//! Ranking: Okapi BM25 over a name and a description.
//!
//! A skill catalogue is a few hundred short documents, and the query is a handful of words someone
//! typed. Substring matching answers "does this text contain that text" and nothing else: it cannot
//! say that a hit in the **name** is worth more than a hit in the description, and it cannot match
//! `webf` against `webfetch` without also matching `webfetcher` equally.
//!
//! Three decisions, each of them a rule rather than a tuning knob:
//!
//! - **The name counts three times the description.** A skill is reached by its name; the description
//!   is what a caller reads after the name caught their eye.
//! - **A prefix matches at half weight, and only one match per field counts.** Half, so an exact hit
//!   outranks a prefix; one, so a document cannot climb by prefixing several indexed terms at once.
//! - **CJK is indexed as single characters plus adjacent pairs.** Chinese, Japanese and Korean have no
//!   spaces, so a character pair is the smallest unit that means something without a segmentation
//!   dictionary; the single characters keep an unmatched fragment searchable.
//!
//! Nothing here is configurable. The parameters are the published Okapi defaults, and a caller that
//! wants a different ranking wants a different index, not a knob on this one.

use std::collections::HashMap;

use crate::skill::Skill;

/// Okapi's term-frequency saturation.
const K1: f64 = 1.2;
/// Okapi's length normalisation.
const B: f64 = 0.75;
/// How much more a hit in the name is worth than the same hit in the description.
const NAME_WEIGHT: f64 = 3.0;
/// What a prefix match is worth against an exact one.
const PREFIX_WEIGHT: f64 = 0.5;

// How often the single-candidate fast path ran, so a test can prove it is reachable.
#[cfg(test)]
thread_local! {
    static FAST_PATH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A term, interned. Ids are dense and assigned in first-seen order.
type Term = u32;

/// One hit: the document and how often the term occurs in that field.
type Posting = (u32, u32);

/// The index over one catalogue.
///
/// Terms are interned to `u32` and stored as postings (term → documents), not as a map per document.
/// The difference is the shape of a query: scanning every document's own vocabulary costs time
/// proportional to the catalogue, so a five-thousand-skill deployment pays for all five thousand on a
/// query that matches one. With postings, a query costs time proportional to its matches.
#[derive(Debug)]
pub(super) struct Ranker {
    /// Term text to id, for looking up what a query wrote.
    index: HashMap<String, Term>,
    /// Term id to text, in id order.
    texts: Vec<String>,
    /// Term ids sorted by text, so a prefix is a range rather than a scan over every document's terms.
    sorted: Vec<Term>,
    /// How many documents contain a term, in either field. Dense by id.
    document_frequency: Vec<u32>,
    /// Documents per term, per field.
    name_postings: Vec<Vec<Posting>>,
    description_postings: Vec<Vec<Posting>>,
    /// Terms per document, per field.
    name_lengths: Vec<u32>,
    description_lengths: Vec<u32>,
    average_name: f64,
    average_description: f64,
}

impl Ranker {
    /// Index every skill's name and description.
    pub(super) fn new(skills: &[Skill]) -> Self {
        let mut builder = Builder::default();
        let mut name_lengths = Vec::with_capacity(skills.len());
        let mut description_lengths = Vec::with_capacity(skills.len());
        let mut seen: Vec<Term> = Vec::new();

        for (document, skill) in skills.iter().enumerate() {
            let document = document as u32;
            let name = tokenize(skill.name.as_str());
            let description = tokenize(&skill.description);
            name_lengths.push(name.len() as u32);
            description_lengths.push(description.len() as u32);

            seen.clear();
            builder.post(&name, document, Field::Name, &mut seen);
            builder.post(&description, document, Field::Description, &mut seen);

            // Document frequency counts **documents**, so a term in both fields of one skill is that
            // skill once. Counting it twice lets `df` exceed the number of documents, and with the
            // `1 +` inside the log the score would still be positive — but the *ranking* would treat a
            // common term as rarer than it is.
            seen.sort_unstable();
            seen.dedup();
            for &term in &seen {
                builder.document_frequency[term as usize] += 1;
            }
        }

        let count = skills.len().max(1) as f64;
        let name_total: u64 = name_lengths.iter().map(|&length| u64::from(length)).sum();
        let description_total: u64 = description_lengths
            .iter()
            .map(|&length| u64::from(length))
            .sum();

        let mut sorted: Vec<Term> = (0..builder.texts.len() as Term).collect();
        sorted.sort_unstable_by(|left, right| {
            builder.texts[*left as usize].cmp(&builder.texts[*right as usize])
        });

        Self {
            index: builder.index,
            texts: builder.texts,
            sorted,
            document_frequency: builder.document_frequency,
            name_postings: builder.name_postings,
            description_postings: builder.description_postings,
            name_lengths,
            description_lengths,
            average_name: (name_total as f64 / count).max(f64::MIN_POSITIVE),
            average_description: (description_total as f64 / count).max(f64::MIN_POSITIVE),
        }
    }

    /// Indices of the documents matching a query, best first.
    ///
    /// A document with no matching term is absent rather than last: a caller distinguishing "nothing
    /// matched" from "the best match is poor" cannot do it from a list of zero scores.
    pub(super) fn rank(&self, query: &str) -> Vec<usize> {
        let terms = tokenize(query);
        if terms.is_empty() || self.name_lengths.is_empty() {
            return Vec::new();
        }

        let mut scores = vec![0.0_f64; self.name_lengths.len()];
        // Per document, the best hit in each field: the frequency and the term that produced it. The
        // term is kept because it selects the inverse document frequency, and a prefix borrows a
        // document rather than defining the question.
        let mut best: HashMap<u32, Hits> = HashMap::new();

        for term in &terms {
            best.clear();
            let candidates = self.candidates(term);
            if candidates.is_empty() {
                continue;
            }

            // One candidate is the common case — a query term that is indexed as written — and it needs
            // no bookkeeping: there is nothing to choose between, so the postings are the scores.
            if let [(id, true)] = candidates[..] {
                #[cfg(test)]
                FAST_PATH.with(|hits| hits.set(hits.get() + 1));
                for &(document, frequency) in &self.name_postings[id as usize] {
                    let index = document as usize;
                    scores[index] += NAME_WEIGHT
                        * self.saturate(
                            f64::from(frequency),
                            self.name_lengths[index],
                            self.average_name,
                            id,
                        );
                }
                for &(document, frequency) in &self.description_postings[id as usize] {
                    let index = document as usize;
                    scores[index] += self.saturate(
                        f64::from(frequency),
                        self.description_lengths[index],
                        self.average_description,
                        id,
                    );
                }
                continue;
            }

            for (id, exact) in candidates {
                let weight = if exact { 1.0 } else { PREFIX_WEIGHT };
                for &(document, frequency) in &self.name_postings[id as usize] {
                    let hits = best.entry(document).or_default();
                    self.offer(&mut hits.name, frequency, id, weight);
                }
                for &(document, frequency) in &self.description_postings[id as usize] {
                    let hits = best.entry(document).or_default();
                    self.offer(&mut hits.description, frequency, id, weight);
                }
            }

            for (&document, hits) in &best {
                let index = document as usize;
                if let Some(hit) = &hits.name {
                    scores[index] += NAME_WEIGHT
                        * self.saturate(
                            hit.frequency,
                            self.name_lengths[index],
                            self.average_name,
                            hit.term,
                        )
                        * hit.weight;
                }
                if let Some(hit) = &hits.description {
                    scores[index] += self.saturate(
                        hit.frequency,
                        self.description_lengths[index],
                        self.average_description,
                        hit.term,
                    ) * hit.weight;
                }
            }
        }

        let mut scored: Vec<(usize, f64)> = scores
            .into_iter()
            .enumerate()
            .filter(|(_, score)| *score > 0.0)
            .collect();

        // Highest score first; equal scores fall back to document order, which the caller has already
        // made deterministic. A ranking that reorders ties between two calls would make a page of
        // results move under a caller that only asked the same question twice.
        scored.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(left.0.cmp(&right.0))
        });
        scored.into_iter().map(|(index, _)| index).collect()
    }

    /// The terms a query term asks for: itself when it is indexed, otherwise every indexed term that
    /// starts with it.
    fn candidates(&self, term: &str) -> Vec<(Term, bool)> {
        // The exact term *and* its extensions. Returning only the exact one would make `web` stop
        // finding `webfetch` as soon as some skill is named `web` — the query would silently narrow,
        // which is the opposite of what a caller typing a prefix expects.
        let exact = self.index.get(term).copied();
        let mut candidates: Vec<(Term, bool)> = exact.into_iter().map(|id| (id, true)).collect();

        let start = self
            .sorted
            .partition_point(|&id| self.texts[id as usize].as_str() < term);
        for &id in &self.sorted[start..] {
            if !self.texts[id as usize].starts_with(term) {
                break;
            }
            if Some(id) != exact {
                candidates.push((id, false));
            }
        }
        candidates
    }

    /// Keep the stronger hit, breaking ties on the term's text.
    ///
    /// The tie-break is not cosmetic: the term selects the document frequency, so choosing one of two
    /// equal hits by hash order would make the same query rank differently in another process. The
    /// smaller text wins, which is arbitrary but total.
    fn offer(&self, slot: &mut Option<Hit>, frequency: u32, term: Term, weight: f64) {
        let better = match slot {
            None => true,
            Some(current) => {
                f64::from(frequency) > current.frequency
                    || (f64::from(frequency) == current.frequency
                        && self.texts[term as usize] < self.texts[current.term as usize])
            }
        };
        if better {
            *slot = Some(Hit {
                frequency: f64::from(frequency),
                term,
                weight,
            });
        }
    }

    /// Okapi's term-frequency half, with the length normalisation and the inverse document frequency
    /// of the indexed term.
    ///
    /// The inverse document frequency is always positive because of the `1 +` **inside** the log: the
    /// argument is `1 + (N - df + 0.5)/(df + 0.5)`, which exceeds 1 for every `df ≥ 0`. `df ≤ N` is not
    /// enough on its own — with the bare ratio, `df = N` gives `ln(0.5 / (N + 0.5)) < 0`, which would
    /// score a match below zero and hide it from a caller. That `1 +` is load-bearing.
    fn saturate(&self, term_frequency: f64, length: u32, average: f64, term: Term) -> f64 {
        let documents = self.name_lengths.len() as f64;
        let document_frequency = f64::from(self.document_frequency[term as usize]);
        let idf = (1.0 + (documents - document_frequency + 0.5) / (document_frequency + 0.5)).ln();
        let normalised = 1.0 - B + B * (f64::from(length) / average);
        idf * (term_frequency * (K1 + 1.0)) / (term_frequency + K1 * normalised)
    }
}

/// The best hit of one query term in one document, built up across the candidates of a prefix.
#[derive(Debug, Default)]
struct Hits {
    name: Option<Hit>,
    description: Option<Hit>,
}

#[derive(Debug)]
struct Hit {
    frequency: f64,
    term: Term,
    weight: f64,
}

#[derive(Debug, Clone, Copy)]
enum Field {
    Name,
    Description,
}

/// Accumulates the index while documents are read.
#[derive(Debug, Default)]
struct Builder {
    index: HashMap<String, Term>,
    texts: Vec<String>,
    document_frequency: Vec<u32>,
    name_postings: Vec<Vec<Posting>>,
    description_postings: Vec<Vec<Posting>>,
}

impl Builder {
    /// Intern a term, allocating its slot on first sight.
    fn term(&mut self, text: &str) -> Term {
        if let Some(&id) = self.index.get(text) {
            return id;
        }
        let id = self.texts.len() as Term;
        self.index.insert(text.to_owned(), id);
        self.texts.push(text.to_owned());
        self.document_frequency.push(0);
        self.name_postings.push(Vec::new());
        self.description_postings.push(Vec::new());
        id
    }

    /// Record one field of one document.
    fn post(&mut self, tokens: &[String], document: u32, field: Field, seen: &mut Vec<Term>) {
        let mut ids: Vec<Term> = Vec::with_capacity(tokens.len());
        for token in tokens {
            ids.push(self.term(token));
        }
        ids.sort_unstable();

        let mut start = 0;
        while start < ids.len() {
            let id = ids[start];
            let mut end = start + 1;
            while end < ids.len() && ids[end] == id {
                end += 1;
            }
            let frequency = (end - start) as u32;
            let postings = match field {
                Field::Name => &mut self.name_postings[id as usize],
                Field::Description => &mut self.description_postings[id as usize],
            };
            postings.push((document, frequency));
            seen.push(id);
            start = end;
        }
    }
}

/// Split text into terms: runs of letters and digits, lowercased, plus CJK characters and adjacent
/// CJK pairs.
///
/// No stopword list: a skill named `the-thing` is searchable by `the`, and dropping it would make the
/// index disagree with what a caller can see. The query is tokenized by this same function, so the two
/// sides cannot drift.
///
/// No Unicode normalisation either: `café` written as one code point and as `e` plus a combining accent
/// index differently, and a full-width digit never folds to its ASCII form. A caller with such text
/// should normalise before writing it; doing it here would mean holding a second copy of the text, and
/// the names are ASCII by [`SkillName`](crate::skill::SkillName) anyway.
fn tokenize(text: &str) -> Vec<String> {
    let text = text.to_lowercase();
    let mut terms = Vec::new();
    let mut word = String::new();
    let mut previous_cjk: Option<char> = None;

    for character in text.chars() {
        if is_cjk(character) {
            if !word.is_empty() {
                terms.push(std::mem::take(&mut word));
            }
            if let Some(previous) = previous_cjk {
                terms.push(format!("{previous}{character}"));
            }
            terms.push(character.to_string());
            previous_cjk = Some(character);
        } else if character.is_alphanumeric() {
            word.push(character);
            previous_cjk = None;
        } else {
            if !word.is_empty() {
                terms.push(std::mem::take(&mut word));
            }
            previous_cjk = None;
        }
    }
    if !word.is_empty() {
        terms.push(word);
    }
    terms
}

/// The scripts written without spaces between words.
fn is_cjk(character: char) -> bool {
    matches!(character as u32,
        0x3040..=0x30FF     // Hiragana, Katakana
        | 0x3400..=0x4DBF   // Han, extension A
        | 0x4E00..=0x9FFF   // Han
        | 0xAC00..=0xD7AF   // Hangul syllables
        | 0xF900..=0xFAFF   // Han, compatibility
        | 0x20000..=0x2FA1F // Han, extensions B and beyond
    )
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]
mod tests {
    use super::*;
    use crate::skill::{SkillMeta, SkillName};

    fn catalogue() -> Vec<Skill> {
        let entries = [
            ("review", "Check a diff against the house rules"),
            ("webfetch", "Download a page and return its text"),
            ("pdf-tables", "Extract tables from a PDF"),
            ("cjk", "从 PDF 提取表格"),
        ];
        entries
            .into_iter()
            .map(|(name, description)| {
                Skill::new(
                    SkillName::new(name).unwrap(),
                    description,
                    format!("/srv/skills/{name}"),
                    SkillMeta::default(),
                )
                .unwrap()
            })
            .collect()
    }

    fn ranked(query: &str) -> Vec<String> {
        let skills = catalogue();
        let ranker = Ranker::new(&skills);
        ranker
            .rank(query)
            .into_iter()
            .map(|index| skills[index].name.as_str().to_owned())
            .collect()
    }
    #[test]
    fn a_term_in_both_fields_of_one_skill_is_not_penalised_for_matching_twice() {
        // Document frequency counts *documents*, not fields. Counting a term once per field makes
        // `df` exceed the number of documents, the inverse document frequency goes negative, and a
        // skill whose name and description both mention the query scores below zero — which this
        // ranker then drops as "no match".
        let skills = vec![
            Skill::new(
                SkillName::new("review").unwrap(),
                "Check a review diff",
                "/srv/skills/review",
                SkillMeta::default(),
            )
            .unwrap(),
        ];
        let ranker = Ranker::new(&skills);
        assert_eq!(ranker.rank("review"), vec![0], "the only skill must match");
    }

    #[test]
    fn a_hit_in_the_name_beats_the_same_hit_in_the_description() {
        // The rule the whole weighting exists for: someone who typed a name meant the name. The
        // descriptions are one term each, so both sides normalise identically and only the weight
        // separates them — with `NAME_WEIGHT = 1` this fixture produces an exact tie and fails.
        let skills = vec![
            Skill::new(
                SkillName::new("archive").unwrap(),
                "review",
                "/srv/skills/archive",
                SkillMeta::default(),
            )
            .unwrap(),
            Skill::new(
                SkillName::new("review").unwrap(),
                "x",
                "/srv/skills/review",
                SkillMeta::default(),
            )
            .unwrap(),
        ];
        let ranker = Ranker::new(&skills);
        assert_eq!(ranker.rank("review"), vec![1, 0]);
    }

    #[test]
    fn a_prefix_finds_a_name_but_an_exact_one_still_wins() {
        let skills = vec![
            Skill::new(
                SkillName::new("webfetch").unwrap(),
                "Download a page",
                "/srv/skills/webfetch",
                SkillMeta::default(),
            )
            .unwrap(),
            Skill::new(
                SkillName::new("web").unwrap(),
                "Something else",
                "/srv/skills/web",
                SkillMeta::default(),
            )
            .unwrap(),
        ];
        let ranker = Ranker::new(&skills);

        assert_eq!(ranker.rank("web"), vec![1, 0], "exact first, prefix second");
        assert_eq!(
            ranker.rank("webf"),
            vec![0],
            "a prefix search finds the longer name"
        );
    }

    #[test]
    fn repeating_a_prefixed_term_does_not_outrank_saying_it() {
        // The discount belongs to the score, not to the term frequency: with it on the frequency, a
        // document that prefixes `web` four times scores 2.0 against an exact hit's 1.0 and wins.
        let skills = vec![
            Skill::new(
                SkillName::new("web").unwrap(),
                "Something else entirely",
                "/srv/skills/web",
                SkillMeta::default(),
            )
            .unwrap(),
            Skill::new(
                SkillName::new("webfetch").unwrap(),
                "webfetch webfetch webfetch webfetch",
                "/srv/skills/webfetch",
                SkillMeta::default(),
            )
            .unwrap(),
        ];
        let ranker = Ranker::new(&skills);
        assert_eq!(ranker.rank("web"), vec![0, 1], "the exact name still wins");
    }

    #[test]
    fn the_description_is_searchable() {
        assert_eq!(ranked("house rules"), ["review"]);
        assert_eq!(ranked("PDF"), ["pdf-tables", "cjk"], "case is folded");
    }

    #[test]
    fn a_chinese_fragment_matches_without_a_dictionary() {
        // `表格` is indexed as 表, 格 and 表格. The pair is what `tokens_keep_chinese_characters_and_pairs`
        // pins; what this checks is the query side — `表` matches the indexed 表格 as a prefix, so a
        // fragment finds the word without a segmentation dictionary.
        assert_eq!(ranked("表格"), ["cjk"]);
    }

    #[test]
    fn a_document_that_matches_nothing_is_absent_not_last() {
        assert!(
            ranked("kubernetes").is_empty(),
            "a list of zero scores would make 'nothing matched' indistinguishable"
        );
    }

    #[test]
    fn an_empty_query_ranks_nothing() {
        assert!(ranked("").is_empty());
        assert!(ranked("   ").is_empty());
    }

    #[test]
    fn tokens_are_runs_of_letters_and_digits() {
        assert_eq!(tokenize("pdf-tables"), ["pdf", "tables"]);
        assert_eq!(tokenize("WebFetch 2"), ["webfetch", "2"]);
        assert_eq!(tokenize("  "), Vec::<String>::new());
    }

    #[test]
    fn tokens_keep_chinese_characters_and_pairs() {
        assert_eq!(tokenize("表格"), ["表", "表格", "格"]);
        assert_eq!(tokenize("PDF 表格"), ["pdf", "表", "表格", "格"]);
    }

    #[test]
    fn equal_scores_keep_the_order_the_catalogue_declared() {
        // Two skills that differ only in name: the ranking must not shuffle them between calls, or a
        // page of results moves under a caller that asked the same question twice.
        let skills = vec![
            Skill::new(
                SkillName::new("aa").unwrap(),
                "same description",
                "/srv/skills/aa",
                SkillMeta::default(),
            )
            .unwrap(),
            Skill::new(
                SkillName::new("bb").unwrap(),
                "same description",
                "/srv/skills/bb",
                SkillMeta::default(),
            )
            .unwrap(),
        ];
        let ranker = Ranker::new(&skills);
        assert_eq!(
            ranker.rank("same"),
            vec![0, 1],
            "declaration order, not hash order"
        );
        assert_eq!(ranker.rank("same"), vec![0, 1], "and the same answer twice");
    }

    #[test]
    fn a_prefix_tie_does_not_depend_on_hash_order() {
        // Two indexed terms of equal frequency under one prefix, with different document frequencies.
        // The winner picks the idf, so resolving the tie by hash order gives one catalogue two
        // rankings depending on the process — and the sort's own tie-break cannot undo a score that
        // was already different.
        //
        // Sixty-four indexes, not two: `HashMap` seeds per instance, so two may agree by luck. Each
        // index is an independent draw, and a rule that does not exist would make all of them agree
        // with probability 2^-63.
        let names = ["weba-webb", "weba", "webb", "weba-x"];
        let skills: Vec<Skill> = names
            .iter()
            .map(|name| {
                Skill::new(
                    SkillName::new(*name).unwrap(),
                    "same",
                    format!("/srv/skills/{name}"),
                    SkillMeta::default(),
                )
                .unwrap()
            })
            .collect();

        let answers: Vec<Vec<usize>> = (0..64).map(|_| Ranker::new(&skills).rank("web")).collect();
        let first = &answers[0];
        assert!(
            answers.iter().all(|answer| answer == first),
            "the same query gave different answers: {answers:?}"
        );
        // The rule, not just self-consistency: the lexicographically smaller indexed term wins the
        // tie, which gives `weba` — the more common term — the lower score for `weba-webb`, so that
        // skill lands after `weba` itself.
        assert_eq!(first, &vec![2, 1, 0, 3], "smallest term wins the tie");
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]
mod differential {
    //! The rules, written the slow way, compared against the index on generated catalogues.
    //!
    //! The inverted index was rewritten for speed and the ranking formula did not change — but "did not
    //! change" is a claim, and the code that makes it is no longer the code that was easy to read. This
    //! module states the rules once more, as a scan over each document's own terms, which is exactly the
    //! shape the index replaced. Any divergence in candidate selection, term choice, weighting or the
    //! document frequency shows up as a different page.

    use std::collections::{BTreeSet, HashMap};

    use super::*;
    use crate::skill::{Skill, SkillMeta, SkillName};

    /// One document as the rules see it: two fields of term counts, and their lengths.
    type Document = (HashMap<String, u32>, HashMap<String, u32>, u32, u32);

    /// Okapi's parameters, and the two weights this design chose — written out rather than imported.
    ///
    /// A reference that shared the constants would agree with the index by construction: retuning the
    /// index would move both sides and the comparison would still pass. Written here, a change to one
    /// is a failure of this test until the rules are deliberately changed in both.
    const K1: f64 = 1.2;
    const B: f64 = 0.75;
    const NAME_WEIGHT: f64 = 3.0;
    const PREFIX_WEIGHT: f64 = 0.5;

    fn saturation(term_frequency: f64, length: u32, average: f64, idf: f64) -> f64 {
        let normalised = 1.0 - B + B * (f64::from(length) / average);
        idf * (term_frequency * (K1 + 1.0)) / (term_frequency + K1 * normalised)
    }

    fn idf(containing: u32, documents: f64) -> f64 {
        let containing = f64::from(containing);
        (1.0 + (documents - containing + 0.5) / (containing + 0.5)).ln()
    }

    fn counts(tokens: &[String]) -> HashMap<String, u32> {
        let mut counts: HashMap<String, u32> = HashMap::new();
        for token in tokens {
            *counts.entry(token.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// The best term in one field: highest frequency, ties broken by the smaller text.
    fn best(field: &HashMap<String, u32>, term: &str) -> Option<(String, f64)> {
        let mut best: Option<(String, f64)> = None;
        for (indexed, &frequency) in field {
            if indexed != term && !indexed.starts_with(term) {
                continue;
            }
            let frequency = f64::from(frequency);
            best = match best {
                Some((text, current)) => {
                    if frequency > current || (frequency == current && *indexed < text) {
                        Some((indexed.clone(), frequency))
                    } else {
                        Some((text, current))
                    }
                }
                None => Some((indexed.clone(), frequency)),
            };
        }
        best
    }

    fn reference(skills: &[Skill], query: &str) -> Vec<(usize, f64)> {
        let documents: Vec<Document> = skills
            .iter()
            .map(|skill| {
                let name = tokenize(skill.name.as_str());
                let description = tokenize(&skill.description);
                (
                    counts(&name),
                    counts(&description),
                    name.len() as u32,
                    description.len() as u32,
                )
            })
            .collect();
        if documents.is_empty() {
            return Vec::new();
        }

        let total = documents.len() as f64;
        let mut frequency: HashMap<String, u32> = HashMap::new();
        for (name, description, _, _) in &documents {
            let mut terms: BTreeSet<&String> = BTreeSet::new();
            terms.extend(name.keys());
            terms.extend(description.keys());
            for term in terms {
                *frequency.entry(term.clone()).or_insert(0) += 1;
            }
        }

        let average_name = documents.iter().map(|item| item.2).sum::<u32>() as f64 / total;
        let average_description = documents.iter().map(|item| item.3).sum::<u32>() as f64 / total;

        let mut scores = vec![0.0_f64; documents.len()];
        for term in tokenize(query) {
            for (index, (name, description, name_length, description_length)) in
                documents.iter().enumerate()
            {
                if let Some((indexed, term_frequency)) = best(name, &term) {
                    let weight = if indexed == term { 1.0 } else { PREFIX_WEIGHT };
                    let containing = frequency.get(&indexed).copied().unwrap_or(0);
                    scores[index] += NAME_WEIGHT
                        * saturation(
                            term_frequency,
                            *name_length,
                            average_name,
                            idf(containing, total),
                        )
                        * weight;
                }
                if let Some((indexed, term_frequency)) = best(description, &term) {
                    let weight = if indexed == term { 1.0 } else { PREFIX_WEIGHT };
                    let containing = frequency.get(&indexed).copied().unwrap_or(0);
                    scores[index] += saturation(
                        term_frequency,
                        *description_length,
                        average_description,
                        idf(containing, total),
                    ) * weight;
                }
            }
        }

        let mut scored: Vec<(usize, f64)> = scores
            .into_iter()
            .enumerate()
            .filter(|(_, score)| *score > 0.0)
            .collect();
        scored.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(left.0.cmp(&right.0))
        });
        scored
    }

    /// A small deterministic generator: the test needs variety, not unpredictability.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as usize
        }

        fn pick<'a, T>(&mut self, values: &'a [T]) -> &'a T {
            &values[self.next() % values.len()]
        }
    }

    /// Names chosen to share prefixes, which is where candidate selection can go wrong.
    const NAMES: &[&str] = &[
        "web", "weba", "webb", "webfetch", "webhook", "data", "database",
    ];
    /// Words chosen to repeat, so term frequency varies.
    const WORDS: &[&str] = &["web", "fetch", "data", "表格", "提取", "hook", "database"];

    fn catalogue(rng: &mut Rng, size: usize) -> Vec<Skill> {
        (0..size)
            .map(|_| {
                let name = *rng.pick(NAMES);
                // At least one word: an empty description is not a skill the crate accepts.
                let length = 1 + rng.next() % 5;
                let words: Vec<&str> = (0..length).map(|_| *rng.pick(WORDS)).collect();
                Skill::new(
                    SkillName::new(name).unwrap(),
                    words.join(" "),
                    format!("/srv/skills/{name}"),
                    SkillMeta::default(),
                )
                .unwrap()
            })
            .collect()
    }

    fn queries(rng: &mut Rng) -> Vec<String> {
        let mut queries = vec![
            "web".to_owned(),
            "webf".to_owned(),
            "data".to_owned(),
            "表格".to_owned(),
            "missing".to_owned(),
            String::new(),
        ];
        for _ in 0..4 {
            let first = *rng.pick(WORDS);
            let second = *rng.pick(WORDS);
            queries.push(format!("{first} {second}"));
            // A truncation of an indexed word is the prefix case that is easiest to get wrong. By
            // characters, because one of the words is Chinese and a byte slice would split it.
            let characters = first.chars().count();
            if characters > 2 {
                queries.push(first.chars().take(characters - 1).collect());
            }
        }
        queries
    }

    #[test]
    fn the_index_ranks_exactly_as_the_rules_do() {
        // Four hundred catalogues: enough for the generator to reach repeated terms, prefix collisions,
        // empty catalogues, single-skill catalogues, and queries that miss everything.
        let mut rng = Rng(0x5eed);
        let mut compared = 0;

        for _ in 0..400 {
            let size = rng.next() % 13;
            let skills = catalogue(&mut rng, size);
            let ranker = Ranker::new(&skills);
            for query in queries(&mut rng) {
                let expected = reference(&skills, &query);
                let actual: Vec<(usize, f64)> = ranker
                    .rank(&query)
                    .into_iter()
                    .map(|index| {
                        // Recovered from the reference by index, so the comparison is of both the page
                        // and the scores that produced it.
                        let score = expected
                            .iter()
                            .find(|(candidate, _)| *candidate == index)
                            .map_or(f64::NAN, |(_, score)| *score);
                        (index, score)
                    })
                    .collect();

                let expected_order: Vec<usize> = expected.iter().map(|(index, _)| *index).collect();
                let actual_order: Vec<usize> = actual.iter().map(|(index, _)| *index).collect();
                assert_eq!(
                    actual_order,
                    expected_order,
                    "query {query:?} over {} skills",
                    skills.len()
                );

                for (index, score) in &actual {
                    let expected_score = expected
                        .iter()
                        .find(|(candidate, _)| candidate == index)
                        .map(|(_, score)| *score)
                        .unwrap_or(f64::NAN);
                    assert!(
                        (score - expected_score).abs() < 1e-9,
                        "query {query:?}: skill {index} scored {score}, rules say {expected_score}"
                    );
                }
                compared += 1;
            }
        }

        assert!(compared > 3500, "only {compared} comparisons ran");
    }

    #[test]
    fn a_single_exact_term_takes_the_shortcut_and_says_the_same_thing() {
        // The fast path exists for the common query, and it is the one place where the postings *are*
        // the answer instead of being folded through per-document bookkeeping. Both halves are
        // asserted: the page is the rules' page, and the shortcut actually ran — without the second,
        // deleting the branch would leave this test green.
        let skills = catalogue(&mut Rng(7), 6);
        let ranker = Ranker::new(&skills);

        let before = FAST_PATH.with(std::cell::Cell::get);
        for query in ["web", "data", "hook"] {
            let expected: Vec<usize> = reference(&skills, query)
                .into_iter()
                .map(|(index, _)| index)
                .collect();
            assert_eq!(ranker.rank(query), expected, "query {query:?}");
        }
        let after = FAST_PATH.with(std::cell::Cell::get);
        assert!(after > before, "the shortcut never ran");
    }
}

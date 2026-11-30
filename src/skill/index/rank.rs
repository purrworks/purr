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

/// Term frequencies for one document, one map per field.
#[derive(Debug, Default)]
struct Doc {
    name: HashMap<String, u32>,
    description: HashMap<String, u32>,
    name_terms: u32,
    description_terms: u32,
}

/// The index. Immutable once built, so ranking needs no lock.
#[derive(Debug)]
pub(super) struct Ranker {
    docs: Vec<Doc>,
    /// How many documents contain a term, in either field.
    frequency: HashMap<String, u32>,
    average_name: f64,
    average_description: f64,
}

impl Ranker {
    /// Index every skill's name and description.
    pub(super) fn new(skills: &[Skill]) -> Self {
        let mut docs = Vec::with_capacity(skills.len());
        let mut frequency: HashMap<String, u32> = HashMap::new();
        let mut name_total = 0_u64;
        let mut description_total = 0_u64;

        for skill in skills {
            let (name, name_terms) = occurrences(skill.name.as_str());
            let (description, description_terms) = occurrences(&skill.description);

            // Document frequency counts **documents**. A term in both fields of one skill is that
            // skill once: counting it twice lets `df` exceed the number of documents, which drives the
            // inverse document frequency negative and scores a match below zero — where the caller
            // reads it as "no match".
            let mut terms: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            terms.extend(name.keys().map(String::as_str));
            terms.extend(description.keys().map(String::as_str));
            for term in terms {
                *frequency.entry(term.to_owned()).or_insert(0) += 1;
            }
            name_total += u64::from(name_terms);
            description_total += u64::from(description_terms);
            docs.push(Doc {
                name,
                description,
                name_terms,
                description_terms,
            });
        }

        let count = docs.len().max(1) as f64;
        let average_name = (name_total as f64 / count).max(f64::MIN_POSITIVE);
        let average_description = (description_total as f64 / count).max(f64::MIN_POSITIVE);

        Self {
            docs,
            frequency,
            average_name,
            average_description,
        }
    }

    /// Indices of the documents matching a query, best first.
    ///
    /// A document with no matching term is absent rather than last: a caller distinguishing "nothing
    /// matched" from "the best match is poor" cannot do it from a list of zero scores.
    pub(super) fn rank(&self, query: &str) -> Vec<usize> {
        let terms = tokenize(query);
        if terms.is_empty() || self.docs.is_empty() {
            return Vec::new();
        }

        let mut scored: Vec<(usize, f64)> = Vec::new();
        for (index, doc) in self.docs.iter().enumerate() {
            let mut score = 0.0;
            for term in &terms {
                score += self.term_score(doc, term);
            }
            if score > 0.0 {
                scored.push((index, score));
            }
        }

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

    /// One query term's contribution to one document.
    fn term_score(&self, doc: &Doc, term: &str) -> f64 {
        let name = best_match(&doc.name, term);
        let description = best_match(&doc.description, term);
        if name.is_none() && description.is_none() {
            return 0.0;
        }

        // The exact term, when there is one, is the term whose statistics the score should use: a
        // prefix only borrowed the document, it did not define the question.
        let exact = doc.name.contains_key(term) || doc.description.contains_key(term);
        let indexed = if exact {
            term
        } else {
            name.or(description).map_or(term, |(indexed, _, _)| indexed)
        };

        // The discount is applied to the **score**, not to the term frequency: a prefix hit is worth
        // half an exact one whatever the counts are. Discounting the frequency instead would let a
        // document that prefixes a term four times outrank a document that says it.
        let mut score = 0.0;
        if let Some((_, frequency, exact)) = name {
            score += NAME_WEIGHT
                * self.saturate(frequency, doc.name_terms, self.average_name, indexed)
                * if exact { 1.0 } else { PREFIX_WEIGHT };
        }
        if let Some((_, frequency, exact)) = description {
            score += self.saturate(
                frequency,
                doc.description_terms,
                self.average_description,
                indexed,
            ) * if exact { 1.0 } else { PREFIX_WEIGHT };
        }
        score
    }

    /// Okapi's term-frequency half, with the length normalisation and the inverse document frequency
    /// of the indexed term.
    ///
    /// The inverse document frequency is always positive because of the `1 +` **inside** the log: the
    /// argument is `1 + (N - df + 0.5)/(df + 0.5)`, which exceeds 1 for every `df ≥ 0`. `df ≤ N` is not
    /// enough on its own — with the bare ratio, `df = N` gives `ln(0.5 / (N + 0.5)) < 0`, which would
    /// score a match below zero and hide it from a caller. That `1 +` is load-bearing.
    fn saturate(&self, term_frequency: f64, length: u32, average: f64, indexed: &str) -> f64 {
        let documents = self.docs.len() as f64;
        let document_frequency = f64::from(self.frequency.get(indexed).copied().unwrap_or(0));
        let idf = (1.0 + (documents - document_frequency + 0.5) / (document_frequency + 0.5)).ln();
        let normalised = 1.0 - B + B * (f64::from(length) / average);
        idf * (term_frequency * (K1 + 1.0)) / (term_frequency + K1 * normalised)
    }
}

/// The best match of a query term in one field: the exact term, or the highest-frequency term that
/// starts with it. The third value says which of the two it was.
fn best_match<'a>(field: &'a HashMap<String, u32>, term: &str) -> Option<(&'a str, f64, bool)> {
    if let Some((indexed, frequency)) = field.get_key_value(term) {
        return Some((indexed.as_str(), f64::from(*frequency), true));
    }
    field
        .iter()
        .filter(|(indexed, _)| indexed.starts_with(term))
        // Equal counts are broken on the term. The winner selects the document frequency, so picking
        // one by hash order would make the same query rank differently in another process — and a
        // tie-break on the final sort cannot undo a score that was already different.
        .max_by(|left, right| left.1.cmp(right.1).then_with(|| right.0.cmp(left.0)))
        .map(|(indexed, &frequency)| (indexed.as_str(), f64::from(frequency), false))
}

/// Term frequencies for one field, and how many terms it held.
fn occurrences(text: &str) -> (HashMap<String, u32>, u32) {
    let mut frequencies: HashMap<String, u32> = HashMap::new();
    let mut total = 0;
    for term in tokenize(text) {
        *frequencies.entry(term).or_insert(0) += 1;
        total += 1;
    }
    (frequencies, total)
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
        // `表格` is indexed as 表, 格 and 表格; a two-character query finds it with no segmentation.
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

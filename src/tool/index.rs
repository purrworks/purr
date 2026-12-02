//! The seam a tool index answers through, and the one this crate ships.
//!
//! A catalogue that outgrows a prompt has to be searchable, and **how** it is searched is a storage
//! decision: a lexical ranker over the text, an embedding store over vectors, a hand-written allow-list
//! keyed by the turn. [`ToolIndex`] is the seam those answer through, and [`Lexical`] is the one this
//! crate ships.
//!
//! Nothing joins an index to a [`Registry`](super::Registry) on the caller's behalf. The index is
//! derived from [`definitions`](super::Registry::definitions), so the caller decides what to hand over
//! and when — a registry that kept an index would carry a cache it had to invalidate on every refresh,
//! and a caller whose catalogue changes on a schedule it chose would be paying for that invalidation
//! either way.

use crate::error::Result;
use crate::message::{ToolDefinition, ToolName};
use crate::search::{Bm25, Document, Query};

/// Something that answers "which tools match this".
///
/// The definitions are a parameter because a ranker can only answer about the slice it is given: the
/// caller owns what is current and hands one catalogue over per call, so the question and the corpus
/// arrive together. A store that keeps its own corpus — an embedding service, an allow-list — is
/// allowed to ignore the parameter, and is then the one responsible for what it serves.
pub trait ToolIndex: Send + Sync {
    /// The tools matching a query, in the order they should be presented, at most `query.limit` of them
    /// when one is given, after skipping `query.offset`.
    ///
    /// What "matching" means is the implementation's decision — a lexical ranker, an embedding store, a
    /// hand-written allow-list — and an empty `text` means everything. The crate does not define the
    /// rule, for the reason [`SkillIndex`](crate::skill::SkillIndex) gives: two stores answering one
    /// question under one trait must not each claim to be the answer.
    ///
    /// # Errors
    ///
    /// The store could not be read. An index that ranks text it was handed cannot fail; one that
    /// queries a database or an embedding service can.
    fn search(&self, query: Query<'_>, tools: &[ToolDefinition]) -> Result<Vec<ToolName>>;
}

/// The index this crate ships: a lexical rank, by [`Bm25`], over a tool's name and its description.
///
/// Stateless: it holds nothing. The ranker is built from the slice handed to each call, so an answer is
/// a pure function of the definitions the caller passed. That means this index adds no staleness of its
/// own — and also that it cannot tell whether the slice it was given is still the one being served:
/// keeping `definitions()` across a [`Registry::refresh`](super::Registry::refresh) is the caller's
/// decision, and the answer then describes the catalogue that slice holds rather than the one being
/// served. `benches/tool.rs` measures the rebuild, which is what a pure function per query costs. An
/// application that wants a cache, an embedding store or an allow-list implements [`ToolIndex`] itself;
/// there is nothing on this one to configure.
///
/// # What a caller can observe
///
/// A tie is broken by the slice: the ranked path keeps the order the definitions arrived in, while an
/// empty query sorts by name, so a caller that assembles its own slice gets a different tie order from
/// the two paths. And two definitions with one name come back twice — nothing here deduplicates,
/// because the slice is the caller's to keep unique. `definitions()` cannot produce such a pair, since
/// it is a map keyed by name.
///
/// # What is indexed, and what is not
///
/// The name and the description. Not [`input_schema`](ToolDefinition::input_schema): argument text
/// stays out of the ranking. Argument names are the most repeated tokens in a tool catalogue — `id`,
/// `limit`, `query`, `name` — so indexing them widens every tool's document without separating any two
/// of them, and a tool's contract is its description. That is a choice rather than a property of JSON
/// Schema: recall relies on descriptions written to be found, and a catalogue of one-word descriptions
/// will search worse than one whose descriptions say what the tool is for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Lexical;

impl Lexical {
    /// The index, as a value a caller can name.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ToolIndex for Lexical {
    fn search(&self, query: Query<'_>, tools: &[ToolDefinition]) -> Result<Vec<ToolName>> {
        let text = query.text.trim();
        let ranked: Vec<&ToolDefinition> = if text.is_empty() {
            // "Show me what there is" and "find me something" must not disagree about what everything
            // is, so an empty query answers in name order — the same order `definitions()` is already
            // in — rather than in whatever order the caller's slice happened to arrive.
            let mut all: Vec<&ToolDefinition> = tools.iter().collect();
            all.sort_by(|left, right| left.name.cmp(&right.name));
            all
        } else {
            let documents: Vec<Document<'_>> = tools.iter().map(document).collect();
            Bm25::new(documents.iter().copied())
                .rank(text)
                .into_iter()
                .map(|index| &tools[index])
                .collect()
        };

        Ok(ranked
            .into_iter()
            .skip(query.offset)
            .take(query.limit.unwrap_or(usize::MAX))
            .map(|definition| definition.name.clone())
            .collect())
    }
}

/// A definition as the ranker reads it: the name, the description, and nothing else.
fn document(definition: &ToolDefinition) -> Document<'_> {
    Document {
        name: definition.name.as_str(),
        description: &definition.description,
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]
mod tests {
    use super::*;

    fn tool(name: &str, description: &str) -> ToolDefinition {
        ToolDefinition {
            name: ToolName::new(name).unwrap(),
            description: description.to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
        }
    }

    fn searched(query: Query<'_>, tools: &[ToolDefinition]) -> Vec<String> {
        Lexical::new()
            .search(query, tools)
            .unwrap()
            .into_iter()
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    #[test]
    fn a_tool_found_by_its_name_outranks_one_found_by_its_description() {
        // The rule the whole weighting exists for: someone who typed a name meant the name. Both
        // descriptions are one term and both names are one term, so the two documents normalise
        // identically and only the name's weight separates them — with the weight gone this fixture is
        // an exact tie, declared order wins, and the answer starts with `archive`.
        let tools = [tool("archive", "review"), tool("review", "diffs")];
        assert_eq!(
            searched(Query::new("review"), &tools),
            ["review", "archive"]
        );
    }

    #[test]
    fn a_term_prefix_finds_a_tool_and_an_exact_hit_comes_first() {
        let tools = [
            tool("webfetch", "Download a page"),
            tool("web", "Something else"),
        ];
        assert_eq!(searched(Query::new("web"), &tools), ["web", "webfetch"]);
        assert_eq!(
            searched(Query::new("webf"), &tools),
            ["webfetch"],
            "a prefix reaches the longer name without the shorter one"
        );
    }

    #[test]
    fn an_empty_query_lists_every_tool_in_name_order() {
        // The slice arrives in declaration order on purpose: an index that echoed it would pass a test
        // whose fixture was already sorted, and a caller assembling tools in the order it registered
        // them would get a list that changes with registration rather than with the catalogue.
        let tools = [
            tool("zulu", "Last alphabetically, first here"),
            tool("alpha", "First alphabetically"),
            tool("mike", "In the middle"),
        ];
        assert_eq!(
            searched(Query::all(), &tools),
            ["alpha", "mike", "zulu"],
            "everything means everything, in name order"
        );
        assert_eq!(
            searched(Query::all().limit(0), &tools),
            Vec::<String>::new(),
            "zero asks for none of them, which is not the same as unlimited"
        );
    }

    #[test]
    fn an_offset_pages_the_ranked_order_rather_than_the_name_order() {
        // Two orders are in play and they disagree here: the ranking puts `kubernetes` first because
        // the query is its name, while name order puts `aaa` first. A page at offset one is `aaa` only
        // if the skip happened after the ranking.
        let tools = [
            tool("aaa", "kubernetes deploy"),
            tool("mmm", "kubernetes deploy"),
            tool("kubernetes", "Run a command"),
        ];
        let ranked = searched(Query::new("kubernetes"), &tools);
        assert_eq!(
            ranked,
            ["kubernetes", "aaa", "mmm"],
            "the name hit leads, and the two description hits keep declaration order"
        );

        assert_eq!(
            searched(Query::new("kubernetes").offset(1).limit(1), &tools),
            ["aaa"],
            "offset skips into the ranked page, not into the name order"
        );
        assert!(
            searched(Query::new("kubernetes").limit(0), &tools).is_empty(),
            "zero is none of them on the ranked path too, not unlimited"
        );
        assert_eq!(
            searched(Query::all().offset(1).limit(1), &tools),
            ["kubernetes"],
            "and an empty query pages its own order"
        );
    }

    #[test]
    fn a_tool_with_no_description_is_still_found_by_its_name() {
        // The limit case of the description the type's doc contemplates: a definition with the least
        // text there is. It is found by its name, and an empty description is not a wildcard — a term
        // that only the other tool's description carries does not reach it.
        let tools = [tool("deploy", ""), tool("report", "Write a report")];
        assert_eq!(searched(Query::new("deploy"), &tools), ["deploy"]);
        assert_eq!(
            searched(Query::new("report"), &tools),
            ["report"],
            "the empty description matches nothing, not everything"
        );
    }

    #[test]
    fn a_query_matching_nothing_returns_an_empty_list_rather_than_everything() {
        let tools = [tool("webfetch", "Download a page")];
        assert!(
            searched(Query::new("kubernetes"), &tools).is_empty(),
            "a miss is an empty answer, not the whole catalogue"
        );
        assert!(
            searched(Query::new("kubernetes"), &[]).is_empty(),
            "and an empty catalogue has nothing to offer either way"
        );
    }

    #[test]
    fn argument_names_are_not_searchable() {
        // The owner's decision, and the one an implementer will reach to undo: the schema is right
        // there, `repository` is a word in it, and indexing it would make this tool findable by the
        // name of one of its arguments. Argument names are the most repeated tokens in a catalogue, so
        // they would widen every document without separating any two of them.
        let mut fetch = tool("fetch", "Download a page and return its text");
        fetch.input_schema = serde_json::json!({
            "type": "object",
            "properties": {"repository": {"type": "string"}},
        });
        assert!(
            searched(Query::new("repository"), std::slice::from_ref(&fetch)).is_empty(),
            "the schema is not part of the document"
        );

        let described = tool("described", "Read the repository at a git URL");
        assert_eq!(
            searched(Query::new("repository"), &[described]),
            ["described"],
            "the miss above is the schema, not the query"
        );
    }
}

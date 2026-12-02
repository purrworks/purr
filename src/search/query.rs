//! The question: what to match, and how much of the answer.

/// What a caller wants back.
///
/// A struct rather than a second parameter, because a store needs the **limit** to be part of the
/// question: an index that ranks by similarity cannot stop early if it learns the limit after
/// computing every score, and a database would rather be told `LIMIT 5` than hand back a thousand rows
/// for the caller to truncate.
///
/// `limit: None` means no limit. `Some(0)` means none of them, which is a different answer.
///
/// `text` is **opaque**. The crate does not say what a query is made of: a store may treat it as one
/// substring, split it on spaces, stem it, or embed it and compare vectors — which is what makes
/// several keywords, a BM25 ranker, or a phrase query a storage decision rather than a parameter here.
/// What the crate promises is only that the answer comes back in the order the store ranks it.
///
/// The same goes for paging: `offset` skips into **that** order, so a page is stable only while the
/// catalogue does not change between two calls. A store that reorders on every access makes the second
/// page a different set, and nothing here can prevent that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<'a> {
    /// The text to match. Empty means everything.
    pub text: &'a str,
    /// How many to return at most.
    pub limit: Option<usize>,
    /// How many of the ranked results to skip first.
    pub offset: usize,
}

impl<'a> Query<'a> {
    /// A query with neither a limit nor an offset.
    #[must_use]
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            limit: None,
            offset: 0,
        }
    }

    /// Everything, with no limit.
    #[must_use]
    pub fn all() -> Self {
        Self::new("")
    }

    /// Return at most this many.
    #[must_use]
    pub fn limit(self, limit: usize) -> Self {
        Self {
            limit: Some(limit),
            ..self
        }
    }

    /// Skip this many ranked results first.
    #[must_use]
    pub fn offset(self, offset: usize) -> Self {
        Self { offset, ..self }
    }
}

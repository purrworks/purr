//! What a ranker is given: two fields of text.

/// One thing there is to rank.
///
/// Borrowed, and two fields rather than a type: the index keeps its own vocabulary of what a thing is
/// — a skill, later a tool and the arguments it takes — and hands over the text. Nothing here
/// validates the text, because a name is whatever the index it came from called it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Document<'a> {
    /// What a caller types to reach it. Indexed at three times the weight of the description.
    pub name: &'a str,
    /// The line a caller reads after the name caught their eye.
    pub description: &'a str,
}

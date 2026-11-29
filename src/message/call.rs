//! One call, and the answer to it.

use super::*;
use serde::{Deserialize, Serialize};

/// One call the model asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The provider-assigned id. Results echo it, and a batch folds back in this
    /// order.
    pub id: String,
    /// Which tool.
    pub name: ToolName,
    /// What to pass. Opaque here: decoding it is the tool's business.
    #[serde(default)]
    pub arguments: ToolArguments,
}
/// What one call produced.
///
/// Three fields, and no more. A tool does not report cost here and does not ask
/// for visibility here: the first is accounting's vocabulary and the second is a
/// projection's, and both would make a result carry an opinion it cannot be
/// held to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    /// Which call this answers.
    pub call_id: String,
    /// What to hand the model. Content, not a string: a tool that returns an
    /// image and one that returns prose travel the same path.
    pub content: Content,
    /// Whether the model should read this as a failure.
    ///
    /// The error text is the recovery information, so a failure is content with
    /// this flag rather than an absent result.
    #[serde(default)]
    pub is_error: bool,
}
impl ToolResult {
    /// A successful result.
    #[must_use]
    pub fn ok(call_id: impl Into<String>, content: Content) -> Self {
        Self {
            call_id: call_id.into(),
            content,
            is_error: false,
        }
    }
    /// A failure the model must read.
    #[must_use]
    pub fn failed(call_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            content: Content::text(message),
            is_error: true,
        }
    }
}

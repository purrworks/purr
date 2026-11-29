//! What a model is given, and what comes back.
//!
//! A message is a role plus ordered parts. The parts are the union both sides of every seam agree
//! on: a tool result is a part in the same way a paragraph is, which is why a failed call needs no
//! second error channel — the text the model must read lives in a part.
//!
//! The tool nouns — [`ToolName`], [`ToolDefinition`], [`ToolArguments`], [`ToolCall`] and
//! [`ToolResult`] — live here for the same reason. A definition is not a message, but both are input
//! a model reads, and keeping them beside the messages is what lets `inference` name a tool schema
//! without depending on `tool`.

mod content;
mod conversation;
mod part;
mod record;
#[cfg(test)]
mod tests;
mod tool;

pub use content::Content;
pub use conversation::{validate_callable, validate_well_formed};
pub use part::{MediaSource, Part, PartKind};
pub use record::{Message, Metadata, Role};
pub use tool::{ToolArguments, ToolCall, ToolDefinition, ToolName, ToolResult};

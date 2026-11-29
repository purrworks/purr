//! What a model is given, and what comes back.
//!
//! A message is a role plus ordered parts. The parts are the union both sides of every seam agree
//! on: a tool result is a part in the same way a paragraph is, which is why a failed call needs no
//! second error channel — the text the model must read lives in a part.
//!
//! [`ToolDefinition`] and [`ToolName`] live here for the same reason. A definition is not a message,
//! but both are input a model reads, and keeping them beside the messages is what lets `inference`
//! name a tool schema without depending on `tool`.

mod arguments;
mod content;
mod conversation;
mod definition;
mod part;
mod record;
#[cfg(test)]
mod tests;
mod tool;

pub use arguments::{Arguments, ToolCall, ToolResult};
pub use content::Content;
pub use conversation::{validate_callable, validate_well_formed};
pub use definition::ToolDefinition;
pub use part::{MediaSource, Part, PartKind};
pub use record::{Message, Metadata, Role};
pub use tool::ToolName;

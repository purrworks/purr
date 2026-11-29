//! A little kit for agents with claws.
//!
//! `purr` supplies the pieces an application needs to assemble its own agent, and nothing that
//! assembles one for it.
//!
//! | Module | What it covers |
//! | --- | --- |
//! | [`error`] | One failure shape, with a coordinate in the request. |
//! | [`message`] | Messages, their parts, and the tool definitions that ride beside them. |
//! | [`inference`] | Model identity, capabilities and limits, extensions, and what a call cost. |
//!
//! What is absent is as deliberate as what is present. There is no loop, no storage, no session and
//! no provider client: the application owns the conversation and decides when to call a model or run
//! a tool. `docs/architecture.md` states the rules that decide where a type lives.

pub mod error;
pub mod inference;
pub mod message;

pub use error::{Error, ErrorKind, Result};
pub use inference::{
    Billing, CacheTtl, Capabilities, Details, ExtensionId, ExtensionSet, Field, FinishReason,
    InputTokenUsage, Lifecycle, Limits, Modality, Mode, ModelDescriptor, ModelId, ModelRef, Money,
    Outcome, Output, OutputTokenUsage, ReasoningAccounting, Receipt, Usage, Warning, WorkKind,
};
pub use message::{
    Content, MediaSource, Message, Metadata, Part, PartKind, Role, ToolArguments, ToolCall,
    ToolDefinition, ToolName, ToolResult,
};

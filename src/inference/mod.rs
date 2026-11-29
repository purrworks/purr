//! What a call names, what a model declares, and what it cost.
//!
//! Three questions with one answer between them. A call names a model ([`id`]); the model declares what
//! it can do ([`model`]); provider-specific options ride beside the request without the crate reading
//! them ([`extension`]). When the answer comes back it carries both halves of what a caller needs to
//! record: which model answered, and what it used.
//!
//! Accounting lives here rather than in a module of its own because nothing else has a price. A tool
//! spends wall-clock time inside a sandbox boundary and reports no meter; a conversation's spend is
//! the sum of its model calls.

mod details;
pub mod extension;
pub mod id;
pub mod model;
mod money;
mod outcome;
#[cfg(test)]
mod tests;
mod usage;

pub use details::{CacheTtl, Details, Modality};
pub use extension::{ExtensionId, ExtensionSet, Field, Warning};
pub use id::{ModelId, ModelRef};
pub use model::{Capabilities, FinishReason, Lifecycle, Limits, Mode, ModelDescriptor, Output};
pub use money::{Billing, Money};
pub use outcome::{Outcome, Receipt};
pub use usage::{InputTokenUsage, OutputTokenUsage, ReasoningAccounting, Usage, WorkKind};

//! What a tool is, and what it may touch.
//!
//! A tool declares the capabilities it reads, by name, and receives exactly those; a call naming a
//! tool the registry does not hold is refused by name. Nothing here decides whether a call *should*
//! run: a tool that reports a failure returns content the model reads, and a caller that wants a human
//! in the loop asks before dispatching.
//!
//! A capability is a trait with a name, not an enum, and purr-kit implements none of them: which
//! capabilities exist is the application's decision, and this module only supplies the slot a tool
//! reads one from.

mod binding;
mod capability;
mod registry;
#[cfg(test)]
mod tests;

pub use binding::Binding;
pub use capability::{Allow, CapSet, CapView, Capability};
pub use registry::{Registry, Tool, ToolMeta};

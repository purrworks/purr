//! What a tool is, and what it may touch.
//!
//! A tool declares the capabilities it reads and receives exactly those; a call naming a tool the
//! registry does not hold is refused by name. Nothing here decides whether a call *should* run: a tool
//! that reports a failure returns content the model reads, and a caller that wants a human in the loop
//! asks before dispatching.

mod binding;
mod capability;
mod registry;
#[cfg(test)]
mod tests;

pub use binding::{Binding, FileTree};
pub use capability::{Allow, CapSet, CapView, Capability, Kind};
pub use registry::{Registry, Tool, ToolMeta};

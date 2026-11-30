//! The `POST /v1/messages` surface: its options, its request, and what it answers with.
//!
//! One endpoint, because this wire has one route that is a conversation. Counting tokens, batches,
//! files and skills are other operations rather than other shapes of this one; a driver that served
//! them would need a loop, and this crate has none.

mod options;
pub(crate) mod request;
pub(crate) mod response;
pub(crate) mod stream;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod tests;

pub use options::{
    CacheControl, Effort, MessagesOptions, OutputFormat, ServiceTier, Speed, Thinking,
    ThinkingDisplay, ToolChoice,
};
#[doc(hidden)]
pub use request::messages_body_for_bench;
#[doc(hidden)]
pub use response::messages_parse_for_bench;
#[doc(hidden)]
pub use stream::stream_assembler_for_bench;

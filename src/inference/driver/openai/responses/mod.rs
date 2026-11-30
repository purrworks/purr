//! The `POST /responses` surface: its options, its request, and what it answers with.
//!
//! One constant response shape serves both a whole answer and a stream: the terminal stream event
//! carries the same object the non-streaming call returns, so an assembler is not a second
//! implementation of the mapping. That is the property this module is arranged around.

mod input;
mod options;
pub(crate) mod request;
pub(crate) mod response;
pub(crate) mod stream;

#[doc(hidden)]
pub use request::responses_body_for_bench;
#[doc(hidden)]
pub use response::responses_parse_for_bench;
#[doc(hidden)]
pub use stream::stream_assembler_for_bench;

pub use options::{
    HostedTool, Include, PromptCacheMode, PromptCacheTtl, PromptTemplate, ReasoningEffort,
    ReasoningMode, ReasoningSummary, ResponseFormat, ResponsesOptions, SearchContextSize,
    ServiceTier, ToolChoice, Truncation, Verbosity,
};

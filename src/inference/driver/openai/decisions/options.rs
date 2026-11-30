//! What the decision endpoint takes beyond the questions themselves.

use super::super::responses::{PromptCacheMode, PromptCacheTtl};
use crate::inference::ProviderOptions;

/// What to send with `POST /decisions`.
///
/// The cache fields share the responses route's closed enums because both endpoints spell the same
/// cache object; a free-form value would only turn a typo into a provider refusal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DecisionsOptions {
    /// An opaque end-user identifier, scoped by the organisation.
    ///
    /// Stored by the provider for abuse detection; it is never an authenticated identity.
    pub safety_identifier: Option<String>,
    /// A key that partitions prompt-cache reuse.
    pub prompt_cache_key: Option<String>,
    /// The minimum lifetime of a cache entry this request writes.
    pub prompt_cache_ttl: Option<PromptCacheTtl>,
    /// Whether the provider adds an implicit cache breakpoint.
    pub prompt_cache_mode: Option<PromptCacheMode>,
}

impl ProviderOptions for DecisionsOptions {
    const ID: &'static str = "openai/decisions";
}

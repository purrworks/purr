//! What the embedding endpoint takes.

use crate::inference::ProviderOptions;

/// What to send with `POST /embeddings`.
///
/// `encoding_format` is deliberately not a knob: this driver always asks for `float`, because
/// `base64` would only mean decoding a vector here before handing on the same floats.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmbeddingsOptions {
    /// An opaque end-user identifier for the provider's abuse detection.
    pub user: Option<String>,
}

impl ProviderOptions for EmbeddingsOptions {
    const ID: &'static str = "openai/embeddings";
}

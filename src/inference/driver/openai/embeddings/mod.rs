//! The embedding endpoint: `POST /embeddings`.
//!
//! A batch of documents in, one vector per document out. A batch is not a conversation: a document
//! has no role, and the answer is a list of vectors rather than a message, which is why this route
//! answers the [`Embedder`](crate::inference::Embedder) door rather than the generator's. What the
//! door already checks — the vector count, and a requested width — is not checked again here.
//!
//! One file per concern, the way the sibling directories are arranged: options are the public
//! surface, request builds a body, response reads one.

mod options;
mod request;
mod response;
#[cfg(test)]
mod tests;

pub use options::EmbeddingsOptions;
pub(crate) use request::build;
pub(crate) use response::parse;

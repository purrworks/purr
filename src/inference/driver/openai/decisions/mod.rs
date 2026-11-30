//! The decision endpoint: `POST /decisions`.
//!
//! A text input and a batch of typed questions go in; one verdict per question comes back in the
//! same order. This is a direct wire mapping rather than generation with a schema, which is why it
//! serves [`Decider`](crate::inference::Decider) through its own option type.

mod options;
mod request;
mod response;
#[cfg(test)]
mod tests;

pub use options::DecisionsOptions;
pub(crate) use request::build;
pub(crate) use response::parse;

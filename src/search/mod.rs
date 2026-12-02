//! Search: a question, a document, and a ranker over them.
//!
//! Three types and no storage. [`Query`] is what a caller asks, [`Document`] is one thing there is to
//! rank, and [`Bm25`] answers with the documents that matched, best first.
//!
//! Nothing here knows what a skill is. A catalogue borrows its own fields into a [`Document`], so this
//! module needs nothing but `std` — no feature, no dependency, and no module above it. That is what
//! makes it shareable: `skill` uses it today, and a tool index that ranks a tool's name and its
//! description uses it the same way, without `tool` depending on `skill`.

mod bm25;
mod document;
mod query;

pub use bm25::Bm25;
pub use document::Document;
pub use query::Query;

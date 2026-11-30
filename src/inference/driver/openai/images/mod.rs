//! The image endpoints: `POST /images/generations` and `POST /images/edits`.
//!
//! Two routes, one answer shape. Generating takes a sentence; editing takes one or more images and a
//! sentence, and a `multipart` body. Both come back as a list of images and an account of the tokens
//! the provider spent, which is the one place this crate's per-content-kind breakdown is filled in by
//! a provider rather than left empty.
//!
//! Neither route takes a conversation. A prompt is a string on this wire, so the caller's messages are
//! read under a strict rule — one user message, prose only — rather than flattened into one: a model
//! told it received an image when it received a sentence is worse than a refusal that names the spot.

//! One file per concern, the way `responses/` is arranged: options are the public surface, request
//! builds a body, response reads one. The two routes share both ends — an edit is a generation with
//! files and a matte — so splitting by route would have duplicated the option application and the
//! parser, and a `shared.rs` would exist only because a directory needed a third member.

mod options;
mod request;
mod response;
#[cfg(test)]
mod tests;

pub use options::{
    ImageBackground, ImageEditOptions, ImageModeration, ImageOutputFormat, ImageQuality,
    ImagesOptions, InputFidelity,
};
#[doc(hidden)]
pub use request::images_form_for_bench;
pub(crate) use request::{edits, generations};
pub(crate) use response::parse;

use crate::error::{Error, Result};
use crate::inference::ModelRequest;

/// Which image route a call names, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    /// A generation.
    Generate,
    /// An edit.
    Edit,
}

/// Which image route this call names, if any.
///
/// Both at once is a refusal rather than a precedence rule: they are different endpoints and two
/// different bills.
pub(crate) fn named(request: &ModelRequest) -> Result<Option<Named>> {
    let generate = request.options.get::<ImagesOptions>().is_some();
    let edit = request.options.get::<ImageEditOptions>().is_some();
    match (generate, edit) {
        (true, true) => Err(Error::invalid(
            "this call names both an image generation and an image edit",
        )
        .at("options")),
        (true, false) => Ok(Some(Named::Generate)),
        (false, true) => Ok(Some(Named::Edit)),
        (false, false) => Ok(None),
    }
}

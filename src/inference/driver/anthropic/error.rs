//! What this host's refusals say, read into this crate's vocabulary.
//!
//! The tables are a vendor's and not the transport's: another host names the same failure with a
//! different code, so one shared mapping would be wrong for both.

use serde::Deserialize;

use crate::error::{Error, ErrorKind};

/// The envelope every refusal arrives in.
#[derive(Debug, Deserialize)]
struct Envelope {
    error: Option<Detail>,
}

/// The `error` object, all of it optional: a gateway that answers 502 with HTML must not turn into a
/// decode failure, because then the failure reported is about the decoder rather than about the call.
#[derive(Debug, Deserialize)]
pub(crate) struct Detail {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// One refusal, as an [`Error`].
///
/// The kind comes from the host's own `error.type` first and the status second: a 400 carrying
/// `billing_error` is a spent budget rather than a malformed request, and a caller routes on the
/// answer.
pub(super) fn status_error(status: u16, body: &str) -> Error {
    let detail = serde_json::from_str::<Envelope>(body)
        .ok()
        .and_then(|envelope| envelope.error);
    refused(
        detail.as_ref(),
        &format!("the provider refused the request with HTTP {status}"),
        Some(status),
    )
}

/// One refusal, judged by the host's own code first and the status behind it second.
///
/// Shared with the streaming surface: a stream's `error` event is the same envelope without a status,
/// so it is read by this one table rather than by a second that could drift from it.
pub(crate) fn refused(detail: Option<&Detail>, fallback: &str, status: Option<u16>) -> Error {
    let code = detail.and_then(|detail| detail.r#type.as_deref());
    let message = detail
        .and_then(|detail| detail.message.clone())
        .unwrap_or_else(|| fallback.to_owned());
    // The host's own word is kept when the message does not carry it: a caller reading a dashboard
    // needs it, and losing it turns every unknown refusal into one line of prose.
    let message = match code {
        Some(code) if !message.contains(code) => format!("{message} ({code})"),
        _ => message,
    };

    let kind = match code.and_then(kind_of_code) {
        // A 404 whose message names a model is a wrong name rather than a missing route, and the
        // difference decides whether a caller tries another model or another endpoint.
        Some(ErrorKind::NotFound) if message.contains("model:") => ErrorKind::UnknownModel,
        Some(kind) => kind,
        None => status.map(kind_of_status).unwrap_or(ErrorKind::Unavailable),
    };
    Error::new(kind, message)
}

/// A host's own error type, when this crate has something to say about it.
///
/// `None` hands the decision back to the status, which is the honest answer for a type nobody
/// catalogued: guessing a kind would put a wrong label on a dashboard.
fn kind_of_code(code: &str) -> Option<ErrorKind> {
    Some(match code {
        "invalid_request_error" => ErrorKind::Invalid,
        "authentication_error" | "permission_error" => ErrorKind::Denied,
        "billing_error" | "rate_limit_error" => ErrorKind::Budget,
        "not_found_error" => ErrorKind::NotFound,
        "overloaded_error" | "api_error" => ErrorKind::Unavailable,
        "timeout_error" => ErrorKind::Timeout,
        "conflict_error" => ErrorKind::Conflict,
        // The two memory failures this host reports are preconditions of a store this crate keeps
        // nothing in, so they are reported as what they are to a caller: unavailable now.
        "memory_precondition_failed_error" | "memory_path_conflict_error" => ErrorKind::Unavailable,
        _ => return None,
    })
}

/// A status, when the body said nothing usable.
fn kind_of_status(status: u16) -> ErrorKind {
    match status {
        400 | 413 | 415 | 422 => ErrorKind::Invalid,
        401 | 403 => ErrorKind::Denied,
        404 => ErrorKind::NotFound,
        408 => ErrorKind::Timeout,
        409 => ErrorKind::Conflict,
        402 | 429 => ErrorKind::Budget,
        500..=599 => ErrorKind::Unavailable,
        _ => ErrorKind::Unavailable,
    }
}

/// How long a `Retry-After` asks for, when it is a number of seconds.
///
/// The date form is not read: a delay computed from a clock this crate does not have is a guess, and
/// this host sends seconds.
pub(super) fn retry_after_millis(value: &str) -> Option<u64> {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .map(|seconds| seconds.saturating_mul(1_000))
}

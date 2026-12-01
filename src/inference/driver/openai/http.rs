//! What went wrong, read from the wire, in this vendor's words.
//!
//! Two translations live here and nothing else does: a status and an `error` envelope become an
//! [`ErrorKind`], a message and a coordinate. The table is this vendor's — `model_not_found` is a
//! name to change rather than a missing route — so it stays here rather than in the shared transport,
//! where it would be the wrong answer for the next host. How long a refusal asked a caller to wait is
//! the same rule for every host, and lives in `transport`.

use serde::Deserialize;

use crate::error::{Error, ErrorKind};

/// The envelope every endpoint refuses with.
#[derive(Debug, Deserialize)]
struct Envelope {
    error: Option<Detail>,
}

/// The `error` object, all of it optional: a gateway that answers 502 with HTML must not turn into a
/// decode failure, because then the failure reported is about the decoder rather than about the call.
#[derive(Debug, Deserialize)]
struct Detail {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    param: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

/// One refusal, as an [`Error`].
///
/// The kind comes from the provider's own `code` first and the status second: a 400 carrying
/// `model_not_found` is a wrong name rather than a wrong request, and a caller routes on the answer.
/// `field` is the provider's `param` verbatim — it names the field it refused, and rewriting it into a
/// local path would be a table that drifts with every parameter the vendor adds.
pub(crate) fn status_error(status: u16, body: &str) -> Error {
    let detail = serde_json::from_str::<Envelope>(body)
        .ok()
        .and_then(|envelope| envelope.error);
    let kind = detail
        .as_ref()
        .and_then(|detail| detail.code.as_deref().and_then(kind_of_code))
        .or_else(|| {
            detail
                .as_ref()
                .and_then(|detail| detail.r#type.as_deref().and_then(kind_of_code))
        })
        .unwrap_or_else(|| kind_of_status(status));

    let message = match (&detail, &detail.as_ref().and_then(|d| d.message.clone())) {
        (Some(_), Some(message)) => message.clone(),
        _ => format!("the provider refused the request with HTTP {status}"),
    };
    // The code is kept when the message does not carry it: a caller matching on a dashboard needs the
    // vendor's own word, and losing it turns every unknown refusal into one line of prose.
    let message = match detail.as_ref().and_then(|detail| detail.code.as_deref()) {
        Some(code) if !message.contains(code) => format!("{message} ({code})"),
        _ => message,
    };

    let mut error = Error::new(kind, message);
    if let Some(param) = detail.and_then(|detail| detail.param) {
        error = error.at(param);
    }
    error
}

/// A provider's own code, when this crate has something to say about it.
///
/// `None` hands the decision back to the status, which is the honest answer for a code nobody
/// catalogued: guessing a kind would put a wrong label on a dashboard.
pub(crate) fn kind_of_code(code: &str) -> Option<ErrorKind> {
    Some(match code {
        "invalid_request_error"
        | "invalid_prompt"
        | "invalid_value"
        | "unsupported_parameter"
        | "unsupported_value"
        | "context_length_exceeded" => ErrorKind::Invalid,
        "invalid_api_key" | "permission_denied" | "content_policy_violation" => ErrorKind::Denied,
        "model_not_found" | "DeploymentNotFound" => ErrorKind::UnknownModel,
        "insufficient_quota" | "rate_limit_exceeded" | "billing_hard_limit_reached" => {
            ErrorKind::Budget
        }
        "server_error" | "internal_error" | "service_unavailable" => ErrorKind::Unavailable,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_keeps_the_providers_own_words_and_its_coordinate() {
        let body = r#"{"error":{"message":"Unsupported value: 'x'","type":"invalid_request_error",
            "param":"temperature","code":"unsupported_value"}}"#;
        let error = status_error(400, body);
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("temperature"));
        assert!(error.message.contains("Unsupported value"), "{error:?}");
        assert_eq!(error.retry_after_millis, None);
    }

    #[test]
    fn a_quota_failure_is_a_budget_rather_than_a_server_fault() {
        // The status says 400 and the meaning is "you have no quota left", which a caller retries
        // against a different model rather than against a clock.
        let body = r#"{"error":{"message":"You exceeded your current quota","type":"invalid_request_error",
            "param":null,"code":"insufficient_quota"}}"#;
        assert_eq!(status_error(400, body).kind, ErrorKind::Budget);
    }

    #[test]
    fn an_unknown_code_falls_back_to_the_status_instead_of_guessing() {
        let body =
            r#"{"error":{"message":"something new","type":"brand_new_error","code":"made_up"}}"#;
        let error = status_error(503, body);
        assert_eq!(error.kind, ErrorKind::Unavailable);
        // The vendor's word is kept, because a dashboard groups on it.
        assert!(error.message.contains("made_up"), "{error:?}");
    }

    #[test]
    fn a_body_that_is_not_an_envelope_still_becomes_an_error() {
        // A gateway in front of the API answers 502 with HTML. Reporting a decode failure here would
        // report the decoder rather than the call.
        let error = status_error(502, "<html>bad gateway</html>");
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert!(error.message.contains("502"), "{error:?}");
        assert_eq!(error.field, None);
    }

    #[test]
    fn a_missing_model_is_its_own_kind_in_both_vendors_spellings() {
        for code in ["model_not_found", "DeploymentNotFound"] {
            let body = format!(r#"{{"error":{{"code":"{code}","message":"nope"}}}}"#);
            assert_eq!(status_error(404, &body).kind, ErrorKind::UnknownModel);
        }
    }
}

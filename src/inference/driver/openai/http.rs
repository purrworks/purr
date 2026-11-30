//! What went wrong, read from the wire.
//!
//! Three translations live here and nothing else does, because they are the only three facts a
//! transport has that a caller can act on: a status becomes an [`ErrorKind`], an `error` envelope
//! becomes a message and a coordinate, and a `Retry-After` becomes a delay field rather than a
//! number somebody parses out of prose.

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

/// How long a `Retry-After` asks for, in milliseconds, against a clock the caller supplies.
///
/// Two forms are legal on the wire and both appear in practice: a number of seconds, and an HTTP
/// date. The clock is a parameter rather than a read so that the function is a fact about the header
/// and not about when the test ran.
pub(crate) fn retry_after_millis(value: &str, now_epoch_millis: u64) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    let at = http_date_epoch_millis(value)?;
    Some(at.saturating_sub(now_epoch_millis))
}

/// An IMF-fixdate, as Unix milliseconds.
///
/// `Sun, 06 Nov 1994 08:49:37 GMT`. The two obsolete forms RFC 7231 still permits are not parsed: a
/// header that arrives in one of them is a header this crate does not understand, and inventing a
/// delay is worse than reporting none.
fn http_date_epoch_millis(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let _weekday = parts.next()?;
    let day = parts.next()?.parse::<i64>().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year = parts.next()?.parse::<i64>().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour = clock.next()?.parse::<i64>().ok()?;
    let minute = clock.next()?.parse::<i64>().ok()?;
    let second = clock.next()?.parse::<i64>().ok()?;
    if clock.next().is_some() || parts.next() != Some("GMT") || parts.next().is_some() {
        return None;
    }
    if !(1..=31).contains(&day) || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    if !(0..61).contains(&second) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u64::try_from(seconds).ok().map(|seconds| seconds * 1_000)
}

/// Days since 1970-01-01 for a civil date, by way of a 400-year era.
///
/// The arithmetic is Howard Hinnant's, which is the shortest version that is right for every date
/// rather than only for the ones a test happened to pick.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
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

    #[test]
    fn a_retry_after_in_seconds_is_a_delay() {
        assert_eq!(retry_after_millis("7", 0), Some(7_000));
        assert_eq!(retry_after_millis(" 0 ", 12_345), Some(0));
    }

    #[test]
    fn a_retry_after_as_a_date_is_the_difference_from_the_clock_it_was_given() {
        // The example date from RFC 7231, 784111777 seconds after the epoch.
        let now = 784_111_777_000;
        assert_eq!(
            retry_after_millis("Sun, 06 Nov 1994 08:49:37 GMT", now - 5_000),
            Some(5_000)
        );
        // A date already past is a delay of nothing, not an error and not a negative number.
        assert_eq!(
            retry_after_millis("Sun, 06 Nov 1994 08:49:37 GMT", now + 60_000),
            Some(0)
        );
    }

    #[test]
    fn a_header_this_crate_does_not_understand_reports_no_delay_rather_than_zero() {
        // Zero would read as "retry now", which is a claim; `None` is the absence of one.
        for value in [
            "",
            "soon",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun 06 Nov 1994",
        ] {
            assert_eq!(retry_after_millis(value, 0), None, "{value:?}");
        }
    }

    #[test]
    fn the_date_arithmetic_agrees_with_dates_before_the_epoch() {
        // A negative second count exercises the era branch, which is where a hand-written calendar
        // usually goes wrong.
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(1600, 1, 1), -135_140);
    }
}

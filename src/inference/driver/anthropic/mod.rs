//! The Anthropic driver.
//!
//! One host, one route: `POST /v1/messages` answers one turn of a conversation, prose and tool calls
//! included. What a call does is decided by the options it carries — [`MessagesOptions`] — and nothing
//! here guesses it from a model name.
//!
//! # Building one
//!
//! ```no_run
//! # fn main() -> Result<(), purr_kit::Error> {
//! use purr_kit::inference::driver::anthropic::{Anthropic, Auth, Config};
//!
//! let config = Config::new(Auth::Header {
//!     name: "x-api-key".to_owned(),
//!     value: std::env::var("ANTHROPIC_API_KEY").unwrap_or_default(),
//! });
//! let driver = Anthropic::new(config)?;
//! let provider = driver.provider();
//! # let _ = provider;
//! # Ok(())
//! # }
//! ```
//!
//! A configuration that cannot work is refused here rather than at the first call: an empty
//! credential, a base URL that is not one, a version header that cannot be sent, a deadline of zero.
//! The credential is redacted in every `Debug` form, because the one place it must never appear is a
//! log line.
//!
//! # The version header
//!
//! `anthropic-version` is not optional. A request without it is a 400 rather than a request the host
//! fills a default in for, so [`Config::api_version`] carries one and every request sends it.
//!
//! # What this driver does not do
//!
//! It does not retry: a retry spends the caller's money, and how many times to spend it is the
//! application's decision; a refusal that named a delay carries it in
//! [`Error::retry_after_millis`](crate::Error::retry_after_millis) instead.
//!
//! # Streaming, which is the opposite arrangement
//!
//! `POST /v1/messages` has no terminal object — `message_stop` carries nothing — so a streamed answer
//! arrives by being assembled from increments. Where the chat surface's driver reads its answer out of
//! one frame at the end, [`Generator::generate_stream`] here holds the half-built answer and reads it
//! with the same mapping a whole call uses once the last frame arrives.

mod config;
mod messages;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;

use crate::error::{Error, ErrorKind, Result};
use crate::inference::driver::anthropic::config::Resource;
use crate::inference::{
    GenerateResponse, Generator, ModelRef, ModelRequest, Provider, ProviderOptions, Stream,
};

pub use crate::inference::driver::Auth;
pub use config::{Config, Endpoint};
pub use messages::{
    CacheControl, Effort, MessagesOptions, OutputFormat, ServiceTier, Speed, Thinking,
    ThinkingDisplay, ToolChoice,
};

pub use messages::{messages_body_for_bench, messages_parse_for_bench, stream_assembler_for_bench};

/// One host, one credential, and the deadlines between them.
#[derive(Debug, Clone)]
pub struct Anthropic {
    config: Config,
    agent: reqwest::Client,
}

impl Anthropic {
    /// Build one, or refuse the configuration.
    ///
    /// # Errors
    ///
    /// The credential, the base URL, the version header, a header name, or a deadline cannot make a
    /// request the host would accept.
    pub fn new(config: Config) -> Result<Self> {
        config.validate()?;
        // No deadline on the client: `reqwest`'s client-level timeout is a total one that covers
        // reading the body, so it would cut a stream while its frames were still arriving. Each
        // request carries the deadline its kind needs — see `post` below — and a stream is bounded by
        // its idle window instead.
        let agent = reqwest::Client::builder().build().map_err(|error| {
            Error::invalid(format!("the HTTP client could not be built: {error}")).at("endpoint")
        })?;
        Ok(Self { config, agent })
    }

    /// One request, with the deadline its kind deserves.
    ///
    /// A whole call is bounded by `timeout`; a stream is bounded by `stream_idle_timeout` instead and
    /// carries no total deadline, because a total deadline counts the time spent receiving a body that
    /// is arriving perfectly well.
    fn post(&self, url: String, streaming: bool) -> reqwest::RequestBuilder {
        let builder = self.agent.post(url);
        if streaming {
            builder
        } else {
            builder.timeout(self.config.timeout)
        }
    }

    /// What this driver was built with, for a caller that logs its own wiring.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The one operation this host serves, assembled into the door an application calls.
    ///
    /// One operation, so no embedder and no decider: this host has no embeddings endpoint and no
    /// decisions endpoint, and [`Provider`] answering `Unsupported` for them is the honest report
    /// rather than a stub that always refuses.
    #[must_use]
    pub fn provider(&self) -> Provider {
        Provider::new(std::sync::Arc::new(self.clone()))
    }

    /// One `POST /v1/messages`, whole.
    async fn answer(&self, request: ModelRequest) -> Result<GenerateResponse> {
        let prepared = messages::request::build(&request, &self.config, false)?;
        let url = self.config.endpoint.url(Resource::Messages);

        let response = self
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        // The headers are read before the body is consumed, because they are gone afterwards and both
        // of them are facts a caller acts on.
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
        let text = response.text().await.map_err(transport)?;

        if !status.is_success() {
            let mut error = status_error(status.as_u16(), &text);
            if let Some(delay) = retry_after.as_deref().and_then(retry_after_millis) {
                error = error.retry_after(delay);
            }
            return Err(error);
        }

        let body: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
            Error::new(
                ErrorKind::Unusable,
                format!("the answer is not JSON: {error}"),
            )
            .at("body")
        })?;
        let mut answer =
            messages::response::parse(&body, self.config.vendor(), &prepared.model, request_id)?;
        // What the request could not carry comes first: it describes the call, not the answer.
        let mut warnings = prepared.warnings;
        warnings.append(&mut answer.warnings);
        answer.warnings = warnings;
        Ok(answer)
    }

    /// One `POST /v1/messages`, incrementally.
    ///
    /// The body is the one a whole call sends, with `stream: true` in it, so the two ask for the same
    /// thing and differ only in how the answer comes back.
    async fn stream(&self, request: ModelRequest) -> Result<Box<dyn Stream>> {
        let prepared = messages::request::build(&request, &self.config, true)?;
        let url = self.config.endpoint.url(Resource::Messages);

        let response = self
            .post(url, true)
            .headers(self.header_map()?)
            .header("accept", "text/event-stream")
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        // Read before the body is: they are gone once the stream is taken, and both of them are facts
        // a caller acts on.
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
        if !status.is_success() {
            let text = response.text().await.map_err(transport)?;
            let mut error = status_error(status.as_u16(), &text);
            if let Some(delay) = retry_after.as_deref().and_then(retry_after_millis) {
                error = error.retry_after(delay);
            }
            return Err(error);
        }

        let assembler = messages::stream::Assembler::new(
            self.config.vendor(),
            prepared.model,
            request_id,
            prepared.warnings,
        );
        Ok(Box::new(
            crate::inference::driver::frames::ResponseStream::new(
                assembler,
                crate::inference::driver::frames::Network::new(response),
                self.config.stream_idle_timeout,
            ),
        ))
    }

    /// The headers every request carries.
    fn header_map(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        let (name, value) = self.config.auth.header();
        insert(&mut headers, name, &value)?;
        // Sent on every request rather than only when a caller named a version: without it the host
        // answers 400, so it is part of the wire rather than a knob.
        insert(&mut headers, "anthropic-version", &self.config.api_version)?;
        for (name, value) in &self.config.headers {
            insert(&mut headers, name, value)?;
        }
        Ok(headers)
    }
}

#[async_trait]
impl Generator for Anthropic {
    fn accepts(&self) -> &'static [&'static str] {
        ACCEPTS
    }

    async fn generate(&self, request: ModelRequest) -> Result<GenerateResponse> {
        self.answer(request).await
    }

    async fn generate_stream(&self, request: ModelRequest) -> Result<Box<dyn Stream>> {
        self.stream(request).await
    }
}

/// The routes this driver's generator serves.
const ACCEPTS: &[&str] = &[MessagesOptions::ID];

/// The model a call resolves to, refusing a name this driver cannot route.
///
/// The vendor half of a `ModelRef` is what says this driver was meant at all, so a request naming
/// another vendor is refused locally rather than spending a request on a 404.
pub(crate) fn model_of(request: &ModelRequest, config: &Config) -> Result<ModelRef> {
    let model = match &request.model {
        Some(model) => model.clone(),
        None => {
            let id = config.default_model.as_ref().ok_or_else(|| {
                Error::invalid("the request names no model, and this driver has no default")
                    .at("model")
            })?;
            answering_model(config.vendor(), id.as_str())?
        }
    };
    if model.vendor() != config.vendor() {
        return Err(Error::invalid(format!(
            "this driver answers to {:?}, and the request names {model}",
            config.vendor()
        ))
        .at("model"));
    }
    Ok(model)
}

/// The reference a host's own model name becomes, without losing a slash inside it.
///
/// A model id may contain a separator — a gateway may publish `vendor/name` — so formatting
/// `vendor/name` and parsing it back would report the whole string as the vendor half. This builds the
/// two halves separately.
pub(crate) fn answering_model(vendor: &str, name: &str) -> Result<ModelRef> {
    let id = crate::inference::ModelId::new(name)?;
    ModelRef::new(format!("{vendor}/{}", id.as_str()))
}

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
fn status_error(status: u16, body: &str) -> Error {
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
fn retry_after_millis(value: &str) -> Option<u64> {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .map(|seconds| seconds.saturating_mul(1_000))
}

/// One header, or the error naming which one could not be built.
fn insert(headers: &mut HeaderMap, name: &str, value: &str) -> Result<()> {
    let name = HeaderName::try_from(name)
        .map_err(|_| Error::invalid(format!("{name:?} is not a header name")).at("headers"))?;
    let value = HeaderValue::try_from(value).map_err(|_| {
        Error::invalid(format!("the value for {name} cannot be sent")).at("headers")
    })?;
    headers.insert(name, value);
    Ok(())
}

/// The provider's request id, under either name the hosts use.
///
/// The vendor names it `request-id`, gateways speaking the same wire commonly send `x-request-id`.
/// The two are different headers, not different spellings, so both are read; without the fallback a
/// gateway deployment would report no request id at all and a log could not be joined to the host's.
fn request_id(headers: &HeaderMap) -> Option<String> {
    header(headers, "request-id").or_else(|| header(headers, "x-request-id"))
}

/// One response header, when it is there and readable.
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// A transport failure, as one of this crate's kinds.
///
/// A timeout is the caller's deadline; a payload that would not decode is unusable; anything else is
/// the host being unreachable. A kind invented for a case this driver cannot name would be a kind
/// nobody can branch on.
fn transport(error: reqwest::Error) -> Error {
    let kind = if error.is_timeout() {
        ErrorKind::Timeout
    } else if error.is_decode() {
        ErrorKind::Unusable
    } else {
        ErrorKind::Unavailable
    };
    Error::new(kind, error.to_string())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use super::*;
    use crate::inference::{DecisionRequest, EmbedRequest};

    fn provider() -> Provider {
        let config = Config::new(Auth::Header {
            name: "x-api-key".to_owned(),
            value: "sk-ant-1".to_owned(),
        });
        Anthropic::new(config).unwrap().provider()
    }

    #[test]
    fn a_whole_call_carries_the_deadline_and_a_stream_carries_none() {
        // `reqwest`'s client-level timeout is a total deadline that covers reading the body, so a
        // stream carrying one would be cut while its frames were still arriving: the idle window is
        // what bounds a stream. `Request` exposes the deadline it will use, so this is checked rather
        // than remembered.
        let config = Config::new(Auth::Header {
            name: "x-api-key".to_owned(),
            value: "sk-ant-1".to_owned(),
        });
        let built = Anthropic::new(config).unwrap();
        let url = built.config.endpoint.url(Resource::Messages);
        let whole = built.post(url.clone(), false).build().unwrap();
        assert_eq!(whole.timeout(), Some(&built.config.timeout));

        let streamed = built.post(url, true).build().unwrap();
        assert_eq!(streamed.timeout(), None, "a stream has no total deadline");
    }

    #[tokio::test]
    async fn this_host_answers_no_embedding_and_no_decision_with_unsupported() {
        // One operation, so the door says what the vendor is rather than a stub pretending to try:
        // a caller routes on the kind, and `Internal` or `Unavailable` would be a lie about this host.
        let provider = provider();
        let error = provider.embed(EmbedRequest::default()).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert!(error.message.contains("embedding"), "{error:?}");

        let error = provider
            .decide(DecisionRequest::default())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert!(error.message.contains("judgment"), "{error:?}");
    }
}

//! The OpenAI driver.
//!
//! One driver, one endpoint per operation. What a call does is decided by the options it carries and
//! the shape it asks for — the caller writes the route down, and nothing here guesses it from a model
//! name:
//!
//! | The call | Its options | Goes to |
//! | --- | --- | --- |
//! | a text turn | none, or [`ResponsesOptions`] | `POST /responses` |
//!
//! The remaining routes of this driver — images, edits, speech, transcription, embeddings, decisions —
//! arrive with their own option types, which are what selects them.
//!
//! # Building one
//!
//! ```no_run
//! # fn main() -> Result<(), purr_kit::Error> {
//! use purr_kit::inference::driver::openai::{Auth, Config, Driver};
//!
//! let driver = Driver::new(Config::new(Auth::Bearer(std::env::var("OPENAI_API_KEY").unwrap_or_default())))?;
//! let provider = driver.provider();
//! # let _ = provider;
//! # Ok(())
//! # }
//! ```
//!
//! A configuration that cannot work is refused here rather than at the first call: an empty
//! credential, a base URL that is not one, a deadline of zero. The credential is redacted in every
//! `Debug` form, because the one place it must never appear is a log line.
//!
//! # What this driver does not do
//!
//! It does not retry. A retry spends the caller's money, and how many times to spend it is the
//! application's decision; a refusal that named a delay carries it in
//! [`Error::retry_after_millis`](crate::Error::retry_after_millis) instead.

mod config;
mod http;
mod responses;

pub use config::{Auth, Azure, Config, Endpoint};
pub use responses::{
    HostedTool, Include, PromptCacheMode, PromptCacheTtl, PromptTemplate, ReasoningEffort,
    ReasoningMode, ReasoningSummary, ResponseFormat, ResponsesOptions, SearchContextSize,
    ServiceTier, ToolChoice, Truncation, Verbosity,
};

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::error::{Error, ErrorKind, Result};
use crate::inference::{
    GenerateResponse, Generator, ModelRequest, Provider, ProviderOptions, Stream,
    driver::openai::config::Resource,
};

/// One endpoint, one credential, and the deadlines between them.
#[derive(Debug, Clone)]
pub struct Driver {
    config: Config,
    agent: reqwest::Client,
}

impl Driver {
    /// Build one, or refuse the configuration.
    ///
    /// # Errors
    ///
    /// The credential, the base URL, a header name, or a deadline cannot make a request the provider
    /// would accept.
    pub fn new(config: Config) -> Result<Self> {
        config.validate()?;
        let agent = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|error| {
                Error::invalid(format!("the HTTP client could not be built: {error}"))
                    .at("endpoint")
            })?;
        Ok(Self { config, agent })
    }

    /// What this driver was built with, for a caller that logs its own wiring.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The generator and the operations this driver serves, assembled into the door an application
    /// calls.
    #[must_use]
    pub fn provider(&self) -> Provider {
        Provider::new(Arc::new(self.clone()))
    }

    /// One `POST /responses`, whole.
    async fn answer(&self, request: ModelRequest) -> Result<GenerateResponse> {
        let prepared = responses::request::build(&request, &self.config, false)?;
        let url = self.config.endpoint.url(Resource::Responses);

        let response = self
            .agent
            .post(url)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        // The headers are read before the body is consumed, because they are gone afterwards and both
        // of them are facts a caller acts on.
        let request_id = header(&response, "x-request-id");
        let retry_after = header(&response, "retry-after");
        let text = response.text().await.map_err(transport)?;

        if !status.is_success() {
            let mut error = http::status_error(status.as_u16(), &text);
            if let Some(delay) =
                retry_after.and_then(|value| http::retry_after_millis(&value, now()))
            {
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
            responses::response::parse(&body, self.config.vendor(), &prepared.model, request_id)?;
        // What the request could not carry comes first: it describes the call, not the answer.
        let mut warnings = prepared.warnings;
        warnings.append(&mut answer.warnings);
        answer.warnings = warnings;
        Ok(answer)
    }

    /// One `POST /responses`, as it arrives.
    async fn stream(&self, request: ModelRequest) -> Result<Box<dyn Stream>> {
        let prepared = responses::request::build(&request, &self.config, true)?;
        let url = self.config.endpoint.url(Resource::Responses);

        let response = self
            .agent
            .post(url)
            .headers(self.header_map()?)
            .header("accept", "text/event-stream")
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = header(&response, "x-request-id");
        let retry_after = header(&response, "retry-after");
        if !status.is_success() {
            let text = response.text().await.map_err(transport)?;
            let mut error = http::status_error(status.as_u16(), &text);
            if let Some(delay) =
                retry_after.and_then(|value| http::retry_after_millis(&value, now()))
            {
                error = error.retry_after(delay);
            }
            return Err(error);
        }

        let assembler = responses::stream::Assembler::new(
            self.config.vendor(),
            prepared.model,
            request_id,
            prepared.warnings,
        );
        Ok(Box::new(responses::stream::ResponseStream::new(
            assembler,
            response,
            self.config.stream_idle_timeout,
        )))
    }

    /// The headers every request carries.
    fn header_map(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        let (name, value) = self.config.auth.header();
        insert(&mut headers, name, &value)?;
        if let Some(organization) = &self.config.organization {
            insert(&mut headers, "openai-organization", organization)?;
        }
        if let Some(project) = &self.config.project {
            insert(&mut headers, "openai-project", project)?;
        }
        for (name, value) in &self.config.headers {
            insert(&mut headers, name, value)?;
        }
        Ok(headers)
    }
}

#[async_trait]
impl Generator for Driver {
    fn accepts(&self) -> &'static [&'static str] {
        &[ResponsesOptions::ID]
    }

    async fn generate(&self, request: ModelRequest) -> Result<GenerateResponse> {
        self.answer(request).await
    }

    async fn generate_stream(&self, request: ModelRequest) -> Result<Box<dyn Stream>> {
        self.stream(request).await
    }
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

/// One response header, when it is there and readable.
fn header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Milliseconds since the epoch, for turning a date-shaped `Retry-After` into a delay.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// A transport failure, as one of this crate's kinds.
///
/// A timeout is the caller's deadline; a connection that never opened is the provider being
/// unreachable; anything else on the wire is reported as unavailable, because a kind this driver
/// invents for a case it cannot name would be a kind nobody can branch on.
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

    fn driver(auth: Auth) -> Result<Driver> {
        Driver::new(Config::new(auth))
    }

    #[test]
    fn a_driver_cannot_be_built_without_a_credential() {
        let error = driver(Auth::Bearer(String::new())).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("auth"));
    }

    #[test]
    fn a_bearer_credential_arrives_with_its_scheme() {
        let built = driver(Auth::Bearer("sk-1".to_owned())).unwrap();
        let headers = built.header_map().unwrap();
        assert_eq!(headers["authorization"], "Bearer sk-1");
    }

    #[test]
    fn the_organisation_and_project_ride_along_when_set() {
        let mut config = Config::new(Auth::Bearer("sk-1".to_owned()));
        config.organization = Some("org-1".to_owned());
        config.project = Some("proj-1".to_owned());
        config
            .headers
            .insert("x-gateway".to_owned(), "yes".to_owned());
        let built = Driver::new(config).unwrap();
        let headers = built.header_map().unwrap();
        assert_eq!(headers["openai-organization"], "org-1");
        assert_eq!(headers["openai-project"], "proj-1");
        assert_eq!(headers["x-gateway"], "yes");
    }

    #[test]
    fn a_header_that_cannot_cross_the_wire_is_refused_where_the_driver_is_built() {
        // A dropped header is a request that reaches a gateway without the routing hint it needs, and
        // the failure would surface as a 404 rather than as the typing mistake it is.
        let mut config = Config::new(Auth::Bearer("sk-1".to_owned()));
        config.headers.insert("x key".to_owned(), "v".to_owned());
        let error = Driver::new(config).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("headers"));
    }

    #[test]
    fn the_provider_reports_the_options_this_driver_declares() {
        let built = driver(Auth::Bearer("sk-1".to_owned())).unwrap();
        let provider = built.provider();
        assert_eq!(provider.generator().accepts(), &[ResponsesOptions::ID]);
    }

    #[test]
    fn a_config_debug_form_still_hides_the_key_after_a_driver_was_built() {
        let built = driver(Auth::Bearer("sk-never-print".to_owned())).unwrap();
        let printed = format!("{:?}", built.config());
        assert!(!printed.contains("sk-never-print"), "{printed}");
        let printed = format!("{built:?}");
        assert!(!printed.contains("sk-never-print"), "{printed}");
    }
}

//! The OpenAI driver.
//!
//! One driver, one endpoint per operation. What a call does is decided by the options it carries and
//! the shape it asks for — the caller writes the route down, and nothing here guesses it from a model
//! name:
//!
//! | The call | Its options | Goes to |
//! | --- | --- | --- |
//! | a text turn | none, or [`ResponsesOptions`] | `POST /responses` |
//! | an image | [`ImagesOptions`] | `POST /images/generations` |
//! | an edited image | [`ImageEditOptions`] | `POST /images/edits` |
//! | speech | [`AudioSpeechOptions`] | `POST /audio/speech` |
//! | a transcript | [`AudioTranscriptionOptions`] | `POST /audio/transcriptions` |
//! | a batch of documents | [`EmbeddingsOptions`] | `POST /embeddings`, through [`Embedder`] |
//! | a batch of questions | [`DecisionsOptions`] | `POST /decisions`, through [`Decider`] |
//!
//! # Building one
//!
//! ```no_run
//! # fn main() -> Result<(), purr_kit::Error> {
//! use purr_kit::inference::driver::openai::{Auth, Config, Driver, Extra};
//!
//! let driver = Driver::new(Config::new(
//!     Auth::Bearer(std::env::var("OPENAI_API_KEY").unwrap_or_default()),
//!     Extra::default(),
//! ))?;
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

mod audio;
mod config;
mod decisions;
mod embeddings;
mod http;
mod images;
mod responses;
mod route;

pub use audio::{
    AudioResponseFormat, AudioSpeechOptions, AudioTranscriptionOptions, Granularity,
    TranscriptionResponseFormat, Voice,
};
pub use config::{Azure, Config, Endpoint, Extra};
pub use decisions::DecisionsOptions;
pub use embeddings::EmbeddingsOptions;
pub use images::{
    ImageBackground, ImageEditOptions, ImageModeration, ImageOutputFormat, ImageQuality,
    ImagesOptions, InputFidelity,
};
pub use responses::{
    responses_body_for_bench, responses_parse_for_bench, stream_assembler_for_bench,
};

pub use images::images_form_for_bench;

pub use responses::{
    HostedTool, Include, PromptCacheMode, PromptCacheTtl, PromptTemplate, ReasoningEffort,
    ReasoningMode, ReasoningSummary, ResponseFormat, ResponsesOptions, SearchContextSize,
    ServiceTier, ToolChoice, Truncation, Verbosity,
};

pub use crate::inference::driver::Auth;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::error::{Error, ErrorKind, Result};
use crate::inference::driver::transport::{Client, header, request_id, transport};
use crate::inference::{
    Decider, DecisionRequest, DecisionResponse, EmbedRequest, EmbedResponse, Embedder,
    GenerateResponse, Generator, ModelRef, ModelRequest, Provider, Stream,
    driver::openai::config::Resource,
};
use route::{ACCEPTS, DECISION_ACCEPTS, EMBED_ACCEPTS, Route, route};

/// One endpoint, one credential, and the deadlines between them.
#[derive(Debug, Clone)]
pub struct Driver {
    config: Config,
    client: Client,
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
        let client = Client::new(config.timeout)?;
        Ok(Self { config, client })
    }

    /// What this driver was built with, for a caller that logs its own wiring.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// One image call, whole: a generation or an edit.
    async fn image(&self, request: ModelRequest, edits: bool) -> Result<GenerateResponse> {
        let url = self.config.endpoint.url(if edits {
            Resource::ImageEdits
        } else {
            Resource::Images
        });
        let (prepared, format) = if edits {
            let options = request
                .options
                .get::<ImageEditOptions>()
                .ok_or_else(|| Error::invalid("an image edit needs its own options").at("options"))?
                .clone();
            let format = options.output_format;
            (images::edits(&request, &self.config, &options)?, format)
        } else {
            let options = request
                .options
                .get::<ImagesOptions>()
                .cloned()
                .unwrap_or_default();
            let format = options.output_format;
            (
                images::generations(&request, &self.config, &options)?,
                format,
            )
        };

        let mut builder = self.client.post(url, false).headers(self.header_map()?);
        builder = match prepared.form {
            Some(form) => builder.multipart(form),
            None => builder.json(&prepared.body),
        };
        let response = builder.send().await.map_err(transport)?;
        let status = response.status();
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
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
                format!("the image answer is not JSON: {error}"),
            )
            .at("body")
        })?;
        images::parse(&body, &prepared.model, request_id, format)
    }

    /// The generator, embedder and decider this driver serves, assembled into the door an
    /// application calls.
    #[must_use]
    pub fn provider(&self) -> Provider {
        Provider::new(Arc::new(self.clone()))
            .with_embedder(Arc::new(self.clone()))
            .with_decider(Arc::new(self.clone()))
    }

    /// One `POST /embeddings`, whole.
    async fn vectors(&self, request: EmbedRequest) -> Result<EmbedResponse> {
        let options = request
            .options
            .get::<EmbeddingsOptions>()
            .cloned()
            .unwrap_or_default();
        let prepared = embeddings::build(&request, &self.config, &options)?;
        let url = self.config.endpoint.url(Resource::Embeddings);

        let response = self
            .client
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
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
                format!("the embedding answer is not JSON: {error}"),
            )
            .at("body")
        })?;
        embeddings::parse(&body, self.config.vendor(), &prepared.model, request_id)
    }

    /// One `POST /decisions`, whole.
    async fn judgments(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        let options = request
            .options
            .get::<DecisionsOptions>()
            .cloned()
            .unwrap_or_default();
        let prepared = decisions::build(&request, &self.config, &options)?;
        let url = self.config.endpoint.url(Resource::Decisions);

        let response = self
            .client
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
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
                format!("the decision answer is not JSON: {error}"),
            )
            .at("body")
        })?;
        decisions::parse(
            &body,
            self.config.vendor(),
            &prepared.model,
            &request.questions,
            request_id,
        )
    }

    /// One `POST /audio/speech`, whole: the clip is the answer.
    async fn speech(&self, request: ModelRequest) -> Result<GenerateResponse> {
        let options = request
            .options
            .get::<AudioSpeechOptions>()
            .ok_or_else(|| Error::invalid("a speech call needs its own options").at("options"))?;
        let prepared = audio::speech_request(&request, &self.config, options)?;
        let url = self.config.endpoint.url(Resource::AudioSpeech);

        let response = self
            .client
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
        // Read as bytes rather than text, because a success is audio and `text()` would refuse
        // bytes that are not UTF-8. A refusal is still JSON, so the status path lossily decodes.
        let bytes = response.bytes().await.map_err(transport)?;
        if !status.is_success() {
            let mut error = http::status_error(status.as_u16(), &String::from_utf8_lossy(&bytes));
            if let Some(delay) =
                retry_after.and_then(|value| http::retry_after_millis(&value, now()))
            {
                error = error.retry_after(delay);
            }
            return Err(error);
        }
        // The endpoint's own default container is mp3, so a call that named none is read as one.
        let format = options.response_format.unwrap_or(AudioResponseFormat::Mp3);
        audio::speech(
            &bytes,
            format,
            &prepared.model,
            request_id,
            &prepared.prompt,
        )
    }

    /// One `POST /audio/transcriptions`, whole.
    async fn transcribe(&self, request: ModelRequest) -> Result<GenerateResponse> {
        let options = request
            .options
            .get::<AudioTranscriptionOptions>()
            .ok_or_else(|| Error::invalid("a transcription needs its own options").at("options"))?;
        let prepared = audio::transcription_request(&request, &self.config, options)?;
        let url = self.config.endpoint.url(Resource::AudioTranscriptions);

        let response = self
            .client
            .post(url, false)
            .headers(self.header_map()?)
            .multipart(prepared.form)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
        let text = response.text().await.map_err(transport)?;
        if !status.is_success() {
            // A refusal here can arrive as `text/plain` holding a JSON envelope, which the status
            // reader decodes as far as it can and otherwise reports as the status.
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
                format!("the transcript is not JSON: {error}"),
            )
            .at("body")
        })?;
        audio::transcription(&body, &prepared.model, request_id)
    }

    /// One `POST /responses`, whole.
    async fn answer(&self, request: ModelRequest) -> Result<GenerateResponse> {
        let prepared = responses::request::build(&request, &self.config, false)?;
        let url = self.config.endpoint.url(Resource::Responses);

        let response = self
            .client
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
            .client
            .post(url, true)
            .headers(self.header_map()?)
            .header("accept", "text/event-stream")
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = request_id(response.headers());
        let retry_after = header(response.headers(), "retry-after");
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
        if let Some(organization) = &self.config.extra.organization {
            insert(&mut headers, "openai-organization", organization)?;
        }
        if let Some(project) = &self.config.extra.project {
            insert(&mut headers, "openai-project", project)?;
        }
        for (name, value) in &self.config.headers {
            insert(&mut headers, name, value)?;
        }
        Ok(headers)
    }
}

#[async_trait]
impl Embedder for Driver {
    fn accepts(&self) -> &'static [&'static str] {
        EMBED_ACCEPTS
    }

    async fn embed(&self, request: EmbedRequest) -> Result<EmbedResponse> {
        self.vectors(request).await
    }
}

#[async_trait]
impl Decider for Driver {
    fn accepts(&self) -> &'static [&'static str] {
        DECISION_ACCEPTS
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.judgments(request).await
    }
}

#[async_trait]
impl Generator for Driver {
    fn accepts(&self) -> &'static [&'static str] {
        ACCEPTS
    }

    async fn generate(&self, request: ModelRequest) -> Result<GenerateResponse> {
        match route(&request)? {
            Route::Text => self.answer(request).await,
            Route::Images => self.image(request, false).await,
            Route::Edits => self.image(request, true).await,
            Route::Speech => self.speech(request).await,
            Route::Transcription => self.transcribe(request).await,
        }
    }

    async fn generate_stream(&self, request: ModelRequest) -> Result<Box<dyn Stream>> {
        match route(&request)? {
            Route::Text => self.stream(request).await,
            // A partial image is a `Chunk` with a template, and the SSE dialect for it is a second
            // parser; answering `Unsupported` is the honest half a driver can ship.
            Route::Images | Route::Edits => Err(Error::unsupported(
                "this driver does not stream images yet: ask for the whole answer",
            )),
            // Speech's `sse` stream and a transcription's fragment stream are two more dialects to
            // parse, and neither is the shape a caller can collect today: the whole clip and the
            // whole transcript are what these routes answer with.
            Route::Speech => Err(Error::unsupported(
                "this driver does not stream speech: the bytes arrive whole, so ask for the clip",
            )),
            Route::Transcription => Err(Error::unsupported(
                "this driver does not stream a transcription: the prose arrives whole, so ask for \
                 the transcript",
            )),
        }
    }
}

/// The model a generation request resolves to, refusing a name this driver cannot route.
///
/// The conversation's wrapper around [`resolve_model`], so that every route that carries one reaches
/// the same vendor check.
pub(crate) fn model_of(request: &ModelRequest, config: &Config) -> Result<ModelRef> {
    resolve_model(request.model.as_ref(), config)
}

/// The model an embedding or decision call resolves to, through the rule every driver shares.
pub(crate) fn resolve_model(model: Option<&ModelRef>, config: &Config) -> Result<ModelRef> {
    crate::inference::driver::model::resolve_model(
        model,
        config.vendor(),
        config.default_model.as_ref(),
    )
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

/// Milliseconds since the epoch, for turning a date-shaped `Retry-After` into a delay.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;

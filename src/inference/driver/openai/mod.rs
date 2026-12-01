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

mod audio;
mod config;
mod decisions;
mod embeddings;
mod http;
mod images;
mod responses;

pub use audio::{
    AudioResponseFormat, AudioSpeechOptions, AudioTranscriptionOptions, Granularity,
    TranscriptionResponseFormat, Voice,
};
pub use config::{Azure, Config, Endpoint};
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
use crate::inference::{
    Decider, DecisionRequest, DecisionResponse, EmbedRequest, EmbedResponse, Embedder,
    GenerateResponse, Generator, ModelRef, ModelRequest, Output, Provider, ProviderOptions, Stream,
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

        let mut builder = self.post(url, false).headers(self.header_map()?);
        builder = match prepared.form {
            Some(form) => builder.multipart(form),
            None => builder.json(&prepared.body),
        };
        let response = builder.send().await.map_err(transport)?;
        let status = response.status();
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
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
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
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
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
            .post(url, false)
            .headers(self.header_map()?)
            .json(&prepared.body)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = header(&response, "x-request-id");
        let retry_after = header(&response, "retry-after");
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
            .post(url, false)
            .headers(self.header_map()?)
            .multipart(prepared.form)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let request_id = header(&response, "x-request-id");
        let retry_after = header(&response, "retry-after");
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
            .post(url, false)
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
            .post(url, true)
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

/// Which of this driver's routes a call names.
///
/// The options a caller typed are what select a route; `output` is checked against them rather than
/// read as a hint, because a call that asks for an image and carries text options cannot be honoured
/// either way, and guessing which half to believe is how a driver spends money on the wrong model.
fn route(request: &ModelRequest) -> Result<Route> {
    let image = images::named(request)?;
    let audio = audio::named(request)?;
    let text = request.options.get::<ResponsesOptions>().is_some();
    let named = usize::from(image.is_some()) + usize::from(audio.is_some()) + usize::from(text);
    if named > 1 {
        return Err(Error::invalid(
            "this call names two routes: its options belong to two operations, and only one of them \
             can run",
        )
        .at("options"));
    }
    match (image, audio) {
        (Some(image), _) => {
            produces(request.output, Output::Image)?;
            Ok(match image {
                images::Named::Generate => Route::Images,
                images::Named::Edit => Route::Edits,
            })
        }
        (None, Some(audio)) => {
            produces(request.output, audio.output())?;
            Ok(match audio {
                audio::Named::Speech => Route::Speech,
                audio::Named::Transcription => Route::Transcription,
            })
        }
        (None, None) if text => {
            produces(request.output, Output::Text)?;
            Ok(Route::Text)
        }
        // Options alone name the route: `output: None` is "the caller did not say", not "text".
        (None, None) => match request.output {
            Some(Output::Image) => Err(Error::invalid(
                "an image output needs image options: this driver does not pick a model for you",
            )
            .at("output")),
            Some(Output::Audio) => Err(Error::invalid(
                "an audio output needs speech options: this driver does not pick a voice for you",
            )
            .at("output")),
            Some(Output::Video) => {
                Err(Error::unsupported("this driver does not answer with video").at("output"))
            }
            Some(_) | None => Ok(Route::Text),
        },
    }
}

/// Check what a call asked to produce against what the route it named produces.
///
/// `None` agrees with everything: saying nothing about the shape is not saying `Text`, and the
/// options already said what the call is.
fn produces(output: Option<Output>, shape: Output) -> Result<()> {
    match output {
        Some(named) if named != shape => Err(Error::invalid(format!(
            "{named:?} is not what these options produce: they name the {shape:?} route"
        ))
        .at("output")),
        Some(_) | None => Ok(()),
    }
}

/// The routes this driver's generator serves.
const ACCEPTS: &[&str] = &[
    ResponsesOptions::ID,
    ImagesOptions::ID,
    ImageEditOptions::ID,
    AudioSpeechOptions::ID,
    AudioTranscriptionOptions::ID,
];

/// The options this driver's embedder serves.
///
/// Not in [`ACCEPTS`]: an embedding is not a generation call, so a request carrying these options is
/// one the generator must still refuse.
const EMBED_ACCEPTS: &[&str] = &[EmbeddingsOptions::ID];

/// The options this driver's decider serves.
///
/// Separate from both generation and embeddings: a batch of questions has its own request and door.
const DECISION_ACCEPTS: &[&str] = &[DecisionsOptions::ID];

/// One route, chosen before dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// A text turn, over `POST /responses`.
    Text,
    /// A generation, over `POST /images/generations`.
    Images,
    /// An edit, over `POST /images/edits`.
    Edits,
    /// Speech, over `POST /audio/speech`.
    Speech,
    /// A transcript, over `POST /audio/transcriptions`.
    Transcription,
}

/// The model a generation request resolves to, refusing a name this driver cannot route.
///
/// The conversation's wrapper around [`resolve_model`], so that every route that carries one reaches
/// the same vendor check.
pub(crate) fn model_of(request: &ModelRequest, config: &Config) -> Result<ModelRef> {
    resolve_model(request.model.as_ref(), config)
}

/// The model a call resolves to, refusing a name this driver cannot route.
///
/// Shared by every route: the vendor half of a `ModelRef` is what says this driver was meant at all.
pub(crate) fn resolve_model(model: Option<&ModelRef>, config: &Config) -> Result<ModelRef> {
    let model = match model {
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
        // The route is wrong, and the answer is a local coordinate rather than the 404 the server
        // would eventually give for a model it has never heard of.
        return Err(Error::invalid(format!(
            "this driver answers to {:?}, and the request names {model}",
            config.vendor()
        ))
        .at("model"));
    }
    Ok(model)
}

/// The reference a provider's own model name becomes, without losing a slash inside it.
///
/// A model id may contain a separator — `meta-llama/Llama-3.3-70B-Instruct` is a real one — so
/// formatting `vendor/name` and parsing it back would report the whole string as the vendor half.
/// This builds the two halves separately, which is why a response model is never round-tripped
/// through a formatted reference.
pub(crate) fn answering_model(vendor: &str, name: &str) -> Result<ModelRef> {
    let id = crate::inference::ModelId::new(name)?;
    ModelRef::new(format!("{vendor}/{}", id.as_str()))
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
    fn an_answering_model_name_with_a_slash_is_not_a_vendor_change() {
        // Providers publish ids with separators in them. Joining `vendor/name` and parsing it back
        // would take the first half as the vendor, and a wrong vendor is a wrong bill.
        let model = answering_model("openai", "meta-llama/Llama-3.3-70B-Instruct").unwrap();
        assert_eq!(model.vendor(), "openai");
        assert_eq!(model.name(), "meta-llama/Llama-3.3-70B-Instruct");
        assert_eq!(model.as_str(), "openai/meta-llama/Llama-3.3-70B-Instruct");
    }

    #[test]
    fn a_whole_call_carries_the_deadline_and_a_stream_carries_none() {
        // `reqwest`'s client-level timeout is a total deadline that covers reading the body, so a
        // stream carrying one would be cut while its frames were still arriving: the idle window is
        // what bounds a stream. `Request` exposes the deadline it will use, so this is checked rather
        // than remembered.
        let built = driver(Auth::Bearer("sk-1".to_owned())).unwrap();
        let url = built.config.endpoint.url(Resource::Responses);
        let whole = built.post(url.clone(), false).build().unwrap();
        assert_eq!(whole.timeout(), Some(&built.config.timeout));

        let streamed = built.post(url, true).build().unwrap();
        assert_eq!(streamed.timeout(), None, "a stream has no total deadline");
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
    fn the_provider_reports_every_route_this_driver_declares() {
        // An option a driver refused here would fail before dispatch, so the list is what makes the
        // image and audio routes reachable at all.
        let built = driver(Auth::Bearer("sk-1".to_owned())).unwrap();
        let provider = built.provider();
        assert_eq!(
            provider.generator().accepts(),
            &[
                ResponsesOptions::ID,
                ImagesOptions::ID,
                ImageEditOptions::ID,
                AudioSpeechOptions::ID,
                AudioTranscriptionOptions::ID
            ]
        );
        let embedder: &dyn Embedder = &built;
        assert_eq!(
            embedder.accepts(),
            &[EmbeddingsOptions::ID],
            "the embedder declares the one route it serves, and the generator does not claim it"
        );
        let decider: &dyn Decider = &built;
        assert_eq!(
            decider.accepts(),
            &[DecisionsOptions::ID],
            "the decider declares the one route it serves, and the generator does not claim it"
        );
        let assembled = format!("{provider:?}");
        assert!(assembled.contains("decider: true"), "{assembled}");
    }

    #[test]
    fn an_image_output_without_image_options_is_refused_rather_than_guessed() {
        let request = ModelRequest {
            model: Some(crate::inference::ModelRef::new("openai/gpt-image-1").unwrap()),
            output: Some(crate::inference::Output::Image),
            ..ModelRequest::default()
        };
        let error = route(&request).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("output"));
    }

    #[test]
    fn image_options_alone_name_the_route_because_output_silent_is_not_output_text() {
        let mut request = ModelRequest {
            model: Some(crate::inference::ModelRef::new("openai/gpt-image-1").unwrap()),
            ..ModelRequest::default()
        };
        request.options.insert(ImagesOptions::default());
        assert!(matches!(route(&request), Ok(Route::Images)));

        request.options.insert(ImageEditOptions::default());
        let error = route(&request).unwrap_err();
        assert_eq!(
            error.field.as_deref(),
            Some("options"),
            "two image routes at once"
        );
    }

    #[test]
    fn text_options_and_image_options_in_one_call_are_refused() {
        let mut request = ModelRequest::default();
        request.options.insert(ResponsesOptions::default());
        request.options.insert(ImagesOptions::default());
        let error = route(&request).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("options"));
    }

    #[test]
    fn a_video_output_is_refused_with_the_reason_why() {
        // The endpoint exists in the vendor's spec and was retired; a driver that sent this call would
        // spend a request to learn that.
        let request = ModelRequest {
            output: Some(crate::inference::Output::Video),
            ..ModelRequest::default()
        };
        let error = route(&request).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert_eq!(error.field.as_deref(), Some("output"));
        assert!(error.message.contains("video"), "{error:?}");
    }

    #[test]
    fn an_audio_output_without_audio_options_is_refused_rather_than_guessed() {
        // There are two audio routes and they produce opposite shapes, so "give me audio" on its own
        // names neither. Picking a voice or a model for the caller is the driver's decision to not
        // take.
        let request = ModelRequest {
            output: Some(crate::inference::Output::Audio),
            ..ModelRequest::default()
        };
        let error = route(&request).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("output"));
    }

    #[test]
    fn audio_options_alone_name_the_route_because_output_silent_is_not_output_text() {
        let mut speech = ModelRequest::default();
        speech.options.insert(AudioSpeechOptions::new(Voice::Alloy));
        assert_eq!(route(&speech).unwrap(), Route::Speech);

        let mut transcription = ModelRequest::default();
        transcription
            .options
            .insert(AudioTranscriptionOptions::default());
        assert_eq!(route(&transcription).unwrap(), Route::Transcription);
    }

    #[test]
    fn audio_options_with_the_other_shape_are_refused_rather_than_answered_the_wrong_way() {
        // Asking for audio and naming the route that turns audio into text is a contradiction, and
        // so is the reverse: one of the two halves is a mistake, and the driver cannot tell which.
        let mut speech = ModelRequest {
            output: Some(crate::inference::Output::Text),
            ..ModelRequest::default()
        };
        speech.options.insert(AudioSpeechOptions::new(Voice::Alloy));
        let error = route(&speech).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("output"));

        let mut transcription = ModelRequest {
            output: Some(crate::inference::Output::Audio),
            ..ModelRequest::default()
        };
        transcription
            .options
            .insert(AudioTranscriptionOptions::default());
        let error = route(&transcription).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("output"));
    }

    #[test]
    fn a_call_that_names_two_audio_routes_is_refused() {
        let mut request = ModelRequest::default();
        request
            .options
            .insert(AudioSpeechOptions::new(Voice::Alloy));
        request.options.insert(AudioTranscriptionOptions::default());
        let error = route(&request).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("options"));
    }

    #[test]
    fn two_routes_of_different_operations_in_one_call_are_refused() {
        // Every pair, not just the two that existed when the rule was written: the check counts the
        // option names a call carries, so a route added next year cannot slip past it.
        let mut text_and_speech = ModelRequest::default();
        text_and_speech.options.insert(ResponsesOptions::default());
        text_and_speech
            .options
            .insert(AudioSpeechOptions::new(Voice::Alloy));
        let error = route(&text_and_speech).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("options"));

        let mut image_and_transcription = ModelRequest::default();
        image_and_transcription
            .options
            .insert(ImagesOptions::default());
        image_and_transcription
            .options
            .insert(AudioTranscriptionOptions::default());
        let error = route(&image_and_transcription).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("options"));
    }

    #[tokio::test]
    async fn a_stream_of_an_audio_route_says_that_it_does_not_stream() {
        // Two more dialects to parse — `sse` for speech, fragments for a transcript — and neither is
        // shipped, so the refusal names streaming rather than quietly answering whole.
        let built = driver(Auth::Bearer("sk-1".to_owned())).unwrap();
        let mut speech = ModelRequest {
            model: Some(crate::inference::ModelRef::new("openai/gpt-4o-mini-tts").unwrap()),
            messages: std::sync::Arc::from([crate::message::Message::user("hi")]),
            ..ModelRequest::default()
        };
        speech.options.insert(AudioSpeechOptions::new(Voice::Alloy));
        let error = built.generate_stream(speech).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert!(error.message.contains("stream"), "{error:?}");

        let mut transcription = ModelRequest {
            model: Some(crate::inference::ModelRef::new("openai/whisper-1").unwrap()),
            messages: std::sync::Arc::from([crate::message::Message::user("hi")]),
            ..ModelRequest::default()
        };
        transcription
            .options
            .insert(AudioTranscriptionOptions::default());
        let error = built.generate_stream(transcription).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert!(error.message.contains("stream"), "{error:?}");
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

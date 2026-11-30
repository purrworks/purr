//! Where the driver sends, what it sends with, and what it will not accept.
//!
//! Three things a caller decides once and a driver reads on every call: the endpoint, the credential,
//! and the deadlines. A configuration that cannot work is refused in [`Driver::new`](super::Driver)
//! rather than at the first call, because a wrong base URL and an empty key are the same class of
//! mistake — they are wrong before any request exists.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::inference::ModelId;

/// The route inside an endpoint, one variant per operation the driver serves.
///
/// Private on purpose: a caller says what it wants with an option type (see
/// [`ResponsesOptions`](super::ResponsesOptions)), never with a path. One variant per endpoint is
/// what makes an unspellable path impossible rather than merely discouraged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resource {
    /// `POST /responses`
    Responses,
    /// `POST /images/generations`
    Images,
    /// `POST /images/edits`
    ImageEdits,
    /// `POST /audio/speech`
    AudioSpeech,
    /// `POST /audio/transcriptions`
    AudioTranscriptions,
    /// `POST /embeddings`
    Embeddings,
    /// `POST /decisions`
    Decisions,
}

impl Resource {
    /// The path this resource lives at, relative to an endpoint's base URL.
    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::Images => "images/generations",
            Self::ImageEdits => "images/edits",
            Self::AudioSpeech => "audio/speech",
            Self::AudioTranscriptions => "audio/transcriptions",
            Self::Embeddings => "embeddings",
            Self::Decisions => "decisions",
        }
    }
}

/// Azure OpenAI in Microsoft Foundry, on the v1 surface.
///
/// The v1 surface takes no `api-version`: the version is the path. That is why there is no field for
/// one here — a field a reader can fill in but that nothing sends is worse than no field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Azure {
    /// `https://{resource}.openai.azure.com` or `https://{resource}.services.ai.azure.com`.
    pub base_url: String,
    /// A Foundry project, when the resource is addressed through one.
    ///
    /// Given, the base becomes `{base}/api/projects/{project}/openai/v1`; omitted, it is
    /// `{base}/openai/v1`.
    pub project: Option<String>,
}

/// Where requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `https://api.openai.com/v1`.
    OpenAi,
    /// Azure OpenAI, on the v1 surface.
    Azure(Azure),
    /// Anything else that speaks the same wire: a gateway, a proxy, a self-hosted server.
    Compatible {
        /// The base URL, `https://…`, without the resource path.
        base_url: String,
        /// Sent as `?api-version=` when set, for the gateways that still require it.
        api_version: Option<String>,
    },
}

impl Endpoint {
    /// The base every resource path hangs off.
    #[must_use]
    pub fn base_url(&self) -> String {
        let (prefix, base) = match self {
            Self::OpenAi => {
                return "https://api.openai.com/v1".to_owned();
            }
            Self::Azure(azure) => (
                match &azure.project {
                    Some(project) => format!("/api/projects/{project}"),
                    None => String::new(),
                },
                azure.base_url.as_str(),
            ),
            Self::Compatible { base_url, .. } => (String::new(), base_url.as_str()),
        };
        let base = base.trim_end_matches('/');
        match self {
            Self::Azure(_) => format!("{base}{prefix}/openai/v1"),
            Self::OpenAi | Self::Compatible { .. } => format!("{base}{prefix}"),
        }
    }

    /// The full URL of one resource, query string included when the endpoint needs one.
    #[must_use]
    pub(crate) fn url(&self, resource: Resource) -> String {
        let mut url = format!("{}/{}", self.base_url(), resource.path());
        if let Self::Compatible {
            api_version: Some(version),
            ..
        } = self
        {
            url.push_str("?api-version=");
            url.push_str(version);
        }
        url
    }

    /// The `ModelRef` vendor this endpoint answers to by default.
    #[must_use]
    pub fn default_vendor(&self) -> &'static str {
        match self {
            Self::OpenAi | Self::Compatible { .. } => "openai",
            Self::Azure(_) => "azure",
        }
    }

    /// Refuse a base URL that is not one.
    fn validate(&self) -> Result<()> {
        let base = match self {
            Self::OpenAi => return Ok(()),
            Self::Azure(azure) => {
                if let Some(project) = &azure.project
                    && project.is_empty()
                {
                    return Err(Error::invalid("an Azure project name cannot be empty")
                        .at("endpoint.project"));
                }
                &azure.base_url
            }
            Self::Compatible { base_url, .. } => base_url,
        };
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            return Err(Error::invalid(format!(
                "a base URL starts with http:// or https://, got {base:?}"
            ))
            .at("endpoint.base_url"));
        }
        Ok(())
    }
}

/// How a credential travels.
///
/// Two shapes because two hosts want different ones: a bearer token, and a named header. Azure's v1
/// surface accepts both — an `api-key` header, or `Authorization: Bearer` with an Entra ID token —
/// and a gateway may want a third name. Which header is used is the endpoint's default unless the
/// caller names one.
#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    /// `Authorization: Bearer <value>`.
    Bearer(String),
    /// `{name}: {value}`, for a host that wants its own header.
    Header {
        /// The header name, without the colon.
        name: String,
        /// The value, sent verbatim.
        value: String,
    },
}

impl Auth {
    /// The header this credential travels in, and the value to put there.
    ///
    /// The name belongs to the credential rather than to the host: a bearer token is
    /// `Authorization: Bearer …` wherever it goes, including at Azure with an Entra ID token, and a
    /// host that wants its own header says so with [`Auth::Header`].
    pub(crate) fn header(&self) -> (&str, String) {
        match self {
            Self::Bearer(value) => ("authorization", format!("Bearer {value}")),
            Self::Header { name, value } => (name.as_str(), value.clone()),
        }
    }

    /// The value to send, without the scheme.
    fn value(&self) -> &str {
        match self {
            Self::Bearer(value) | Self::Header { value, .. } => value,
        }
    }

    /// Refuse a credential that cannot be sent.
    fn validate(&self) -> Result<()> {
        if self.value().is_empty() {
            return Err(Error::invalid("a credential cannot be empty").at("auth"));
        }
        if let Self::Header { name, .. } = self {
            if name.is_empty() {
                return Err(Error::invalid("a credential header needs a name").at("auth.name"));
            }
            // A header name with a colon or a space does not reach the wire, and a value with a
            // newline splits the request in two — the one place an injected newline matters.
            if name.contains([':', ' ', '\t']) || name.chars().any(char::is_control) {
                return Err(
                    Error::invalid(format!("{name:?} is not a header name")).at("auth.name")
                );
            }
        }
        if self.value().chars().any(char::is_control) {
            return Err(Error::invalid("a credential cannot carry a control character").at("auth"));
        }
        Ok(())
    }
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The one thing this type must never do is print what it holds. Redaction lives here rather
        // than in `Config`'s `Debug` so that a credential cannot leak through a second path.
        match self {
            Self::Bearer(_) => formatter.debug_tuple("Bearer").field(&"***").finish(),
            Self::Header { name, .. } => formatter
                .debug_struct("Header")
                .field("name", name)
                .field("value", &"***")
                .finish(),
        }
    }
}

/// Everything a [`Driver`](super::Driver) is built with.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    /// Where requests go.
    pub endpoint: Endpoint,
    /// What they carry.
    pub auth: Auth,
    /// The `ModelRef` vendor this driver answers to.
    ///
    /// `None` uses the endpoint's own (`openai`, or `azure` for Azure). Set it when a proxy publishes
    /// its own label and its callers write `ModelRef::new("my-proxy/gpt-5")`.
    pub vendor: Option<String>,
    /// `OpenAI-Organization`, when the call should be attributed to one.
    pub organization: Option<String>,
    /// `OpenAI-Project`, when it should be attributed to a project. Azure's project is part of
    /// [`Endpoint::Azure`] instead — it is a path there, not a header.
    pub project: Option<String>,
    /// Headers a gateway may need, sent on every request.
    pub headers: BTreeMap<String, String>,
    /// One call's deadline, headers to last byte. Default two minutes.
    pub timeout: Duration,
    /// How long a stream may say nothing before it is a [`Timeout`](crate::ErrorKind::Timeout).
    pub stream_idle_timeout: Duration,
    /// What a request that names no model gets.
    pub default_model: Option<ModelId>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoint: Endpoint::OpenAi,
            auth: Auth::Bearer(String::new()),
            vendor: None,
            organization: None,
            project: None,
            headers: BTreeMap::new(),
            timeout: Duration::from_secs(120),
            stream_idle_timeout: Duration::from_secs(120),
            default_model: None,
        }
    }
}

impl Config {
    /// A bearer credential against the public endpoint, everything else at its default.
    #[must_use]
    pub fn new(auth: Auth) -> Self {
        Self {
            auth,
            ..Self::default()
        }
    }

    /// The vendor label this configuration answers to.
    #[must_use]
    pub fn vendor(&self) -> &str {
        self.vendor
            .as_deref()
            .unwrap_or_else(|| self.endpoint.default_vendor())
    }

    /// Refuse a configuration no request could be built from.
    pub(crate) fn validate(&self) -> Result<()> {
        self.endpoint.validate()?;
        self.auth.validate()?;
        if self.vendor.as_deref().is_some_and(str::is_empty) {
            return Err(Error::invalid("a vendor label cannot be empty").at("vendor"));
        }
        if self.timeout.is_zero() {
            return Err(Error::invalid("a timeout of zero refuses every call").at("timeout"));
        }
        if self.stream_idle_timeout.is_zero() {
            return Err(Error::invalid("an idle timeout of zero ends every stream")
                .at("stream_idle_timeout"));
        }
        for name in self.headers.keys() {
            if name.contains([':', ' ', '\t']) || name.chars().any(char::is_control) {
                return Err(Error::invalid(format!("{name:?} is not a header name")).at("headers"));
            }
        }
        Ok(())
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `Auth`'s own `Debug` is redacted, so the credential is safe here; the header *names* are
        // printed, because a caller debugging a gateway needs to see which ones were set.
        formatter
            .debug_struct("Config")
            .field("endpoint", &self.endpoint)
            .field("auth", &self.auth)
            .field("vendor", &self.vendor)
            .field("organization", &self.organization)
            .field("project", &self.project)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("timeout", &self.timeout)
            .field("stream_idle_timeout", &self.stream_idle_timeout)
            .field("default_model", &self.default_model)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use super::*;

    fn azure(base: &str, project: Option<&str>) -> Endpoint {
        Endpoint::Azure(Azure {
            base_url: base.to_owned(),
            project: project.map(str::to_owned),
        })
    }

    #[test]
    fn the_public_endpoint_puts_one_v1_before_the_resource() {
        assert_eq!(
            Endpoint::OpenAi.url(Resource::Responses),
            "https://api.openai.com/v1/responses"
        );
    }

    #[test]
    fn the_audio_routes_hang_off_the_same_prefix_as_every_other_one() {
        let endpoint = Endpoint::OpenAi;
        assert_eq!(
            endpoint.url(Resource::AudioSpeech),
            "https://api.openai.com/v1/audio/speech"
        );
        assert_eq!(
            endpoint.url(Resource::AudioTranscriptions),
            "https://api.openai.com/v1/audio/transcriptions"
        );
    }

    #[test]
    fn the_embedding_and_decision_routes_hang_off_the_same_prefix_as_every_other_one() {
        assert_eq!(
            Endpoint::OpenAi.url(Resource::Embeddings),
            "https://api.openai.com/v1/embeddings"
        );
        assert_eq!(
            Endpoint::OpenAi.url(Resource::Decisions),
            "https://api.openai.com/v1/decisions"
        );
    }

    #[test]
    fn an_azure_endpoint_sends_no_api_version_because_the_path_is_the_version() {
        let url = azure("https://mine.openai.azure.com", None).url(Resource::Responses);
        assert_eq!(url, "https://mine.openai.azure.com/openai/v1/responses");
        assert!(!url.contains("api-version"), "{url}");
    }

    #[test]
    fn an_azure_project_endpoint_keeps_its_project_prefix() {
        assert_eq!(
            azure("https://mine.services.ai.azure.com", Some("tidy")).url(Resource::Responses),
            "https://mine.services.ai.azure.com/api/projects/tidy/openai/v1/responses"
        );
    }

    #[test]
    fn a_trailing_slash_does_not_double_the_slash() {
        // Both spellings are what a caller copies out of a dashboard, so both have to work.
        assert_eq!(
            azure("https://mine.openai.azure.com/", None).url(Resource::Responses),
            "https://mine.openai.azure.com/openai/v1/responses"
        );
        let compatible = Endpoint::Compatible {
            base_url: "https://gateway.internal/v1/".to_owned(),
            api_version: None,
        };
        assert_eq!(
            compatible.url(Resource::Responses),
            "https://gateway.internal/v1/responses"
        );
    }

    #[test]
    fn an_api_version_is_a_query_parameter_only_when_one_was_named() {
        let with = Endpoint::Compatible {
            base_url: "https://gateway.internal".to_owned(),
            api_version: Some("2026-01-01".to_owned()),
        };
        assert_eq!(
            with.url(Resource::Responses),
            "https://gateway.internal/responses?api-version=2026-01-01"
        );
        let without = Endpoint::Compatible {
            base_url: "https://gateway.internal".to_owned(),
            api_version: None,
        };
        assert_eq!(
            without.url(Resource::Responses),
            "https://gateway.internal/responses"
        );
    }

    #[test]
    fn the_header_belongs_to_the_credential_rather_than_to_the_host() {
        // Azure's api-key and its Entra ID token are two different headers, so a host-derived default
        // would be wrong for one of them. The credential says which, and a bearer keeps its scheme.
        let bearer = Auth::Bearer("sk-1".to_owned());
        let (name, value) = bearer.header();
        assert_eq!(name, "authorization");
        assert_eq!(value, "Bearer sk-1");

        let key = Auth::Header {
            name: "api-key".to_owned(),
            value: "k".to_owned(),
        };
        let (name, value) = key.header();
        assert_eq!(name, "api-key");
        assert_eq!(value, "k");
    }

    #[test]
    fn an_azure_endpoint_answers_to_its_own_vendor_by_default() {
        // A deployment that routes on the vendor half of a `ModelRef` can hold both at once.
        let config = Config {
            endpoint: azure("https://mine.openai.azure.com", None),
            auth: Auth::Header {
                name: "api-key".to_owned(),
                value: "k".to_owned(),
            },
            ..Config::default()
        };
        assert_eq!(config.vendor(), "azure");
        assert_eq!(Config::default().vendor(), "openai");

        let named = Config {
            vendor: Some("my-proxy".to_owned()),
            ..config
        };
        assert_eq!(named.vendor(), "my-proxy");
    }

    #[test]
    fn a_debug_form_never_prints_the_key() {
        let mut config = Config::new(Auth::Bearer("sk-live-do-not-print-me".to_owned()));
        config.headers.insert(
            "x-gateway-key".to_owned(),
            "another-secret-value".to_owned(),
        );
        let printed = format!("{config:?}");
        assert!(!printed.contains("sk-live"), "{printed}");
        assert!(!printed.contains("another-secret"), "{printed}");
        assert!(printed.contains("***"), "{printed}");
        // The name is safe and useful; only the value is not.
        assert!(printed.contains("x-gateway-key"), "{printed}");

        let header = Auth::Header {
            name: "api-key".to_owned(),
            value: "still-a-secret".to_owned(),
        };
        let printed = format!("{header:?}");
        assert!(!printed.contains("still-a-secret"), "{printed}");
        assert!(printed.contains("api-key"), "{printed}");
    }

    #[test]
    fn an_empty_key_is_refused_before_any_request_exists() {
        let error = Config::default().validate().unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("auth"));
    }

    #[test]
    fn a_base_url_that_is_not_one_is_refused_by_field() {
        let config = Config {
            endpoint: azure("mine.openai.azure.com", None),
            auth: Auth::Bearer("k".to_owned()),
            ..Config::default()
        };
        let error = config.validate().unwrap_err();
        assert_eq!(error.field.as_deref(), Some("endpoint.base_url"));

        let config = Config {
            endpoint: Endpoint::Compatible {
                base_url: "https://gateway.internal".to_owned(),
                api_version: None,
            },
            auth: Auth::Bearer("k".to_owned()),
            default_model: None,
            ..Config::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn a_header_name_that_cannot_cross_the_wire_is_refused() {
        // A newline in a value splits the request in two; a colon in a name renames the header.
        for (name, value) in [("x-key:", "k"), ("x key", "k"), ("x-key", "a\nb")] {
            let config = Config {
                auth: Auth::Header {
                    name: name.to_owned(),
                    value: value.to_owned(),
                },
                ..Config::default()
            };
            assert!(config.validate().is_err(), "{name:?} / {value:?} passed");
        }
    }
}

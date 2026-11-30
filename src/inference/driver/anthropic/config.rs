//! Where the driver sends, what it sends with, and what it will not accept.
//!
//! Three things a caller decides once and a driver reads on every call: the endpoint, the credential,
//! and the deadlines. A configuration that cannot work is refused in
//! [`Anthropic::new`](super::Anthropic) rather than at the first call, because a wrong base URL and an
//! empty key are the same class of mistake — they are wrong before any request exists.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::inference::ModelId;
use crate::inference::driver::Auth;

/// The route inside an endpoint, one variant per operation the driver serves.
///
/// Private on purpose: a caller says what it wants with an option type (see
/// [`MessagesOptions`](super::MessagesOptions)), never with a path. One variant per endpoint is what
/// makes an unspellable path impossible rather than merely discouraged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resource {
    /// `POST /messages`
    Messages,
}

impl Resource {
    /// The path this resource lives at, relative to an endpoint's base URL.
    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::Messages => "messages",
        }
    }
}

/// Where requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `https://api.anthropic.com/v1`.
    Anthropic,
    /// Anything else that speaks the same wire: a gateway, a proxy, a self-hosted server.
    Compatible {
        /// The base URL, `https://…`, without the resource path.
        base_url: String,
    },
}

impl Endpoint {
    /// The base every resource path hangs off.
    #[must_use]
    pub fn base_url(&self) -> String {
        match self {
            Self::Anthropic => "https://api.anthropic.com/v1".to_owned(),
            Self::Compatible { base_url } => base_url.trim_end_matches('/').to_owned(),
        }
    }

    /// The full URL of one resource.
    #[must_use]
    pub(crate) fn url(&self, resource: Resource) -> String {
        format!("{}/{}", self.base_url(), resource.path())
    }

    /// Refuse a base URL that is not one.
    fn validate(&self) -> Result<()> {
        let base = match self {
            Self::Anthropic => return Ok(()),
            Self::Compatible { base_url } => base_url,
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

/// Everything an [`Anthropic`](super::Anthropic) driver is built with.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    /// Where requests go.
    pub endpoint: Endpoint,
    /// What they carry. `x-api-key`, as [`Auth::Header`], is the shape this host wants.
    pub auth: Auth,
    /// The `anthropic-version` header, sent on every request.
    ///
    /// Not optional: this wire answers a request without it with a 400 rather than with a default, so
    /// a version is a fact the caller holds and the driver sends.
    pub api_version: String,
    /// The `ModelRef` vendor this driver answers to.
    ///
    /// `None` uses `anthropic`. Set it when a proxy publishes its own label and its callers write
    /// `ModelRef::new("my-proxy/claude-sonnet-4-5")`.
    pub vendor: Option<String>,
    /// One call's deadline, headers to last byte.
    ///
    /// Two minutes, where the vendor's own SDK allows ten: a request that runs that long has already
    /// outlived the turn a caller is waiting for.
    pub timeout: Duration,
    /// How long a stream may say nothing before it is a [`Timeout`](crate::ErrorKind::Timeout).
    pub stream_idle_timeout: Duration,
    /// What a request that names no model gets.
    pub default_model: Option<ModelId>,
    /// Headers a gateway may need, sent on every request.
    pub headers: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoint: Endpoint::Anthropic,
            auth: Auth::Bearer(String::new()),
            api_version: "2026-10-21".to_owned(),
            vendor: None,
            timeout: Duration::from_secs(120),
            stream_idle_timeout: Duration::from_secs(120),
            default_model: None,
            headers: BTreeMap::new(),
        }
    }
}

impl Config {
    /// A credential against the public endpoint, everything else at its default.
    #[must_use]
    pub fn new(auth: Auth) -> Self {
        Self {
            auth,
            ..Self::default()
        }
    }

    /// The vendor label this configuration answers to.
    ///
    /// [`Endpoint::Compatible`] speaks the same wire, so it answers to the same label: a gateway in
    /// front of this host is a different address, not a different vendor.
    #[must_use]
    pub fn vendor(&self) -> &str {
        self.vendor.as_deref().unwrap_or("anthropic")
    }

    /// Refuse a configuration no request could be built from.
    pub(crate) fn validate(&self) -> Result<()> {
        self.endpoint.validate()?;
        self.auth.validate()?;
        if self.api_version.is_empty() {
            return Err(Error::invalid(
                "a request without a version header is refused by this host",
            )
            .at("api_version"));
        }
        // The version travels in a header, so a control character in it splits the request in two.
        if self.api_version.chars().any(char::is_control) {
            return Err(
                Error::invalid("a version cannot carry a control character").at("api_version")
            );
        }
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
            .field("api_version", &self.api_version)
            .field("vendor", &self.vendor)
            .field("timeout", &self.timeout)
            .field("stream_idle_timeout", &self.stream_idle_timeout)
            .field("default_model", &self.default_model)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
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

    fn keyed() -> Auth {
        Auth::Header {
            name: "x-api-key".to_owned(),
            value: "sk-ant-1".to_owned(),
        }
    }

    fn compatible(base_url: &str) -> Config {
        Config {
            endpoint: Endpoint::Compatible {
                base_url: base_url.to_owned(),
            },
            auth: keyed(),
            ..Config::default()
        }
    }

    #[test]
    fn the_public_endpoint_puts_one_v1_before_the_resource() {
        assert_eq!(
            Endpoint::Anthropic.url(Resource::Messages),
            "https://api.anthropic.com/v1/messages"
        );
    }

    #[test]
    fn a_compatible_base_url_is_taken_as_the_whole_prefix() {
        // A gateway publishes its own path, and adding another `/v1` would be a path nobody serves.
        assert_eq!(
            compatible("https://gateway.internal/anthropic/v1")
                .endpoint
                .url(Resource::Messages),
            "https://gateway.internal/anthropic/v1/messages"
        );
        assert_eq!(
            compatible("https://gateway.internal/anthropic/v1/")
                .endpoint
                .url(Resource::Messages),
            "https://gateway.internal/anthropic/v1/messages"
        );
    }

    #[test]
    fn a_gateway_answers_to_the_same_vendor_because_it_speaks_the_same_wire() {
        assert_eq!(Config::default().vendor(), "anthropic");
        assert_eq!(compatible("https://gateway.internal").vendor(), "anthropic");
        let named = Config {
            vendor: Some("my-proxy".to_owned()),
            ..compatible("https://gateway.internal")
        };
        assert_eq!(named.vendor(), "my-proxy");
    }

    #[test]
    fn the_version_header_has_a_default_because_the_wire_requires_one() {
        assert_eq!(Config::default().api_version, "2026-10-21");
    }

    #[test]
    fn an_empty_key_is_refused_before_any_request_exists() {
        let error = Config::default().validate().unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("auth"));
    }

    #[test]
    fn a_base_url_that_is_not_one_is_refused_by_field() {
        let error = compatible("gateway.internal").validate().unwrap_err();
        assert_eq!(error.field.as_deref(), Some("endpoint.base_url"));
        assert!(compatible("https://gateway.internal").validate().is_ok());
    }

    #[test]
    fn a_version_that_cannot_be_sent_is_refused_where_the_driver_is_built() {
        // Empty is a 400 from the host; a control character is a second request the caller did not
        // write, so both are refused locally.
        for version in ["", "2026-10-21\r\nx-key: no"] {
            let config = Config {
                api_version: version.to_owned(),
                ..Config::new(keyed())
            };
            let error = config.validate().unwrap_err();
            assert_eq!(error.field.as_deref(), Some("api_version"), "{version:?}");
        }
    }

    #[test]
    fn a_deadline_of_zero_ends_every_call_and_is_refused() {
        let config = Config {
            timeout: Duration::ZERO,
            ..Config::new(keyed())
        };
        assert_eq!(
            config.validate().unwrap_err().field.as_deref(),
            Some("timeout")
        );

        let config = Config {
            stream_idle_timeout: Duration::ZERO,
            ..Config::new(keyed())
        };
        assert_eq!(
            config.validate().unwrap_err().field.as_deref(),
            Some("stream_idle_timeout")
        );
    }

    #[test]
    fn a_header_name_that_cannot_cross_the_wire_is_refused() {
        let mut config = Config::new(keyed());
        config.headers.insert("x key".to_owned(), "v".to_owned());
        assert_eq!(
            config.validate().unwrap_err().field.as_deref(),
            Some("headers")
        );
    }

    #[test]
    fn an_empty_vendor_label_is_refused_rather_than_read_as_the_default() {
        let config = Config {
            vendor: Some(String::new()),
            ..Config::new(keyed())
        };
        assert_eq!(
            config.validate().unwrap_err().field.as_deref(),
            Some("vendor")
        );
    }
}

//! The HTTP rules every vendor driver shares.
//!
//! The client, its per-call deadline, response headers and transport failures belong above any one
//! vendor: a gateway speaks the same transport even when its error codes have a vendor's vocabulary.

use std::time::Duration;

use reqwest::header::HeaderMap;

use crate::error::{Error, ErrorKind, Result};

/// Join an endpoint's base URL to one of its vendor-known resource paths.
///
/// Trailing slashes on the base are removed so exactly one slash separates it from the resource. A
/// gateway's `api-version` is appended as a query parameter, never as another path segment.
pub(crate) fn endpoint_url(
    base_url: &str,
    resource_path: &str,
    api_version: Option<&str>,
) -> String {
    let mut url = format!("{}/{}", base_url.trim_end_matches('/'), resource_path);
    if let Some(version) = api_version {
        url.push_str("?api-version=");
        url.push_str(version);
    }
    url
}

/// One driver's HTTP client, with the deadline a whole call carries.
///
/// The underlying client has no total deadline: `reqwest`'s client-level timeout includes reading
/// the body, so it would cut a stream while its frames were still arriving. Each whole call carries
/// `timeout` on its request instead, and a stream is bounded by its driver's idle window.
#[derive(Debug, Clone)]
pub(crate) struct Client {
    agent: reqwest::Client,
    timeout: Duration,
}

impl Client {
    /// Build a client for a driver's configured whole-call deadline.
    pub(crate) fn new(timeout: Duration) -> Result<Self> {
        let agent = reqwest::Client::builder().build().map_err(|error| {
            Error::invalid(format!("the HTTP client could not be built: {error}")).at("endpoint")
        })?;
        Ok(Self { agent, timeout })
    }

    /// One request, bounded as a whole call or left to the stream's idle window.
    pub(crate) fn post(&self, url: String, streaming: bool) -> reqwest::RequestBuilder {
        let builder = self.agent.post(url);
        if streaming {
            builder
        } else {
            builder.timeout(self.timeout)
        }
    }
}

/// One response header, when it is there and readable.
pub(crate) fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// The provider's request id, under either name the hosts use.
///
/// The vendor names it `request-id`, while a gateway speaking the same wire commonly sends
/// `x-request-id`. They are two different headers, not two spellings, so both are read: without the
/// fallback a log from a gateway deployment could not be joined to the host's log.
pub(crate) fn request_id(headers: &HeaderMap) -> Option<String> {
    header(headers, "request-id").or_else(|| header(headers, "x-request-id"))
}

/// A transport failure, as one of this crate's kinds.
///
/// A timeout is the caller's deadline, a payload that would not decode is unusable, and anything
/// else is unavailable. An unclassifiable failure gets no invented kind because dashboards group on
/// kinds: a one-off kind would hide the failure from the group a caller already watches.
pub(crate) fn transport(error: reqwest::Error) -> Error {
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

    use std::io::{Read, Write};
    use std::net::TcpListener;

    use reqwest::header::HeaderValue;

    use super::*;

    fn direct_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[test]
    fn a_base_url_and_resource_path_have_exactly_one_slash_between_them() {
        for base_url in [
            "https://gateway.internal/v1",
            "https://gateway.internal/v1/",
        ] {
            assert_eq!(
                endpoint_url(base_url, "messages", None),
                "https://gateway.internal/v1/messages"
            );
        }
    }

    #[test]
    fn an_api_version_is_a_query_parameter_rather_than_a_path_segment() {
        assert_eq!(
            endpoint_url(
                "https://gateway.internal/v1/",
                "responses",
                Some("2026-01-01")
            ),
            "https://gateway.internal/v1/responses?api-version=2026-01-01"
        );
    }

    #[test]
    fn a_whole_call_carries_the_deadline_and_a_stream_carries_none() {
        // `Request` exposes the deadline it will use, so the rule that keeps a healthy stream open is
        // checked rather than remembered.
        let timeout = Duration::from_secs(7);
        let client = Client::new(timeout).unwrap();
        let url = "https://example.com/messages".to_owned();
        let whole = client.post(url.clone(), false).build().unwrap();
        assert_eq!(whole.timeout(), Some(&timeout));

        let streamed = client.post(url, true).build().unwrap();
        assert_eq!(streamed.timeout(), None, "a stream has no total deadline");
    }

    #[test]
    fn an_unreadable_response_header_is_absent_rather_than_lossy() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("7"));
        assert_eq!(header(&headers, "retry-after").as_deref(), Some("7"));

        headers.insert("retry-after", HeaderValue::from_bytes(b"\xff").unwrap());
        assert_eq!(header(&headers, "retry-after"), None);
        assert_eq!(header(&headers, "missing"), None);
    }

    #[test]
    fn the_request_id_is_read_under_either_name_the_hosts_use() {
        let mut headers = HeaderMap::new();
        headers.insert("x-request-id", "gw-1".parse().unwrap());
        assert_eq!(request_id(&headers).as_deref(), Some("gw-1"));

        headers.insert("request-id", "vendor-1".parse().unwrap());
        assert_eq!(
            request_id(&headers).as_deref(),
            Some("vendor-1"),
            "the vendor's own name wins when both are present"
        );
    }

    #[tokio::test]
    async fn an_unclassifiable_reqwest_failure_is_unavailable() {
        let error = direct_client().get("not a URL").send().await.unwrap_err();
        assert!(!error.is_timeout() && !error.is_decode());
        let error = transport(error);
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert!(!error.message.is_empty());
    }

    #[tokio::test]
    async fn a_response_that_cannot_be_decoded_is_unusable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Type: application/json\r\nConnection: close\r\n\r\nno!",
                )
                .unwrap();
        });

        let error = direct_client()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap_err();
        assert!(error.is_decode());
        assert_eq!(transport(error).kind, ErrorKind::Unusable);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn a_reqwest_deadline_is_a_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });

        let error = direct_client()
            .get(format!("http://{address}"))
            .timeout(Duration::from_millis(10))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_timeout());
        assert_eq!(transport(error).kind, ErrorKind::Timeout);
        server.join().unwrap();
    }
}

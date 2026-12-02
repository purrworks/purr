//! What a protocol failure means in this crate's vocabulary.
//!
//! The SDK has three error types — one for a request, one for a handshake and one for the transport
//! under both — and this crate has one. The mapping is the interesting part and it is one file, so a
//! caller branching on [`ErrorKind`] reads the whole of it: a connection that went away is
//! `Unavailable`, a request the server refused is classified by the code it refused with, and an
//! answer this adapter cannot use is `Unusable`.
//!
//! Nothing here decides whether to retry. A kind that [`ErrorKind::is_retryable`] calls retryable is a
//! statement about the failure, not an instruction to the source: a listing retries by reconnecting on
//! its next call, and a tool call never retries at all.

use rmcp::model::{ErrorCode, ErrorData};
use rmcp::service::{ClientInitializeError, ServiceError};

use crate::error::{Error, ErrorKind};

/// Every failure here is about the source, so every one carries this coordinate.
const AT: &str = "mcp";

/// The command could not be started, so there was never a wire.
pub(super) fn spawn(name: &str, error: &std::io::Error) -> Error {
    Error::new(
        ErrorKind::Unavailable,
        format!("{name} could not be started: {error}"),
    )
    .at(AT)
}

/// A connection could not be opened: the handshake, a stream that ended during it, an endpoint that
/// refused.
pub(super) fn connect(name: &str, error: &ClientInitializeError) -> Error {
    let kind = match error {
        ClientInitializeError::JsonRpcError(data) => code(data),
        ClientInitializeError::NoCompatibleProtocolVersion { .. } => ErrorKind::Unsupported,
        ClientInitializeError::Cancelled => ErrorKind::Cancelled,
        _ => ErrorKind::Unavailable,
    };
    Error::new(kind, format!("{name} could not be reached: {error}")).at(AT)
}

/// `tools/list` was asked and did not answer.
pub(super) fn listing(name: &str, error: &ServiceError) -> Error {
    let kind = request(error);
    Error::new(kind, format!("{name} could not list its tools: {error}")).at(AT)
}

/// One `tools/call` was asked and did not answer.
///
/// Never retried here: a tool may have run, and a source that repeated the request would be running it
/// twice on the caller's behalf.
pub(super) fn call(tool: &str, error: &ServiceError) -> Error {
    let kind = request(error);
    Error::new(kind, format!("{tool} could not be run: {error}")).at("tool")
}

/// What one request's failure means.
fn request(error: &ServiceError) -> ErrorKind {
    match error {
        ServiceError::McpError(data) => code(data),
        ServiceError::TransportClosed | ServiceError::TransportSend(_) => ErrorKind::Unavailable,
        ServiceError::Timeout { .. } => ErrorKind::Timeout,
        ServiceError::Cancelled { .. } => ErrorKind::Cancelled,
        // The server asked for input flows this source does not drive, which is a feature it does not
        // serve rather than a failure of the request.
        ServiceError::InputRequiredRoundsExceeded { .. } => ErrorKind::Unsupported,
        // An answer this adapter could not use: a different result than the one asked for, a list
        // that never ended, a subscription buffer nobody drained.
        _ => ErrorKind::Unusable,
    }
}

/// What a JSON-RPC error code means.
///
/// The code is an open integer on this wire, so anything unrecognised is `Unavailable`: the server
/// answered, it failed, and the next attempt reads nothing into a code this crate has not been taught.
fn code(error: &ErrorData) -> ErrorKind {
    match error.code {
        ErrorCode::INVALID_REQUEST | ErrorCode::INVALID_PARAMS | ErrorCode::PARSE_ERROR => {
            ErrorKind::Invalid
        }
        ErrorCode::METHOD_NOT_FOUND | ErrorCode::RESOURCE_NOT_FOUND => ErrorKind::NotFound,
        ErrorCode::UNSUPPORTED_PROTOCOL_VERSION
        | ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY
        | ErrorCode::HEADER_MISMATCH => ErrorKind::Unsupported,
        _ => ErrorKind::Unavailable,
    }
}

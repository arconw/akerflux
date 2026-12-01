//! Structured errors for transport, protocol and JSON-RPC failures.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

/// A JSON-RPC error object returned by the peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    /// JSON-RPC / ACP error code.
    pub code: i32,
    /// Short, human-readable description.
    pub message: String,
    /// Optional structured details chosen by the peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl RpcError {
    #[must_use]
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    #[must_use]
    pub fn invalid_request() -> Self {
        Self::new(-32600, "Invalid request")
    }

    #[must_use]
    pub fn method_not_found() -> Self {
        Self::new(-32601, "Method not found")
    }

    #[must_use]
    pub fn invalid_params() -> Self {
        Self::new(-32602, "Invalid params")
    }

    #[must_use]
    pub fn internal_error() -> Self {
        Self::new(-32603, "Internal error")
    }

    #[must_use]
    pub fn request_cancelled() -> Self {
        Self::new(-32800, "Request cancelled")
    }

    #[must_use]
    pub fn parse_error() -> Self {
        Self::new(-32700, "Parse error")
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for RpcError {}

/// Transport and protocol failures. Messages never contain prompt payloads or
/// configured environment values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The adapter process could not be started.
    Spawn { message: String },
    /// Reading or writing the child process failed.
    Io {
        context: &'static str,
        message: String,
    },
    /// A request did not receive a response in time.
    Timeout { method: String, after: Duration },
    /// The adapter closed the connection.
    Disconnected { message: String },
    /// The peer sent a malformed JSON-RPC message.
    Protocol { message: String },
    /// The adapter selected a protocol version this client does not speak.
    VersionMismatch { expected: u16, got: u16 },
    /// The adapter answered a request with a JSON-RPC error.
    Rpc {
        method: String,
        error: Box<RpcError>,
    },
    /// A response payload did not match its ACP schema.
    InvalidResponse { method: String, message: String },
    /// The caller supplied invalid local input.
    InvalidArgument { message: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { message } => write!(f, "failed to start ACP adapter: {message}"),
            Self::Io { context, message } => write!(f, "{context}: {message}"),
            Self::Timeout { method, after } => {
                write!(f, "{method} timed out after {} ms", after.as_millis())
            }
            Self::Disconnected { message } => write!(f, "ACP connection closed: {message}"),
            Self::Protocol { message } => write!(f, "ACP protocol error: {message}"),
            Self::VersionMismatch { expected, got } => {
                write!(
                    f,
                    "ACP version mismatch: expected {expected}, adapter selected {got}"
                )
            }
            Self::Rpc { method, error } => write!(f, "{method} failed: {error}"),
            Self::InvalidResponse { method, message } => {
                write!(f, "invalid {method} response: {message}")
            }
            Self::InvalidArgument { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// A malformed message delivered as an event without stopping the transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    /// Generic description; raw wire data is intentionally omitted.
    pub message: String,
    /// Number of protocol errors observed on this connection.
    pub count: u64,
}

/// Why the connection stopped delivering events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The adapter closed stdout.
    Eof,
    /// Reading stdout failed.
    ReadError(String),
    /// Writing to the adapter failed or exceeded its deadline.
    WriteError(String),
    /// The client explicitly shut the connection down.
    Shutdown,
}

/// Failure while waiting for a transport event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventRecvError {
    /// No event arrived within the requested time.
    Timeout,
    /// The event channel is closed.
    Closed,
}

impl fmt::Display for EventRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timed out waiting for an ACP event"),
            Self::Closed => f.write_str("ACP event channel is closed"),
        }
    }
}

impl std::error::Error for EventRecvError {}

/// Result type used by the ACP client.
pub type Result<T, E = Error> = std::result::Result<T, E>;

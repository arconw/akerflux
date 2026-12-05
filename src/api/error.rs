//! JSON-RPC and application error mappings with stable machine codes.

use serde::ser::{Serialize, SerializeStruct, Serializer};
use serde_json::{Value, json};
use std::fmt;

pub mod codes {
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;
    pub const PERMISSION_DENIED: i32 = -32001;
    pub const NOT_FOUND: i32 = -32002;
    pub const CONFLICT: i32 = -32003;
    pub const UNSUPPORTED: i32 = -32004;
    pub const INVALID_STATE: i32 = -32005;
    pub const RESYNC_REQUIRED: i32 = -32007;
    pub const STORE_ERROR: i32 = -32008;
    pub const HOOK_DENIED: i32 = -32009;
    pub const CAPABILITY_REVIEW: i32 = -32010;
}

/// One application failure. `machine` is the stable code for scripts; the
/// message stays human-readable and localized by clients if needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub code: i32,
    pub machine: &'static str,
    pub message: String,
}

impl ApiError {
    #[must_use]
    pub fn new(code: i32, machine: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            machine,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn parse(message: impl Into<String>) -> Self {
        Self::new(codes::PARSE_ERROR, "parse_error", message)
    }

    #[must_use]
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_REQUEST, "invalid_request", message)
    }

    #[must_use]
    pub fn method_not_found() -> Self {
        Self::new(
            codes::METHOD_NOT_FOUND,
            "method_not_found",
            "unknown application operation",
        )
    }

    #[must_use]
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_PARAMS, "invalid_argument", message)
    }

    #[must_use]
    pub fn permission_denied() -> Self {
        Self::new(
            codes::PERMISSION_DENIED,
            "permission_denied",
            "permission denied",
        )
    }

    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(codes::NOT_FOUND, "not_found", message)
    }

    #[must_use]
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(codes::CONFLICT, "conflict", message)
    }

    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(codes::UNSUPPORTED, "unsupported", message)
    }

    #[must_use]
    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_STATE, "invalid_state", message)
    }

    #[must_use]
    pub fn store(message: impl Into<String>) -> Self {
        Self::new(codes::STORE_ERROR, "store_error", message)
    }

    #[must_use]
    pub fn hook_denied(message: impl Into<String>) -> Self {
        Self::new(codes::HOOK_DENIED, "hook_denied", message)
    }

    #[must_use]
    pub fn capability_review(message: impl Into<String>) -> Self {
        Self::new(
            codes::CAPABILITY_REVIEW,
            "capability_review_required",
            message,
        )
    }

    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(codes::INTERNAL_ERROR, "internal_error", message)
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "data": { "code": self.machine }
        })
    }

    /// Maps controller errors to actionable JSON-RPC codes without claiming
    /// more than the controller reported.
    #[must_use]
    pub fn from_controller(message: String) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("does not advertise") || lower.contains("cannot reopen") {
            Self::unsupported(message)
        } else if lower.contains("no longer exists")
            || lower.contains("not available")
            || lower.contains("no listed")
            || lower.contains("not found")
        {
            Self::not_found(message)
        } else if lower.contains("absolute")
            || lower.contains("invalid")
            || lower.contains("must be")
        {
            Self::invalid_params(message)
        } else {
            Self::invalid_state(message)
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

impl Serialize for ApiError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("ApiError", 3)?;
        state.serialize_field("code", &self.code)?;
        state.serialize_field("message", &self.message)?;
        state.serialize_field("data", &json!({ "code": self.machine }))?;
        state.end()
    }
}

#[derive(Debug)]
pub enum ClientError {
    Unavailable { endpoint: String, message: String },
    Io(String),
    Protocol(String),
    TimedOut,
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { endpoint, message } => write!(
                formatter,
                "Akerflux host is not available at {endpoint}: {message}. Start it with `akerflux host start`."
            ),
            Self::Io(message) | Self::Protocol(message) => formatter.write_str(message),
            Self::TimedOut => formatter.write_str("timed out waiting for the host"),
        }
    }
}

impl std::error::Error for ClientError {}

/// One JSON-RPC error returned by the host.
#[derive(Clone, Debug)]
pub struct RpcFailure {
    pub code: i32,
    pub message: String,
    pub machine: Option<String>,
    pub data: Option<Box<Value>>,
}

impl RpcFailure {
    #[must_use]
    pub fn is_permission_denied(&self) -> bool {
        self.code == -32001 || self.machine.as_deref() == Some("permission_denied")
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "data": self.data.as_deref()
        })
    }
}

impl fmt::Display for RpcFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RpcFailure {}

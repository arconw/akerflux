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
    pub const PERMISSION_REQUEST_PENDING: i32 = -32011;
    pub const PERMISSION_REQUEST_DENIED: i32 = -32012;
    pub const GRANT_REVOKED: i32 = -32013;
    pub const RATE_LIMITED: i32 = -32014;
}

/// One application failure. `machine` is the stable code for scripts; the
/// message stays human-readable and localized by clients if needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub code: i32,
    pub machine: &'static str,
    pub message: String,
    pub details: Value,
}

impl ApiError {
    #[must_use]
    pub fn new(code: i32, machine: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            machine,
            message: message.into(),
            details: json!({}),
        }
    }

    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    #[must_use]
    pub fn permission_request_pending(request_id: &str) -> Self {
        Self::new(
            codes::PERMISSION_REQUEST_PENDING,
            "permission_request_pending",
            "approval is pending",
        )
        .with_details(json!({ "request_id": request_id }))
    }

    #[must_use]
    pub fn permission_request_denied(request_id: &str) -> Self {
        Self::new(
            codes::PERMISSION_REQUEST_DENIED,
            "permission_request_denied",
            "approval was denied",
        )
        .with_details(json!({ "request_id": request_id }))
    }

    #[must_use]
    pub fn grant_revoked(request_id: &str, grant_id: &str) -> Self {
        Self::new(
            codes::GRANT_REVOKED,
            "grant_revoked",
            "approval grant was revoked",
        )
        .with_details(json!({ "request_id": request_id, "grant_id": grant_id }))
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
    pub fn no_standing_grant() -> Self {
        Self::new(
            codes::PERMISSION_DENIED,
            "permission_denied",
            "no standing grant",
        )
    }

    #[must_use]
    pub fn permission_denied_by_rule(rule: &str, operation: &str) -> Self {
        Self::new(
            codes::PERMISSION_DENIED,
            "permission_denied",
            format!("permission denied: {operation} is blocked by the {rule} rule"),
        )
        .with_details(json!({ "rule": rule }))
    }

    #[must_use]
    pub fn peer_stopped() -> Self {
        Self::invalid_state("the recipient is stopping or stopped; resume it before sending")
            .with_details(json!({ "reason": "stopped" }))
    }

    #[must_use]
    pub fn peer_loop() -> Self {
        Self::invalid_state("peer send rejected by the loop guard")
            .with_details(json!({ "reason": "loop" }))
    }

    #[must_use]
    pub fn peer_rate_limited(retry_after_ms: u64) -> Self {
        Self::new(
            codes::RATE_LIMITED,
            "rate_limited",
            "peer send rate limit reached",
        )
        .with_details(json!({
            "reason": "rate_limited",
            "retry_after_ms": retry_after_ms,
            "limit": 5,
            "window_ms": 60000
        }))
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
            "data": self.data_json()
        })
    }

    fn data_json(&self) -> Value {
        let mut data = self.details.as_object().cloned().unwrap_or_default();
        data.insert("code".into(), json!(self.machine));
        Value::Object(data)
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
        state.serialize_field("data", &self.data_json())?;
        state.end()
    }
}

#[derive(Debug)]
pub enum ClientError {
    /// The socket is missing or refused the connection. Guidance is added by the caller.
    Unavailable {
        endpoint: String,
        message: String,
    },
    /// The operating system denied access to the socket.
    AccessDenied {
        endpoint: String,
        message: String,
    },
    /// Any other failure of the single socket connection attempt.
    ConnectionFailed {
        endpoint: String,
        message: String,
    },
    Io(String),
    Protocol(String),
    TimedOut,
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { endpoint, message } => {
                write!(
                    formatter,
                    "Akerflux host is not reachable at {endpoint}: {message}."
                )
            }
            Self::AccessDenied { endpoint, message } => write!(
                formatter,
                "Access to the Akerflux socket at {endpoint} was denied: {message}."
            ),
            Self::ConnectionFailed { endpoint, message } => write!(
                formatter,
                "Could not connect to the Akerflux socket at {endpoint}: {message}."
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

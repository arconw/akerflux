//! ACP v1 wire types and the client's advertised identity.
//!
//! The protocol types come from the maintained `agent-client-protocol-schema`
//! crate. Slint types never enter this boundary.
//!
//! Older adapters still advertise the pre-`configOptions` `models` field and
//! answer `session/set_model` or `current_model_update`. Those legacy shapes
//! are decoded here without changing the typed schema boundary.

use crate::acp::error::RpcError;
use serde::Deserialize;

pub use agent_client_protocol_schema::ProtocolVersion;
pub use agent_client_protocol_schema::v1::*;

/// Raw ACP method used by adapters that predate `configOptions` model entries.
pub const LEGACY_SESSION_SET_MODEL_METHOD: &str = "session/set_model";

/// Pre-standard ACP extension for steering an active turn. Both Codex ACP
/// 2.12.1 and Claude ACP 0.113 implement it; other adapters are gated behind
/// their default-off connector opt-in.
pub const SESSION_STEERING_METHOD: &str = "_session/steering";

/// One entry in the legacy `models.availableModels` list.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LegacySessionModel {
    pub model_id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// The legacy `models` field of `session/new`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LegacySessionModelState {
    pub current_model_id: String,
    #[serde(default)]
    pub available_models: Vec<LegacySessionModel>,
}

/// Session setup fields this client consumes, including legacy model state that
/// the current typed schema no longer exposes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSetup {
    pub session_id: SessionId,
    pub modes: Option<SessionModeState>,
    pub config_options: Option<Vec<SessionConfigOption>>,
    pub models: Option<LegacySessionModelState>,
}

/// A legacy `current_model_update` notification decoded outside the typed
/// [`SessionUpdate`] enum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyCurrentModelUpdate {
    pub session_id: SessionId,
    pub model_id: String,
}

/// Implementation details sent to adapters during `initialize`.
#[must_use]
pub fn client_info() -> Implementation {
    Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")).title("Akerflux")
}

/// Optional client capabilities that this client actually implements.
///
/// File system, terminal and elicitation capabilities stay off until a concrete
/// client-side implementation exists. Session compaction updates are enabled
/// because the transcript presents confirmed compaction status; agents still
/// decide whether to advertise a compact command.
#[must_use]
pub fn client_capabilities() -> ClientCapabilities {
    ClientCapabilities::new().session(
        ClientSessionCapabilities::new()
            .compaction(CompactionCapabilities::new())
            .notices(NoticeCapabilities::new()),
    )
}

/// Whether the adapter advertised the `_session/steering` extension in its
/// top-level initialize `_meta.steering.supported` flag.
#[must_use]
pub fn initialize_supports_steering(response: &InitializeResponse) -> bool {
    response
        .meta
        .as_ref()
        .and_then(|meta| meta.get("steering"))
        .and_then(|steering| steering.get("supported"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// Parsed `_session/steering` outcomes defined by the extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteeringResponse {
    Injected,
    PromptRequired,
    StartedNewTurn,
    Failed(String),
    Unknown(String),
}

/// Decodes a `_session/steering` response without silently accepting a new
/// outcome the client cannot reconcile with its host-owned prompt lifecycle.
#[must_use]
pub fn decode_steering_response(result: Result<serde_json::Value, RpcError>) -> SteeringResponse {
    let value = match result {
        Ok(value) => value,
        Err(error) => return SteeringResponse::Unknown(error.to_string()),
    };
    match value.get("outcome").and_then(serde_json::Value::as_str) {
        Some("injected") => SteeringResponse::Injected,
        Some("promptRequired") => SteeringResponse::PromptRequired,
        Some("startedNewTurn") => SteeringResponse::StartedNewTurn,
        Some("failed") => {
            let detail = value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.get("reason").and_then(serde_json::Value::as_str))
                .unwrap_or("the adapter reported a failed steering request");
            SteeringResponse::Failed(detail.to_owned())
        }
        Some(other) => SteeringResponse::Unknown(format!("unknown steering outcome {other:?}")),
        None => SteeringResponse::Unknown("invalid _session/steering response".into()),
    }
}

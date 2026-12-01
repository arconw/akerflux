//! ACP v1 wire types and the client's advertised identity.
//!
//! The protocol types come from the maintained `agent-client-protocol-schema`
//! crate. Slint types never enter this boundary.
//!
//! Older adapters still advertise the pre-`configOptions` `models` field and
//! answer `session/set_model` or `current_model_update`. Those legacy shapes
//! are decoded here without changing the typed schema boundary.

use serde::Deserialize;

pub use agent_client_protocol_schema::ProtocolVersion;
pub use agent_client_protocol_schema::v1::*;

/// Raw ACP method used by adapters that predate `configOptions` model entries.
pub const LEGACY_SESSION_SET_MODEL_METHOD: &str = "session/set_model";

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
    ClientCapabilities::new()
        .session(ClientSessionCapabilities::new().compaction(CompactionCapabilities::new()))
}

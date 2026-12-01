//! ACP v1 wire types and the client's advertised identity.
//!
//! The protocol types come from the maintained `agent-client-protocol-schema`
//! crate. Slint types never enter this boundary.

pub use agent_client_protocol_schema::ProtocolVersion;
pub use agent_client_protocol_schema::v1::*;

/// Implementation details sent to adapters during `initialize`.
#[must_use]
pub fn client_info() -> Implementation {
    Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")).title("Akerflux")
}

/// Optional client capabilities that this client actually implements.
///
/// File system, terminal and elicitation capabilities stay off until a concrete
/// client-side implementation exists.
#[must_use]
pub fn client_capabilities() -> ClientCapabilities {
    ClientCapabilities::new()
}

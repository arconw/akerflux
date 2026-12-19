//! Scoped MCP stdio bridge and its profile policy.
//!
//! MCP policy controls tool and resource exposure only. The policy is stored
//! in `mcp.json`; host authorization and approval remain authoritative.

pub mod config;
pub mod connections;
mod server;

pub use config::{CONFIG_FILE, CONFIG_VERSION, McpConfig};
pub(crate) use server::configure_codex_launch;
pub use server::{acp_servers, serve};

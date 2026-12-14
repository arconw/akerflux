//! Scoped MCP stdio bridge and its profile policy.
//!
//! MCP policy controls tool and resource exposure only. The policy is stored
//! in `mcp.json`; host authorization and approval remain authoritative.

pub mod config;
mod server;

pub use config::{CONFIG_FILE, CONFIG_VERSION, McpConfig};
pub use server::{acp_servers, serve};

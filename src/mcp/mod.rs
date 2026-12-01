//! Scoped MCP stdio bridge and its profile policy.
//!
//! MCP exposure is independent from terminal grants. The policy is stored in
//! `mcp.json` inside the profile directory; owner-only operations are never
//! exposed even if listed there.

pub mod config;
mod server;

pub use config::{CONFIG_FILE, CONFIG_VERSION, McpConfig};
pub use server::{acp_servers, serve};

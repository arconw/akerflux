//! Opt-in live adapter handshakes. No prompts are sent.
//!
//! The checks are ignored by default, so a normal `cargo test` reports them as
//! ignored. Run one explicitly in an authorized environment:
//!
//! `AKERFLUX_LIVE_ACP=opencode cargo test --test acp_live opencode_initialize_handshake -- --ignored --nocapture`
//!
//! The launch configuration comes from the production `akerflux::agents`
//! helpers, so PATH discovery, adapter names and default arguments are
//! exercised exactly as the application uses them. Claude Code remains
//! fixture-only and is never launched here.

use akerflux::acp::{Connection, Launch, ProtocolVersion};
use akerflux::agents::{self, AgentId};
use std::path::PathBuf;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
const LIVE_ENV: &str = "AKERFLUX_LIVE_ACP";

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_initialize_handshake() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    let launch = agents::launch_for(AgentId::OpenCode)
        .unwrap_or_else(|error| panic!("production OpenCode launch is unavailable: {error}"));
    let connection =
        Connection::spawn(launch.current_dir(scratch("opencode"))).expect("spawn opencode acp");
    let response = connection.initialize(TIMEOUT).expect("opencode initialize");
    assert_eq!(response.protocol_version, ProtocolVersion::V1);
    report("OpenCode", &response);
    connection.shutdown().expect("shutdown");
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=codex (or all) and run with --ignored"]
fn codex_initialize_handshake() {
    assert!(
        live_enabled("codex"),
        "{LIVE_ENV} must list `codex` or `all` when this ignored check is run"
    );
    let connection =
        Connection::spawn(codex_launch().current_dir(scratch("codex"))).expect("spawn codex-acp");
    let response = connection.initialize(TIMEOUT).expect("codex initialize");
    assert_eq!(response.protocol_version, ProtocolVersion::V1);
    report("Codex", &response);
    connection.shutdown().expect("shutdown");
}

fn report(name: &str, response: &akerflux::acp::InitializeResponse) {
    let agent = response
        .agent_info
        .as_ref()
        .map(|info| info.name.as_str())
        .unwrap_or("unknown");
    let auth: Vec<&str> = response
        .auth_methods
        .iter()
        .map(|method| method.name())
        .collect();
    eprintln!(
        "{name}: adapter={agent}, protocol=v{}, capabilities={:?}, authMethods={auth:?}",
        response.protocol_version.as_u16(),
        response.agent_capabilities
    );
}

fn live_enabled(name: &str) -> bool {
    let Ok(value) = std::env::var(LIVE_ENV) else {
        return false;
    };
    value
        .split(|character: char| character == ',' || character.is_whitespace())
        .any(|item| item.eq_ignore_ascii_case(name) || item.eq_ignore_ascii_case("all"))
}

fn codex_launch() -> Launch {
    if let Some(path) = std::env::var_os("AKERFLUX_LIVE_CODEX_ACP") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "AKERFLUX_LIVE_CODEX_ACP does not point to a file"
        );
        let args = agents::parse_args(AgentId::Codex.default_args())
            .expect("production Codex arguments are valid");
        return Launch::new(path).args(args);
    }
    agents::launch_for(AgentId::Codex).unwrap_or_else(|error| {
        panic!(
            "production Codex launch is unavailable: {error}; install codex-acp or set \
             AKERFLUX_LIVE_CODEX_ACP"
        )
    })
}

fn scratch(name: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp/akerflux-acp/01-acp-transport")
        .join(name);
    std::fs::create_dir_all(&directory).expect("create scratch directory");
    directory
}

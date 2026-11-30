//! ACP agent server configs and their detection on this machine.

use crate::AgentConfig;
use std::path::{Path, PathBuf};

/// Known agents: (name, CLI binary, ACP command, ACP args).
const BUILTIN: [(&str, &str, &str, &str); 3] = [
    ("Claude Code", "claude", "claude-code-acp", ""),
    ("Codex", "codex", "codex-acp", ""),
    ("OpenCode", "opencode", "opencode", "acp"),
];

pub fn defaults() -> Vec<AgentConfig> {
    BUILTIN
        .iter()
        .map(|(name, cli, command, args)| {
            let mut a = AgentConfig {
                name: (*name).into(),
                cli: (*cli).into(),
                command: (*command).into(),
                args: (*args).into(),
                ..Default::default()
            };
            detect(&mut a);
            a.enabled = !a.cli_path.is_empty();
            a
        })
        .collect()
}

/// Resolves the CLI and ACP command paths and derives the status.
pub fn detect(a: &mut AgentConfig) {
    a.cli_path = resolve(&a.cli).unwrap_or_default().into();
    a.command_path = resolve(&a.command).unwrap_or_default().into();
    a.status = if !a.command_path.is_empty() {
        "ready"
    } else if !a.cli_path.is_empty() {
        "no-adapter"
    } else {
        "missing"
    }
    .into();
}

/// Stand-in for an ACP `initialize` handshake.
pub fn test(a: &mut AgentConfig) {
    detect(a);
    a.status = if a.command_path.is_empty() { "failed" } else { "connected" }.into();
}

/// Finds `cmd` like a shell would: absolute/relative path or a PATH lookup.
fn resolve(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let found = if cmd.contains(std::path::MAIN_SEPARATOR) {
        Some(PathBuf::from(cmd)).filter(|p| is_executable(p))
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths).find_map(|dir| {
                executable_names(cmd).map(|n| dir.join(n)).find(|p| is_executable(p))
            })
        })
    };
    found.map(|p| p.display().to_string())
}

fn executable_names(cmd: &str) -> impl Iterator<Item = String> + '_ {
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    exts.iter().map(move |e| format!("{cmd}{e}"))
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

//! Managed ACP connection installation: pinned catalog, verified downloads,
//! staged installation and persisted selection.

pub mod archive;
pub mod catalog;
pub mod download;
pub mod install;
pub mod releases;
pub mod state;

pub use catalog::{ArchiveFormat, Artifact, CatalogEntry, Target};
pub use install::{InstallError, Phase, Plan, PlanArtifact};
pub use state::{ManagedInstall, ManagedSettings};

use crate::agents::AgentId;
use crate::agents::{AgentCheck, CheckError};
use serde::Serialize;
use std::path::Path;

/// The separate outcomes of one managed operation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ManagedCheckStatus {
    /// `available`, `sign_in_required` or `failed`.
    pub outcome: String,
    pub detail: String,
    pub protocol_version: Option<u16>,
    pub agent_info: Option<String>,
    pub auth_methods: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ManagedStatus {
    pub agent: String,
    /// `idle`, `downloading`, `verifying`, `installing`, `checking`,
    /// `installed`, `sign_in_required`, `failed` or `cancelled`.
    pub state: String,
    pub progress: i32,
    pub detail: String,
    pub version: Option<String>,
    pub installed: bool,
    pub selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<ManagedCheckStatus>,
}

impl ManagedStatus {
    #[must_use]
    pub fn idle(agent: AgentId) -> Self {
        Self {
            agent: agent.as_str().into_owned(),
            state: "idle".into(),
            progress: 0,
            ..Default::default()
        }
    }
}

#[must_use]
pub fn check_status(agent: AgentId, result: Result<AgentCheck, CheckError>) -> ManagedCheckStatus {
    check_status_with_login(result, agent.login_hint())
}

/// Builds the official sign-in step with app-owned absolute paths, because a
/// managed installation is deliberately not placed on PATH.
#[must_use]
pub fn login_hint(agent: AgentId, install: &ManagedInstall) -> String {
    if install.dir.trim().is_empty() || install.command.trim().is_empty() {
        return agent.login_hint().to_owned();
    }
    login_hint_from_paths(agent, Path::new(&install.dir), &install.command)
}

/// Builds the same absolute-path sign-in hint from a selected launch command.
/// Returns `None` when the command is not an absolute managed path.
#[must_use]
pub fn login_hint_for_command(agent: AgentId, command: &str) -> Option<String> {
    let agent = agent.builtin_template()?;
    let path = Path::new(command);
    if !path.is_absolute() {
        return None;
    }
    let root = match agent {
        AgentId::Codex => {
            let runtime = path
                .ancestors()
                .find(|candidate| candidate.file_name().is_some_and(|name| name == "runtime"))?;
            runtime.parent()?
        }
        AgentId::OpenCode | AgentId::ClaudeCode => path.parent()?,
        AgentId::Connector { .. } => return None,
    };
    Some(login_hint_from_paths(agent, root, command))
}

fn login_hint_from_paths(agent: AgentId, root: &Path, command: &str) -> String {
    let node = shell_words::quote(command);
    match agent {
        AgentId::Codex => {
            let cli = root.join("node_modules/@openai/codex/bin/codex.js");
            let cli_path = cli.display().to_string();
            let cli = shell_words::quote(&cli_path);
            format!("Run `{node} {cli} login`, then test the agent again.")
        }
        AgentId::OpenCode => {
            let command = shell_words::quote(command);
            format!("Run `{command} auth login`, then test the agent again.")
        }
        AgentId::ClaudeCode => {
            let cli = claude_cli(root).display().to_string();
            let cli = shell_words::quote(&cli);
            format!("Run `{cli}` and sign in, then test the agent again.")
        }
        AgentId::Connector { .. } => agent.login_hint().to_owned(),
    }
}

/// The archive pairs the ACP adapter with the standalone `claude` CLI, which is
/// the official interactive sign-in entry point.
fn claude_cli(root: &Path) -> std::path::PathBuf {
    if cfg!(windows) {
        root.join("claude.exe")
    } else {
        root.join("claude")
    }
}

#[must_use]
pub fn check_status_with_login(
    result: Result<AgentCheck, CheckError>,
    login_hint: &str,
) -> ManagedCheckStatus {
    match result {
        Ok(check) => {
            let methods = check
                .auth_methods
                .iter()
                .map(|method| crate::acp::AuthMethod::name(method).to_owned())
                .collect::<Vec<_>>();
            let agent_info = check.agent_info.as_ref().map(|info| info.name.clone());
            let detail = if methods.is_empty() {
                format!(
                    "Initialize succeeded with protocol v{}.",
                    check.protocol_version
                )
            } else {
                format!(
                    "Initialize succeeded with protocol v{}. Sign-in methods: {}.",
                    check.protocol_version,
                    methods.join(", ")
                )
            };
            ManagedCheckStatus {
                outcome: "available".into(),
                detail,
                protocol_version: Some(check.protocol_version),
                agent_info,
                auth_methods: methods,
            }
        }
        Err(error) => {
            let message = error.to_string();
            let lower = message.to_ascii_lowercase();
            let sign_in = ["auth", "login", "sign in", "sign-in", "unauthorized"]
                .iter()
                .any(|needle| lower.contains(needle));
            ManagedCheckStatus {
                outcome: if sign_in {
                    "sign_in_required".into()
                } else {
                    "failed".into()
                },
                detail: if sign_in {
                    format!("{message} {login_hint}")
                } else {
                    message
                },
                protocol_version: None,
                agent_info: None,
                auth_methods: Vec::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_failures_are_reported_separately_from_protocol_failures() {
        let status = check_status(
            AgentId::Codex,
            Err(CheckError::Acp(crate::acp::Error::Protocol {
                message: "-32000 requires authentication".into(),
            })),
        );
        assert_eq!(status.outcome, "sign_in_required");
        assert!(status.detail.contains("codex login"), "{}", status.detail);

        let status = check_status(
            AgentId::OpenCode,
            Err(CheckError::Acp(crate::acp::Error::Protocol {
                message: "unexpected EOF".into(),
            })),
        );
        assert_eq!(status.outcome, "failed");
    }

    #[test]
    fn managed_sign_in_hints_use_app_owned_absolute_paths() {
        let install = |agent: &str, root: &str, command: &str| ManagedInstall {
            agent: agent.into(),
            version: "1".into(),
            dir: root.into(),
            command: command.into(),
            args: String::new(),
            env: String::new(),
            artifacts: Vec::new(),
            installed_at: 1,
        };
        let codex = install(
            "codex",
            "/profile/managed/agents/codex/2.12.1",
            "/profile/managed/agents/codex/2.12.1/runtime/bin/node",
        );
        let hint = login_hint(AgentId::Codex, &codex);
        assert!(hint.contains("/profile/managed/agents/codex/2.12.1/runtime/bin/node"));
        assert!(
            hint.contains(
                "/profile/managed/agents/codex/2.12.1/node_modules/@openai/codex/bin/codex.js login"
            ),
            "{hint}"
        );
        let status = check_status_with_login(
            Err(CheckError::Acp(crate::acp::Error::Protocol {
                message: "login required".into(),
            })),
            &hint,
        );
        assert_eq!(status.outcome, "sign_in_required");
        assert!(
            status
                .detail
                .contains("/profile/managed/agents/codex/2.12.1/runtime/bin/node")
        );

        let opencode = install(
            "opencode",
            "/profile/managed/agents/opencode/1.19.6",
            "/profile/managed/agents/opencode/1.19.6/opencode",
        );
        let hint = login_hint(AgentId::OpenCode, &opencode);
        assert!(hint.contains("/profile/managed/agents/opencode/1.19.6/opencode auth login"));

        let claude = install(
            "claude-code",
            "/profile/managed/agents/claude-code/0.113.0",
            "/profile/managed/agents/claude-code/0.113.0/claude-agent-acp",
        );
        let hint = login_hint(AgentId::ClaudeCode, &claude);
        assert!(hint.contains("/profile/managed/agents/claude-code/0.113.0/claude`"));
        assert!(!hint.contains("claude-agent-acp"), "{hint}");

        let hint = login_hint_for_command(
            AgentId::ClaudeCode,
            "/profile/managed/agents/claude-code/0.113.0/claude-agent-acp",
        )
        .expect("managed Claude command");
        assert!(hint.contains("/profile/managed/agents/claude-code/0.113.0/claude`"));
        assert!(!hint.contains("claude-agent-acp"), "{hint}");

        let hint = login_hint_for_command(
            AgentId::Codex,
            "/profile/managed/agents/codex/2.12.1/runtime/bin/node",
        )
        .expect("managed Codex command");
        assert!(
            hint.contains(
                "/profile/managed/agents/codex/2.12.1/node_modules/@openai/codex/bin/codex.js login"
            ),
            "{hint}"
        );
        assert!(login_hint_for_command(AgentId::Codex, "codex-acp").is_none());
        assert!(
            login_hint_for_command(
                AgentId::OpenCode,
                "/profile/managed/agents/opencode/1.19.6/opencode"
            )
            .is_some_and(|hint| hint.contains("auth login"))
        );
    }
}

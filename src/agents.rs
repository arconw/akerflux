//! Stable agent identities, launch configuration and PATH discovery.
//!
//! This module is part of the headless library so tests and later tasks can
//! exercise the same launch path as the application. Slint view conversion
//! stays in the binary.

use crate::acp::{self, Launch};
use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Stable connector identity. Built-in IDs also identify their templates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AgentId {
    ClaudeCode,
    Codex,
    OpenCode,
    Connector {
        template: ConnectorTemplate,
        id: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConnectorTemplate {
    ClaudeCode,
    Codex,
    OpenCode,
    Custom,
}

impl ConnectorTemplate {
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub const fn builtin(self) -> Option<AgentId> {
        match self {
            Self::ClaudeCode => Some(AgentId::ClaudeCode),
            Self::Codex => Some(AgentId::Codex),
            Self::OpenCode => Some(AgentId::OpenCode),
            Self::Custom => None,
        }
    }

    pub const fn key(self) -> &'static str {
        match self.builtin() {
            Some(agent) => agent.template_key(),
            None => "custom",
        }
    }
}

impl AgentId {
    #[must_use]
    pub fn as_str(self) -> Cow<'static, str> {
        match self {
            Self::Connector { template, id } => Cow::Owned(format!("{}:{id:016x}", template.key())),
            builtin => Cow::Borrowed(builtin.template_key()),
        }
    }

    pub const fn template_key(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Connector { template, .. } => template.key(),
        }
    }

    pub const fn is_profile(self) -> bool {
        matches!(self, Self::Connector { .. })
    }

    pub const fn builtin_template(self) -> Option<Self> {
        match self {
            Self::Connector { template, .. } => template.builtin(),
            builtin => Some(builtin),
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Connector { template, .. } => match template.builtin() {
                Some(agent) => agent.display_name(),
                None => "Custom ACP",
            },
        }
    }

    /// The underlying agent CLI used for PATH detection.
    #[must_use]
    pub const fn cli(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Connector { template, .. } => match template.builtin() {
                Some(agent) => agent.cli(),
                None => "",
            },
        }
    }

    /// Current official ACP adapter executable name.
    #[must_use]
    pub const fn adapter(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-agent-acp",
            Self::Codex => "codex-acp",
            Self::OpenCode => "opencode",
            Self::Connector { template, .. } => match template.builtin() {
                Some(agent) => agent.adapter(),
                None => "",
            },
        }
    }

    /// Default adapter arguments.
    #[must_use]
    pub const fn default_args(self) -> &'static str {
        match self {
            Self::OpenCode => "acp",
            Self::ClaudeCode | Self::Codex => "",
            Self::Connector { template, .. } => match template.builtin() {
                Some(agent) => agent.default_args(),
                None => "",
            },
        }
    }

    /// A concrete next step for an adapter that reported an authentication
    /// error.
    #[must_use]
    pub const fn login_hint(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Run `claude` and sign in, then test the agent again.",
            Self::Codex => "Run `codex login`, then test the agent again.",
            Self::OpenCode => "Run `opencode auth login`, then test the agent again.",
            Self::Connector { .. } => {
                "Sign in using this connector's environment, then test it again."
            }
        }
    }

    /// Resolves the stable ID used by the store, IPC and CLI.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if let Some((key, id)) = value.split_once(':') {
            if id.len() != 16
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                return None;
            }
            return Some(Self::Connector {
                template: ConnectorTemplate::from_key(key)?,
                id: u64::from_str_radix(id, 16).ok()?,
            });
        }
        ConnectorTemplate::from_key(value)?.builtin()
    }
}

impl serde::Serialize for AgentId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for AgentId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid ACP connector ID"))
    }
}

/// A built-in provider definition.
#[derive(Clone, Copy, Debug)]
pub struct AgentSpec {
    pub id: AgentId,
    pub cli: &'static str,
    pub command: &'static str,
    pub args: &'static str,
}

pub const SPECS: [AgentSpec; 3] = [
    AgentSpec {
        id: AgentId::ClaudeCode,
        cli: AgentId::ClaudeCode.cli(),
        command: AgentId::ClaudeCode.adapter(),
        args: AgentId::ClaudeCode.default_args(),
    },
    AgentSpec {
        id: AgentId::Codex,
        cli: AgentId::Codex.cli(),
        command: AgentId::Codex.adapter(),
        args: AgentId::Codex.default_args(),
    },
    AgentSpec {
        id: AgentId::OpenCode,
        cli: AgentId::OpenCode.cli(),
        command: AgentId::OpenCode.adapter(),
        args: AgentId::OpenCode.default_args(),
    },
];

/// Failure to turn UI fields into a launch configuration. Messages never
/// include environment values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    MissingCommand,
    Disabled,
    MissingConnector,
    CommandNotFound { command: String },
    InvalidArguments { message: String },
    InvalidEnvironment { message: String },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => f.write_str("no ACP command is configured"),
            Self::Disabled => f.write_str("agent is disabled in Settings"),
            Self::MissingConnector => f.write_str("ACP connector is no longer configured"),
            Self::CommandNotFound { command } => write!(f, "ACP command not found: {command}"),
            Self::InvalidArguments { message } => write!(f, "invalid arguments: {message}"),
            Self::InvalidEnvironment { message } => {
                write!(f, "invalid environment assignment: {message}")
            }
        }
    }
}

impl std::error::Error for LaunchError {}

impl From<LaunchError> for CheckError {
    fn from(error: LaunchError) -> Self {
        Self::Launch(error)
    }
}

/// Failure while probing an adapter with `initialize`.
#[derive(Debug)]
pub enum CheckError {
    Launch(LaunchError),
    Acp(acp::Error),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Launch(error) => error.fmt(f),
            Self::Acp(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CheckError {}

/// Result of an initialize handshake, including advertised auth information.
#[derive(Debug, Clone)]
pub struct AgentCheck {
    pub protocol_version: u16,
    pub agent_info: Option<acp::Implementation>,
    pub capabilities: acp::AgentCapabilities,
    pub auth_methods: Vec<acp::AuthMethod>,
}

/// Builds a launch configuration from the UI's editable agent fields.
pub fn launch_from_fields(command: &str, args: &str, env: &str) -> Result<Launch, LaunchError> {
    let command = command.trim();
    if command.is_empty() {
        return Err(LaunchError::MissingCommand);
    }
    let command = resolve(command).ok_or_else(|| LaunchError::CommandNotFound {
        command: command.to_owned(),
    })?;
    Ok(Launch::new(command)
        .args(parse_args(args)?)
        .envs(parse_env(env)?))
}

/// Builds the production launch configuration for a stable agent identity.
pub fn launch_for(agent: AgentId) -> Result<Launch, LaunchError> {
    if agent.is_profile() {
        return Err(LaunchError::MissingConnector);
    }
    launch_from_fields(agent.adapter(), agent.default_args(), "")
}

/// Runs a bounded initialize handshake from plain field values. Safe to call
/// from a worker thread.
pub fn check_fields(
    command: &str,
    args: &str,
    env: &str,
    timeout: Duration,
) -> Result<AgentCheck, CheckError> {
    check_launch(launch_from_fields(command, args, env)?, timeout)
}

/// Runs the same bounded initialize handshake against an already prepared
/// launch, including non-persisted environment overrides.
pub fn check_launch(launch: Launch, timeout: Duration) -> Result<AgentCheck, CheckError> {
    probe(launch, timeout)
}

fn probe(launch: Launch, timeout: Duration) -> Result<AgentCheck, CheckError> {
    let connection = acp::Connection::spawn(launch).map_err(CheckError::Acp)?;
    let result = (|| {
        let response = connection.initialize(timeout)?;
        Ok(AgentCheck {
            protocol_version: response.protocol_version.as_u16(),
            agent_info: response.agent_info.clone(),
            capabilities: response.agent_capabilities.clone(),
            auth_methods: response.auth_methods.clone(),
        })
    })();
    let _ = connection.shutdown();
    result.map_err(CheckError::Acp)
}

/// Parses the adapter argument field with shell-like quoting but no shell
/// expansion, command substitution or globbing.
pub fn parse_args(text: &str) -> Result<Vec<OsString>, LaunchError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    shell_words::split(text)
        .map(|args| args.into_iter().map(OsString::from).collect())
        .map_err(|error| LaunchError::InvalidArguments {
            message: error.to_string(),
        })
}

/// Parses whitespace/quote-separated `KEY=value` pairs without a shell.
pub fn parse_env(text: &str) -> Result<Vec<(OsString, OsString)>, LaunchError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let tokens = shell_words::split(text).map_err(|error| LaunchError::InvalidEnvironment {
        message: error.to_string(),
    })?;
    let mut parsed = Vec::with_capacity(tokens.len());
    for token in tokens {
        let Some((key, value)) = token.split_once('=') else {
            return Err(LaunchError::InvalidEnvironment {
                message: "expected KEY=value".into(),
            });
        };
        if !valid_env_name(key) {
            return Err(LaunchError::InvalidEnvironment {
                message: "invalid variable name".into(),
            });
        }
        parsed.push((OsString::from(key), OsString::from(value)));
    }
    Ok(parsed)
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Finds `cmd` like a shell would: absolute/relative path or a PATH lookup.
#[must_use]
pub fn resolve(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    if command.contains(std::path::MAIN_SEPARATOR) {
        return Some(PathBuf::from(command)).filter(|path| is_executable(path));
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            executable_names(command)
                .map(|name| dir.join(name))
                .find(|path| is_executable(path))
        })
    })
}

fn executable_names(command: &str) -> impl Iterator<Item = String> + '_ {
    let extensions: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    extensions
        .iter()
        .map(move |extension| format!("{command}{extension}"))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ids_and_official_adapter_names() {
        let ids: Vec<_> = SPECS.iter().map(|spec| spec.id.template_key()).collect();
        assert_eq!(ids, ["claude-code", "codex", "opencode"]);
        assert_eq!(AgentId::ClaudeCode.adapter(), "claude-agent-acp");
        assert_eq!(AgentId::Codex.adapter(), "codex-acp");
        assert_eq!(AgentId::OpenCode.adapter(), "opencode");
        assert_eq!(AgentId::OpenCode.default_args(), "acp");
    }

    #[test]
    fn serialized_agent_ids_match_their_stable_ids() {
        for id in [AgentId::ClaudeCode, AgentId::Codex, AgentId::OpenCode] {
            let text = serde_json::to_string(&id).expect("serialize agent id");
            assert_eq!(text, format!("\"{}\"", id.as_str()));
            let parsed: AgentId = serde_json::from_str(&text).expect("deserialize agent id");
            assert_eq!(parsed, id);
        }
    }

    #[test]
    fn arguments_honor_quotes_without_shell_expansion() {
        let parsed = parse_args(r#"--flag "two words" '$HOME' plain"#).unwrap();
        let parsed: Vec<String> = parsed
            .into_iter()
            .map(|arg| arg.to_string_lossy().into())
            .collect();
        assert_eq!(parsed, ["--flag", "two words", "$HOME", "plain"]);
    }

    #[test]
    fn environment_parses_quotes_and_equals() {
        let parsed = parse_env(r#"FOO=bar BAZ="two words" EQUALS=a=b EMPTY="#).unwrap();
        let parsed: Vec<(String, String)> = parsed
            .into_iter()
            .map(|(key, value)| (key.to_string_lossy().into(), value.to_string_lossy().into()))
            .collect();
        assert_eq!(
            parsed,
            [
                ("FOO".to_owned(), "bar".to_owned()),
                ("BAZ".to_owned(), "two words".to_owned()),
                ("EQUALS".to_owned(), "a=b".to_owned()),
                ("EMPTY".to_owned(), String::new()),
            ]
        );
        assert!(parse_env("1BAD=value").is_err());
        assert!(parse_env("MISSING").is_err());
    }

    #[test]
    fn launch_keeps_command_arguments_and_environment_separate() {
        let launch = launch_from_fields("sh", r#"-c "exit 0""#, r#"FOO="a b""#).unwrap();
        assert!(launch.command.ends_with("sh"));
        assert_eq!(
            launch.args,
            [OsString::from("-c"), OsString::from("exit 0")]
        );
        assert_eq!(launch.env, [(OsString::from("FOO"), OsString::from("a b"))]);
    }

    #[cfg(unix)]
    #[test]
    fn path_resolution_finds_existing_binary() {
        let resolved = resolve("sh").expect("sh should be on PATH on Unix");
        assert!(resolved.is_absolute());
        assert!(resolved.exists());
    }

    #[test]
    fn missing_command_is_reported_without_invoking_a_shell() {
        let error = launch_from_fields("", "", "").unwrap_err();
        assert_eq!(error, LaunchError::MissingCommand);
    }
}

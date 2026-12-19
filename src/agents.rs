//! Stable agent identities, launch configuration and PATH discovery.
//!
//! This module is part of the headless library so tests and later tasks can
//! exercise the same launch path as the application. Slint view conversion
//! stays in the binary.

use crate::acp::{self, Launch};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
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

    /// OpenCode stays on ordinary queue delivery even if a version advertises
    /// the steering extension: 1.x lacks it and 2.x has reported false
    /// `injected` acknowledgements.
    #[must_use]
    pub const fn allows_steering_extension(self) -> bool {
        !matches!(self.builtin_template(), Some(Self::OpenCode))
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

/// User-level and system directories checked after PATH for agent CLIs.
const FALLBACK_DIRS: &[&str] = &[
    "~/.local/bin",
    "~/.opencode/bin",
    "~/.bun/bin",
    "~/.npm-global/bin",
    "~/.claude/local",
    "~/.cargo/bin",
    "~/bin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
];

/// Finds `cmd` like a shell would: absolute/relative path or a PATH lookup.
/// A bare command also checks well-known user and system directories, which
/// desktop launches often omit from PATH.
#[must_use]
pub fn resolve(command: &str) -> Option<PathBuf> {
    let home = home_dir();
    resolve_with(
        command,
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
        FALLBACK_DIRS,
    )
}

fn resolve_with(
    command: &str,
    path: Option<&OsStr>,
    home: Option<&Path>,
    fallback: &[&str],
) -> Option<PathBuf> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    if command.contains(std::path::MAIN_SEPARATOR) {
        return Some(PathBuf::from(command)).filter(|path| is_executable(path));
    }
    let dirs = path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .chain(fallback_dirs(home, fallback));
    find_in_dirs(command, dirs)
}

fn find_in_dirs(command: &str, dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    dirs.into_iter().find_map(|dir| {
        executable_names(command)
            .map(|name| dir.join(name))
            .find(|path| is_executable(path))
    })
}

/// Finds every executable with this name on PATH, in the well-known
/// directories and in `extra`, deduplicated by canonicalized path.
#[must_use]
pub fn candidates(command: &str) -> Vec<PathBuf> {
    candidates_with(command, &[])
}

/// Like [`candidates`], with additional app-owned directories appended after
/// the well-known ones.
#[must_use]
pub fn candidates_with(command: &str, extra: &[PathBuf]) -> Vec<PathBuf> {
    let home = home_dir();
    candidates_in(
        command,
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
        FALLBACK_DIRS,
        extra,
    )
}

fn candidates_in(
    command: &str,
    path: Option<&OsStr>,
    home: Option<&Path>,
    fallback: &[&str],
    extra: &[PathBuf],
) -> Vec<PathBuf> {
    let command = command.trim();
    if command.is_empty() || command.contains(std::path::MAIN_SEPARATOR) {
        return Vec::new();
    }
    let dirs = path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .chain(fallback_dirs(home, fallback))
        .chain(extra.iter().cloned());
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for dir in dirs {
        let Some(candidate) = executable_names(command)
            .map(|name| dir.join(name))
            .find(|path| is_executable(path))
        else {
            continue;
        };
        let canonical = std::fs::canonicalize(&candidate).ok();
        let key = canonical.clone().unwrap_or_else(|| candidate.clone());
        if !seen.insert(key) {
            continue;
        }
        candidates.push(if dir.is_absolute() {
            candidate
        } else {
            canonical.unwrap_or(candidate)
        });
    }
    candidates
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

fn fallback_dirs<'a>(
    home: Option<&'a Path>,
    dirs: &'a [&'a str],
) -> impl Iterator<Item = PathBuf> + 'a {
    dirs.iter().filter_map(move |dir| expand_home(dir, home))
}

fn expand_home(dir: &str, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = dir.strip_prefix("~/") {
        return home.map(|home| home.join(rest));
    }
    if dir == "~" {
        return home.map(Path::to_path_buf);
    }
    Some(PathBuf::from(dir))
}

/// Runs `<path> --version` with a hard timeout and returns its first non-empty
/// line. Used by Settings to label discovered adapters without blocking the UI.
#[must_use]
pub fn version(path: &Path, timeout: Duration) -> Option<String> {
    let output = output_with_timeout(path, &["--version"], timeout)?;
    String::from_utf8_lossy(&output)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(120).collect())
}

fn output_with_timeout(path: &Path, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    let mut child = std::process::Command::new(path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut bytes = Vec::new();
        let _ = stdout.take(64 * 1024).read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    rx.recv_timeout(remaining).ok()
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

    #[cfg(unix)]
    #[test]
    fn fallback_directories_expand_home_and_follow_path() {
        let directory = scratch("fallback");
        let home = directory.path().join("home");
        let path_dir = directory.path().join("path");
        let local_bin = home.join(".local/bin");
        let opencode_bin = home.join(".opencode/bin");
        for dir in [&path_dir, &local_bin, &opencode_bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        write_executable(&opencode_bin.join("fake-agent"));
        let fallback = ["~/.local/bin", "~/.opencode/bin"];
        let resolved = resolve_with("fake-agent", Some(OsStr::new("")), Some(&home), &fallback)
            .expect("fallback directory resolves a bare command");
        assert_eq!(resolved, opencode_bin.join("fake-agent"));

        write_executable(&path_dir.join("fake-agent"));
        let resolved = resolve_with(
            "fake-agent",
            Some(path_dir.as_os_str()),
            Some(&home),
            &fallback,
        )
        .expect("PATH keeps priority");
        assert_eq!(resolved, path_dir.join("fake-agent"));
    }

    #[cfg(unix)]
    #[test]
    fn fallback_directories_skip_tilde_entries_without_home() {
        let directory = scratch("no-home");
        let bin = directory.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_executable(&bin.join("fake-agent"));
        let absolute = bin.display().to_string();
        let fallback = ["~/bin", absolute.as_str()];
        let resolved = resolve_with("fake-agent", Some(OsStr::new("")), None, &fallback)
            .expect("absolute fallback entries do not need HOME");
        assert_eq!(resolved, bin.join("fake-agent"));
    }

    #[cfg(unix)]
    #[test]
    fn path_commands_bypass_fallback_directories() {
        let directory = scratch("separator");
        let bin = directory.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_executable(&bin.join("fake-agent"));
        let absolute = bin.display().to_string();
        assert!(
            resolve_with(
                "missing/fake-agent",
                Some(OsStr::new("")),
                None,
                &[absolute.as_str()],
            )
            .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn candidates_keep_path_order_and_dedupe_symlinks() {
        let directory = scratch("candidates");
        let home = directory.path().join("home");
        let path_dir = directory.path().join("path");
        let local_bin = home.join(".local/bin");
        let opencode_bin = home.join(".opencode/bin");
        let managed = directory.path().join("managed");
        for dir in [&path_dir, &local_bin, &opencode_bin, &managed] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let first = directory.path().join("first");
        write_executable(&first);
        write_executable(&opencode_bin.join("fake-agent"));
        write_executable(&managed.join("fake-agent"));
        std::os::unix::fs::symlink(&first, path_dir.join("fake-agent")).unwrap();
        std::os::unix::fs::symlink(&first, local_bin.join("fake-agent")).unwrap();
        let fallback = ["~/.local/bin", "~/.opencode/bin"];
        let found = candidates_in(
            "fake-agent",
            Some(path_dir.as_os_str()),
            Some(&home),
            &fallback,
            std::slice::from_ref(&managed),
        );
        assert_eq!(
            found,
            [
                path_dir.join("fake-agent"),
                opencode_bin.join("fake-agent"),
                managed.join("fake-agent"),
            ]
        );
    }

    #[test]
    fn missing_command_is_reported_without_invoking_a_shell() {
        let error = launch_from_fields("", "", "").unwrap_err();
        assert_eq!(error, LaunchError::MissingCommand);
    }

    #[cfg(unix)]
    fn scratch(name: &str) -> tempfile::TempDir {
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(".tmp/agent-discovery/{name}"));
        std::fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new()
            .prefix("test-")
            .tempdir_in(root)
            .unwrap()
    }

    #[cfg(unix)]
    fn write_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).unwrap();
    }
}

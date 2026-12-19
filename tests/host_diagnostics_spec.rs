//! Independent integration tests for issue #20 host connection diagnostics.
//!
//! Oracle: `.agents/waves/issue-20/spec.md`, `.agents/waves/issue-20/tester-brief.md`
//! and the approved diagnostic design
//! `design/src/pages/issues/issue-20-host-diagnostics.html`.
//!
//! Every profile lives under `.tmp/akerflux-acp/20`. The tests use synthetic
//! credentials only and exercise the public CLI against isolated hosts and
//! socket fixtures. Raw connect errno mapping is covered by the private client
//! unit tests.
//!
//! Run:
//!   cargo test --test host_diagnostics_spec -- --test-threads=1
//! Single scenario:
//!   cargo test --test host_diagnostics_spec <test_name> -- --test-threads=1

#![cfg(unix)]
#![allow(clippy::too_many_lines)]

use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch() -> TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/20");
    fs::create_dir_all(&root).expect("create host diagnostics test root");
    tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(root)
        .expect("create scratch")
}

fn sanitize(command: &mut Command) -> &mut Command {
    command
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE")
        .env("AKERFLUX_NO_SHELL_ENV", "1")
}

fn cli_command(profile: &Path) -> Command {
    let mut command = Command::new(BIN);
    command.arg("--json").arg("--profile").arg(profile);
    sanitize(&mut command);
    command
}

fn bare_command(args: &[&str]) -> Command {
    let mut command = Command::new(BIN);
    command.args(args);
    sanitize(&mut command);
    command
}

fn output_of(mut command: Command, context: &str) -> Output {
    command
        .output()
        .unwrap_or_else(|error| panic!("{context}: {error}"))
}

fn output_of_bounded(mut command: Command, context: &str, timeout: Duration) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{context}: spawn: {error}"));
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let output = child
                        .wait_with_output()
                        .unwrap_or_else(|error| panic!("{context}: reap timed-out child: {error}"));
                    panic!(
                        "{context}: command did not exit within {timeout:?}; killed child; stdout: {}; stderr: {}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{context}: wait failed: {error}");
            }
        }
    }
    child
        .wait_with_output()
        .unwrap_or_else(|error| panic!("{context}: collect output: {error}"))
}

fn wait_child_bounded(child: &mut Child, context: &str, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{context}: child did not exit within {timeout:?}");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{context}: wait failed: {error}");
            }
        }
    }
}

fn parse_json(bytes: &[u8], context: &str) -> Value {
    let text = String::from_utf8_lossy(bytes);
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    serde_json::from_str(line)
        .unwrap_or_else(|error| panic!("{context}: expected JSON output, got {error}: {text:?}"))
}

fn owner_json(profile: &Path, args: &[&str]) -> Value {
    let mut command = cli_command(profile);
    command.arg("--owner").args(args);
    let output = output_of(command, "owner CLI");
    assert!(
        output.status.success(),
        "owner CLI {args:?} failed ({}): {}\nstdout: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    parse_json(&output.stdout, "owner CLI")
}

fn agent_command(profile: &Path, grant: &str, args: &[&str]) -> Command {
    let mut command = cli_command(profile);
    command
        .env("AKERFLUX_CALLER", "agent")
        .env("AKERFLUX_GRANT", grant)
        .args(args);
    command
}

fn cli_failure(command: Command, context: &str) -> (i32, Value, String) {
    cli_failure_from_output(output_of(command, context), context)
}

fn cli_failure_from_output(output: Output, context: &str) -> (i32, Value, String) {
    assert!(
        !output.status.success(),
        "{context}: command unexpectedly succeeded:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let json = parse_json(&output.stdout, context);
    assert!(
        json.get("error").is_some(),
        "{context}: failure JSON has no error object: {json}"
    );
    (
        output.status.code().unwrap_or(-1),
        json,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn endpoint(profile: &Path) -> String {
    format!("unix:{}", profile.join("host.sock").display())
}

fn error_code(json: &Value) -> &str {
    json["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("missing machine error code: {json}"))
}

fn error_message(json: &Value) -> &str {
    json["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("missing machine error message: {json}"))
}

fn assert_no_rpc_code(json: &Value, context: &str) {
    assert!(
        json["error"].get("rpc_code").is_none(),
        "{context}: a transport failure must not carry an RPC code: {json}"
    );
}

fn assert_no_host_reached_claim(text: &str, context: &str) {
    let lower = text.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(relative) = lower[offset..].find("host was reached") {
        let index = offset + relative;
        let start = lower[..index].rfind(['\n', '.', ';']).map_or(0, |i| i + 1);
        let end = lower[index..]
            .find(['\n', '.', ';'])
            .map_or(lower.len(), |i| index + i);
        let sentence = lower[start..end].trim();
        let allowed = sentence.contains("after the host was reached")
            || sentence.contains("when the host was reached")
            || sentence.contains("if the host was reached")
            || sentence.contains("not ")
            || sentence.contains("n't")
            || sentence.contains("never ")
            || sentence.contains("cannot ")
            || sentence.contains("without ")
            || sentence.contains("whether ");
        assert!(
            allowed,
            "{context}: must not claim permission_denied establishes that the host was reached: {sentence:?}"
        );
        offset = index + "host was reached".len();
    }
}

fn permission_denied_guidance(text: &str, radius: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut selected = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.to_ascii_lowercase().contains("permission_denied") {
            let start = index.saturating_sub(radius);
            let end = (index + radius + 1).min(lines.len());
            selected.extend_from_slice(&lines[start..end]);
        }
    }
    selected.join("\n").to_ascii_lowercase()
}

fn exit_three_guidance(text: &str, radius: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut selected = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.to_ascii_lowercase().contains("exit 3")
            || line.to_ascii_lowercase().contains("exit `3`")
        {
            let start = index.saturating_sub(radius);
            let end = (index + radius + 1).min(lines.len());
            selected.extend_from_slice(&lines[start..end]);
        }
    }
    selected.join("\n").to_ascii_lowercase()
}

fn guidance_around(text: &str, needle: &str, radius: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut selected = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.to_ascii_lowercase().contains(needle) {
            let start = index.saturating_sub(radius);
            let end = (index + radius + 1).min(lines.len());
            selected.extend_from_slice(&lines[start..end]);
        }
    }
    selected.join("\n").to_ascii_lowercase()
}

fn assert_exit_three_guidance(text: &str, radius: usize, context: &str) {
    let lower = text.to_ascii_lowercase();
    assert!(
        lower.contains("host startup or transport failure"),
        "{context}: must describe exit 3 as host startup or transport failure: {text}"
    );
    let guidance = exit_three_guidance(text, radius);
    assert!(
        !guidance.is_empty(),
        "{context}: guidance must describe exit 3: {text}"
    );
    assert!(
        guidance.contains("initial connection"),
        "{context}: must scope the socket code table to initial connection outcomes: {guidance:?}"
    );
    assert!(
        guidance.contains("event stream") || guidance.contains("event-stream"),
        "{context}: must cover established event-stream failures: {guidance:?}"
    );
    assert!(
        guidance.contains("interrupt")
            || guidance.contains("established")
            || guidance.contains("after subscription")
            || guidance.contains("stream-read")
            || guidance.contains("stream read"),
        "{context}: must explain that an established event stream can fail with exit 3: {guidance:?}"
    );
    let rpc_guidance = guidance_around(text, "rpc_code", radius);
    assert!(
        !rpc_guidance.is_empty(),
        "{context}: must explain that locally generated failures omit rpc_code: {text}"
    );
    assert!(
        rpc_guidance.contains("local") || rpc_guidance.contains("locally"),
        "{context}: rpc_code guidance must scope the statement to locally generated failures: {rpc_guidance:?}"
    );
    assert!(
        rpc_guidance.contains("connection") || rpc_guidance.contains("connect"),
        "{context}: rpc_code guidance must cover connection failures: {rpc_guidance:?}"
    );
    assert!(
        rpc_guidance.contains("stream"),
        "{context}: rpc_code guidance must cover stream-read failures: {rpc_guidance:?}"
    );
}

fn assert_permission_denied_guidance(text: &str, radius: usize, context: &str) {
    let guidance = permission_denied_guidance(text, radius);
    assert!(
        !guidance.is_empty(),
        "{context}: guidance must mention permission_denied: {text:?}"
    );
    assert!(
        guidance.contains("local")
            && (guidance.contains("guard")
                || guidance.contains("reject")
                || guidance.contains("before")),
        "{context}: must explain that permission_denied can arise from a local guard: {guidance:?}"
    );
    assert!(
        guidance.contains("credential")
            || guidance.contains("owner token")
            || guidance.contains("owner-token"),
        "{context}: must explain that permission_denied can arise from a credential failure: {guidance:?}"
    );
    assert!(
        guidance.contains("authorization")
            && (guidance.contains("host") || guidance.contains("remote")),
        "{context}: must explain that permission_denied can arise from a host authorization decision: {guidance:?}"
    );
    assert_no_host_reached_claim(text, context);
}

fn assert_no_lifecycle_or_owner_instructions(text: &str, context: &str) {
    let lower = text.to_ascii_lowercase();
    for forbidden in [
        "host start",
        "start it",
        "start akerflux",
        "start the host",
        "restart",
        "--owner",
        "owner mode",
        "owner authority",
        "owner credential",
    ] {
        assert!(
            !lower.contains(forbidden),
            "{context}: must not recommend host lifecycle or owner mode ({forbidden:?}): {text:?}"
        );
    }
}

fn assert_agent_unavailable_guidance(text: &str, context: &str) {
    let lower = text.to_ascii_lowercase();
    assert!(
        lower.contains("check"),
        "{context}: guidance should ask to check the selected profile and host: {text:?}"
    );
    assert!(
        lower.contains("profile"),
        "{context}: guidance should name the profile: {text:?}"
    );
    assert!(
        lower.contains("host"),
        "{context}: guidance should name the host: {text:?}"
    );
    assert!(
        lower.contains("operator") || lower.contains("ask"),
        "{context}: agent guidance should direct the operator: {text:?}"
    );
    assert_no_lifecycle_or_owner_instructions(text, context);
}

struct Host {
    child: Child,
    profile: PathBuf,
}

impl Host {
    fn start(profile: &Path) -> Self {
        let mut command = Command::new(BIN);
        sanitize(&mut command);
        let child = command
            .arg("--json")
            .arg("--profile")
            .arg(profile)
            .args(["host", "start"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start headless host");
        let mut host = Self {
            child,
            profile: profile.to_path_buf(),
        };
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let output = output_of(
                {
                    let mut command = cli_command(&host.profile);
                    command.arg("--owner").arg("version");
                    command
                },
                "host readiness probe",
            );
            if output.status.success() {
                return host;
            }
            if let Some(status) = host.child.try_wait().expect("host status") {
                panic!("host exited early with {status}");
            }
            assert!(Instant::now() < deadline, "timed out waiting for host");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn assert_running(&mut self) {
        assert!(
            self.child.try_wait().expect("host status").is_none(),
            "the host must keep running after a failed client connection"
        );
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let mut stop = cli_command(&self.profile);
            stop.arg("--owner").args(["host", "stop"]);
            let _ = stop.output();
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
    }
}

struct ModeGuard {
    path: PathBuf,
    original: u32,
}

impl ModeGuard {
    fn deny(path: &Path) -> Self {
        let original = fs::metadata(path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("deny socket mode");
        Self {
            path: path.to_path_buf(),
            original,
        }
    }
}

impl Drop for ModeGuard {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.original));
    }
}

struct RenameGuard {
    original: PathBuf,
    hidden: PathBuf,
}

impl RenameGuard {
    fn hide(path: &Path) -> Self {
        let hidden = path.with_extension("token.hidden");
        let _ = fs::remove_file(&hidden);
        fs::rename(path, &hidden).unwrap_or_else(|error| {
            panic!("hide {} as {}: {error}", path.display(), hidden.display())
        });
        Self {
            original: path.to_path_buf(),
            hidden,
        }
    }
}

impl Drop for RenameGuard {
    fn drop(&mut self) {
        if self.hidden.exists() {
            let _ = fs::rename(&self.hidden, &self.original);
        }
    }
}

fn stale_socket_fixture(profile: &Path) {
    fs::create_dir_all(profile).expect("create profile");
    let socket = profile.join("host.sock");
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).expect("bind stale listener");
    drop(listener);
    let metadata = fs::symlink_metadata(&socket).expect("stale socket metadata");
    assert!(
        metadata.file_type().is_socket(),
        "stale fixture must leave a socket inode"
    );
}

fn issue_token(profile: &Path, caller: &str, allow: &[&str]) -> String {
    let mut args = vec!["grant", "issue", "--caller", caller];
    for allowed in allow {
        args.push("--allow");
        args.push(allowed);
    }
    owner_json(profile, &args)["token"]
        .as_str()
        .expect("synthetic grant token")
        .to_owned()
}

#[test]
fn reachable_host_owner_agent_and_socket_access_denial() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let mut host = Host::start(&profile);
    let endpoint = endpoint(&profile);

    let status = owner_json(&profile, &["status"]);
    assert_eq!(status["endpoint"], endpoint);
    let owner_version = owner_json(&profile, &["version"]);
    assert_eq!(owner_version["caller"]["kind"], "owner");
    assert_eq!(owner_version["endpoint"], endpoint);
    let instance = owner_version["instance"].as_str().expect("instance");
    let pid = status["pid"].as_u64().expect("host pid");

    let token = issue_token(&profile, "diagnostics-agent", &["system.version"]);
    let agent_output = output_of(
        agent_command(&profile, &token, &["version"]),
        "agent version",
    );
    assert!(
        agent_output.status.success(),
        "valid agent version failed: {}",
        String::from_utf8_lossy(&agent_output.stderr)
    );
    let agent_version = parse_json(&agent_output.stdout, "agent version");
    assert_eq!(agent_version["caller"]["kind"], "agent");
    assert_eq!(agent_version["endpoint"], endpoint);

    let socket = profile.join("host.sock");
    let original_mode = fs::metadata(&socket)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    let guard = ModeGuard::deny(&socket);
    match UnixStream::connect(&socket) {
        Ok(stream) => {
            // Root or a capability can bypass mode 000; retain the controls.
            drop(stream);
        }
        Err(error) => {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "mode-000 socket probe must fail with EACCES: {error}"
            );
            let (code, json, stderr) = cli_failure(
                agent_command(&profile, &token, &["version"]),
                "denied agent version",
            );
            assert_eq!(code, 3, "denied socket must exit 3: {json}");
            assert_eq!(error_code(&json), "host_access_denied", "{json}");
            assert_no_rpc_code(&json, "denied socket");
            let message = error_message(&json);
            for text in [message, stderr.as_str()] {
                let lower = text.to_ascii_lowercase();
                assert!(
                    lower.contains(&endpoint.to_ascii_lowercase()),
                    "denied access must name the selected endpoint in JSON and stderr: {text:?}"
                );
                assert!(
                    lower.contains("denied"),
                    "denied access must describe the denied access: {text:?}"
                );
                assert!(
                    lower.contains("os error 13") || lower.contains("permission denied"),
                    "denied access must carry the OS cause: {text:?}"
                );
                assert_no_lifecycle_or_owner_instructions(text, "denied socket");
            }
            let mode_after_failure = fs::metadata(&socket)
                .expect("socket metadata after failure")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode_after_failure, 0o000,
                "a failed connection must not change socket permissions"
            );
        }
    }
    host.assert_running();

    drop(guard);
    let restored_mode = fs::metadata(&socket)
        .expect("socket metadata after restore")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(restored_mode, original_mode);

    let status_after = owner_json(&profile, &["status"]);
    assert_eq!(status_after["pid"], pid);
    assert_eq!(status_after["endpoint"], endpoint);
    let version_after = owner_json(&profile, &["version"]);
    assert_eq!(version_after["instance"], instance);
    assert_eq!(version_after["caller"]["kind"], "owner");
    let agent_after = output_of(
        agent_command(&profile, &token, &["version"]),
        "agent version after restore",
    );
    assert!(
        agent_after.status.success(),
        "the valid grant must remain usable after socket access is restored: {}",
        String::from_utf8_lossy(&agent_after.stderr)
    );
    let agent_after = parse_json(&agent_after.stdout, "agent version after restore");
    assert_eq!(agent_after["caller"]["kind"], "agent");
    assert_eq!(agent_after["endpoint"], endpoint);
}

#[test]
fn missing_and_refused_sockets_report_host_unavailable_with_agent_guidance() {
    let scratch = scratch();

    let missing = scratch.path().join("missing-profile");
    assert!(!missing.exists());
    let missing_endpoint = endpoint(&missing);
    let (code, json, stderr) = cli_failure(
        agent_command(&missing, "synthetic-missing-grant", &["version"]),
        "missing socket",
    );
    assert_eq!(code, 3, "missing endpoint must exit 3: {json}");
    assert_eq!(error_code(&json), "host_unavailable", "{json}");
    assert_no_rpc_code(&json, "missing endpoint");
    let message = error_message(&json);
    for text in [message, stderr.as_str()] {
        let lower = text.to_ascii_lowercase();
        assert!(
            lower.contains(&missing_endpoint.to_ascii_lowercase()),
            "missing endpoint failure must name the selected endpoint: {text:?}"
        );
        assert!(
            lower.contains("does not exist")
                || lower.contains("no such file")
                || lower.contains("os error 2"),
            "missing endpoint failure must describe the observed failure: {text:?}"
        );
        assert_agent_unavailable_guidance(text, "missing endpoint");
    }
    assert!(
        !missing.exists(),
        "a failed connection must not create the selected profile"
    );

    let missing_owner = cli_failure(
        {
            let mut command = cli_command(&missing);
            command.arg("--owner").arg("version");
            command
        },
        "owner missing socket",
    );
    assert_eq!(
        missing_owner.0, 3,
        "owner missing endpoint: {}",
        missing_owner.1
    );
    assert_eq!(error_code(&missing_owner.1), "host_unavailable");
    assert_no_rpc_code(&missing_owner.1, "owner missing endpoint");
    assert!(
        error_message(&missing_owner.1).contains(&missing_endpoint),
        "owner failure must name the endpoint: {}",
        missing_owner.1
    );
    assert!(!missing.exists());

    let refused = scratch.path().join("refused-profile");
    stale_socket_fixture(&refused);
    let refused_endpoint = endpoint(&refused);
    let (code, json, stderr) = cli_failure(
        agent_command(&refused, "synthetic-refused-grant", &["version"]),
        "refused socket",
    );
    assert_eq!(code, 3, "refused endpoint must exit 3: {json}");
    assert_eq!(error_code(&json), "host_unavailable", "{json}");
    assert_no_rpc_code(&json, "refused endpoint");
    let message = error_message(&json);
    for text in [message, stderr.as_str()] {
        let lower = text.to_ascii_lowercase();
        assert!(
            lower.contains(&refused_endpoint.to_ascii_lowercase()),
            "refused connection failure must name the selected endpoint: {text:?}"
        );
        assert!(
            lower.contains("refused") || lower.contains("os error 111"),
            "refused connection failure must describe the observed failure: {text:?}"
        );
        assert_agent_unavailable_guidance(text, "refused endpoint");
    }
    assert!(refused.join("host.sock").exists());
    assert!(
        !refused.join("host.lock").exists(),
        "a failed connection must not start a host"
    );
}

#[test]
fn unexpected_connect_failure_reports_connection_failed() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    fs::create_dir_all(&profile).expect("create profile");
    let socket = profile.join("host.sock");
    symlink("host.sock", &socket).expect("self-referential socket symlink");
    let error = fs::symlink_metadata(&socket);
    assert!(error.is_ok());

    let endpoint = endpoint(&profile);
    let (code, json, stderr) = cli_failure(
        agent_command(&profile, "synthetic-loophole-grant", &["version"]),
        "unexpected connect failure",
    );
    assert_eq!(code, 3, "unexpected connect failure must exit 3: {json}");
    assert_eq!(error_code(&json), "host_connection_failed", "{json}");
    assert_no_rpc_code(&json, "unexpected connect failure");
    let message = error_message(&json);
    for text in [message, stderr.as_str()] {
        let lower = text.to_ascii_lowercase();
        assert!(
            lower.contains(&endpoint.to_ascii_lowercase()),
            "connection failure must name the selected endpoint: {text:?}"
        );
        assert!(
            lower.contains("os error 40") || lower.contains("too many levels"),
            "connection failure must carry the OS cause: {text:?}"
        );
        assert_no_lifecycle_or_owner_instructions(text, "unexpected connect failure");
    }
}

#[test]
fn event_stream_read_failure_after_subscription_keeps_exit_three() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let _host = Host::start(&profile);

    let mut command = cli_command(&profile);
    command
        .arg("--owner")
        .args(["events", "watch", "--scope", "threads"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut watcher = command.spawn().expect("start event stream");
    let stdout = watcher.stdout.take().expect("event stream stdout");
    let stderr = watcher.stderr.take().expect("event stream stderr");
    let (line_tx, line_rx) = std::sync::mpsc::channel();
    let stdout_reader = std::thread::spawn(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let _ = line_tx.send(line.clone());
            lines.push(line);
        }
        lines
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let mut reader = BufReader::new(stderr);
        let _ = reader.read_to_string(&mut text);
        text
    });

    let subscribed_line = line_rx
        .recv_timeout(TIMEOUT)
        .expect("event stream subscription line");
    let subscribed = parse_json(subscribed_line.as_bytes(), "event stream subscription");
    assert_eq!(
        subscribed["subscribed"], true,
        "event stream must subscribe before the host stops: {subscribed}"
    );

    let stop = output_of(
        {
            let mut command = cli_command(&profile);
            command.arg("--owner").args(["host", "stop"]);
            command
        },
        "owner host stop during event stream",
    );
    assert!(
        stop.status.success(),
        "owner host stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );

    let status = wait_child_bounded(&mut watcher, "event stream after host stop", TIMEOUT);
    let lines = stdout_reader.join().expect("event stream stdout reader");
    let stderr = stderr_reader.join().expect("event stream stderr reader");
    assert_eq!(
        status.code(),
        Some(3),
        "a failed established event-stream read must retain exit 3; lines: {lines:?}; stderr: {stderr:?}"
    );
    let error_json = lines
        .iter()
        .rev()
        .find_map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(|value| value.get("error").is_some())
        })
        .unwrap_or_else(|| panic!("event stream failure has no error JSON: {lines:?}"));
    assert_no_rpc_code(&error_json, "event stream read failure");
    let code = error_code(&error_json);
    assert!(
        matches!(code, "host_unavailable" | "host_connection_failed"),
        "an established event-stream read failure is a transport failure, not authorization or access denial: {error_json}"
    );
    let message = error_message(&error_json);
    for text in [message, stderr.as_str()] {
        assert!(
            !text.trim().is_empty(),
            "event stream failure must report a message: {error_json}"
        );
        assert_no_lifecycle_or_owner_instructions(text, "event stream read failure");
    }
}

fn assert_local_owner_denial(command: Command, context: &str) {
    let (code, json, stderr) = cli_failure(command, context);
    assert_eq!(code, 4, "{context}: local owner guard must exit 4: {json}");
    assert_eq!(error_code(&json), "permission_denied", "{context}: {json}");
    assert_no_rpc_code(&json, context);
    let message = error_message(&json);
    let lower_message = message.to_ascii_lowercase();
    let lower_stderr = stderr.to_ascii_lowercase();
    assert!(
        lower_message.contains("permission denied"),
        "{context}: JSON message must describe the local denial: {json}"
    );
    assert!(
        lower_stderr.contains("permission denied"),
        "{context}: stderr must describe the local denial: {stderr:?}"
    );
    assert!(
        !lower_message.contains("unix:") && !lower_stderr.contains("unix:"),
        "{context}: local owner denial must happen before socket connection: {json} / {stderr:?}"
    );
    assert_no_lifecycle_or_owner_instructions(message, context);
    assert_no_lifecycle_or_owner_instructions(&stderr, context);
    assert_no_host_reached_claim(message, context);
    assert_no_host_reached_claim(&stderr, context);
}

#[test]
fn local_owner_guard_precedes_connection_and_host_start_stays_denied() {
    let scratch = scratch();

    let marker_profile = scratch.path().join("owner-marker");
    assert_local_owner_denial(
        {
            let mut command = cli_command(&marker_profile);
            command
                .env("AKERFLUX_CALLER", "agent")
                .arg("--owner")
                .arg("version");
            command
        },
        "agent marker --owner",
    );
    assert!(!marker_profile.exists());

    let supplied_profile = scratch.path().join("owner-supplied-grant");
    assert_local_owner_denial(
        {
            let mut command = cli_command(&supplied_profile);
            command
                .arg("--grant")
                .arg("synthetic-supplied-grant")
                .arg("--owner")
                .arg("version");
            command
        },
        "supplied grant --owner",
    );
    assert!(!supplied_profile.exists());

    let inherited_profile = scratch.path().join("owner-inherited-grant");
    assert_local_owner_denial(
        {
            let mut command = cli_command(&inherited_profile);
            command
                .env("AKERFLUX_GRANT", "synthetic-inherited-grant")
                .arg("--owner")
                .arg("version");
            command
        },
        "inherited grant --owner",
    );
    assert!(!inherited_profile.exists());

    let both_profile = scratch.path().join("owner-marker-and-grant");
    assert_local_owner_denial(
        {
            let mut command = cli_command(&both_profile);
            command
                .env("AKERFLUX_CALLER", "agent")
                .env("AKERFLUX_GRANT", "synthetic-both-grant")
                .arg("--owner")
                .arg("version");
            command
        },
        "agent marker with inherited grant --owner",
    );
    assert!(!both_profile.exists());

    let refused_profile = scratch.path().join("owner-refused-socket");
    stale_socket_fixture(&refused_profile);
    assert_local_owner_denial(
        {
            let mut command = cli_command(&refused_profile);
            command
                .env("AKERFLUX_CALLER", "agent")
                .arg("--owner")
                .arg("version");
            command
        },
        "agent marker --owner over refused socket",
    );
    assert!(refused_profile.join("host.sock").exists());
    assert!(!refused_profile.join("host.lock").exists());

    for (label, marker, inherited_grant) in [
        ("agent marker", true, false),
        ("inherited grant", false, true),
    ] {
        let profile = scratch.path().join(format!("host-start-{label}"));
        let mut command = cli_command(&profile);
        if marker {
            command.env("AKERFLUX_CALLER", "agent");
        }
        if inherited_grant {
            command.env("AKERFLUX_GRANT", "synthetic-host-start-grant");
        }
        command.args(["host", "start"]);
        let output = output_of_bounded(command, "agent host start", Duration::from_secs(5));
        let (code, json, stderr) = cli_failure_from_output(output, "agent host start");
        assert_eq!(code, 4, "agent host start ({label}) must exit 4: {json}");
        assert_eq!(error_code(&json), "permission_denied", "{json}");
        assert_no_rpc_code(&json, "agent host start");
        assert!(
            stderr.to_ascii_lowercase().contains("permission denied"),
            "agent host start ({label}) stderr: {stderr:?}"
        );
        assert!(
            !profile.exists(),
            "denied host start ({label}) must not create or start the profile"
        );
    }
}

#[test]
fn running_host_auth_guard_and_owner_credential_failure_guidance() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let _host = Host::start(&profile);
    let endpoint = endpoint(&profile);

    let before_version = owner_json(&profile, &["version"]);
    assert_eq!(before_version["caller"]["kind"], "owner");
    assert_eq!(before_version["endpoint"], endpoint);
    let instance = before_version["instance"].as_str().expect("instance");
    let before_status = owner_json(&profile, &["status"]);
    let pid = before_status["pid"].as_u64().expect("host pid");

    let token = issue_token(&profile, "diagnostics-agent", &["system.version"]);
    let agent_output = output_of(
        agent_command(&profile, &token, &["version"]),
        "agent version",
    );
    assert!(
        agent_output.status.success(),
        "valid synthetic grant failed: {}",
        String::from_utf8_lossy(&agent_output.stderr)
    );
    let agent_version = parse_json(&agent_output.stdout, "agent version");
    assert_eq!(agent_version["caller"]["kind"], "agent");

    let (code, json, stderr) = cli_failure(
        {
            let mut command = cli_command(&profile);
            command
                .arg("--grant")
                .arg("not-a-valid-grant")
                .arg("version");
            command
        },
        "bad synthetic grant",
    );
    assert_eq!(code, 4, "bad synthetic grant must exit 4: {json}");
    assert_eq!(error_code(&json), "permission_denied", "{json}");
    let message = error_message(&json);
    assert!(
        message.to_ascii_lowercase().contains("permission denied"),
        "bad grant message: {json}"
    );
    assert!(
        stderr.to_ascii_lowercase().contains("permission denied"),
        "bad grant stderr: {stderr:?}"
    );
    assert_no_lifecycle_or_owner_instructions(message, "bad synthetic grant");
    assert_no_lifecycle_or_owner_instructions(&stderr, "bad synthetic grant");
    assert_no_host_reached_claim(message, "bad synthetic grant");
    assert_no_host_reached_claim(&stderr, "bad synthetic grant");

    let owner_token = profile.join("owner.token");
    assert!(
        owner_token.exists(),
        "host must create a synthetic owner token"
    );

    let hidden = RenameGuard::hide(&owner_token);
    assert!(!owner_token.exists());
    assert_local_owner_denial(
        {
            let mut command = cli_command(&profile);
            command
                .env("AKERFLUX_CALLER", "agent")
                .arg("--owner")
                .arg("version");
            command
        },
        "running host agent marker --owner (owner token unavailable)",
    );
    assert!(
        !owner_token.exists(),
        "guard must reject before owner token access"
    );
    assert_local_owner_denial(
        {
            let mut command = cli_command(&profile);
            command
                .arg("--grant")
                .arg("synthetic-owner-guard-grant")
                .arg("--owner")
                .arg("version");
            command
        },
        "running host grant-bearing --owner (owner token unavailable)",
    );
    assert!(
        !owner_token.exists(),
        "guard must reject before owner token access"
    );
    drop(hidden);
    assert!(owner_token.exists());

    let hidden = RenameGuard::hide(&owner_token);
    let (code, json, stderr) = cli_failure(
        {
            let mut command = cli_command(&profile);
            command.arg("--owner").arg("version");
            command
        },
        "owner credential failure after connection",
    );
    assert_eq!(
        code, 4,
        "owner credential failure must exit 4 with permission_denied: {json}"
    );
    assert_eq!(
        error_code(&json),
        "permission_denied",
        "owner credential failure machine code: {json}"
    );
    assert_no_rpc_code(&json, "owner credential failure");
    let message = error_message(&json);
    assert!(
        message.to_ascii_lowercase().contains("owner token"),
        "owner credential failure must name the owner token: {json}"
    );
    for text in [message, stderr.as_str()] {
        assert_no_lifecycle_or_owner_instructions(text, "owner credential failure");
        assert_no_host_reached_claim(text, "owner credential failure");
    }
    drop(hidden);
    assert!(owner_token.exists());

    let after_status = owner_json(&profile, &["status"]);
    assert_eq!(after_status["pid"], pid);
    let after_version = owner_json(&profile, &["version"]);
    assert_eq!(after_version["instance"], instance);
    assert_eq!(after_version["caller"]["kind"], "owner");
    let agent_after = output_of(
        agent_command(&profile, &token, &["version"]),
        "agent version after owner token restore",
    );
    assert!(
        agent_after.status.success(),
        "the valid grant must still work after owner credential failures: {}",
        String::from_utf8_lossy(&agent_after.stderr)
    );
}

#[test]
fn bundled_skill_and_cli_help_distinguish_transport_from_authorization() {
    let skill_output = output_of(
        bare_command(&["--json", "skill", "show"]),
        "bundled skill show",
    );
    assert!(
        skill_output.status.success(),
        "skill show failed: {}",
        String::from_utf8_lossy(&skill_output.stderr)
    );
    let skill_json = parse_json(&skill_output.stdout, "bundled skill show");
    let skill = skill_json["content"].as_str().expect("skill content");
    let lower = skill.to_ascii_lowercase();

    for code in [
        "host_access_denied",
        "host_connection_failed",
        "host_unavailable",
        "permission_denied",
    ] {
        assert!(
            skill.contains(code),
            "bundled skill must explain {code}: {skill}"
        );
    }
    assert!(
        lower.contains("endpoint"),
        "bundled skill must mention the selected endpoint: {skill}"
    );
    assert!(
        lower.contains("operator"),
        "bundled skill must direct access-denial reports to the operator: {skill}"
    );
    assert!(
        lower.contains("os error") || lower.contains("os cause"),
        "bundled skill must tell the agent to report the OS error: {skill}"
    );
    let forbids_owner = skill.split("\n\n").any(|block| {
        let block = block.to_ascii_lowercase();
        block.contains("--owner")
            && (block.contains("never")
                || block.contains("do not")
                || block.contains("don't")
                || block.contains("must not"))
    });
    assert!(
        forbids_owner,
        "bundled skill must forbid owner fallback: {skill}"
    );
    assert!(
        !lower.contains("ask the user to start akerflux or its headless host"),
        "bundled skill must not treat every exit 3 as a reason to start a host: {skill}"
    );
    assert!(
        lower.contains("does not establish that the host is stopped")
            || lower.contains("does not prove the host is stopped"),
        "bundled skill must say exit 3 alone does not establish the host is stopped: {skill}"
    );
    assert_permission_denied_guidance(skill, 8, "bundled skill");
    assert_exit_three_guidance(skill, 16, "bundled skill");

    let help_output = output_of(bare_command(&["--help"]), "CLI help");
    assert!(
        help_output.status.success(),
        "CLI help failed: {}",
        String::from_utf8_lossy(&help_output.stderr)
    );
    let help = String::from_utf8_lossy(&help_output.stdout);
    for code in [
        "host_access_denied",
        "host_connection_failed",
        "host_unavailable",
        "permission_denied",
    ] {
        assert!(help.contains(code), "CLI help must explain {code}: {help}");
    }
    let help_lower = help.to_ascii_lowercase();
    assert!(
        help_lower.contains("connection") || help_lower.contains("socket"),
        "CLI help must describe transport failures: {help}"
    );
    assert!(
        help_lower.contains("permission") || help_lower.contains("authorization"),
        "CLI help must distinguish authorization failures: {help}"
    );
    assert!(
        help_lower.contains("does not establish that the host is stopped")
            || help_lower.contains("does not prove the host is stopped"),
        "CLI help must say exit 3 alone does not establish the host is stopped: {help}"
    );
    assert_permission_denied_guidance(&help, 8, "CLI help");
    assert_exit_three_guidance(&help, 10, "CLI help");
}

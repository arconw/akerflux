//! Independent spec tests for issue #7 peer send (wave 5 B, backend).
//!
//! Oracle: .agents/waves/wave-5/spec-b.md, issue #7 and the approved design
//! design/src/pages/issues/issue-7-peer-send.html. Agent calls run through the
//! shared launcher harness so they carry the chat-injected identity.
//!
//! Smoke first; full plan in .agents/waves/wave-5/b/tester.md.
//! Run: cargo test --test peer_send_spec -- --test-threads=1

//! Run:
//!   cargo test --test discovery_reads_spec -- --test-threads=1
//! Single scenario:
//!   cargo test --test discovery_reads_spec <test_name> -- --test-threads=1

#![allow(clippy::too_many_lines)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use akerflux::acp::Launch;
use akerflux::agents::{AgentId, LaunchError};
use akerflux::api::Profile;
use akerflux::api::approvals::{
    ApprovalAttempt, ApprovalEventKind, ApprovalGrantStatus, ApprovalStore,
};
use akerflux::api::grants::GrantStore;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::domain::{
    ChatState, Message, MessageId, MessageKind, MessageOrigin, PeerDirection, PeerMessage,
    PeerStatus, QueueEntryId, QueuedPeerMetadata, SendOutcome, Subagent, ThreadId,
};
use akerflux::store::{AgentSettings, PersistedState, Store, UiSettings};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Host and CLI helpers
// ---------------------------------------------------------------------------

fn scratch_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/07-peer-send");
    std::fs::create_dir_all(&root).expect("create scratch root");
    root
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(scratch_root())
        .expect("create scratch")
}

fn cli_raw(profile: &Path, owner: bool, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    command.arg("--json");
    if owner {
        command.arg("--owner");
    }
    command
        .arg("--profile")
        .arg(profile)
        .args(args)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE");
    command.output().expect("run akerflux CLI")
}

fn owner_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, true, args);
    assert!(
        output.status.success(),
        "owner CLI {args:?} failed ({}): {}\nstdout: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    parse_json(&output.stdout)
}

fn parse_json(bytes: &[u8]) -> Value {
    let text = String::from_utf8_lossy(bytes);
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    serde_json::from_str(line)
        .unwrap_or_else(|error| panic!("expected JSON output, got {error}: {text:?}"))
}

fn find_number(value: &Value, wanted: i64) -> bool {
    match value {
        Value::Number(number) => number.as_i64() == Some(wanted),
        Value::Array(items) => items.iter().any(|item| find_number(item, wanted)),
        Value::Object(fields) => fields.values().any(|field| find_number(field, wanted)),
        _ => false,
    }
}

struct Host {
    profile: PathBuf,
    child: Option<Child>,
    log: PathBuf,
    _dir: tempfile::TempDir,
}

impl Host {
    fn start(dir: tempfile::TempDir) -> Self {
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).expect("create profile");
        crate::support::require_approvals(&profile);
        let log = dir.path().join("host.log");
        let mut host = Self {
            profile,
            child: None,
            log,
            _dir: dir,
        };
        host.spawn();
        host.wait_ready();
        host
    }

    fn spawn(&mut self) {
        let stderr = std::fs::File::create(&self.log).expect("host log");
        let child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(&self.profile)
            .args(["host", "start"])
            .env_remove("AKERFLUX_CALLER")
            .env_remove("AKERFLUX_GRANT")
            .env_remove("AKERFLUX_ENDPOINT")
            .env_remove("AKERFLUX_PROFILE")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("start host");
        self.child = Some(child);
    }

    fn wait_ready(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if cli_raw(&self.profile, true, &["status"]).status.success() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "host not ready:\n{}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&mut self) {
        let _ = cli_raw(&self.profile, true, &["host", "stop"]);
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
    }

    fn restart(&mut self) {
        self.stop();
        self.spawn();
        self.wait_ready();
    }

    fn configure(&self, agent: &str, command: &Path) {
        owner_json(
            &self.profile,
            &[
                "agents",
                "config",
                agent,
                "--command",
                command.to_str().expect("command path"),
                "--args",
                "",
            ],
        );
    }

    fn create_thread(&self, agent: &str, workspace: &Path) -> u64 {
        std::fs::create_dir_all(workspace).expect("workspace");
        owner_json(
            &self.profile,
            &[
                "threads",
                "create",
                agent,
                workspace.to_str().expect("workspace path"),
            ],
        )["thread"]["id"]
            .as_u64()
            .expect("thread id")
    }

    fn send(&self, thread: u64, text: &str) -> Value {
        owner_json(
            &self.profile,
            &["threads", "send", &thread.to_string(), text],
        )
    }

    fn thread(&self, thread: u64) -> Value {
        owner_json(&self.profile, &["threads", "read", &thread.to_string()])["thread"].clone()
    }

    fn pending(&self) -> Vec<Value> {
        owner_json(&self.profile, &["permissions", "pending"])["requests"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn approve(&self, request: &str, scope: &str) -> Value {
        owner_json(
            &self.profile,
            &["permissions", "approve", request, "--scope", scope],
        )
    }

    fn deny(&self, request: &str, scope: &str) -> Value {
        owner_json(
            &self.profile,
            &["permissions", "deny", request, "--scope", scope],
        )
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_until<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---------------------------------------------------------------------------
// Agent launcher: runs with the host-injected identity of its chat.
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct AgentCall {
    code: Option<i32>,
    json: Value,
    stderr: String,
}

struct Agent {
    dir: PathBuf,
    seq: AtomicU64,
}

impl Agent {
    fn install(host: &Host, agent_id: &str, name: &str, mode: &str) -> Self {
        Self::install_with_args(host, agent_id, name, mode, "")
    }

    fn install_with_args(host: &Host, agent_id: &str, name: &str, mode: &str, extra: &str) -> Self {
        let command = format!("'{FIXTURE}' --mode {mode} {extra}");
        Self::install_with_command(host, agent_id, name, &command)
    }

    fn install_with_command(host: &Host, agent_id: &str, name: &str, command: &str) -> Self {
        let dir = host.profile.join(format!("agent-{name}"));
        std::fs::create_dir_all(&dir).expect("agent dir");
        let script = dir.join("agent.sh");
        let body = format!(
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\nif [ -n \"$AKERFLUX_CALLER\" ]; then\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nLOOP=$!\nfi\n{command} \"$@\"; code=$?\nif [ -n \"$LOOP\" ]; then kill $LOOP; fi\nexit $code\n",
            dir = dir.display(),
            bin = BIN,
            command = command,
        );
        std::fs::write(&script, body).expect("write launcher");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("launcher mode");
        host.configure(agent_id, &script);
        Self {
            dir,
            seq: AtomicU64::new(0),
        }
    }

    fn start(host: &Host, agent_id: &str, name: &str, workspace: &Path) -> (Self, u64) {
        let agent = Self::install(host, agent_id, name, "cancel");
        let chat = host.create_thread(agent_id, workspace);
        host.send(chat, "cancel the owning chat turn");
        agent.wait_ready();
        (agent, chat)
    }

    fn wait_ready(&self) {
        let call = self.call("permissions requests");
        assert_eq!(
            call.code,
            Some(0),
            "the agent identity is not usable: {} / {}",
            call.json,
            call.stderr
        );
    }

    fn start_call(&self, args: &str) -> String {
        std::fs::create_dir_all(self.dir.join("q")).expect("queue dir");
        std::fs::create_dir_all(self.dir.join("r")).expect("result dir");
        let id = self.seq.fetch_add(1, Ordering::SeqCst).to_string();
        std::fs::write(self.dir.join("q").join(&id), args).expect("write agent command");
        id
    }

    fn finish_call(&self, id: &str) -> AgentCall {
        let result = self.dir.join("r");
        let code = wait_until("agent call", TIMEOUT, || {
            std::fs::read_to_string(result.join(format!("{id}.code")))
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
        });
        let out = std::fs::read_to_string(result.join(format!("{id}.out"))).unwrap_or_default();
        let stderr = std::fs::read_to_string(result.join(format!("{id}.err"))).unwrap_or_default();
        AgentCall {
            code: Some(code),
            json: parse_json(out.as_bytes()),
            stderr,
        }
    }

    fn call(&self, args: &str) -> AgentCall {
        let id = self.start_call(args);
        self.finish_call(&id)
    }

    fn read(&self, thread: u64) -> AgentCall {
        self.call(&format!("threads read {thread}"))
    }
}

fn error_code(call: &AgentCall) -> &str {
    call.json["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("missing error code: {}", call.json))
}

fn request_id(call: &AgentCall) -> String {
    call.json["error"]["request_id"]
        .as_str()
        .or_else(|| call.json["request"]["id"].as_str())
        .unwrap_or_else(|| panic!("missing request id: {}", call.json))
        .to_owned()
}

/// Explicit profile allow for the read capability: the capability gate passes,
/// so the workspace boundary is the only thing deciding whether a request is
/// needed.
fn assert_allowed(call: &AgentCall, thread: u64, context: &str) {
    assert_eq!(
        call.code,
        Some(0),
        "{context}: expected content, got {}",
        call.json
    );
    assert_eq!(
        call.json["thread"]["id"].as_u64(),
        Some(thread),
        "{context}"
    );
    assert!(call.json["thread"]["messages"].is_array(), "{context}");
}

fn assert_pending(call: &AgentCall, context: &str) -> String {
    assert_eq!(
        call.code,
        Some(4),
        "{context}: expected a pending request, got {}",
        call.json
    );
    assert_eq!(error_code(call), "permission_request_pending", "{context}");
    assert!(
        find_number(&call.json, -32011),
        "{context}: the pending error carries RPC -32011: {}",
        call.json
    );
    request_id(call)
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

struct Tree {
    repo: PathBuf,
    other: PathBuf,
}

fn tree(dir: &Path) -> Tree {
    let root = dir.join("tree");
    let repo = root.join("repo");
    let other = root.join("other");
    for path in [&repo, &other] {
        std::fs::create_dir_all(path).expect("create tree");
    }
    Tree { repo, other }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn allow_capabilities(host: &Host, actions: &[&str]) {
    let mut args: Vec<&str> = vec!["terminal", "set"];
    args.extend_from_slice(actions);
    owner_json(&host.profile, &args);
}

fn pending_scope(host: &Host, id: &str) -> String {
    host.pending()
        .iter()
        .find(|request| request["id"] == id)
        .and_then(|request| request["scope"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("request {id} is not pending: {:?}", host.pending()))
}

fn rename_thread(host: &Host, thread: u64, title: &str) {
    owner_json(
        &host.profile,
        &["threads", "rename", &thread.to_string(), title],
    );
}

fn json_has_thread(listing: &Value, thread: u64) -> bool {
    listing["threads"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["id"].as_u64() == Some(thread)))
}

fn seed_git_workspace(path: &Path) {
    std::fs::create_dir_all(path).expect("git workspace");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Akerflux Test")
            .env("GIT_AUTHOR_EMAIL", "akerflux@example.invalid")
            .env("GIT_COMMITTER_NAME", "Akerflux Test")
            .env("GIT_COMMITTER_EMAIL", "akerflux@example.invalid")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    std::fs::write(path.join("tracked.txt"), "one\n").expect("tracked file");
    git(&["add", "tracked.txt"]);
    git(&["commit", "-q", "-m", "initial"]);
    std::fs::write(path.join("tracked.txt"), "one\nSECRET_DIFF_LINE_XYZ\n").expect("modified file");
}

fn grant_call(profile: &Path, token: &str, args: &[&str]) -> (Option<i32>, Value) {
    let output = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(profile)
        .args(args)
        .env("AKERFLUX_GRANT", token)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE")
        .output()
        .expect("run akerflux CLI with a grant");
    (output.status.code(), parse_json(&output.stdout))
}

fn normalize_error(json: &Value) -> Value {
    let mut error = json["error"].clone();
    if let Some(fields) = error.as_object_mut() {
        fields.remove("request_id");
        fields.remove("grant_id");
    }
    error
}

fn owner_loaded_sessions(host: &Host, agent_id: &str) -> Value {
    let params = format!("{{\"agent\":\"{agent_id}\",\"more\":false}}");
    owner_json(&host.profile, &["call", "sessions.list", &params]);
    wait_until("owner session state", TIMEOUT, || {
        let state = owner_json(&host.profile, &["call", "sessions.state", "{}"]);
        (state["loading"].as_bool() == Some(false)).then_some(state)
    })
}

fn thread_bound_to_session(host: &Host, thread: u64, session_id: &str) -> bool {
    let value = host.thread(thread);
    let bound = value["segments"].as_array().is_some_and(|segments| {
        segments
            .iter()
            .any(|segment| segment["session_id"] == session_id)
    });
    bound
        && value["status"] == "idle"
        && value["completed_turns"]
            .as_array()
            .is_some_and(|turns| !turns.is_empty())
}

fn loaded_sessions(agent: &Agent, agent_id: &str, more: bool) -> Value {
    // The list starts a bounded import; poll the state instead of restarting it.
    let started = agent.call(&format!(
        "call sessions.list '{{\"agent\":\"{agent_id}\",\"more\":{more}}}'"
    ));
    assert_eq!(
        started.code,
        Some(0),
        "the session list starts: {}",
        started.json
    );
    wait_until("session state", TIMEOUT, || {
        let state = agent.call("call sessions.state '{}'");
        if state.code != Some(0) {
            return None;
        }
        (state.json["loading"].as_bool() == Some(false)).then_some(state.json)
    })
}

#[test]
fn smoke_descendant_peer_send_receipt() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.send",
            "threads.resolve",
            "threads.list",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.repo.join("child"));
    let receipt = agent.call(&format!("threads send {target} 'hello peer'"));
    assert!(
        receipt.code == Some(0)
            && (receipt.json["status"] == "started" || receipt.json["status"] == "queued")
            && receipt.json["peer_message_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            && receipt.json["thread"]["id"].as_u64() == Some(target),
        "smoke: descendant peer send returns a receipt: {}",
        receipt.json
    );
}

fn send(agent: &Agent, target: u64, text: &str) -> AgentCall {
    agent.call(&format!("threads send {target} '{text}'"))
}

fn base_allow(host: &Host) {
    allow_capabilities(
        host,
        &[
            "threads.send",
            "threads.resolve",
            "threads.list",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
            "subagents.create",
            "subagents.send",
        ],
    );
}

#[test]
fn b1_top_level_sends_to_strict_descendant() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.repo.join("child"));
    let r = send(&agent, target, "hello descendant");
    assert!(
        r.code == Some(0)
            && (r.json["status"] == "started" || r.json["status"] == "queued")
            && r.json["peer_message_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            && r.json["thread"]["id"].as_u64() == Some(target),
        "descendant receipt: {}",
        r.json
    );
}

#[test]
fn b1_top_level_sends_to_same_directory_subchat() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let _child_agent = Agent::install(&host, "codex", "child", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(created.code, Some(0), "subchat created: {}", created.json);
    let subchat = created.json["thread"]["id"].as_u64().expect("subchat id");
    let r = send(&agent, subchat, "hello subchat");
    assert!(
        r.code == Some(0)
            && r.json["peer_message_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
            && r.json["thread"]["id"].as_u64() == Some(subchat),
        "subchat receipt: {}",
        r.json
    );
}

#[test]
fn b1_same_directory_top_level_peer_pends() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let peer = host.create_thread("opencode", &layout.repo);
    let r = send(&agent, peer, "hello peer");
    assert_pending(&r, "same-directory top-level peer pends");
}

#[test]
fn b1_sibling_ancestor_and_unrelated_pend() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let root = layout.repo.parent().expect("root").to_path_buf();
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let sibling = host.create_thread("opencode", &layout.other);
    let ancestor = host.create_thread("opencode", &root);
    let unrelated = root.join("elsewhere");
    std::fs::create_dir_all(&unrelated).expect("unrelated");
    let unrelated = host.create_thread("opencode", &unrelated);
    for (target, label) in [
        (sibling, "sibling"),
        (ancestor, "ancestor"),
        (unrelated, "unrelated"),
    ] {
        assert_pending(&send(&agent, target, "hello outside"), label);
    }
}

#[test]
fn b1_parent_link_adds_no_authority() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let child_agent = Agent::install(&host, "codex", "child", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(created.code, Some(0), "subchat created: {}", created.json);
    let subchat = created.json["thread"]["id"].as_u64().expect("subchat id");
    let delegated = agent.call(&format!("subagents send {subchat} 'hello subchat'"));
    assert_eq!(
        delegated.code,
        Some(0),
        "authenticated parent starts its owned child: {}",
        delegated.json
    );
    child_agent.wait_ready();
    assert_pending(
        &send(&child_agent, chat, "hello parent"),
        "subchat to its ancestor pends",
    );
}

#[test]
fn b1_path_prefix_collision_is_out_of_authority() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let repo2 = layout.repo.parent().expect("root").join("repo2");
    std::fs::create_dir_all(&repo2).expect("repo2");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &repo2);
    assert_pending(
        &send(&agent, target, "hello repo2"),
        "prefix collision pends",
    );
}

#[test]
fn b1_self_target_is_a_loop() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let r = send(&agent, chat, "hello self");
    assert_eq!(r.code, Some(5), "self target is invalid_state: {}", r.json);
    assert_eq!(error_code(&r), "invalid_state");
    assert_eq!(r.json["error"]["reason"], "loop");
}

fn set_peer_send(host: &Host, conn: &str, mode: &str) -> Value {
    owner_json(
        &host.profile,
        &["agents", "config", conn, "--peer-send", mode],
    )
}

#[test]
fn b1_policy_config_reports_and_preserves() {
    let dir = scratch();
    let _layout = tree(dir.path());
    let host = Host::start(dir);
    let r = set_peer_send(&host, "opencode", "approval");
    assert_eq!(
        r["agent"]["peer_send"], "approval",
        "config returns peer_send: {r}"
    );
    let list = owner_json(&host.profile, &["agents", "list"]);
    let entry = list["agents"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["id"] == "opencode"))
        .cloned()
        .expect("agent entry");
    assert_eq!(
        entry["peer_send"], "approval",
        "list reports peer_send: {entry}"
    );
    set_peer_send(&host, "opencode", "deny");
    let kept = owner_json(
        &host.profile,
        &[
            "agents",
            "config",
            "opencode",
            "--command",
            FIXTURE,
            "--args",
            "--mode cancel",
        ],
    );
    assert_eq!(
        kept["agent"]["peer_send"], "deny",
        "omitting --peer-send preserves it: {kept}"
    );
    let out = cli_raw(
        &host.profile,
        true,
        &["agents", "config", "opencode", "--peer-send", "bogus"],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "invalid policy mode: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(parse_json(&out.stdout)["error"]["code"], "invalid_argument");
}

#[test]
fn b1_policy_deny_names_the_rule() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    set_peer_send(&host, "opencode", "deny");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);
    let r = send(&agent, target, "denied");
    assert_eq!(r.code, Some(4), "deny refuses: {}", r.json);
    assert_eq!(error_code(&r), "permission_denied");
    assert_eq!(r.json["error"]["rule"], "peer_send:opencode");
    assert!(
        r.json["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("peer_send:opencode")),
        "rule named in message: {}",
        r.json
    );
}

#[test]
fn b1_policy_approval_suppresses_in_authority_path() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    set_peer_send(&host, "opencode", "approval");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.repo.join("child"));
    assert_pending(
        &send(&agent, target, "needs approval even in scope"),
        "approval mode pends in authority",
    );
}

#[test]
fn b1_policy_allowlist_exact_grant_and_revocation() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "threads.resolve",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
            "threads.list",
            "threads.resolve",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    // Sender and recipient use distinct connector launchers so their injected
    // identities and request directories cannot cross-talk.
    let _recipient_agent = Agent::install(&host, "codex", "recipient", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let pending = assert_pending(
        &send(&agent, target, "allowlist miss pends"),
        "allowlist omission pends",
    );
    let scope = pending_scope(&host, &pending);
    host.approve(&pending, &scope);
    let approved = send(&agent, target, "after approval");
    assert_eq!(
        approved.code,
        Some(0),
        "the exact grant survives the allowlist omission (sender chat {chat} opencode/sender -> target {target} codex/recipient): {}",
        approved.json
    );
    assert!(
        approved.json["peer_message_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
            && (approved.json["status"] == "started" || approved.json["status"] == "queued")
            && approved.json["thread"]["id"].as_u64() == Some(target),
        "approved retry returns a peer receipt (sender chat {chat} -> target {target}): {}",
        approved.json
    );
    set_peer_send(&host, "opencode", "deny");
    let under_deny = send(&agent, target, "under deny with grant");
    assert_eq!(
        under_deny.code,
        Some(0),
        "the exact grant authorizes under connector deny (sender chat {chat} opencode/sender -> target {target} codex/recipient): {}",
        under_deny.json
    );
    assert!(
        under_deny.json["peer_message_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
            && (under_deny.json["status"] == "started" || under_deny.json["status"] == "queued")
            && under_deny.json["thread"]["id"].as_u64() == Some(target),
        "granted send under deny returns a peer receipt: {}",
        under_deny.json
    );
    let grants = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let gid = grants
        .iter()
        .find(|g| g["request_id"] == pending.as_str() && g["status"] == "active")
        .and_then(|g| g["id"].as_str())
        .expect("grant")
        .to_owned();
    owner_json(&host.profile, &["grant", "revoke", &gid]);

    // Request and deny a second binding while threads.send is still omitted
    // from the profile allowlist, before automatic access is restored.
    set_peer_send(&host, "opencode", "default");
    let other = host.create_thread("codex", &layout.repo.join("child2"));
    let denied = assert_pending(&send(&agent, other, "to be denied"), "second binding pends");
    let dscope = pending_scope(&host, &denied);
    host.deny(&denied, &dscope);

    // Restore automatic access for both live in-scope recipients. The settled
    // exact bindings still take precedence over the automatic path.
    allow_capabilities(
        &host,
        &[
            "threads.send",
            "threads.list",
            "threads.resolve",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
            "threads.send",
            "threads.list",
            "threads.resolve",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let revoked = send(&agent, target, "after revoke with automatic access");
    let denied_retry = send(&agent, other, "after deny with automatic access");
    assert_eq!(
        revoked.code,
        Some(4),
        "a revoked exact grant settles before automatic access (sender chat {chat} opencode/sender -> target {target} codex/recipient; denied retry: {})",
        denied_retry.json
    );
    assert_eq!(
        error_code(&revoked),
        "grant_revoked",
        "revoked structured error: {}",
        revoked.json
    );
    assert!(
        find_number(&revoked.json, -32013),
        "revoked error carries RPC -32013: {}",
        revoked.json
    );
    assert_eq!(
        revoked.json["error"]["request_id"].as_str(),
        Some(pending.as_str()),
        "revoked error names the original request: {}",
        revoked.json
    );
    assert_eq!(
        revoked.json["error"]["grant_id"].as_str(),
        Some(gid.as_str()),
        "revoked error names the revoked grant: {}",
        revoked.json
    );
    assert_eq!(
        denied_retry.code,
        Some(4),
        "a denied exact binding settles before automatic access (sender chat {chat} opencode/sender -> target {other} codex/recipient): {}",
        denied_retry.json
    );
    assert_eq!(
        error_code(&denied_retry),
        "permission_request_denied",
        "denied structured error: {}",
        denied_retry.json
    );
    assert!(
        find_number(&denied_retry.json, -32012),
        "denied error carries RPC -32012: {}",
        denied_retry.json
    );
    assert_eq!(
        denied_retry.json["error"]["request_id"].as_str(),
        Some(denied.as_str()),
        "denied error names the denied request: {}",
        denied_retry.json
    );
    let other_thread = host.thread(other);
    assert!(
        other_thread["queue"].as_array().is_none_or(Vec::is_empty)
            && other_thread["messages"]
                .as_array()
                .is_none_or(Vec::is_empty),
        "settled refusals create no queue entry or prompt on the second target: {other_thread}"
    );
}

#[test]
fn b1_approval_pending_dedupes_and_has_no_side_effects() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);
    let r1 = send(&agent, target, "hello peer");
    let id1 = assert_pending(&r1, "out-of-authority send pends");
    let pending = host.pending();
    assert_eq!(pending.len(), 1, "one request: {pending:?}");
    assert_eq!(pending[0]["id"], id1);
    assert_eq!(pending[0]["owning_thread"].as_u64(), Some(chat));
    assert_eq!(pending[0]["capability"], "threads.send");
    assert_eq!(pending[0]["target"], target.to_string());
    assert_eq!(pending[0]["scope"], "thread");
    let r2 = send(&agent, target, "hello peer again");
    let id2 = assert_pending(&r2, "repeat pends");
    assert_eq!(id1, id2, "repeat reuses the pending request");
    assert_eq!(host.pending().len(), 1, "no second request");
    let t = host.thread(target);
    assert!(
        t["queue"].as_array().is_some_and(|q| q.is_empty())
            && t["messages"].as_array().is_some_and(|m| m.is_empty()),
        "nothing enqueued before approval: {t}"
    );
}

#[test]
fn b1_approval_existing_and_missing_targets_are_identical() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let existing = host.create_thread("opencode", &layout.other);
    let e = send(&agent, existing, "to existing");
    let m = send(&agent, 9_999_999, "to missing");
    assert_pending(&e, "existing target pends");
    assert_pending(&m, "missing target pends");
    assert_eq!(
        normalize_error(&e.json),
        normalize_error(&m.json),
        "no existence hint"
    );
    assert_eq!(host.pending().len(), 2);
}

#[test]
fn b1_approval_retry_succeeds_and_grants_no_read_authority() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    crate::support::only_in_folders(&host.profile, host._dir.path(), &["threads.send", "threads.resolve", "threads.list"]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);
    let pending = assert_pending(&send(&agent, target, "hello peer"), "pends");
    let scope = pending_scope(&host, &pending);
    host.approve(&pending, &scope);
    let receipt = send(&agent, target, "hello after approve");
    assert!(
        receipt.code == Some(0)
            && (receipt.json["status"] == "started" || receipt.json["status"] == "queued")
            && receipt.json["peer_message_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
        "approved retry receipt: {}",
        receipt.json
    );
    let read = agent.read(target);
    assert_ne!(
        read.code,
        Some(0),
        "send grants no read authority: {}",
        read.json
    );
    assert_pending(&read, "read still pends after a send grant");
}

#[test]
fn b1_approval_denial_is_final() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);
    let pending = assert_pending(&send(&agent, target, "deny me"), "pends");
    let scope = pending_scope(&host, &pending);
    host.deny(&pending, &scope);
    let r = send(&agent, target, "retry after deny");
    assert_eq!(r.code, Some(4), "denied send: {}", r.json);
    assert_eq!(error_code(&r), "permission_request_denied");
    assert!(find_number(&r.json, -32012), "denied RPC: {}", r.json);
}

#[test]
fn b1_discovery_adds_role_parent_model_and_linked_session() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let _child = Agent::install(&host, "codex", "child", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(created.code, Some(0), "subchat created: {}", created.json);
    let subchat = created.json["thread"]["id"].as_u64().expect("subchat id");
    let resolved = agent.call(&format!("call threads.resolve '{{\"thread\":{subchat}}}'"));
    assert_eq!(
        resolved.code,
        Some(0),
        "subchat resolves: {}",
        resolved.json
    );
    assert_eq!(resolved.json["thread"]["role"], "Child");
    assert_eq!(resolved.json["thread"]["parent"].as_u64(), Some(chat));
    assert!(
        resolved.json["thread"].get("model").is_some(),
        "model field present: {}",
        resolved.json
    );
    let parent = agent.call(&format!("call threads.resolve '{{\"thread\":{chat}}}'"));
    assert_eq!(parent.code, Some(0), "parent resolves: {}", parent.json);
    assert!(
        parent.json["thread"]["role"].is_null(),
        "top-level role is null: {}",
        parent.json
    );
    assert!(
        parent.json["thread"]["parent"].is_null(),
        "top-level parent is null"
    );
}

#[test]
fn b1_boundary_unbound_credential_cannot_send() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.send",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let target = host.create_thread("opencode", &layout.repo.join("child"));
    let grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "unbound-b",
            "--allow",
            "threads.send",
        ],
    );
    let token = grant["token"].as_str().expect("token").to_owned();
    let (code, json) = grant_call(
        &host.profile,
        &token,
        &["threads", "send", &target.to_string(), "hello peer"],
    );
    assert_eq!(code, Some(5), "unbound send is invalid_state: {json}");
    assert_eq!(json["error"]["code"], "invalid_state");
    assert!(find_number(&json, -32005), "RPC -32005: {json}");
    assert!(
        host.pending().is_empty(),
        "no approval request for an unbound sender: {:?}",
        host.pending()
    );
}

#[test]
fn b1_boundary_owner_send_and_subchat_guard_preserved() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let _child = Agent::install(&host, "codex", "child", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let top = host.create_thread("opencode", &layout.repo.join("child"));
    let started = host.send(top, "owner hello");
    assert!(
        started["status"] == "started" || started["status"] == "queued",
        "owner send preserved: {started}"
    );
    let created = agent.call("subagents create codex 'Child'");
    let subchat = created.json["thread"]["id"].as_u64().expect("subchat");
    let out = cli_raw(
        &host.profile,
        true,
        &["threads", "send", &subchat.to_string(), "x"],
    );
    assert_eq!(
        out.status.code(),
        Some(4),
        "owner send to a subchat stays denied: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(
        parse_json(&out.stdout)["error"]["code"],
        "permission_denied"
    );
}

#[test]
fn b1_boundary_malformed_inputs_have_no_side_effects() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.repo.join("child"));
    for cmd in [
        format!("threads send 0 'hello'"),
        format!("threads send {target} '   '"),
    ] {
        let r = agent.call(&cmd);
        assert_eq!(r.code, Some(2), "malformed send {cmd}: {}", r.json);
        assert_eq!(error_code(&r), "invalid_argument");
    }
    assert!(
        host.pending().is_empty(),
        "no request for malformed input: {:?}",
        host.pending()
    );
    let t = host.thread(target);
    assert!(
        t["queue"].as_array().is_some_and(|q| q.is_empty())
            && t["messages"].as_array().is_some_and(|m| m.is_empty()),
        "no side effects on the target: {t}"
    );
}

#[test]
fn b1_boundary_policy_precedes_lookup() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    set_peer_send(&host, "opencode", "deny");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let r = send(&agent, 9_999_999, "denied before lookup");
    assert_eq!(r.code, Some(4), "deny precedes lookup: {}", r.json);
    assert_eq!(error_code(&r), "permission_denied");
    assert_eq!(r.json["error"]["rule"], "peer_send:opencode");
    assert!(host.pending().is_empty(), "no request on a rule refusal");
}

#[test]
fn b1_boundary_fresh_deleted_missing_and_hidden_targets() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _hidden_agent = Agent::install(&host, "codex", "hidden", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let hidden = host.create_thread("codex", &layout.other);
    let deleted = host.create_thread("codex", &layout.repo.join("deleted-child"));
    owner_json(&host.profile, &["threads", "delete", &deleted.to_string()]);
    let missing = 9_999_999_u64;

    let cases = [
        (hidden, "hidden live target"),
        (deleted, "deleted target"),
        (missing, "missing target"),
    ];
    let mut pending_ids = Vec::new();
    let mut normalized = Vec::new();
    for (target, label) in cases {
        let call = send(&agent, target, &format!("fresh send to {label}"));
        let context = format!("{label} (sender chat {chat} opencode/sender -> target {target})");
        let id = assert_pending(&call, &context);
        let request = host
            .pending()
            .into_iter()
            .find(|request| request["id"] == id.as_str())
            .unwrap_or_else(|| panic!("{label}: pending request {id} is visible"));
        assert_eq!(request["capability"], "threads.send", "{label}: {request}");
        assert_eq!(request["target"], target.to_string(), "{label}: {request}");
        assert_eq!(request["scope"], "thread", "{label}: {request}");
        normalized.push(normalize_error(&call.json));
        pending_ids.push((label, target, id));
    }
    assert_eq!(
        normalized[0], normalized[1],
        "deleted and hidden targets have the same pending shape: {normalized:?}"
    );
    assert_eq!(
        normalized[0], normalized[2],
        "missing and hidden targets have the same pending shape: {normalized:?}"
    );
    assert_eq!(host.pending().len(), 3, "one request per distinct target");

    let hidden_before = host.thread(hidden);
    assert!(
        hidden_before["queue"].as_array().is_none_or(Vec::is_empty)
            && hidden_before["messages"]
                .as_array()
                .is_none_or(|messages| messages.iter().all(|message| message["peer"].is_null())),
        "no delivery before approval: {hidden_before}"
    );

    for (label, target, id) in &pending_ids {
        if *label == "hidden live target" {
            continue;
        }
        let scope = pending_scope(&host, id);
        host.approve(id, &scope);
        let retry = send(&agent, *target, &format!("approved absent lookup {label}"));
        assert_eq!(
            retry.code,
            Some(5),
            "{label}: approved lookup returns not_found: {}",
            retry.json
        );
        assert_eq!(
            error_code(&retry),
            "not_found",
            "{label}: generic error code: {}",
            retry.json
        );
        assert!(
            find_number(&retry.json, -32002),
            "{label}: generic RPC -32002: {}",
            retry.json
        );
        assert!(
            retry.json["error"].get("reason").is_none_or(Value::is_null),
            "{label}: absent lookup has no deletion reason or tombstone: {}",
            retry.json
        );
        let message = retry.json["error"]["message"].as_str().unwrap_or("");
        assert!(
            !message.contains(&target.to_string()),
            "{label}: generic not_found does not disclose the target: {}",
            retry.json
        );
    }

    let sender_read = agent.read(chat);
    assert_eq!(
        sender_read.code,
        Some(0),
        "sender self transcript read: {}",
        sender_read.json
    );
    assert_eq!(
        peer_receipt_total(&sender_read.json),
        0,
        "absent targets produce zero sender receipts: {}",
        sender_read.json
    );
    let hidden_after = host.thread(hidden);
    assert!(
        hidden_after["queue"].as_array().is_none_or(Vec::is_empty)
            && hidden_after["messages"]
                .as_array()
                .is_none_or(|messages| messages.iter().all(|message| message["peer"].is_null())),
        "hidden target receives no side effect: {hidden_after}"
    );
}

#[test]
fn b1_boundary_stopped_recipient_has_reason_stopped() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let _target = Agent::install(&host, "codex", "target", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel turn to stop");
    wait_until("target running", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    owner_json(&host.profile, &["threads", "stop", &target.to_string()]);
    wait_until("target idle", TIMEOUT, || {
        (host.thread(target)["status"] == "idle").then_some(())
    });
    let r = send(&agent, target, "to a stopped chat");
    assert_eq!(r.code, Some(5), "stopped recipient: {}", r.json);
    assert_eq!(error_code(&r), "invalid_state");
    assert_eq!(r.json["error"]["reason"], "stopped");
}

fn allow_peer_transcripts(host: &Host) {
    allow_capabilities(
        host,
        &[
            "threads.send",
            "threads.read",
            "threads.resolve",
            "threads.list",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
            "subagents.create",
            "subagents.send",
        ],
    );
}

fn wait_marker(marker: &Path, needle: &str) {
    wait_until("prompt marker", TIMEOUT, || {
        let text = std::fs::read_to_string(marker).ok()?;
        text.contains(needle).then_some(())
    });
}

fn start_marker_chat(
    host: &Host,
    agent_id: &str,
    name: &str,
    workspace: &Path,
    marker: &Path,
    release: &Path,
) -> (Agent, u64) {
    let agent = Agent::install_with_args(
        host,
        agent_id,
        name,
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker.display(),
            release.display()
        ),
    );
    let chat = host.create_thread(agent_id, workspace);
    std::fs::write(release, b"bootstrap").expect("bootstrap release");
    host.send(chat, "bootstrap marker chat");
    agent.wait_ready();
    wait_until("marker chat ready", TIMEOUT, || {
        let thread = host.thread(chat);
        (thread["status"] == "idle"
            && thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| !turns.is_empty()))
        .then_some(())
    });
    std::fs::remove_file(release).expect("hold next marker prompt");
    (agent, chat)
}

fn peer_receipt_rows(read: &Value, peer_id: &str) -> Vec<Value> {
    read["thread"]["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| message["peer"]["id"] == peer_id)
        .collect()
}

fn peer_reason_is_empty(peer: &Value) -> bool {
    peer.get("reason").is_none_or(Value::is_null)
}

fn owner_call(host: &Host, args: &[&str]) -> (Option<i32>, Value) {
    let output = cli_raw(&host.profile, true, args);
    (output.status.code(), parse_json(&output.stdout))
}

/// Makes the profile directory read-only so the host cannot create its store
/// temp file. The original mode is restored when the guard drops.
struct StoreWriteBlock {
    directory: PathBuf,
    mode: u32,
}

impl StoreWriteBlock {
    /// The fault relies on mode bits, which root bypasses. A write probe
    /// confirms the block took effect and fails loudly under root.
    fn new(directory: &Path) -> Self {
        let mode = std::fs::metadata(directory)
            .expect("profile metadata")
            .permissions()
            .mode();
        let blocked = mode & !0o222;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(blocked))
            .expect("block store writes");
        let probe = directory.join(".store-write-probe");
        if std::fs::File::create(&probe).is_ok() {
            let _ = std::fs::remove_file(&probe);
            let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode));
            panic!(
                "store write fault injection needs an unprivileged user; mode bits were bypassed"
            );
        }
        Self {
            directory: directory.to_path_buf(),
            mode,
        }
    }
}

impl Drop for StoreWriteBlock {
    fn drop(&mut self) {
        let _ =
            std::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(self.mode));
    }
}

fn count_cancellations(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == "cancel")
        .count()
}

fn peer_receipt_total(read: &Value) -> usize {
    read["thread"]["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["peer"].is_object())
                .count()
        })
        .unwrap_or(0)
}

fn peer_notices(read: &Value, sender: u64, recipient: u64, reason: &str) -> Vec<Value> {
    read["thread"]["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| {
            message["peer_notice"]["sender_thread"].as_u64() == Some(sender)
                && message["peer_notice"]["recipient_thread"].as_u64() == Some(recipient)
                && message["peer_notice"]["reason"] == reason
        })
        .collect()
}

fn user_prompt_count(thread: &Value, text: &str) -> usize {
    thread["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["kind"] == "user" && message["text"] == text)
                .count()
        })
        .unwrap_or(0)
}

fn peer_rows_in_thread(thread: &Value, peer_id: &str) -> Vec<Value> {
    thread["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| message["peer"]["id"] == peer_id)
        .collect()
}

fn queue_entry(view: &Value, entry: u64) -> Value {
    view["queue"]
        .as_array()
        .and_then(|q| q.iter().find(|e| e["id"].as_u64() == Some(entry)))
        .cloned()
        .expect("queue entry")
}

fn missing_launch() -> LaunchProvider {
    Arc::new(|_| Err(LaunchError::MissingCommand))
}

#[derive(Clone)]
struct PersistedPeerCase {
    store: Store,
    state: PersistedState,
    sender: ThreadId,
    recipient: ThreadId,
    parent: Option<ThreadId>,
    peer_id: String,
    receipt_id: MessageId,
    peer_entry: QueueEntryId,
    handoff_entry: Option<QueueEntryId>,
}

/// Seeds an isolated in-process store with a running recipient, a queued peer
/// and optional queued user handoff, without relying on host autosave.
fn persisted_peer_case(dir: &Path, with_parent: bool, with_handoff: bool) -> PersistedPeerCase {
    let root = dir.join("persisted");
    let parent_workspace = root.join("parent");
    let child_workspace = parent_workspace.join("child");
    let sender_workspace = root.join("sender");
    for path in [&parent_workspace, &child_workspace, &sender_workspace] {
        std::fs::create_dir_all(path).expect("persisted workspace");
    }
    let parent_workspace = std::fs::canonicalize(&parent_workspace).expect("canonical parent");
    let child_workspace = std::fs::canonicalize(&child_workspace).expect("canonical child");
    let sender_workspace = std::fs::canonicalize(&sender_workspace).expect("canonical sender");

    let mut chat = ChatState::new();
    let sender = chat.create_thread("Persisted Sender", &sender_workspace, AgentId::OpenCode);
    let parent = with_parent
        .then(|| chat.create_thread("Persisted Parent", &parent_workspace, AgentId::OpenCode));
    let recipient_workspace = if with_parent {
        child_workspace
    } else {
        parent_workspace
    };
    let recipient = chat.create_thread("Persisted Recipient", &recipient_workspace, AgentId::Codex);
    if let Some(parent) = parent {
        chat.thread_mut(recipient).expect("recipient").subagent = Some(Subagent {
            parent,
            model: None,
            effort: None,
            stopped_by: None,
        });
    }
    assert!(
        matches!(
            chat.send(recipient, "active persisted turn"),
            Some(SendOutcome::Started(_))
        ),
        "recipient starts the held turn"
    );
    let peer_entry = match chat.send(recipient, "persisted queued peer payload") {
        Some(SendOutcome::Queued(entry)) => entry,
        other => panic!("queued peer entry expected, got {other:?}"),
    };
    let handoff_entry =
        with_handoff.then(
            || match chat.send(recipient, "persisted selected handoff") {
                Some(SendOutcome::Queued(entry)) => entry,
                other => panic!("queued user handoff expected, got {other:?}"),
            },
        );
    let peer_id = "peer-persisted-durable".to_owned();
    chat.thread_mut(recipient)
        .expect("recipient")
        .queued_peer
        .insert(
            peer_entry,
            QueuedPeerMetadata {
                origin: Some(MessageOrigin::Agent {
                    thread: sender,
                    title: "Persisted Sender".into(),
                    role: None,
                    agent: "opencode".into(),
                }),
                peer: Some(PeerMessage {
                    id: peer_id.clone(),
                    direction: PeerDirection::Incoming,
                    recipient_thread: recipient,
                    status: PeerStatus::Queued,
                    turn: None,
                    reason: None,
                }),
                peer_hops: Some(1),
                peer_chain: vec![sender, recipient],
            },
        );
    let receipt_id = chat.ids.message();
    let mut receipt = Message::new(
        receipt_id,
        None,
        MessageKind::User,
        "persisted queued peer payload".into(),
    );
    receipt.host = true;
    receipt.origin = Some(MessageOrigin::Host);
    receipt.peer = Some(PeerMessage {
        id: peer_id.clone(),
        direction: PeerDirection::Outgoing,
        recipient_thread: recipient,
        status: PeerStatus::Queued,
        turn: None,
        reason: None,
    });
    chat.thread_mut(sender)
        .expect("sender")
        .messages
        .push(receipt);

    let store = Store::new(root.join("state.json"));
    let state = PersistedState::from_chat(&chat, AgentSettings::default(), UiSettings::default());
    store.save(&state).expect("seed persisted peer state");
    PersistedPeerCase {
        store,
        state,
        sender,
        recipient,
        parent,
        peer_id,
        receipt_id,
        peer_entry,
        handoff_entry,
    }
}

fn read_persisted_json(store: &Store) -> Value {
    let bytes = std::fs::read(store.path()).expect("read persisted state");
    serde_json::from_slice(&bytes).expect("persisted state JSON")
}

fn persisted_thread<'a>(raw: &'a Value, thread: u64) -> Option<&'a Value> {
    raw["threads"]
        .as_array()?
        .iter()
        .find(|candidate| candidate["id"].as_u64() == Some(thread))
}

fn queue_entry_ids(thread: &Value) -> Vec<u64> {
    thread["queue"]
        .as_array()
        .map(|queue| {
            queue
                .iter()
                .filter_map(|entry| entry["id"].as_u64())
                .collect()
        })
        .unwrap_or_default()
}

fn thread_peer_notices(thread: &Value, sender: u64, recipient: u64, reason: &str) -> Vec<Value> {
    thread["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| {
            message["peer_notice"]["sender_thread"].as_u64() == Some(sender)
                && message["peer_notice"]["recipient_thread"].as_u64() == Some(recipient)
                && message["peer_notice"]["reason"] == reason
        })
        .collect()
}

#[derive(Clone)]
struct SeededGrant {
    attempt: ApprovalAttempt,
    grant_id: String,
    request_id: String,
    target: ThreadId,
    capability: String,
}

#[derive(Clone, Copy)]
enum DeleteConsistencyFault {
    ChatStore,
    ApprovalStore,
}

impl DeleteConsistencyFault {
    fn label(self) -> &'static str {
        match self {
            Self::ChatStore => "chat-state store write",
            Self::ApprovalStore => "approval store write",
        }
    }
}

fn owner_profile_call(profile: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let thread = |id: &str| id.parse::<u64>().expect("thread id");
    let (method, params) = match args {
        ["threads", action @ ("delete" | "read"), id] => {
            (format!("threads.{action}"), json!({ "thread": thread(id) }))
        }
        ["threads", "send", id, text] => (
            "threads.send".to_owned(),
            json!({ "thread": thread(id), "text": text }),
        ),
        ["grant", "list", "--approvals"] => ("grant.list".to_owned(), json!({ "approvals": true })),
        ["permissions", "audit"] => ("permissions.audit".to_owned(), json!({})),
        _ => panic!("unsupported owner call {args:?}"),
    };
    crate::support::owner_call(profile, &method, params)
}

fn seed_thread_grant(
    approvals: &ApprovalStore,
    owning_thread: ThreadId,
    capability: &str,
    target: ThreadId,
) -> SeededGrant {
    let attempt = ApprovalAttempt {
        owning_thread: Some(owning_thread),
        requester: "opencode".into(),
        capability: capability.into(),
        target: target.get().to_string(),
        scope: "thread".into(),
        reason: format!(
            "Independent delete approval consistency grant for {capability} on thread {}.",
            target.get()
        ),
    };
    let (request, created) = approvals
        .request(attempt.clone())
        .unwrap_or_else(|error| panic!("request exact grant {capability} on {target:?}: {error}"));
    assert!(
        created,
        "fresh exact grant request for {capability} on {target:?}"
    );
    let (_, grant) = approvals
        .decide(&request.id, "thread", true, "independent-owner")
        .unwrap_or_else(|error| panic!("approve exact grant {capability} on {target:?}: {error}"));
    let grant = grant.expect("approved grant");
    SeededGrant {
        attempt,
        grant_id: grant.id,
        request_id: request.id,
        target,
        capability: capability.into(),
    }
}

fn cli_audit_events(profile: &Path) -> Vec<Value> {
    let (code, json) = owner_profile_call(profile, &["permissions", "audit"]);
    assert_eq!(code, Some(0), "owner audit: {json}");
    json["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn seed_delete_grants(
    approvals: &ApprovalStore,
    sender: ThreadId,
    recipient: ThreadId,
    parent: Option<ThreadId>,
) -> (Vec<SeededGrant>, Vec<SeededGrant>) {
    let mut affected = Vec::new();
    for capability in ["threads.send", "threads.read"] {
        affected.push(seed_thread_grant(approvals, sender, capability, recipient));
        if let Some(parent) = parent {
            affected.push(seed_thread_grant(approvals, sender, capability, parent));
        }
    }
    let unaffected = vec![seed_thread_grant(approvals, sender, "threads.read", sender)];
    (affected, unaffected)
}

fn assert_grants_active_and_usable(
    profile: &Path,
    approvals_path: &Path,
    grants: &[SeededGrant],
    context: &str,
) {
    let reloaded = ApprovalStore::load(approvals_path)
        .unwrap_or_else(|error| panic!("reload approvals after {context}: {error}"));
    let events = cli_audit_events(profile);
    let target_deleted: Vec<&Value> = events
        .iter()
        .filter(|event| event["actor"] == "system:target_deleted")
        .collect();
    assert!(
        target_deleted.is_empty(),
        "failed deletion ({context}) records no target-deleted audit event: {target_deleted:?}"
    );
    let (code, reply) = owner_profile_call(profile, &["grant", "list", "--approvals"]);
    assert_eq!(code, Some(0), "owner grant list: {reply}");
    let listed = reply["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for seeded in grants {
        let grant = reloaded
            .grant(&seeded.grant_id)
            .unwrap_or_else(|| panic!("reloaded grant {} after {context}", seeded.grant_id));
        assert_eq!(
            grant.status,
            ApprovalGrantStatus::Active,
            "grant {} ({}) stays active after {context}: {grant:?}",
            seeded.grant_id,
            seeded.capability
        );
        assert!(
            grant.ended_at.is_none(),
            "grant {} keeps a null ended_at after {context}: {grant:?}",
            seeded.grant_id
        );
        assert_eq!(grant.target, seeded.target.get().to_string());
        assert!(
            reloaded.allows(&seeded.attempt),
            "existing grant {} ({}) remains usable on reload after {context}",
            seeded.grant_id,
            seeded.capability
        );
        let row = listed
            .iter()
            .find(|row| row["id"] == seeded.grant_id.as_str())
            .unwrap_or_else(|| panic!("grant {} listed after {context}", seeded.grant_id));
        assert_eq!(
            row["status"], "active",
            "grant list reports active grant {} after {context}: {row}",
            seeded.grant_id
        );
        assert!(
            row.get("ended_at").is_none_or(Value::is_null),
            "grant list reports null ended_at for {} after {context}: {row}",
            seeded.grant_id
        );
        let invalidations: Vec<&Value> = events
            .iter()
            .filter(|event| {
                event["grant_id"] == seeded.grant_id.as_str() && event["event"] == "invalidated"
            })
            .collect();
        assert!(
            invalidations.is_empty(),
            "grant {} has no invalidation event after {context}: {invalidations:?}",
            seeded.grant_id
        );
    }
}

fn assert_queued_peer_state_intact(
    profile: &Path,
    case: &PersistedPeerCase,
    live_targets: &[ThreadId],
    context: &str,
) {
    for target in live_targets {
        let (code, read) = owner_profile_call(profile, &["threads", "read", &target.get().to_string()]);
        assert_eq!(code, Some(0), "owner read: {read}");
        assert_eq!(
            read["thread"]["id"].as_u64(),
            Some(target.get()),
            "target {target:?} remains live after {context}: {read}"
        );
    }
    let recipient = owner_profile_call(profile, &["threads", "read", &case.recipient.get().to_string()]).1;
    let queue = recipient["thread"]["queue"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let queued_peer = queue
        .iter()
        .find(|entry| entry["id"].as_u64() == Some(case.peer_entry.get()))
        .unwrap_or_else(|| {
            panic!(
                "queued peer entry {} remains after {context}: {queue:?}",
                case.peer_entry.get()
            )
        });
    assert_eq!(
        queued_peer["peer"]["id"].as_str(),
        Some(case.peer_id.as_str()),
        "queued peer metadata remains after {context}: {queued_peer}"
    );
    assert_eq!(
        queued_peer["origin"]["kind"], "agent",
        "queued peer origin remains after {context}: {queued_peer}"
    );
    let sender = owner_profile_call(profile, &["threads", "read", &case.sender.get().to_string()]).1;
    let rows = peer_receipt_rows(&sender, &case.peer_id);
    assert_eq!(
        rows.len(),
        1,
        "one sender receipt remains after {context}: {rows:?}"
    );
    assert_eq!(
        rows[0]["id"].as_u64(),
        Some(case.receipt_id.get()),
        "sender receipt identity remains after {context}: {:?}",
        rows[0]
    );
    assert_eq!(
        rows[0]["peer"]["status"], "queued",
        "sender receipt stays queued after {context}: {:?}",
        rows[0]
    );
    assert!(
        peer_reason_is_empty(&rows[0]["peer"]),
        "sender receipt keeps no drop reason after {context}: {:?}",
        rows[0]
    );

    let raw = read_persisted_json(&case.store);
    for target in live_targets {
        assert!(
            persisted_thread(&raw, target.get()).is_some(),
            "persisted target {target:?} remains after {context}: {raw}"
        );
    }
    let persisted_recipient = persisted_thread(&raw, case.recipient.get())
        .unwrap_or_else(|| panic!("persisted recipient remains after {context}: {raw}"));
    assert!(
        queue_entry_ids(persisted_recipient).contains(&case.peer_entry.get()),
        "persisted queued peer entry remains after {context}: {persisted_recipient}"
    );
    assert!(
        persisted_recipient["queued_peer"]
            .as_object()
            .is_some_and(|metadata| metadata
                .values()
                .any(|entry| entry["peer"]["id"] == case.peer_id.as_str())),
        "persisted queued peer metadata remains after {context}: {persisted_recipient}"
    );
    let persisted_sender =
        persisted_thread(&raw, case.sender.get()).expect("persisted sender remains");
    let raw_rows = peer_rows_in_thread(persisted_sender, &case.peer_id);
    assert_eq!(
        raw_rows.len(),
        1,
        "one persisted sender receipt remains after {context}: {raw_rows:?}"
    );
    assert_eq!(
        raw_rows[0]["id"].as_u64(),
        Some(case.receipt_id.get()),
        "persisted sender receipt identity remains after {context}: {:?}",
        raw_rows[0]
    );
    assert_eq!(
        raw_rows[0]["peer"]["status"], "queued",
        "persisted sender receipt stays queued after {context}: {:?}",
        raw_rows[0]
    );
}

fn assert_delete_committed(
    profile: &Path,
    case: &PersistedPeerCase,
    removed_targets: &[ThreadId],
    context: &str,
) {
    let raw = read_persisted_json(&case.store);
    for target in removed_targets {
        assert!(
            persisted_thread(&raw, target.get()).is_none(),
            "persisted target {target:?} is removed after {context}: {raw}"
        );
        let (code, json) =
            owner_profile_call(profile, &["threads", "read", &target.get().to_string()]);
        assert_eq!(
            code,
            Some(5),
            "removed target {target:?} read fails after {context}: {json}"
        );
        assert_eq!(
            json["error"]["code"], "not_found",
            "removed target {target:?} read is not_found after {context}: {json}"
        );
    }
    assert_persisted_sender_drop(&raw, case, "dropped", "deleted");
    let sender = owner_profile_call(profile, &["threads", "read", &case.sender.get().to_string()]).1;
    let rows = peer_receipt_rows(&sender, &case.peer_id);
    assert_eq!(
        rows.len(),
        1,
        "one dropped sender receipt after {context}: {rows:?}"
    );
    assert_eq!(rows[0]["id"].as_u64(), Some(case.receipt_id.get()));
    assert_eq!(rows[0]["peer"]["status"], "dropped");
    assert_eq!(rows[0]["peer"]["reason"], "deleted");
    let notices = peer_notices(&sender, case.sender.get(), case.recipient.get(), "deleted");
    assert_eq!(
        notices.len(),
        1,
        "one sender deleted notice after {context}: {notices:?}"
    );
    assert_eq!(notices[0]["peer_notice"]["count"], 1);
}

fn assert_grants_invalidated_after_delete(
    profile: &Path,
    approvals_path: &Path,
    affected: &[SeededGrant],
    unaffected: &[SeededGrant],
    context: &str,
) {
    let reloaded = ApprovalStore::load(approvals_path)
        .unwrap_or_else(|error| panic!("reload approvals after {context}: {error}"));
    let events = cli_audit_events(profile);
    let (code, reply) = owner_profile_call(profile, &["grant", "list", "--approvals"]);
    assert_eq!(code, Some(0), "owner grant list: {reply}");
    let listed = reply["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for seeded in affected {
        let grant = reloaded
            .grant(&seeded.grant_id)
            .unwrap_or_else(|| panic!("reloaded grant {} after {context}", seeded.grant_id));
        assert_eq!(
            grant.status,
            ApprovalGrantStatus::Invalidated,
            "affected grant {} ({}) invalidates after {context}: {grant:?}",
            seeded.grant_id,
            seeded.capability
        );
        assert!(
            grant.ended_at.is_some(),
            "affected grant {} records ended_at after {context}: {grant:?}",
            seeded.grant_id
        );
        let request = reloaded
            .request_record(&seeded.request_id)
            .unwrap_or_else(|| panic!("request {} after {context}", seeded.request_id));
        assert_eq!(
            request.grant_status,
            Some(ApprovalGrantStatus::Invalidated),
            "request {} reflects invalidated grant after {context}: {request:?}",
            seeded.request_id
        );
        assert!(
            !reloaded.allows(&seeded.attempt),
            "invalidated grant {} no longer authorizes its binding after {context}",
            seeded.grant_id
        );
        let persisted_events: Vec<_> = reloaded
            .events()
            .into_iter()
            .filter(|event| {
                event.event == ApprovalEventKind::Invalidated
                    && event.actor == "system:target_deleted"
                    && event.grant_id.as_deref() == Some(seeded.grant_id.as_str())
            })
            .collect();
        assert_eq!(
            persisted_events.len(),
            1,
            "exactly one persisted target-deleted event for grant {} after {context}: {persisted_events:?}",
            seeded.grant_id
        );
        let cli_events = events
            .iter()
            .filter(|event| {
                event["event"] == "invalidated"
                    && event["actor"] == "system:target_deleted"
                    && event["grant_id"] == seeded.grant_id.as_str()
            })
            .count();
        assert_eq!(
            cli_events, 1,
            "audit API reports one target-deleted event for grant {} after {context}",
            seeded.grant_id
        );
        let row = listed
            .iter()
            .find(|row| row["id"] == seeded.grant_id.as_str())
            .unwrap_or_else(|| panic!("grant {} listed after {context}", seeded.grant_id));
        assert_eq!(
            row["status"], "invalidated",
            "grant list reports invalidated grant {} after {context}: {row}",
            seeded.grant_id
        );
        assert!(
            row.get("ended_at").is_some_and(|value| !value.is_null()),
            "grant list records ended_at for {} after {context}: {row}",
            seeded.grant_id
        );
    }
    let total_target_deleted = reloaded
        .events()
        .into_iter()
        .filter(|event| {
            event.event == ApprovalEventKind::Invalidated && event.actor == "system:target_deleted"
        })
        .count();
    assert_eq!(
        total_target_deleted,
        affected.len(),
        "one target-deleted event per affected grant after {context}"
    );
    for seeded in unaffected {
        let grant = reloaded
            .grant(&seeded.grant_id)
            .unwrap_or_else(|| panic!("unaffected grant {} after {context}", seeded.grant_id));
        assert_eq!(
            grant.status,
            ApprovalGrantStatus::Active,
            "unaffected grant {} stays active after {context}: {grant:?}",
            seeded.grant_id
        );
        assert!(grant.ended_at.is_none());
        assert!(
            reloaded.allows(&seeded.attempt),
            "unaffected grant {} remains usable after {context}",
            seeded.grant_id
        );
        let events_for = reloaded
            .events()
            .into_iter()
            .filter(|event| event.grant_id.as_deref() == Some(seeded.grant_id.as_str()))
            .filter(|event| {
                event.event == ApprovalEventKind::Invalidated
                    && event.actor == "system:target_deleted"
            })
            .count();
        assert_eq!(
            events_for, 0,
            "unaffected grant {} has no target-deleted event after {context}",
            seeded.grant_id
        );
        let row = listed
            .iter()
            .find(|row| row["id"] == seeded.grant_id.as_str())
            .unwrap_or_else(|| {
                panic!(
                    "unaffected grant {} listed after {context}",
                    seeded.grant_id
                )
            });
        assert_eq!(row["status"], "active");
    }
}

fn delete_approval_consistency_scenario(
    profile: Profile,
    profile_dir: PathBuf,
    approvals_path: PathBuf,
    case: PersistedPeerCase,
    affected: Vec<SeededGrant>,
    unaffected: Vec<SeededGrant>,
    fault: DeleteConsistencyFault,
) {
    let delete_target = case.parent.unwrap_or(case.recipient);
    let removed_targets: Vec<ThreadId> = if let Some(parent) = case.parent {
        vec![parent, case.recipient]
    } else {
        vec![case.recipient]
    };
    let all_grants: Vec<SeededGrant> = affected.iter().chain(unaffected.iter()).cloned().collect();

    assert_grants_active_and_usable(profile.dir(), &approvals_path, &all_grants, "baseline");
    assert_queued_peer_state_intact(profile.dir(), &case, &removed_targets, "baseline");

    {
        let _block = match fault {
            DeleteConsistencyFault::ChatStore => StoreWriteBlock::new(
                case.store
                    .path()
                    .parent()
                    .expect("persisted chat store directory"),
            ),
            DeleteConsistencyFault::ApprovalStore => StoreWriteBlock::new(&profile_dir),
        };
        let (code, json) = owner_profile_call(
            profile.dir(),
            &["threads", "delete", &delete_target.get().to_string()],
        );
        let label = fault.label();
        assert_eq!(
            code,
            Some(5),
            "delete under isolated {label} fault returns exit 5: {json}"
        );
        assert_eq!(
            json["error"]["code"], "store_error",
            "delete under isolated {label} fault uses store_error: {json}"
        );
        assert!(
            find_number(&json, -32008),
            "delete under isolated {label} fault carries RPC -32008: {json}"
        );
        assert_grants_active_and_usable(
            profile.dir(),
            &approvals_path,
            &all_grants,
            &format!("failed delete with {label} fault"),
        );
        assert_queued_peer_state_intact(
            profile.dir(),
            &case,
            &removed_targets,
            &format!("failed delete with {label} fault"),
        );
    }

    let (code, json) = owner_profile_call(
        profile.dir(),
        &["threads", "delete", &delete_target.get().to_string()],
    );
    assert_eq!(
        code,
        Some(0),
        "delete retry succeeds after isolated {} fault: {json}",
        fault.label()
    );
    assert_eq!(
        json["deleted"],
        Value::Bool(true),
        "delete retry reports deleted: {json}"
    );
    assert_delete_committed(
        profile.dir(),
        &case,
        &removed_targets,
        &format!("delete retry after {} fault", fault.label()),
    );
    assert_grants_invalidated_after_delete(
        profile.dir(),
        &approvals_path,
        &affected,
        &unaffected,
        &format!("delete retry after {} fault", fault.label()),
    );
}

fn run_delete_approval_consistency_case(
    dir: &Path,
    with_parent: bool,
    fault: DeleteConsistencyFault,
) {
    let case = persisted_peer_case(dir, with_parent, false);
    let profile_dir = dir.join("profile");
    std::fs::create_dir_all(&profile_dir).expect("create profile directory");
    let profile = Profile::new(&profile_dir);
    let approvals_path = profile.approvals_path();
    let approvals = ApprovalStore::load(&approvals_path).expect("load approvals for seeding");
    let (affected, unaffected) =
        seed_delete_grants(&approvals, case.sender, case.recipient, case.parent);
    drop(approvals);

    let mut server = akerflux::api::ApiServer::start(&profile).expect("start in-process API host");
    let mut controller = Controller::new(
        Some(case.store.clone()),
        case.state.clone(),
        None,
        missing_launch(),
    );
    server.apply_launch_environment(&mut controller);

    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let scenario_profile = profile.clone();
    let scenario_profile_dir = profile_dir.clone();
    let scenario_approvals_path = approvals_path.clone();
    let scenario = std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            delete_approval_consistency_scenario(
                scenario_profile,
                scenario_profile_dir,
                scenario_approvals_path,
                case,
                affected,
                unaffected,
                fault,
            );
        }));
        thread_done.store(true, Ordering::SeqCst);
        result
    });
    while !done.load(Ordering::SeqCst) && !server.shutdown_requested() {
        let worker_changed = controller.poll();
        let api_changed = server.poll(&mut controller);
        if worker_changed || api_changed {
            server.publish(&mut controller);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let outcome = scenario.join().expect("consistency scenario thread");
    controller.shutdown();
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

fn assert_persisted_sender_drop(raw: &Value, case: &PersistedPeerCase, status: &str, reason: &str) {
    let sender = persisted_thread(raw, case.sender.get()).expect("persisted sender");
    let rows = peer_rows_in_thread(sender, &case.peer_id);
    assert_eq!(rows.len(), 1, "one persisted sender receipt: {rows:?}");
    assert_eq!(
        rows[0]["id"].as_u64(),
        Some(case.receipt_id.get()),
        "persisted receipt updates in place: {:?}",
        rows[0]
    );
    assert_eq!(rows[0]["peer"]["direction"], "outgoing", "{:?}", rows[0]);
    assert_eq!(
        rows[0]["peer"]["recipient_thread"].as_u64(),
        Some(case.recipient.get())
    );
    assert_eq!(rows[0]["peer"]["status"], status, "{:?}", rows[0]);
    assert_eq!(rows[0]["peer"]["reason"], reason, "{:?}", rows[0]);
    let notices = thread_peer_notices(sender, case.sender.get(), case.recipient.get(), reason);
    assert_eq!(
        notices.len(),
        1,
        "one persisted sender notice for {reason}: {notices:?}"
    );
    assert_eq!(notices[0]["peer_notice"]["count"], 1);
    assert!(
        notices[0]["peer_notice"]
            .get("retry_after_ms")
            .is_none_or(Value::is_null)
    );
}

#[test]
fn b2_idle_recipient_send_starts_a_turn() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let _t = Agent::install_with_args(&host, "codex", "target", "slow-turn", "");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let r = send(&agent, target, "hello idle");
    assert!(r.code == Some(0), "idle send: {}", r.json);
    assert_eq!(
        r.json["status"], "started",
        "idle recipient starts: {}",
        r.json
    );
    assert!(
        r.json["queue_entry"].is_null(),
        "no queue entry for a started send: {}",
        r.json
    );
    assert!(
        r.json["peer_message_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
}

#[test]
fn b2_busy_recipient_queues_fifo_with_immutable_origin() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    base_allow(&host);
    let _t = Agent::install_with_args(&host, "codex", "target", "cancel", "");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    rename_thread(&host, chat, "SENDER_TITLE_X");
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel stay busy");
    wait_until("target running", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let user = host.send(target, "user queued");
    let user_entry = user["queue_entry"].as_u64().expect("user queue entry");
    let before = host.thread(target);
    let before_queue = before["queue"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        before_queue.len(),
        1,
        "the queued user entry is present before peer admission: {before}"
    );
    assert_eq!(
        before_queue[0]["id"].as_u64(),
        Some(user_entry),
        "the existing queue entry is the queued user message: {before}"
    );
    let r = send(&agent, target, "peer text");
    assert_eq!(r.code, Some(0), "busy send: {}", r.json);
    assert_eq!(
        r.json["status"], "queued",
        "busy recipient queues: {}",
        r.json
    );
    let qe = r.json["queue_entry"].as_u64().expect("peer queue entry");
    let pid = r.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let after = host.thread(target);
    assert_eq!(
        after["status"], "running",
        "the running turn is not interrupted"
    );
    let queue = after["queue"].as_array().cloned().unwrap_or_default();
    let u = queue
        .iter()
        .position(|e| e["id"].as_u64() == Some(user_entry))
        .expect("user entry");
    let p = queue
        .iter()
        .position(|e| e["id"].as_u64() == Some(qe))
        .expect("peer entry");
    assert!(
        u < p,
        "FIFO: peer behind the existing user entry: {queue:?}"
    );
    let entry = queue_entry(&after, qe);
    assert_eq!(entry["peer"]["id"], pid);
    assert_eq!(entry["peer"]["direction"], "incoming");
    assert_eq!(entry["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(entry["peer"]["status"], "queued");
    assert_eq!(entry["origin"]["kind"], "agent");
    assert_eq!(entry["origin"]["thread"].as_u64(), Some(chat));
    assert_eq!(entry["origin"]["title"], "SENDER_TITLE_X");
    assert_eq!(entry["origin"]["role"], Value::Null);
    assert_eq!(entry["origin"]["agent"], "opencode");
    // Renaming the sender does not change the snapshotted origin.
    rename_thread(&host, chat, "SENDER_RENAMED_Y");
    let entry_later = queue_entry(&host.thread(target), qe);
    assert_eq!(
        entry_later["origin"]["title"], "SENDER_TITLE_X",
        "origin snapshot is immutable: {entry_later}"
    );
}

#[test]
fn b2_queued_receipt_becomes_delivered_once() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let release = host.profile.join("b2-prompt-release");
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "prompt-marker",
        &format!("--prompt-release-file '{}'", release.display()),
    );
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "hold the first turn");
    wait_until("target busy", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let sent = send(&agent, target, "queued peer delivery");
    assert_eq!(sent.code, Some(0), "busy peer send: {}", sent.json);
    assert_eq!(
        sent.json["status"], "queued",
        "busy recipient queues: {}",
        sent.json
    );
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("queued sender receipt", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    assert_eq!(queued["peer"]["direction"], "outgoing");
    assert_eq!(queued["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(queued["peer"]["status"], "queued");
    assert!(
        peer_reason_is_empty(&queued["peer"]),
        "no drop reason while queued: {queued}"
    );
    let receipt_id = queued["id"].clone();
    std::fs::write(&release, b"release").expect("release the held prompt");
    wait_until("sender receipt delivered", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "delivered").then_some(read.json)
    });
    wait_until("recipient received the peer prompt once", TIMEOUT, || {
        let thread = host.thread(target);
        let peer_messages = thread["messages"]
            .as_array()
            .map(|messages| {
                messages
                    .iter()
                    .filter(|message| message["peer"]["id"] == pid.as_str())
                    .count()
            })
            .unwrap_or(0);
        (peer_messages == 1).then_some(())
    });
    wait_until("target settles", TIMEOUT, || {
        (host.thread(target)["status"] == "idle").then_some(())
    });
    let settled = agent.read(chat);
    assert_eq!(settled.code, Some(0), "sender self read: {}", settled.json);
    let rows = peer_receipt_rows(&settled.json, &pid);
    assert_eq!(
        rows.len(),
        1,
        "exactly one sender receipt after delivery: {rows:?}"
    );
    assert_eq!(
        rows[0]["id"], receipt_id,
        "the receipt is updated in place: {rows:?}"
    );
    assert_eq!(rows[0]["peer"]["direction"], "outgoing");
    assert_eq!(rows[0]["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(rows[0]["peer"]["status"], "delivered");
    assert!(
        peer_reason_is_empty(&rows[0]["peer"]),
        "delivered receipt has no drop reason: {}",
        rows[0]
    );
}

#[test]
fn b2_delivery_is_reported_independently_of_adapter_answer() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(&host, "codex", "target", "fail", "");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let sent = send(&agent, target, "deliver despite failure");
    assert_eq!(
        sent.code,
        Some(0),
        "peer send to failing adapter: {}",
        sent.json
    );
    assert_eq!(
        sent.json["status"], "started",
        "idle recipient starts even when its answer fails: {}",
        sent.json
    );
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    wait_until("recipient turn failed", TIMEOUT, || {
        let thread = host.thread(target);
        let failed = thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "failed"));
        (failed && thread["status"] == "idle").then_some(())
    });
    let receipt = wait_until("sender receipt delivered despite failure", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "delivered").then_some(rows[0].clone())
    });
    assert_eq!(receipt["peer"]["direction"], "outgoing");
    assert_eq!(receipt["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(receipt["peer"]["status"], "delivered");
    assert!(
        peer_reason_is_empty(&receipt["peer"]),
        "a failed adapter answer does not drop the delivered receipt: {receipt}"
    );
    let final_read = agent.read(chat);
    assert_eq!(
        final_read.code,
        Some(0),
        "sender self read: {}",
        final_read.json
    );
    assert_eq!(
        peer_receipt_rows(&final_read.json, &pid).len(),
        1,
        "one delivered receipt after the failed answer"
    );
}

#[test]
fn b2_stop_drops_queued_peer_and_keeps_user_handoff() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel hold busy");
    wait_until("target busy", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let user = host.send(target, "user handoff message");
    assert_eq!(user["status"], "queued", "user message queues: {user}");
    let sent = send(&agent, target, "peer drops on stop");
    assert_eq!(sent.code, Some(0), "busy peer send: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "peer queues: {}", sent.json);
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("queued sender receipt", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();
    owner_json(&host.profile, &["threads", "stop", &target.to_string()]);
    let dropped = wait_until("sender receipt dropped stopped", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1
            && rows[0]["peer"]["status"] == "dropped"
            && rows[0]["peer"]["reason"] == "stopped")
            .then_some(rows[0].clone())
    });
    assert_eq!(
        dropped["id"], receipt_id,
        "stop updates the admitted receipt in place: {dropped}"
    );
    assert_eq!(dropped["peer"]["direction"], "outgoing");
    assert_eq!(dropped["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(dropped["peer"]["status"], "dropped");
    assert_eq!(
        dropped["peer"]["reason"], "stopped",
        "stop drop reason is exact: {dropped}"
    );
    wait_until("user handoff delivered after stop", TIMEOUT, || {
        let thread = host.thread(target);
        let handed_off = thread["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .filter(|message| {
                    message["kind"] == "user" && message["text"] == "user handoff message"
                })
                .count()
                == 1
        });
        let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
        (handed_off && queue_empty && thread["status"] == "idle").then_some(())
    });
    let after_stop = host.thread(target);
    assert!(
        !after_stop["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["text"] == "peer drops on stop" || message["peer"]["id"] == pid.as_str()
            })
        }),
        "the peer is never handed off to the stopped recipient: {after_stop}"
    );
    let turns_before_later = after_stop["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let later = host.send(target, "later user turn");
    assert_eq!(later["status"], "started", "later turn starts: {later}");
    wait_until(
        "later turn completes without the dropped peer",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let later_done = thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.len() > turns_before_later);
            let later_prompt = thread["messages"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["kind"] == "user" && message["text"] == "later user turn"
                })
            });
            (later_done && later_prompt && thread["status"] == "idle").then_some(())
        },
    );
    let final_thread = host.thread(target);
    assert!(
        !final_thread["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["text"] == "peer drops on stop" || message["peer"]["id"] == pid.as_str()
            })
        }),
        "a later turn still never receives the dropped peer: {final_thread}"
    );
    let final_read = agent.read(chat);
    assert_eq!(
        final_read.code,
        Some(0),
        "sender self read: {}",
        final_read.json
    );
    let rows = peer_receipt_rows(&final_read.json, &pid);
    assert_eq!(rows.len(), 1, "one settled dropped receipt: {rows:?}");
    assert_eq!(rows[0]["id"], receipt_id);
    assert_eq!(rows[0]["peer"]["status"], "dropped");
    assert_eq!(rows[0]["peer"]["reason"], "stopped");
}

#[test]
fn b2_delete_drops_queued_peer_and_notifies_sender_only() {
    let dir = scratch();
    let layout = tree(dir.path());
    let mut host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel hold busy");
    wait_until("target busy", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let sent = send(&agent, target, "peer drops on delete");
    assert_eq!(sent.code, Some(0), "busy peer send: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "peer queues: {}", sent.json);
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("queued sender receipt", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();
    let deleted = owner_json(&host.profile, &["threads", "delete", &target.to_string()]);
    assert_eq!(deleted["deleted"], true, "recipient deleted: {deleted}");
    let (target_code, target_error) = owner_call(&host, &["threads", "read", &target.to_string()]);
    assert_eq!(
        target_code,
        Some(5),
        "deleted recipient cannot be read: {target_error}"
    );
    assert_eq!(target_error["error"]["code"], "not_found");
    let dropped = wait_until("sender receipt dropped deleted", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1
            && rows[0]["peer"]["status"] == "dropped"
            && rows[0]["peer"]["reason"] == "deleted")
            .then_some(rows[0].clone())
    });
    assert_eq!(
        dropped["id"], receipt_id,
        "delete preserves and updates the sender receipt in place: {dropped}"
    );
    assert_eq!(dropped["peer"]["direction"], "outgoing");
    assert_eq!(dropped["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(dropped["peer"]["status"], "dropped");
    assert_eq!(
        dropped["peer"]["reason"], "deleted",
        "delete drop reason is exact: {dropped}"
    );
    let notices = wait_until("sender-only deleted notice", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let notices = peer_notices(&read.json, chat, target, "deleted");
        (!notices.is_empty()).then_some(notices)
    });
    assert_eq!(
        notices.len(),
        1,
        "one sender notice for one deleted drop: {notices:?}"
    );
    let notice = &notices[0]["peer_notice"];
    assert_eq!(notice["sender_thread"].as_u64(), Some(chat));
    assert_eq!(notice["recipient_thread"].as_u64(), Some(target));
    assert_eq!(notice["reason"], "deleted");
    assert_eq!(notice["count"], 1);
    assert!(
        notice.get("retry_after_ms").is_none_or(Value::is_null),
        "a deleted drop has no retry time: {notice}"
    );
    let final_read = agent.read(chat);
    assert_eq!(
        final_read.code,
        Some(0),
        "sender self read: {}",
        final_read.json
    );
    let rows = peer_receipt_rows(&final_read.json, &pid);
    assert_eq!(rows.len(), 1, "sender receipt survives deletion: {rows:?}");
    assert_eq!(rows[0]["id"], receipt_id);
    assert_eq!(rows[0]["peer"]["status"], "dropped");
    assert_eq!(rows[0]["peer"]["reason"], "deleted");

    // The settled receipt and sender-only notice persist across a graceful restart.
    host.restart();
    let reattach = host.send(chat, "cancel reattach sender after delete");
    assert_eq!(
        reattach["status"], "started",
        "sender reattaches after deletion restart: {reattach}"
    );
    wait_until("sender running after deletion restart", TIMEOUT, || {
        (host.thread(chat)["status"] == "running").then_some(())
    });
    let (persisted_read, persisted_rows, persisted_notices) =
        wait_until("deleted receipt and notice persist", TIMEOUT, || {
            let read = agent.read(chat);
            if read.code != Some(0) {
                return None;
            }
            let rows = peer_receipt_rows(&read.json, &pid);
            let notices = peer_notices(&read.json, chat, target, "deleted");
            let receipt_ok = rows.len() == 1
                && rows[0]["id"] == receipt_id
                && rows[0]["peer"]["status"] == "dropped"
                && rows[0]["peer"]["reason"] == "deleted";
            let notice_ok = notices.len() == 1
                && notices[0]["peer_notice"]["sender_thread"].as_u64() == Some(chat)
                && notices[0]["peer_notice"]["recipient_thread"].as_u64() == Some(target)
                && notices[0]["peer_notice"]["count"] == 1
                && notices[0]["peer_notice"]["reason"] == "deleted";
            (receipt_ok && notice_ok).then_some((read.json, rows, notices))
        });
    assert_eq!(
        peer_receipt_total(&persisted_read),
        1,
        "one deleted sender receipt after restart: {persisted_read}"
    );
    assert_eq!(
        persisted_rows[0]["id"], receipt_id,
        "the deleted receipt keeps its row identity after restart: {persisted_rows:?}"
    );
    assert_eq!(
        persisted_rows[0]["peer"]["recipient_thread"].as_u64(),
        Some(target)
    );
    assert!(
        persisted_notices[0]["peer_notice"]
            .get("retry_after_ms")
            .is_none_or(Value::is_null),
        "the persisted deletion notice keeps a null retry time: {:?}",
        persisted_notices[0]
    );
}

#[test]
fn b2_peer_queue_entries_are_immutable_and_user_entries_keep_behavior() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel hold active");
    wait_until("target busy", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let peer_sent = send(&agent, target, "immutable peer text");
    assert_eq!(peer_sent.code, Some(0), "peer send: {}", peer_sent.json);
    assert_eq!(peer_sent.json["status"], "queued");
    let peer_entry = peer_sent.json["queue_entry"].as_u64().expect("peer entry");
    let pid = peer_sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let user_a = host.send(target, "user a");
    let user_a_entry = user_a["queue_entry"].as_u64().expect("user a entry");
    let user_b = host.send(target, "user b");
    let user_b_entry = user_b["queue_entry"].as_u64().expect("user b entry");
    let snapshot = host.thread(target)["queue"].clone();
    let target_s = target.to_string();
    let peer_s = peer_entry.to_string();
    let user_a_s = user_a_entry.to_string();
    let user_b_s = user_b_entry.to_string();
    let assert_peer_immutable = |args: &[&str], label: &str| {
        let (code, json) = owner_call(&host, args);
        assert_eq!(code, Some(5), "{label} rejects peer entry: {json}");
        assert_eq!(
            json["error"]["code"], "invalid_state",
            "{label} uses invalid_state: {json}"
        );
        assert!(
            find_number(&json, -32005),
            "{label} carries RPC -32005: {json}"
        );
        assert_eq!(
            host.thread(target)["queue"],
            snapshot,
            "{label} must leave the queue unchanged"
        );
    };
    assert_peer_immutable(
        &["queue", "edit", &target_s, &peer_s, "tampered"],
        "queue edit",
    );
    assert_peer_immutable(&["queue", "remove", &target_s, &peer_s], "queue remove");
    assert_peer_immutable(&["queue", "send-now", &target_s, &peer_s], "queue send-now");
    let (edit_code, edit_json) = owner_call(
        &host,
        &["queue", "edit", &target_s, &user_a_s, "cancel edited user"],
    );
    assert_eq!(edit_code, Some(0), "user queue edit succeeds: {edit_json}");
    let after_edit = host.thread(target);
    assert_eq!(
        queue_entry(&after_edit, user_a_entry)["text"],
        "cancel edited user",
        "user entry text updated: {after_edit}"
    );
    let ids: Vec<Option<u64>> = after_edit["queue"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| entry["id"].as_u64())
        .collect();
    assert_eq!(
        ids,
        vec![Some(peer_entry), Some(user_a_entry), Some(user_b_entry)],
        "user edit preserves queue order"
    );
    let (remove_code, remove_json) = owner_call(&host, &["queue", "remove", &target_s, &user_b_s]);
    assert_eq!(
        remove_code,
        Some(0),
        "user queue remove succeeds: {remove_json}"
    );
    assert_eq!(
        remove_json["removed"], true,
        "user entry removed: {remove_json}"
    );
    let after_remove = host.thread(target);
    assert!(
        !after_remove["queue"].as_array().is_some_and(|queue| queue
            .iter()
            .any(|entry| entry["id"].as_u64() == Some(user_b_entry))),
        "removed user entry is gone: {after_remove}"
    );
    let (send_now_code, send_now_json) =
        owner_call(&host, &["queue", "send-now", &target_s, &user_a_s]);
    assert_eq!(
        send_now_code,
        Some(0),
        "user send-now succeeds: {send_now_json}"
    );
    assert_eq!(
        send_now_json["status"], "accepted",
        "user send-now accepted: {send_now_json}"
    );
    wait_until(
        "user send-now starts while peer stays queued",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let started_user = thread["messages"].as_array().is_some_and(|messages| {
                messages
                    .iter()
                    .filter(|message| {
                        message["kind"] == "user" && message["text"] == "cancel edited user"
                    })
                    .count()
                    == 1
            });
            let peer_still = thread["queue"].as_array().is_some_and(|queue| {
                queue.len() == 1 && queue[0]["id"].as_u64() == Some(peer_entry)
            });
            (started_user && peer_still && thread["status"] == "running").then_some(())
        },
    );
    let after_send_now = host.thread(target);
    let peer_after = queue_entry(&after_send_now, peer_entry);
    assert_eq!(peer_after["text"], "immutable peer text");
    assert_eq!(peer_after["peer"]["id"], pid);
    assert_eq!(peer_after["peer"]["status"], "queued");
    assert!(
        !after_send_now["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["peer"]["id"] == pid.as_str())
            }),
        "user send-now does not start the queued peer: {after_send_now}"
    );
}

#[test]
fn b2_rejection_reasons_are_exact_contract_values() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let loop_send = send(&agent, chat, "self loop");
    assert_eq!(
        loop_send.code,
        Some(5),
        "self target rejected: {}",
        loop_send.json
    );
    assert_eq!(error_code(&loop_send), "invalid_state");
    assert_eq!(
        loop_send.json["error"]["reason"], "loop",
        "loop reason is exact: {}",
        loop_send.json
    );
    assert!(
        find_number(&loop_send.json, -32005),
        "loop rejection carries RPC -32005: {}",
        loop_send.json
    );
    let loop_read = agent.read(chat);
    assert_eq!(
        loop_read.code,
        Some(0),
        "sender self read: {}",
        loop_read.json
    );
    assert_eq!(
        peer_receipt_total(&loop_read.json),
        0,
        "a rejected loop creates no receipt: {}",
        loop_read.json
    );
    assert!(
        host.thread(chat)["queue"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "a rejected loop creates no queue entry"
    );
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let first = send(&agent, target, "cancel rate 1");
    assert_eq!(first.code, Some(0), "first accepted send: {}", first.json);
    assert_eq!(first.json["status"], "started");
    wait_until("target busy for rate burst", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    for n in 2..=5 {
        let r = send(&agent, target, &format!("rate {n}"));
        assert_eq!(r.code, Some(0), "accepted send {n}: {}", r.json);
        assert_eq!(r.json["status"], "queued", "queued send {n}: {}", r.json);
    }
    wait_until("five sender receipts", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        (peer_receipt_total(&read.json) == 5).then_some(())
    });
    let before_queue = host.thread(target)["queue"].clone();
    let sixth = send(&agent, target, "rate sixth");
    assert_eq!(sixth.code, Some(5), "sixth send rejected: {}", sixth.json);
    assert_eq!(error_code(&sixth), "rate_limited");
    assert_eq!(
        sixth.json["error"]["reason"], "rate_limited",
        "rate limit reason is exact: {}",
        sixth.json
    );
    assert!(
        find_number(&sixth.json, -32014),
        "rate limit carries RPC -32014: {}",
        sixth.json
    );
    let retry = sixth.json["error"]["retry_after_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("retry_after_ms present: {}", sixth.json));
    assert!(
        (1..=60_000).contains(&retry),
        "retry_after_ms is positive and bounded: {retry}"
    );
    assert_eq!(
        sixth.json["error"]["limit"], 5,
        "limit reported: {}",
        sixth.json
    );
    assert_eq!(
        sixth.json["error"]["window_ms"], 60_000,
        "window reported: {}",
        sixth.json
    );
    assert_eq!(
        host.thread(target)["queue"],
        before_queue,
        "rate limit rejection leaves the queue unchanged"
    );
    let after_read = agent.read(chat);
    assert_eq!(
        after_read.code,
        Some(0),
        "sender self read: {}",
        after_read.json
    );
    assert_eq!(
        peer_receipt_total(&after_read.json),
        5,
        "rate limit rejection creates no receipt"
    );
    assert!(
        !host.thread(target)["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["text"] == "rate sixth")
            }),
        "rate limit rejection never prompts the recipient"
    );
}

#[test]
fn b2_drop_notices_coalesce_per_group_without_waking() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target_a = host.create_thread("codex", &layout.repo.join("a"));
    let target_b = host.create_thread("codex", &layout.repo.join("b"));
    host.send(target_a, "cancel hold notice a");
    host.send(target_b, "cancel hold notice b");
    wait_until("both targets busy", TIMEOUT, || {
        (host.thread(target_a)["status"] == "running"
            && host.thread(target_b)["status"] == "running")
            .then_some(())
    });
    let sender_before = host.thread(chat);
    let sender_active = sender_before["active_turn"].clone();
    let sender_turns = sender_before["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    for text in ["peer stop one", "peer stop two"] {
        let r = send(&agent, target_a, text);
        assert_eq!(r.code, Some(0), "queued send to A: {}", r.json);
        assert_eq!(r.json["status"], "queued");
    }
    let b_sent = send(&agent, target_b, "peer delete one");
    assert_eq!(b_sent.code, Some(0), "queued send to B: {}", b_sent.json);
    assert_eq!(b_sent.json["status"], "queued");
    owner_json(&host.profile, &["threads", "stop", &target_a.to_string()]);
    wait_until("target A stopped and idle", TIMEOUT, || {
        let thread = host.thread(target_a);
        (thread["status"] == "idle"
            && thread["active_turn"].is_null()
            && thread["queue"].as_array().is_none_or(Vec::is_empty))
        .then_some(())
    });
    let a_after_stop = host.thread(target_a);
    let a_turns = a_after_stop["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let stopped_notice = wait_until("coalesced stopped notice", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let notices = peer_notices(&read.json, chat, target_a, "stopped");
        (notices.len() == 1 && notices[0]["peer_notice"]["count"] == 2)
            .then_some(notices[0].clone())
    });
    let stopped = &stopped_notice["peer_notice"];
    assert_eq!(stopped["sender_thread"].as_u64(), Some(chat));
    assert_eq!(stopped["recipient_thread"].as_u64(), Some(target_a));
    assert_eq!(stopped["reason"], "stopped");
    assert_eq!(stopped["count"], 2, "two stopped drops coalesce: {stopped}");
    assert!(
        stopped.get("retry_after_ms").is_none_or(Value::is_null),
        "a stopped drop has no retry time: {stopped}"
    );
    let recipient_a = host.thread(target_a);
    let recipient_notices: Vec<Value> = recipient_a["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| {
            message["peer_notice"]["sender_thread"].as_u64() == Some(chat)
                && message["peer_notice"]["recipient_thread"].as_u64() == Some(target_a)
                && message["peer_notice"]["reason"] == "stopped"
        })
        .collect();
    assert_eq!(
        recipient_notices.len(),
        1,
        "recipient transcript keeps one coalesced stopped notice: {recipient_notices:?}"
    );
    assert_eq!(recipient_notices[0]["peer_notice"]["count"], 2);
    assert!(
        recipient_notices[0]["peer_notice"]
            .get("retry_after_ms")
            .is_none_or(Value::is_null)
    );
    assert_eq!(recipient_a["status"], "idle");
    assert!(recipient_a["active_turn"].is_null());
    assert_eq!(
        recipient_a["messages"].as_array().map(|messages| {
            messages
                .iter()
                .filter(|message| message["peer_notice"]["reason"] == "stopped")
                .count()
        }),
        Some(1),
        "the stopped notice starts no new turn: {recipient_a}"
    );
    assert_eq!(
        recipient_a["completed_turns"].as_array().map(Vec::len),
        Some(a_turns),
        "no extra turn was started by the notice"
    );
    owner_json(&host.profile, &["threads", "delete", &target_b.to_string()]);
    let deleted_notice = wait_until("deleted notice for recipient B", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let notices = peer_notices(&read.json, chat, target_b, "deleted");
        (notices.len() == 1).then_some(notices[0].clone())
    });
    let deleted = &deleted_notice["peer_notice"];
    assert_eq!(deleted["sender_thread"].as_u64(), Some(chat));
    assert_eq!(deleted["recipient_thread"].as_u64(), Some(target_b));
    assert_eq!(deleted["reason"], "deleted");
    assert_eq!(deleted["count"], 1);
    assert!(
        deleted.get("retry_after_ms").is_none_or(Value::is_null),
        "a deleted drop has no retry time: {deleted}"
    );
    let read = agent.read(chat);
    assert_eq!(read.code, Some(0), "sender self read: {}", read.json);
    assert_eq!(peer_notices(&read.json, chat, target_a, "stopped").len(), 1);
    assert_eq!(peer_notices(&read.json, chat, target_b, "deleted").len(), 1);
    let sender_after = host.thread(chat);
    assert_eq!(
        sender_after["active_turn"], sender_active,
        "notices do not replace the sender's active turn"
    );
    assert_eq!(
        sender_after["completed_turns"].as_array().map(Vec::len),
        Some(sender_turns),
        "notices start no sender turn"
    );
    assert!(
        sender_after["queue"].as_array().is_none_or(Vec::is_empty),
        "notices schedule no sender queue work"
    );
}

#[test]
fn b2_rate_limit_notices_coalesce_with_latest_retry_time() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel hold rate notice");
    wait_until("target busy for rate notices", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    for n in 1..=5 {
        let r = send(&agent, target, &format!("rate notice {n}"));
        assert_eq!(r.code, Some(0), "accepted send {n}: {}", r.json);
        assert_eq!(
            r.json["status"], "queued",
            "the held recipient already has a running turn, so admission {n} queues: {}",
            r.json
        );
    }
    wait_until("five sender receipts", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        (peer_receipt_total(&read.json) == 5).then_some(())
    });
    let sender_before = host.thread(chat);
    let sender_active = sender_before["active_turn"].clone();
    let sender_turns = sender_before["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let target_before = host.thread(target);
    let target_active = target_before["active_turn"].clone();
    let target_turns = target_before["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let target_queue = target_before["queue"].clone();
    let sixth = send(&agent, target, "rate notice sixth");
    assert_eq!(sixth.code, Some(5), "sixth rejected: {}", sixth.json);
    assert_eq!(error_code(&sixth), "rate_limited");
    let sixth_retry = sixth.json["error"]["retry_after_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("sixth retry time: {}", sixth.json));
    let seventh = send(&agent, target, "rate notice seventh");
    assert_eq!(seventh.code, Some(5), "seventh rejected: {}", seventh.json);
    assert_eq!(error_code(&seventh), "rate_limited");
    let latest_retry = seventh.json["error"]["retry_after_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("seventh retry time: {}", seventh.json));
    assert!(
        (1..=60_000).contains(&sixth_retry) && (1..=60_000).contains(&latest_retry),
        "the bounded retry times are reported: {sixth_retry}, {latest_retry}"
    );
    let notice = wait_until("coalesced rate-limited notice", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let notices = peer_notices(&read.json, chat, target, "rate_limited");
        (notices.len() == 1
            && notices[0]["peer_notice"]["count"] == 2
            && notices[0]["peer_notice"]["retry_after_ms"].as_u64() == Some(latest_retry))
        .then_some(notices[0].clone())
    });
    let rate = &notice["peer_notice"];
    assert_eq!(rate["sender_thread"].as_u64(), Some(chat));
    assert_eq!(rate["recipient_thread"].as_u64(), Some(target));
    assert_eq!(rate["reason"], "rate_limited");
    assert_eq!(rate["count"], 2, "two throttles coalesce: {rate}");
    assert_eq!(
        rate["retry_after_ms"].as_u64(),
        Some(latest_retry),
        "the coalesced notice keeps the latest throttle retry time: {rate}"
    );
    assert!(
        (1..=60_000).contains(&rate["retry_after_ms"].as_u64().expect("retry")),
        "the notice retry time is bounded: {rate}"
    );
    let sender_after = host.thread(chat);
    assert_eq!(
        sender_after["active_turn"], sender_active,
        "the notice does not replace the sender's active turn"
    );
    assert_eq!(
        sender_after["completed_turns"].as_array().map(Vec::len),
        Some(sender_turns),
        "the notice starts no sender turn"
    );
    assert!(
        sender_after["queue"].as_array().is_none_or(Vec::is_empty),
        "the notice schedules no sender queue work"
    );
    let target_after = host.thread(target);
    assert_eq!(
        target_after["status"], "running",
        "the notice leaves the recipient turn running: {target_after}"
    );
    assert_eq!(
        target_after["active_turn"], target_active,
        "the notice does not start or replace a recipient turn"
    );
    assert_eq!(
        target_after["completed_turns"].as_array().map(Vec::len),
        Some(target_turns),
        "the notice completes no recipient turn"
    );
    assert_eq!(
        target_after["queue"], target_queue,
        "the notice schedules no recipient queue work"
    );
    assert!(
        !target_after["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["text"] == "rate notice sixth" || message["text"] == "rate notice seventh"
            })
        }),
        "throttled requests never prompt the recipient: {target_after}"
    );
    let read = agent.read(chat);
    assert_eq!(read.code, Some(0), "sender self read: {}", read.json);
    assert_eq!(
        peer_receipt_total(&read.json),
        5,
        "throttled requests create no new receipt"
    );
}

#[test]
fn b2_restart_keeps_queue_paused_until_resume_once() {
    let dir = scratch();
    let layout = tree(dir.path());
    let mut host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    rename_thread(&host, chat, "RESTART_SENDER_TITLE");
    let target = host.create_thread("codex", &layout.repo.join("child"));
    host.send(target, "cancel hold restart");
    wait_until("target busy before restart", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let sent = send(&agent, target, "peer survives restart");
    assert_eq!(sent.code, Some(0), "queued peer send: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "peer queues: {}", sent.json);
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer queue entry");
    let queued = wait_until("queued sender receipt before restart", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();
    let before_stop = host.thread(target);
    let origin_snapshot = queue_entry(&before_stop, peer_entry)["origin"].clone();
    assert_eq!(origin_snapshot["kind"], "agent");
    assert_eq!(origin_snapshot["thread"].as_u64(), Some(chat));
    assert_eq!(origin_snapshot["title"], "RESTART_SENDER_TITLE");
    assert_eq!(origin_snapshot["role"], Value::Null);
    assert_eq!(origin_snapshot["agent"], "opencode");
    let queued_before = queue_entry(&before_stop, peer_entry);
    assert_eq!(queued_before["peer"]["id"], pid);
    assert_eq!(queued_before["peer"]["status"], "queued");
    host.restart();
    let paused = wait_until("paused queue after graceful restart", TIMEOUT, || {
        let thread = host.thread(target);
        let same_entry = thread["queue"].as_array().is_some_and(|queue| {
            queue.len() == 1
                && queue[0]["id"].as_u64() == Some(peer_entry)
                && queue[0]["peer"]["id"] == pid.as_str()
                && queue[0]["peer"]["status"] == "queued"
                && queue[0]["origin"] == origin_snapshot
        });
        (thread["status"] == "idle" && thread["dispatch_paused"] == true && same_entry)
            .then_some(thread)
    });
    assert_eq!(
        user_prompt_count(&paused, "peer survives restart"),
        0,
        "the queued peer must not be prompted on restart: {paused}"
    );
    assert!(
        peer_rows_in_thread(&paused, &pid).is_empty(),
        "no recipient peer prompt exists while paused: {paused}"
    );
    // Re-start the sender's launcher loop so the sender can read its own transcript.
    let reattach = host.send(chat, "cancel reattach sender");
    assert_eq!(reattach["status"], "started", "sender reattach: {reattach}");
    wait_until("sender running after restart", TIMEOUT, || {
        (host.thread(chat)["status"] == "running").then_some(())
    });
    let persisted = wait_until("queued receipt survives restart", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["id"] == receipt_id && rows[0]["peer"]["status"] == "queued")
            .then_some(rows[0].clone())
    });
    assert_eq!(persisted["peer"]["direction"], "outgoing");
    assert_eq!(persisted["peer"]["recipient_thread"].as_u64(), Some(target));
    assert!(peer_reason_is_empty(&persisted["peer"]));
    let still_paused = host.thread(target);
    assert_eq!(
        still_paused["status"], "idle",
        "recipient stays idle: {still_paused}"
    );
    assert_eq!(
        still_paused["dispatch_paused"], true,
        "recipient stays paused until explicit resume: {still_paused}"
    );
    assert_eq!(
        still_paused["queue"].as_array().and_then(|queue| {
            (queue.len() == 1 && queue[0]["id"].as_u64() == Some(peer_entry)).then_some(1)
        }),
        Some(1),
        "queued peer entry remains paused: {still_paused}"
    );
    assert!(
        peer_rows_in_thread(&still_paused, &pid).is_empty(),
        "reading the sender receipt must not wake the recipient: {still_paused}"
    );
    let resumed = host.send(target, "resume target dispatch");
    assert_eq!(
        resumed["status"], "started",
        "explicit resume starts: {resumed}"
    );
    let settled = wait_until("peer delivered once after explicit resume", TIMEOUT, || {
        let thread = host.thread(target);
        let incoming = peer_rows_in_thread(&thread, &pid);
        let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
        let read = agent.read(chat);
        let delivered = if read.code == Some(0) {
            let rows = peer_receipt_rows(&read.json, &pid);
            rows.len() == 1 && rows[0]["peer"]["status"] == "delivered"
        } else {
            false
        };
        (incoming.len() == 1
            && incoming[0]["peer"]["direction"] == "incoming"
            && queue_empty
            && user_prompt_count(&thread, "resume target dispatch") == 1
            && thread["status"] == "idle"
            && delivered)
            .then_some(thread)
    });
    let incoming = peer_rows_in_thread(&settled, &pid);
    assert_eq!(
        incoming.len(),
        1,
        "exactly one incoming peer prompt after explicit resume: {incoming:?}"
    );
    assert_eq!(incoming[0]["peer"]["id"], pid);
    assert_eq!(incoming[0]["peer"]["direction"], "incoming");
    assert_eq!(
        incoming[0]["peer"]["recipient_thread"].as_u64(),
        Some(target)
    );
    assert_eq!(incoming[0]["origin"], origin_snapshot);
    let incoming_turn = incoming[0]["turn"].as_u64().expect("recipient turn id");
    let final_read = agent.read(chat);
    assert_eq!(
        final_read.code,
        Some(0),
        "sender self read: {}",
        final_read.json
    );
    let rows = peer_receipt_rows(&final_read.json, &pid);
    assert_eq!(
        rows.len(),
        1,
        "reconciliation keeps one sender receipt: {rows:?}"
    );
    assert_eq!(
        rows[0]["id"], receipt_id,
        "the original sender receipt row updates in place: {rows:?}"
    );
    assert_eq!(rows[0]["peer"]["status"], "delivered");
    assert_eq!(rows[0]["peer"]["recipient_thread"].as_u64(), Some(target));
    assert_eq!(
        rows[0]["peer"]["turn"].as_u64(),
        Some(incoming_turn),
        "sender receipt carries the matching recipient turn id: {}",
        rows[0]
    );
    assert!(peer_reason_is_empty(&rows[0]["peer"]));
    assert_eq!(
        user_prompt_count(&settled, "resume target dispatch"),
        1,
        "the explicit resume prompt runs once: {settled}"
    );
    assert_eq!(
        user_prompt_count(&settled, "peer survives restart"),
        1,
        "the peer prompt runs once: {settled}"
    );
    assert!(
        settled["queue"].as_array().is_none_or(Vec::is_empty),
        "the queue drains after resume: {settled}"
    );
}

#[test]
fn b2c_admission_store_failure_leaves_no_state_and_preserves_rate_slot() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2c-admission.marker");
    let release = dir.path().join("b2c-admission.release");
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker.display(),
            release.display()
        ),
    );
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let held = host.send(target, "hold target busy for admission failure");
    assert_eq!(held["status"], "started", "target starts held turn: {held}");
    wait_marker(&marker, "prompt:hold target busy for admission failure");
    wait_until("target running for admission failure", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let target_before = host.thread(target);
    let marker_before = std::fs::read_to_string(&marker).unwrap_or_default();
    let sender_before = sender_agent.read(sender_chat);
    assert_eq!(
        sender_before.code,
        Some(0),
        "sender self read before failure: {}",
        sender_before.json
    );
    let receipts_before = peer_receipt_total(&sender_before.json);

    let failed = {
        let _block = StoreWriteBlock::new(&host.profile);
        send(&sender_agent, target, "admission store fail payload")
    };
    assert_eq!(
        failed.code,
        Some(5),
        "admission persistence failure returns exit 5: {} / {}",
        failed.json,
        failed.stderr
    );
    assert_eq!(
        error_code(&failed),
        "store_error",
        "admission persistence failure uses store_error: {}",
        failed.json
    );
    assert!(
        find_number(&failed.json, -32008),
        "admission failure carries RPC -32008: {}",
        failed.json
    );
    assert!(
        failed.json.get("peer_message_id").is_none(),
        "failed admission has no peer receipt id: {}",
        failed.json
    );

    let target_after = host.thread(target);
    assert_eq!(
        target_after["queue"], target_before["queue"],
        "failed admission leaves the recipient queue unchanged: {target_after}"
    );
    assert_eq!(
        target_after["messages"], target_before["messages"],
        "failed admission adds no recipient prompt: {target_after}"
    );
    assert_eq!(
        target_after["status"], "running",
        "the held recipient turn is not interrupted: {target_after}"
    );
    let marker_after = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        marker_after, marker_before,
        "failed admission starts no adapter work"
    );
    let sender_after = sender_agent.read(sender_chat);
    assert_eq!(
        sender_after.code,
        Some(0),
        "sender self read after failure: {}",
        sender_after.json
    );
    assert_eq!(
        peer_receipt_total(&sender_after.json),
        receipts_before,
        "failed admission creates no sender receipt: {}",
        sender_after.json
    );
    assert!(
        !sender_after.json["thread"]["messages"]
            .as_array()
            .is_some_and(|messages| messages
                .iter()
                .any(|message| message["text"] == "admission store fail payload")),
        "failed admission adds no sender transcript row: {}",
        sender_after.json
    );

    for n in 1..=5 {
        let accepted = send(
            &sender_agent,
            target,
            &format!("cancel rate slot after store failure {n}"),
        );
        assert_eq!(
            accepted.code,
            Some(0),
            "the failed admission spends no rate slot ({n}): {}",
            accepted.json
        );
        assert_eq!(
            accepted.json["status"], "queued",
            "the busy recipient queues admission {n}: {}",
            accepted.json
        );
    }
    let sixth = send(
        &sender_agent,
        target,
        "cancel rate slot after store failure six",
    );
    assert_eq!(
        sixth.code,
        Some(5),
        "sixth accepted-window send is rate limited: {}",
        sixth.json
    );
    assert_eq!(error_code(&sixth), "rate_limited");
    assert!(find_number(&sixth.json, -32014));
    let retry = sixth.json["error"]["retry_after_ms"]
        .as_u64()
        .expect("bounded retry time");
    assert!(
        (1..=60_000).contains(&retry),
        "retry after failure is positive and bounded: {retry}"
    );
    let final_read = sender_agent.read(sender_chat);
    assert_eq!(
        final_read.code,
        Some(0),
        "sender final read: {}",
        final_read.json
    );
    assert_eq!(
        peer_receipt_total(&final_read.json),
        receipts_before + 5,
        "the failed admission leaves no receipt among the five accepted sends: {}",
        final_read.json
    );
    assert!(
        !std::fs::read_to_string(&marker)
            .unwrap_or_default()
            .contains("admission store fail payload"),
        "the failed admission payload never reaches the adapter"
    );
}

#[test]
fn b2c_failed_queued_dispatch_keeps_entry_and_receipt_without_prompt() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2c-dispatch.marker");
    let release = dir.path().join("b2c-dispatch.release");
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker.display(),
            release.display()
        ),
    );
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let active = host.send(target, "hold active before failed dispatch");
    assert_eq!(active["status"], "started", "active turn starts: {active}");
    wait_marker(&marker, "prompt:hold active before failed dispatch");
    wait_until("target running before queued peer", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let sent = send(
        &sender_agent,
        target,
        "peer admitted before failed dispatch",
    );
    assert_eq!(
        sent.code,
        Some(0),
        "busy target admitted the peer: {}",
        sent.json
    );
    assert_eq!(sent.json["status"], "queued", "peer queues: {}", sent.json);
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer queue entry");
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("sender receipt queued before dispatch", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();
    let before_release = host.thread(target);
    let queued_row = queue_entry(&before_release, peer_entry);
    assert_eq!(queued_row["peer"]["id"], pid);
    assert_eq!(queued_row["peer"]["status"], "queued");

    let block = StoreWriteBlock::new(&host.profile);
    std::fs::write(&release, b"release").expect("release active prompt");
    let after = wait_until(
        "active turn finishes while peer dispatch cannot persist",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let finished = thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.len() == 1);
            let peer_still_queued = thread["queue"].as_array().is_some_and(|queue| {
                queue.len() == 1
                    && queue[0]["id"].as_u64() == Some(peer_entry)
                    && queue[0]["peer"]["id"] == pid.as_str()
                    && queue[0]["peer"]["status"] == "queued"
            });
            (finished && peer_still_queued).then_some(thread)
        },
    );
    assert_eq!(
        after["status"], "idle",
        "failed dispatch leaves the recipient idle: {after}"
    );
    assert!(
        after["active_turn"].is_null(),
        "failed dispatch starts no recipient turn: {after}"
    );
    assert_eq!(
        after["completed_turns"].as_array().map(Vec::len),
        Some(1),
        "the running turn finishes, but the failed queued peer does not run: {after}"
    );
    let queued_after = queue_entry(&after, peer_entry);
    assert_eq!(queued_after["peer"]["id"], pid);
    assert_eq!(queued_after["peer"]["status"], "queued");
    assert!(
        peer_rows_in_thread(&after, &pid).is_empty(),
        "failed dispatch adds no incoming peer prompt: {after}"
    );
    assert!(
        !after["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "peer admitted before failed dispatch")
        }),
        "the admitted peer text is not placed in the recipient transcript: {after}"
    );
    let marker_after = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(
        !marker_after.contains("prompt:peer admitted before failed dispatch"),
        "failed dispatch sends zero adapter prompts: {marker_after}"
    );
    assert_eq!(
        marker_after
            .matches("prompt:hold active before failed dispatch")
            .count(),
        1,
        "only the original active prompt reaches the adapter: {marker_after}"
    );
    let sender_after = wait_until("sender receipt remains queued together", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["id"] == receipt_id && rows[0]["peer"]["status"] == "queued")
            .then_some(rows[0].clone())
    });
    assert_eq!(sender_after["peer"]["direction"], "outgoing");
    assert_eq!(
        sender_after["peer"]["recipient_thread"].as_u64(),
        Some(target)
    );
    assert!(peer_reason_is_empty(&sender_after["peer"]));
    drop(block);
}

#[test]
fn b2c_idle_admission_store_failure_starts_no_work_and_retry_delivers() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2c-idle.marker");
    let release = dir.path().join("b2c-idle.release");
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker.display(),
            release.display()
        ),
    );
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let target_before = host.thread(target);
    assert_eq!(
        target_before["status"], "idle",
        "idle recipient before admission: {target_before}"
    );
    let marker_before = std::fs::read_to_string(&marker).unwrap_or_default();
    let sender_before = sender_agent.read(sender_chat);
    assert_eq!(
        sender_before.code,
        Some(0),
        "sender self read before failure: {}",
        sender_before.json
    );
    let receipts_before = peer_receipt_total(&sender_before.json);

    let failed = {
        let _block = StoreWriteBlock::new(&host.profile);
        send(&sender_agent, target, "idle admission store fail payload")
    };
    assert_eq!(
        failed.code,
        Some(5),
        "idle admission persistence failure returns exit 5: {} / {}",
        failed.json,
        failed.stderr
    );
    assert_eq!(error_code(&failed), "store_error", "{}", failed.json);
    assert!(find_number(&failed.json, -32008), "{}", failed.json);
    assert!(failed.json.get("peer_message_id").is_none());

    let target_after = host.thread(target);
    assert_eq!(target_after["status"], "idle", "{target_after}");
    assert!(
        target_after["active_turn"].is_null(),
        "failed idle admission starts no recipient turn: {target_after}"
    );
    assert_eq!(target_after["queue"], target_before["queue"]);
    assert_eq!(target_after["messages"], target_before["messages"]);
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap_or_default(),
        marker_before,
        "failed idle admission starts no adapter work"
    );
    let sender_after = sender_agent.read(sender_chat);
    assert_eq!(
        peer_receipt_total(&sender_after.json),
        receipts_before,
        "failed idle admission creates no sender receipt: {}",
        sender_after.json
    );

    let retry = send(&sender_agent, target, "idle admission store fail payload");
    assert_eq!(retry.code, Some(0), "retry after recovery: {}", retry.json);
    assert_eq!(retry.json["status"], "started", "{}", retry.json);
    assert!(retry.json["queue_entry"].is_null(), "{}", retry.json);
    let pid = retry.json["peer_message_id"]
        .as_str()
        .expect("retry peer id")
        .to_owned();
    wait_marker(&marker, "prompt:idle admission store fail payload");
    let delivered = wait_until("retried idle admission delivered", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "delivered").then_some(rows[0].clone())
    });
    assert!(
        delivered["peer"]["turn"].is_u64(),
        "delivered receipt carries the recipient turn: {delivered}"
    );
    assert_eq!(
        peer_rows_in_thread(&host.thread(target), &pid).len(),
        1,
        "exactly one recipient prompt after retry"
    );

    // The failed attempt spent no slot, so the retry plus four more fill the window.
    for n in 2..=5 {
        let accepted = send(&sender_agent, target, &format!("idle admission slot {n}"));
        assert_eq!(
            accepted.code,
            Some(0),
            "accepted send {n} inside the window: {}",
            accepted.json
        );
    }
    let sixth = send(&sender_agent, target, "idle admission slot six");
    assert_eq!(error_code(&sixth), "rate_limited", "{}", sixth.json);
}

#[test]
fn b2c_failed_dispatch_retries_and_reloads_without_duplicate_delivery() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2c-retry.marker");
    let release = dir.path().join("b2c-retry.release");
    let mut host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker.display(),
            release.display()
        ),
    );
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let active = host.send(target, "hold active before retried dispatch");
    assert_eq!(active["status"], "started", "active turn starts: {active}");
    wait_marker(&marker, "prompt:hold active before retried dispatch");
    wait_until("target running before retried peer", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let sent = send(&sender_agent, target, "peer retried after failed dispatch");
    assert_eq!(sent.code, Some(0), "busy target admits: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "{}", sent.json);
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer queue entry");
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("sender receipt queued before failure", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();

    let block = StoreWriteBlock::new(&host.profile);
    std::fs::write(&release, b"release").expect("release active prompt");
    wait_until("failed dispatch leaves the peer queued", TIMEOUT, || {
        let thread = host.thread(target);
        let finished = thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.len() == 1);
        let still_queued = thread["queue"]
            .as_array()
            .is_some_and(|queue| queue.len() == 1 && queue[0]["peer"]["id"] == pid.as_str());
        (finished && still_queued).then_some(())
    });
    drop(block);

    // Reload while paused: the admitted peer and its receipt survive unchanged.
    host.restart();
    let paused = wait_until("paused peer survives reload", TIMEOUT, || {
        let thread = host.thread(target);
        let same_entry = queue_entry(&thread, peer_entry)["peer"]["id"] == pid.as_str();
        (thread["status"] == "idle"
            && thread["dispatch_paused"] == true
            && same_entry
            && peer_rows_in_thread(&thread, &pid).is_empty())
        .then_some(thread)
    });
    assert_eq!(
        paused["completed_turns"].as_array().map(Vec::len),
        Some(1),
        "the finished turn survives reload: {paused}"
    );
    let reattach = host.send(sender_chat, "cancel reattach sender");
    assert_eq!(reattach["status"], "started", "sender reattach: {reattach}");
    wait_until("sender running after reload", TIMEOUT, || {
        (host.thread(sender_chat)["status"] == "running").then_some(())
    });
    let reloaded_receipt = wait_until("receipt still queued after reload", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["id"] == receipt_id && rows[0]["peer"]["status"] == "queued")
            .then_some(rows[0].clone())
    });
    assert!(peer_reason_is_empty(&reloaded_receipt["peer"]));

    // Retry by explicit owner send: the admitted peer starts once and settles in place.
    let resumed = host.send(target, "resume after failed dispatch");
    assert_eq!(resumed["status"], "started", "explicit resume: {resumed}");
    let settled = wait_until("retried peer delivered once", TIMEOUT, || {
        let thread = host.thread(target);
        let incoming = peer_rows_in_thread(&thread, &pid);
        let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
        let read = sender_agent.read(sender_chat);
        let delivered = read.code == Some(0) && {
            let rows = peer_receipt_rows(&read.json, &pid);
            rows.len() == 1 && rows[0]["peer"]["status"] == "delivered"
        };
        (incoming.len() == 1 && queue_empty && thread["status"] == "idle" && delivered)
            .then_some(thread)
    });
    let incoming = peer_rows_in_thread(&settled, &pid);
    let incoming_turn = incoming[0]["turn"].as_u64().expect("recipient turn id");
    let delivered_read = sender_agent.read(sender_chat);
    let rows = peer_receipt_rows(&delivered_read.json, &pid);
    assert_eq!(rows.len(), 1, "one sender receipt after retry: {rows:?}");
    assert_eq!(rows[0]["id"], receipt_id, "receipt updates in place");
    assert_eq!(rows[0]["peer"]["turn"].as_u64(), Some(incoming_turn));

    // Reload after delivery: the completed peer is not dispatched again.
    host.restart();
    let reloaded = wait_until("delivered peer survives second reload", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && peer_rows_in_thread(&thread, &pid).len() == 1
            && thread["queue"].as_array().is_none_or(Vec::is_empty))
        .then_some(thread)
    });
    assert_eq!(
        peer_rows_in_thread(&reloaded, &pid)[0]["turn"].as_u64(),
        Some(incoming_turn),
        "reload keeps the original recipient turn: {reloaded}"
    );
    let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        marker_text
            .matches("prompt:peer retried after failed dispatch")
            .count(),
        1,
        "the retried peer reaches the adapter exactly once: {marker_text}"
    );
}

#[test]
fn b2d_stop_during_send_now_cancellation_drops_peers_and_keeps_user_handoff() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2d-cancel.marker");
    let release = dir.path().join("b2d-cancel.release");
    let proxy_dir = dir.path().join("b2d-proxy");
    std::fs::create_dir_all(&proxy_dir).expect("proxy directory");
    let cancels = proxy_dir.join("cancels");
    let proxy = dir.path().join("b2d-cancel-proxy.sh");
    let script = format!(
        "#!/bin/sh\n\
DIR='{dir}'\n\
rm -f \"$DIR/fixture.in\" \"$DIR/cancels\"\n\
mkfifo \"$DIR/fixture.in\"\n\
'{fixture}' --mode prompt-marker --marker-file '{marker}' --prompt-release-file '{release}' < \"$DIR/fixture.in\" &\n\
FIXTURE_PID=$!\n\
while IFS= read -r line; do\n\
  case \"$line\" in\n\
    *session/cancel*) printf '%s\\n' cancel >> \"$DIR/cancels\" ;;\n\
  esac\n\
  printf '%s\\n' \"$line\"\n\
done > \"$DIR/fixture.in\"\n\
wait \"$FIXTURE_PID\"\n\
exit $?\n",
        dir = proxy_dir.display(),
        fixture = FIXTURE,
        marker = marker.display(),
        release = release.display(),
    );
    std::fs::write(&proxy, script).expect("write cancel proxy");
    std::fs::set_permissions(&proxy, std::fs::Permissions::from_mode(0o755)).expect("proxy mode");
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent =
        Agent::install_with_command(&host, "codex", "target", &format!("'{}'", proxy.display()));
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let active = host.send(target, "hold active for send now stop");
    assert_eq!(active["status"], "started", "active turn starts: {active}");
    wait_marker(&marker, "prompt:hold active for send now stop");
    wait_until("target running before send now", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let user = host.send(target, "selected user handoff");
    assert_eq!(user["status"], "queued", "selected user queues: {user}");
    let user_entry = user["queue_entry"].as_u64().expect("selected user entry");
    let sent = send(&sender_agent, target, "peer dropped during send now stop");
    assert_eq!(sent.code, Some(0), "peer queues: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "peer queues: {}", sent.json);
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer queue entry");
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("queued peer receipt before send now", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();
    let before_send_now = host.thread(target);
    let queue_ids: Vec<Option<u64>> = before_send_now["queue"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| entry["id"].as_u64())
        .collect();
    assert_eq!(
        queue_ids,
        vec![Some(user_entry), Some(peer_entry)],
        "selected user precedes the queued peer: {before_send_now}"
    );

    let target_s = target.to_string();
    let user_s = user_entry.to_string();
    let (send_now_code, send_now_json) =
        owner_call(&host, &["queue", "send-now", &target_s, &user_s]);
    assert_eq!(
        send_now_code,
        Some(0),
        "Send now accepts the user entry: {send_now_json}"
    );
    assert_eq!(send_now_json["status"], "accepted");
    assert_eq!(
        host.thread(target)["status"],
        "cancelling",
        "Send now enters the cancellation barrier"
    );
    wait_until("first cancellation reaches the adapter", TIMEOUT, || {
        (count_cancellations(&cancels) == 1).then_some(())
    });

    let (stop_code, stop_json) = owner_call(&host, &["threads", "stop", &target_s]);
    assert_eq!(stop_code, Some(0), "explicit Stop succeeds: {stop_json}");
    assert_eq!(
        stop_json["status"], "cancelling",
        "explicit Stop keeps the in-flight cancellation: {stop_json}"
    );
    let (repeat_code, repeat_json) = owner_call(&host, &["threads", "stop", &target_s]);
    assert_eq!(
        repeat_code,
        Some(0),
        "repeat Stop is accepted: {repeat_json}"
    );
    assert_eq!(
        repeat_json["status"], "cancelling",
        "repeat Stop keeps the in-flight cancellation: {repeat_json}"
    );
    let dropped = wait_until("peer dropped during Send now cancellation", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1
            && rows[0]["id"] == receipt_id
            && rows[0]["peer"]["status"] == "dropped"
            && rows[0]["peer"]["reason"] == "stopped")
            .then_some(rows[0].clone())
    });
    assert_eq!(dropped["peer"]["direction"], "outgoing");
    assert_eq!(dropped["peer"]["recipient_thread"].as_u64(), Some(target));
    let during_cancel = host.thread(target);
    let during_queue: Vec<Option<u64>> = during_cancel["queue"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| entry["id"].as_u64())
        .collect();
    assert_eq!(
        during_queue,
        vec![Some(user_entry)],
        "Stop drops only the peer and keeps the selected user handoff: {during_cancel}"
    );
    assert_eq!(
        during_cancel["pending_send_now"].as_u64(),
        Some(user_entry),
        "the selected user handoff remains selected: {during_cancel}"
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "explicit Stop and its repeat send no additional adapter cancellation"
    );
    let sender_read = sender_agent.read(sender_chat);
    assert_eq!(
        sender_read.code,
        Some(0),
        "sender read: {}",
        sender_read.json
    );
    let sender_notices = peer_notices(&sender_read.json, sender_chat, target, "stopped");
    assert_eq!(
        sender_notices.len(),
        1,
        "one sender stopped notice for the dropped peer: {sender_notices:?}"
    );
    assert_eq!(sender_notices[0]["peer_notice"]["count"], 1);
    assert!(
        sender_notices[0]["peer_notice"]
            .get("retry_after_ms")
            .is_none_or(Value::is_null)
    );
    let recipient_notices: Vec<Value> = during_cancel["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| {
            message["peer_notice"]["sender_thread"].as_u64() == Some(sender_chat)
                && message["peer_notice"]["recipient_thread"].as_u64() == Some(target)
                && message["peer_notice"]["reason"] == "stopped"
        })
        .collect();
    assert_eq!(
        recipient_notices.len(),
        1,
        "one recipient stopped notice for the dropped peer: {recipient_notices:?}"
    );
    assert_eq!(recipient_notices[0]["peer_notice"]["count"], 1);

    std::fs::write(&release, b"release").expect("release held active prompt");
    let settled = wait_until("selected user handoff completes", TIMEOUT, || {
        let thread = host.thread(target);
        let done = thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.len() == 2);
        let selected_once = user_prompt_count(&thread, "selected user handoff") == 1;
        let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
        (thread["status"] == "idle" && done && selected_once && queue_empty).then_some(thread)
    });
    let outcomes: Vec<String> = settled["completed_turns"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|turn| turn["outcome"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        outcomes,
        vec!["cancelled".to_owned(), "completed".to_owned()],
        "one cancellation then the selected user turn completes: {settled}"
    );
    assert_eq!(
        user_prompt_count(&settled, "selected user handoff"),
        1,
        "the selected user prompt runs exactly once: {settled}"
    );
    assert!(
        peer_rows_in_thread(&settled, &pid).is_empty(),
        "the dropped peer never reaches the recipient transcript: {settled}"
    );
    assert!(
        !settled["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "peer dropped during send now stop")
        }),
        "the dropped peer text never runs: {settled}"
    );
    let marker_after = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        marker_after.matches("prompt:selected user handoff").count(),
        1,
        "the adapter receives the selected user prompt once: {marker_after}"
    );
    assert!(
        !marker_after.contains("prompt:peer dropped during send now stop"),
        "the adapter never receives the dropped peer: {marker_after}"
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "the whole sequence sends exactly one cancellation"
    );
    let final_read = sender_agent.read(sender_chat);
    assert_eq!(
        final_read.code,
        Some(0),
        "sender final read: {}",
        final_read.json
    );
    let rows = peer_receipt_rows(&final_read.json, &pid);
    assert_eq!(rows.len(), 1, "one settled dropped peer receipt: {rows:?}");
    assert_eq!(rows[0]["id"], receipt_id);
    assert_eq!(rows[0]["peer"]["status"], "dropped");
    assert_eq!(rows[0]["peer"]["reason"], "stopped");
    let final_notices = peer_notices(&final_read.json, sender_chat, target, "stopped");
    assert_eq!(final_notices.len(), 1);
    assert_eq!(final_notices[0]["peer_notice"]["count"], 1);
}

#[test]
fn b2d_parent_subagents_stop_during_send_now_drops_peers_and_keeps_handoff() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2d-parent.marker");
    let release = dir.path().join("b2d-parent.release");
    let proxy_dir = dir.path().join("b2d-parent-proxy");
    std::fs::create_dir_all(&proxy_dir).expect("proxy directory");
    let cancels = proxy_dir.join("cancels");
    let proxy = dir.path().join("b2d-parent-cancel-proxy.sh");
    let script = format!(
        "#!/bin/sh\n\
DIR='{dir}'\n\
rm -f \"$DIR/fixture.in\" \"$DIR/cancels\"\n\
mkfifo \"$DIR/fixture.in\"\n\
'{fixture}' --mode prompt-marker --marker-file '{marker}' --prompt-release-file '{release}' < \"$DIR/fixture.in\" &\n\
FIXTURE_PID=$!\n\
while IFS= read -r line; do\n\
  case \"$line\" in\n\
    *session/cancel*) printf '%s\\n' cancel >> \"$DIR/cancels\" ;;\n\
  esac\n\
  printf '%s\\n' \"$line\"\n\
done > \"$DIR/fixture.in\"\n\
wait \"$FIXTURE_PID\"\n\
exit $?\n",
        dir = proxy_dir.display(),
        fixture = FIXTURE,
        marker = marker.display(),
        release = release.display(),
    );
    std::fs::write(&proxy, script).expect("write parent cancel proxy");
    std::fs::set_permissions(&proxy, std::fs::Permissions::from_mode(0o755))
        .expect("parent proxy mode");
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.send",
            "threads.read",
            "threads.resolve",
            "threads.list",
            "queue.list",
            "queue.send_now",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
            "subagents.create",
            "subagents.send",
            "subagents.stop",
        ],
    );
    let _child_agent =
        Agent::install_with_command(&host, "codex", "child", &format!("'{}'", proxy.display()));
    let (parent_agent, parent_chat) = Agent::start(&host, "opencode", "parent", &layout.repo);
    let created = parent_agent.call("subagents create codex 'Parent Child'");
    assert_eq!(
        created.code,
        Some(0),
        "parent creates child: {}",
        created.json
    );
    let child = created.json["thread"]["id"].as_u64().expect("child id");
    let active = parent_agent.call(&format!(
        "subagents send {child} 'hold active for parent stop'"
    ));
    wait_marker(&marker, "prompt:hold active for parent stop");
    wait_until("child running before parent stop", TIMEOUT, || {
        (host.thread(child)["status"] == "running").then_some(())
    });
    let handoff = parent_agent.call(&format!(
        "subagents send {child} 'selected non-peer handoff'"
    ));
    assert_eq!(
        handoff.code,
        Some(0),
        "parent queues non-peer handoff: {} / active {}",
        handoff.json,
        active.json
    );
    let child_with_handoff = host.thread(child);
    let handoff_entry = child_with_handoff["queue"]
        .as_array()
        .and_then(|queue| {
            queue
                .iter()
                .find(|entry| entry["text"] == "selected non-peer handoff")
                .and_then(|entry| entry["id"].as_u64())
        })
        .expect("queued non-peer handoff entry");
    let sent = parent_agent.call(&format!(
        "threads send {child} 'peer dropped by parent stop'"
    ));
    assert_eq!(sent.code, Some(0), "parent queues peer: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "peer queues: {}", sent.json);
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer queue entry");
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("parent queued peer receipt", TIMEOUT, || {
        let read = parent_agent.read(parent_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();

    let send_now_pending = parent_agent.call(&format!(
        "call queue.send_now '{{\"thread\":{child},\"entry\":{handoff_entry}}}'"
    ));
    let request = assert_pending(&send_now_pending, "parent send now needs exact approval");
    let scope = pending_scope(&host, &request);
    host.approve(&request, &scope);
    let send_now = parent_agent.call(&format!(
        "call queue.send_now '{{\"thread\":{child},\"entry\":{handoff_entry}}}'"
    ));
    assert_eq!(
        send_now.code,
        Some(0),
        "approved parent Send now selects handoff: {}",
        send_now.json
    );
    assert_eq!(send_now.json["status"], "accepted");
    wait_until("child enters Send now cancellation", TIMEOUT, || {
        (host.thread(child)["status"] == "cancelling").then_some(())
    });
    wait_until("first cancellation reaches child adapter", TIMEOUT, || {
        (count_cancellations(&cancels) == 1).then_some(())
    });
    let before_stop = host.thread(child);
    assert_eq!(
        queue_entry_ids(&before_stop),
        vec![handoff_entry, peer_entry],
        "selected handoff precedes queued peer: {before_stop}"
    );
    assert_eq!(
        before_stop["pending_send_now"].as_u64(),
        Some(handoff_entry)
    );

    let stopped = parent_agent.call(&format!("subagents stop {child}"));
    assert_eq!(
        stopped.code,
        Some(0),
        "authorized parent subagents.stop succeeds: {} / {}",
        stopped.json,
        stopped.stderr
    );
    assert_eq!(
        stopped.json["status"], "cancelling",
        "parent Stop keeps the in-flight cancellation: {}",
        stopped.json
    );
    let sender_read = parent_agent.read(parent_chat);
    assert_eq!(
        sender_read.code,
        Some(0),
        "parent sender read: {}",
        sender_read.json
    );
    let dropped = peer_receipt_rows(&sender_read.json, &pid);
    assert_eq!(
        dropped.len(),
        1,
        "one dropped parent receipt for the peer: {dropped:?}"
    );
    assert_eq!(dropped[0]["id"], receipt_id);
    assert_eq!(dropped[0]["peer"]["status"], "dropped");
    assert_eq!(dropped[0]["peer"]["reason"], "stopped");
    let during_cancel = host.thread(child);
    assert_eq!(
        queue_entry_ids(&during_cancel),
        vec![handoff_entry],
        "parent Stop drops only the queued peer: {during_cancel}"
    );
    assert_eq!(
        during_cancel["pending_send_now"].as_u64(),
        Some(handoff_entry),
        "parent Stop preserves the selected non-peer handoff: {during_cancel}"
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "parent Stop sends no additional adapter cancellation"
    );
    let sender_notices = peer_notices(&sender_read.json, parent_chat, child, "stopped");
    assert_eq!(
        sender_notices.len(),
        1,
        "one parent stopped notice: {sender_notices:?}"
    );
    assert_eq!(sender_notices[0]["peer_notice"]["count"], 1);
    let child_notices = thread_peer_notices(&during_cancel, parent_chat, child, "stopped");
    assert_eq!(
        child_notices.len(),
        1,
        "one child stopped notice: {child_notices:?}"
    );

    let repeat = parent_agent.call(&format!("subagents stop {child}"));
    assert_eq!(
        repeat.code,
        Some(0),
        "repeat parent Stop stays accepted: {}",
        repeat.json
    );
    assert_eq!(repeat.json["status"], "cancelling");
    let after_repeat = host.thread(child);
    assert_eq!(
        queue_entry_ids(&after_repeat),
        vec![handoff_entry],
        "repeat parent Stop leaves the selected handoff: {after_repeat}"
    );
    assert_eq!(
        after_repeat["pending_send_now"].as_u64(),
        Some(handoff_entry)
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "repeat parent Stop stays a no-op for cancellation"
    );
    let final_sender = parent_agent.read(parent_chat);
    let final_rows = peer_receipt_rows(&final_sender.json, &pid);
    assert_eq!(final_rows.len(), 1);
    assert_eq!(final_rows[0]["peer"]["status"], "dropped");
    assert_eq!(final_rows[0]["peer"]["reason"], "stopped");
    let final_notices = peer_notices(&final_sender.json, parent_chat, child, "stopped");
    assert_eq!(
        final_notices.len(),
        1,
        "repeat parent Stop does not duplicate stopped notice"
    );
    assert_eq!(final_notices[0]["peer_notice"]["count"], 1);

    std::fs::write(&release, b"release").expect("release held child prompt");
    let settled = wait_until("selected non-peer handoff completes", TIMEOUT, || {
        let thread = host.thread(child);
        let done = thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.len() == 2);
        let selected_once = thread["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .filter(|message| message["text"] == "selected non-peer handoff")
                .count()
                == 1
        });
        let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
        (thread["status"] == "idle" && done && selected_once && queue_empty).then_some(thread)
    });
    let outcomes: Vec<String> = settled["completed_turns"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|turn| turn["outcome"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        outcomes,
        vec!["cancelled".to_owned(), "completed".to_owned()],
        "parent Stop preserves one cancellation then the selected handoff: {settled}"
    );
    assert!(
        peer_rows_in_thread(&settled, &pid).is_empty(),
        "the dropped peer never reaches the child transcript: {settled}"
    );
    assert!(
        !settled["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "peer dropped by parent stop")
        }),
        "the dropped peer text never reaches the child transcript: {settled}"
    );
    assert!(
        settled["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "Interrupted to send a queued message")
        }),
        "cancellation keeps the Send now attribution: {settled}"
    );
    assert!(
        !settled["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "Stopped by agent")
        }),
        "parent Stop during Send now does not rewrite cancellation attribution: {settled}"
    );
    let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        marker_text
            .matches("prompt:selected non-peer handoff")
            .count(),
        1,
        "adapter receives the selected non-peer handoff once: {marker_text}"
    );
    assert!(
        !marker_text.contains("prompt:peer dropped by parent stop"),
        "adapter never receives the dropped peer: {marker_text}"
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "the whole parent Stop sequence sends one cancellation"
    );
}

#[test]
fn b2e_stop_persists_peer_drop_before_autosave_or_shutdown() {
    let dir = scratch();
    let case = persisted_peer_case(dir.path(), false, true);
    let mut controller = Controller::new(
        Some(case.store.clone()),
        case.state.clone(),
        None,
        missing_launch(),
    );
    let _ = controller.stop(case.recipient);

    let raw = read_persisted_json(&case.store);
    assert_persisted_sender_drop(&raw, &case, "dropped", "stopped");
    let recipient =
        persisted_thread(&raw, case.recipient.get()).expect("persisted recipient remains");
    let ids = queue_entry_ids(recipient);
    assert!(
        !ids.contains(&case.peer_entry.get()),
        "Stop removes the peer from the persisted recipient queue: {recipient}"
    );
    assert!(
        recipient["queued_peer"]
            .as_object()
            .is_none_or(|metadata| metadata
                .values()
                .all(|entry| entry["peer"]["id"] != case.peer_id.as_str())),
        "Stop removes all persisted queued peer metadata: {recipient}"
    );
    assert!(
        peer_rows_in_thread(recipient, &case.peer_id).is_empty(),
        "Stop persists no incoming peer prompt: {recipient}"
    );
    let handoff = case.handoff_entry.expect("user handoff entry");
    assert!(
        ids.contains(&handoff.get()),
        "Stop keeps the surviving user handoff entry in the committed snapshot: {recipient}"
    );
    let recipient_notices = thread_peer_notices(
        recipient,
        case.sender.get(),
        case.recipient.get(),
        "stopped",
    );
    assert_eq!(
        recipient_notices.len(),
        1,
        "Stop commits one recipient stopped notice: {recipient_notices:?}"
    );
    assert_eq!(recipient_notices[0]["peer_notice"]["count"], 1);
    controller.shutdown();
}

#[test]
fn b2e_delete_persists_peer_drop_direct_and_parent_cascade() {
    let direct_dir = scratch();
    let direct = persisted_peer_case(direct_dir.path(), false, false);
    let mut controller = Controller::new(
        Some(direct.store.clone()),
        direct.state.clone(),
        None,
        missing_launch(),
    );
    let _ = controller.delete(direct.recipient);
    let raw = read_persisted_json(&direct.store);
    assert!(
        persisted_thread(&raw, direct.recipient.get()).is_none(),
        "direct deletion commits removal of the recipient in the same snapshot: {raw}"
    );
    assert_persisted_sender_drop(&raw, &direct, "dropped", "deleted");
    controller.shutdown();

    let cascade_dir = scratch();
    let cascade = persisted_peer_case(cascade_dir.path(), true, false);
    let parent = cascade.parent.expect("parent thread");
    let mut controller = Controller::new(
        Some(cascade.store.clone()),
        cascade.state.clone(),
        None,
        missing_launch(),
    );
    let _ = controller.delete(parent);
    let raw = read_persisted_json(&cascade.store);
    assert!(
        persisted_thread(&raw, parent.get()).is_none(),
        "parent deletion commits parent removal: {raw}"
    );
    assert!(
        persisted_thread(&raw, cascade.recipient.get()).is_none(),
        "parent deletion commits removal of the child recipient with queued peer work: {raw}"
    );
    assert_persisted_sender_drop(&raw, &cascade, "dropped", "deleted");
    controller.shutdown();
}

#[test]
fn b2e_delete_approval_consistency_chat_store_fault_direct() {
    let dir = scratch();
    run_delete_approval_consistency_case(dir.path(), false, DeleteConsistencyFault::ChatStore);
}

#[test]
fn b2e_delete_approval_consistency_chat_store_fault_cascade() {
    let dir = scratch();
    run_delete_approval_consistency_case(dir.path(), true, DeleteConsistencyFault::ChatStore);
}

#[test]
fn b2e_delete_approval_consistency_approval_store_fault_direct() {
    let dir = scratch();
    run_delete_approval_consistency_case(dir.path(), false, DeleteConsistencyFault::ApprovalStore);
}

#[test]
fn b2e_delete_approval_consistency_approval_store_fault_cascade() {
    let dir = scratch();
    run_delete_approval_consistency_case(dir.path(), true, DeleteConsistencyFault::ApprovalStore);
}

#[test]
fn b2e_stop_and_delete_write_failure_reports_store_error() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2e-failure.marker");
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "hang",
        &format!("--marker-file {}", marker.display()),
    );
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let active = host.send(target, "hold active before stop write failure");
    assert_eq!(active["status"], "started", "active turn starts: {active}");
    wait_marker(&marker, "prompt:hold active before stop write failure");
    wait_until("target running before stop write failure", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let user = host.send(target, "selected user handoff before stop commit");
    assert_eq!(user["status"], "queued", "user handoff queues: {user}");
    let user_entry = user["queue_entry"].as_u64().expect("user entry");
    let sent = send(&sender_agent, target, "peer queued before write failure");
    assert_eq!(sent.code, Some(0), "peer queues: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "{}", sent.json);
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer entry");
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    wait_until(
        "queued sender receipt before write failure",
        TIMEOUT,
        || {
            let read = sender_agent.read(sender_chat);
            if read.code != Some(0) {
                return None;
            }
            let rows = peer_receipt_rows(&read.json, &pid);
            (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(())
        },
    );
    let before = host.thread(target);
    let before_ids = queue_entry_ids(&before);
    assert_eq!(before_ids, vec![user_entry, peer_entry]);

    {
        let _block = StoreWriteBlock::new(&host.profile);
        let (stop_code, stop_json) = owner_call(&host, &["threads", "stop", &target.to_string()]);
        assert_eq!(
            stop_code,
            Some(5),
            "Stop write failure returns exit 5: {stop_json}"
        );
        assert_eq!(
            stop_json["error"]["code"], "store_error",
            "Stop write failure uses store_error: {stop_json}"
        );
        assert!(
            find_number(&stop_json, -32008),
            "Stop write failure carries RPC -32008: {stop_json}"
        );
        let after_stop_failure = host.thread(target);
        assert_eq!(
            after_stop_failure["status"], "running",
            "failed Stop commit keeps the active turn unchanged: {after_stop_failure}"
        );
        assert_eq!(
            queue_entry_ids(&after_stop_failure),
            before_ids,
            "failed Stop commit keeps queue entries unchanged: {after_stop_failure}"
        );
        let sender_after_stop_failure = sender_agent.read(sender_chat);
        assert_eq!(
            sender_after_stop_failure.code,
            Some(0),
            "sender read after failed Stop: {}",
            sender_after_stop_failure.json
        );
        let rows = peer_receipt_rows(&sender_after_stop_failure.json, &pid);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["peer"]["status"], "queued",
            "failed Stop commit leaves receipt queued: {:?}",
            rows[0]
        );
        std::thread::sleep(Duration::from_millis(200));
        let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
        assert!(
            !marker_text.contains("prompt:selected user handoff before stop commit"),
            "failed Stop commit cannot let the user handoff overtake it: {marker_text}"
        );

        let (delete_code, delete_json) =
            owner_call(&host, &["threads", "delete", &target.to_string()]);
        assert_eq!(
            delete_code,
            Some(5),
            "delete write failure returns exit 5: {delete_json}"
        );
        assert_eq!(
            delete_json["error"]["code"], "store_error",
            "delete write failure uses store_error: {delete_json}"
        );
        assert!(
            find_number(&delete_json, -32008),
            "delete write failure carries RPC -32008: {delete_json}"
        );
        let after_delete_failure = host.thread(target);
        assert_eq!(
            after_delete_failure["id"].as_u64(),
            Some(target),
            "failed delete commit keeps the recipient: {after_delete_failure}"
        );
        assert_eq!(
            queue_entry_ids(&after_delete_failure),
            before_ids,
            "failed delete commit keeps the recipient queue: {after_delete_failure}"
        );
        let sender_after_delete_failure = sender_agent.read(sender_chat);
        assert_eq!(
            sender_after_delete_failure.code,
            Some(0),
            "sender read after failed delete: {}",
            sender_after_delete_failure.json
        );
        let rows = peer_receipt_rows(&sender_after_delete_failure.json, &pid);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["peer"]["status"], "queued",
            "failed delete commit leaves receipt queued: {:?}",
            rows[0]
        );
    }
}

#[test]
fn b2e_parent_subagents_stop_write_failure_reports_store_error() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.send",
            "threads.read",
            "threads.resolve",
            "threads.list",
            "queue.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
            "subagents.create",
            "subagents.send",
            "subagents.stop",
        ],
    );
    let _child_agent = Agent::install(&host, "codex", "child", "hang");
    let (parent_agent, parent_chat) = Agent::start(&host, "opencode", "parent", &layout.repo);
    let created = parent_agent.call("subagents create codex 'Parent Failure Child'");
    assert_eq!(
        created.code,
        Some(0),
        "parent creates child: {}",
        created.json
    );
    let child = created.json["thread"]["id"].as_u64().expect("child id");
    let active = parent_agent.call(&format!(
        "subagents send {child} 'hold active before parent stop failure'"
    ));
    assert_eq!(
        active.code,
        Some(0),
        "parent starts child turn: {}",
        active.json
    );
    wait_until("child running before parent stop failure", TIMEOUT, || {
        (host.thread(child)["status"] == "running").then_some(())
    });
    let sent = parent_agent.call(&format!(
        "threads send {child} 'peer queued before parent stop failure'"
    ));
    assert_eq!(sent.code, Some(0), "parent queues peer: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "{}", sent.json);
    let peer_entry = sent.json["queue_entry"].as_u64().expect("peer queue entry");
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    wait_until(
        "parent queued receipt before parent stop failure",
        TIMEOUT,
        || {
            let read = parent_agent.read(parent_chat);
            if read.code != Some(0) {
                return None;
            }
            let rows = peer_receipt_rows(&read.json, &pid);
            (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(())
        },
    );
    {
        let _block = StoreWriteBlock::new(&host.profile);
        let failed = parent_agent.call(&format!("subagents stop {child}"));
        assert_eq!(
            failed.code,
            Some(5),
            "parent Stop write failure returns exit 5: {} / {}",
            failed.json,
            failed.stderr
        );
        assert_eq!(error_code(&failed), "store_error", "{}", failed.json);
        assert!(find_number(&failed.json, -32008), "{}", failed.json);
        let after_failure = host.thread(child);
        assert_eq!(
            after_failure["status"], "running",
            "failed parent Stop keeps the child turn running: {after_failure}"
        );
        assert_eq!(
            queue_entry_ids(&after_failure),
            vec![peer_entry],
            "failed parent Stop keeps the peer queue unchanged: {after_failure}"
        );
        let sender = parent_agent.read(parent_chat);
        assert_eq!(sender.code, Some(0), "parent read: {}", sender.json);
        let rows = peer_receipt_rows(&sender.json, &pid);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["peer"]["status"], "queued",
            "failed parent Stop leaves the receipt queued: {:?}",
            rows[0]
        );
    }
    let retry = parent_agent.call(&format!("subagents stop {child}"));
    assert_eq!(
        retry.code,
        Some(0),
        "parent Stop retry succeeds after recovery: {}",
        retry.json
    );
    assert_eq!(retry.json["status"], "cancelling");
    let settled = wait_until("parent Stop retry drops the queued peer", TIMEOUT, || {
        let read = parent_agent.read(parent_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1
            && rows[0]["peer"]["status"] == "dropped"
            && rows[0]["peer"]["reason"] == "stopped")
            .then_some(())
    });
    let _ = settled;
    let child_after = host.thread(child);
    assert!(
        queue_entry_ids(&child_after).is_empty(),
        "successful parent Stop removes the peer queue: {child_after}"
    );
}

#[test]
fn b2e_stop_drop_stays_dropped_after_reopen_and_resume() {
    let dir = scratch();
    let layout = tree(dir.path());
    let marker = dir.path().join("b2e-reopen.marker");
    let release = dir.path().join("b2e-reopen.release");
    let mut host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker.display(),
            release.display()
        ),
    );
    let (sender_agent, sender_chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let active = host.send(target, "hold active before reopen");
    assert_eq!(active["status"], "started", "active turn starts: {active}");
    wait_marker(&marker, "prompt:hold active before reopen");
    wait_until("target running before reopen", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    let user = host.send(target, "handoff before reopen");
    assert_eq!(user["status"], "queued", "user handoff queues: {user}");
    let sent = send(&sender_agent, target, "peer dropped before reopen");
    assert_eq!(sent.code, Some(0), "peer queues: {}", sent.json);
    assert_eq!(sent.json["status"], "queued", "{}", sent.json);
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    let queued = wait_until("queued sender receipt before reopen stop", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "queued").then_some(rows[0].clone())
    });
    let receipt_id = queued["id"].clone();
    owner_json(&host.profile, &["threads", "stop", &target.to_string()]);
    let dropped = wait_until("stop settles peer receipt before reopen", TIMEOUT, || {
        let read = sender_agent.read(sender_chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1
            && rows[0]["id"] == receipt_id
            && rows[0]["peer"]["status"] == "dropped"
            && rows[0]["peer"]["reason"] == "stopped")
            .then_some(rows[0].clone())
    });
    assert_eq!(dropped["id"], receipt_id);
    std::fs::write(&release, b"release").expect("release held active prompt");
    wait_until(
        "stop completes and hands off selected user",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let done = thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.len() >= 2);
            let handed_off = thread["messages"].as_array().is_some_and(|messages| {
                messages
                    .iter()
                    .filter(|message| {
                        message["kind"] == "user" && message["text"] == "handoff before reopen"
                    })
                    .count()
                    == 1
            });
            let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
            (thread["status"] == "idle" && done && handed_off && queue_empty).then_some(())
        },
    );

    host.restart();
    let reattach = host.send(sender_chat, "cancel reattach sender after reopen");
    assert_eq!(
        reattach["status"], "started",
        "sender reattaches after reopen: {reattach}"
    );
    wait_until("sender running after reopen", TIMEOUT, || {
        (host.thread(sender_chat)["status"] == "running").then_some(())
    });
    let resumed = host.send(target, "resume after reopen");
    assert_eq!(
        resumed["status"], "started",
        "explicit resume starts after reopen: {resumed}"
    );
    wait_until(
        "target completes explicit resume after reopen",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let resumed_prompt = thread["messages"].as_array().is_some_and(|messages| {
                messages
                    .iter()
                    .filter(|message| {
                        message["kind"] == "user" && message["text"] == "resume after reopen"
                    })
                    .count()
                    == 1
            });
            let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
            (thread["status"] == "idle" && resumed_prompt && queue_empty).then_some(())
        },
    );
    let after = host.thread(target);
    assert!(
        peer_rows_in_thread(&after, &pid).is_empty(),
        "dropped peer stays absent after reopen and resume: {after}"
    );
    assert!(
        !after["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "peer dropped before reopen")
        }),
        "dropped peer text never runs after reopen and resume: {after}"
    );
    assert!(
        !std::fs::read_to_string(&marker)
            .unwrap_or_default()
            .contains("prompt:peer dropped before reopen"),
        "adapter never receives the dropped peer after reopen"
    );
    let read = sender_agent.read(sender_chat);
    assert_eq!(
        read.code,
        Some(0),
        "sender read after reopen: {}",
        read.json
    );
    let rows = peer_receipt_rows(&read.json, &pid);
    assert_eq!(rows.len(), 1, "one surviving dropped receipt: {rows:?}");
    assert_eq!(rows[0]["id"], receipt_id);
    assert_eq!(rows[0]["peer"]["status"], "dropped");
    assert_eq!(rows[0]["peer"]["reason"], "stopped");
    let notices = peer_notices(&read.json, sender_chat, target, "stopped");
    assert_eq!(
        notices.len(),
        1,
        "one stopped sender notice after reopen: {notices:?}"
    );
    assert_eq!(notices[0]["peer_notice"]["count"], 1);
}

#[test]
fn b2_peer_prompt_does_not_auto_reply_forward_or_subscribe() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "slow-turn");
    let (agent, chat) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let before_sender = host.thread(chat);
    let sent = send(&agent, target, "peer without auto reply");
    assert_eq!(sent.code, Some(0), "peer send: {}", sent.json);
    assert_eq!(
        sent.json["status"], "started",
        "idle target starts: {}",
        sent.json
    );
    let pid = sent.json["peer_message_id"]
        .as_str()
        .expect("peer id")
        .to_owned();
    wait_until("delivered sender receipt", TIMEOUT, || {
        let read = agent.read(chat);
        if read.code != Some(0) {
            return None;
        }
        let rows = peer_receipt_rows(&read.json, &pid);
        (rows.len() == 1 && rows[0]["peer"]["status"] == "delivered").then_some(())
    });
    wait_until("target completes its peer turn", TIMEOUT, || {
        let thread = host.thread(target);
        let completed = thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "completed"));
        (thread["status"] == "idle" && completed).then_some(())
    });
    std::thread::sleep(Duration::from_millis(150));
    let sender_after = host.thread(chat);
    let target_after = host.thread(target);
    assert_eq!(
        target_after["completed_turns"].as_array().map(Vec::len),
        Some(1),
        "recipient completes only the delivered peer turn: {target_after}"
    );
    assert!(
        target_after["queue"].as_array().is_none_or(Vec::is_empty),
        "no automatic reply is queued: {target_after}"
    );
    assert!(
        !target_after["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["peer"]["direction"] == "outgoing")
        }),
        "recipient sends nothing back on its own: {target_after}"
    );
    assert!(
        !sender_after["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["peer"]["direction"] == "incoming"
                    || message["peer_notice"].is_object()
                    || message["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("slow-reply"))
            })
        }),
        "sender receives no auto reply, forwarded output, notice, or completion subscription: {sender_after}"
    );
    assert!(
        sender_after["queue"].as_array().is_none_or(Vec::is_empty),
        "sender gets no forwarded queue work: {sender_after}"
    );
    assert_eq!(
        sender_after["completed_turns"].as_array().map(Vec::len),
        before_sender["completed_turns"].as_array().map(Vec::len),
        "sender turn count is unchanged"
    );
    assert_eq!(
        sender_after["active_turn"], before_sender["active_turn"],
        "sender active turn is unchanged"
    );
    assert_eq!(sender_after["status"], "running");
}

#[test]
fn b2_subagents_send_owned_child_delegation_preserved() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _child_agent = Agent::install(&host, "codex", "child", "cancel");
    let (agent, chat) = Agent::start(&host, "opencode", "orchestrator", &layout.repo);
    rename_thread(&host, chat, "ORCHESTRATOR_OWNER");
    let created = agent.call("subagents create codex 'Owned Child'");
    assert_eq!(created.code, Some(0), "subagent created: {}", created.json);
    let child = created.json["thread"]["id"].as_u64().expect("child id");
    let delegated = agent.call(&format!("subagents send {child} 'owned delegation'"));
    assert_eq!(
        delegated.code,
        Some(0),
        "owned subagents.send succeeds: {}",
        delegated.json
    );
    assert_eq!(
        delegated.json["thread"]["id"].as_u64(),
        Some(child),
        "existing response carries the child thread: {}",
        delegated.json
    );
    assert!(
        delegated.json.get("peer_message_id").is_none(),
        "direct delegation keeps its existing response: {}",
        delegated.json
    );
    assert!(
        delegated.json.get("queue_entry").is_none(),
        "direct delegation is not a peer result: {}",
        delegated.json
    );
    wait_until("owned child receives delegation", TIMEOUT, || {
        let thread = host.thread(child);
        let got = thread["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["text"] == "owned delegation")
        });
        let done = thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "completed"));
        (got && done && thread["status"] == "idle").then_some(())
    });
    let child_thread = host.thread(child);
    let prompt = child_thread["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message["text"] == "owned delegation")
        })
        .cloned()
        .expect("owned child prompt");
    assert_eq!(prompt["origin"]["kind"], "agent");
    assert_eq!(prompt["origin"]["thread"].as_u64(), Some(chat));
    assert_eq!(prompt["origin"]["title"], "ORCHESTRATOR_OWNER");
    assert_eq!(prompt["origin"]["role"], Value::Null);
    assert_eq!(prompt["origin"]["agent"], "opencode");
    assert!(
        prompt.get("peer").is_none_or(Value::is_null),
        "direct delegation does not create a peer record: {prompt}"
    );
    assert!(child_thread["queue"].as_array().is_none_or(Vec::is_empty));
}

#[test]
fn b2_subagents_send_non_owned_uses_peer_path_and_authority() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let (agent_a, chat_a) = Agent::start(&host, "opencode", "chat-a", &layout.repo);
    let (agent_b, _chat_b) = Agent::start(&host, "codex", "chat-b", &layout.repo);
    let (agent_c, _chat_c) = Agent::start(&host, "claude-code", "chat-c", &layout.other);
    let same_created = agent_b.call("subagents create codex 'Foreign Same Dir Child'");
    assert_eq!(
        same_created.code,
        Some(0),
        "same-dir foreign child created: {}",
        same_created.json
    );
    let same_child = same_created.json["thread"]["id"]
        .as_u64()
        .expect("same child");
    let same_send = agent_a.call(&format!("subagents send {same_child} 'same dir peer path'"));
    assert_eq!(
        same_send.code,
        Some(0),
        "non-owned same-dir subagents.send uses peer path: {}",
        same_send.json
    );
    assert!(
        same_send.json["status"] == "started" || same_send.json["status"] == "queued",
        "peer result status: {}",
        same_send.json
    );
    let same_pid = same_send.json["peer_message_id"]
        .as_str()
        .expect("same peer id")
        .to_owned();
    assert!(!same_pid.is_empty());
    assert_eq!(
        same_send.json["thread"]["id"].as_u64(),
        Some(same_child),
        "peer result thread: {}",
        same_send.json
    );
    assert!(
        same_send.json.get("queue_entry").is_some(),
        "peer result queue_entry field: {}",
        same_send.json
    );
    wait_until(
        "same-dir foreign child receives peer prompt",
        TIMEOUT,
        || {
            let thread = host.thread(same_child);
            let rows = peer_rows_in_thread(&thread, &same_pid);
            (rows.len() == 1 && rows[0]["peer"]["direction"] == "incoming").then_some(())
        },
    );
    let same_thread = host.thread(same_child);
    let same_incoming = peer_rows_in_thread(&same_thread, &same_pid)
        .into_iter()
        .next()
        .expect("same-dir incoming");
    assert_eq!(same_incoming["origin"]["kind"], "agent");
    assert_eq!(same_incoming["origin"]["thread"].as_u64(), Some(chat_a));
    assert_eq!(same_incoming["origin"]["agent"], "opencode");
    assert_eq!(
        same_incoming["peer"]["recipient_thread"].as_u64(),
        Some(same_child)
    );
    let other_created = agent_c.call("subagents create codex 'Foreign Other Child'");
    assert_eq!(
        other_created.code,
        Some(0),
        "other-workspace foreign child created: {}",
        other_created.json
    );
    let other_child = other_created.json["thread"]["id"]
        .as_u64()
        .expect("other child");
    let other_send = agent_a.call(&format!(
        "subagents send {other_child} 'other workspace peer'"
    ));
    let pending_id = assert_pending(&other_send, "out-of-scope non-owned send pends");
    let request = host
        .pending()
        .into_iter()
        .find(|request| request["id"] == pending_id.as_str())
        .expect("pending peer request");
    assert_eq!(request["capability"], "threads.send");
    assert_eq!(request["target"], other_child.to_string());
    assert_eq!(request["scope"], "thread");
    assert!(
        peer_rows_in_thread(&host.thread(other_child), &pending_id).is_empty(),
        "nothing is delivered before approval"
    );
    assert!(
        host.thread(other_child)["messages"]
            .as_array()
            .is_none_or(|messages| messages.iter().all(|message| message["peer"].is_null())),
        "no peer prompt appears before approval"
    );
    let scope = pending_scope(&host, &pending_id);
    host.approve(&pending_id, &scope);
    let retry = agent_a.call(&format!(
        "subagents send {other_child} 'other workspace peer'"
    ));
    assert_eq!(
        retry.code,
        Some(0),
        "approved non-owned subagents.send uses peer path: {}",
        retry.json
    );
    assert!(
        retry.json["status"] == "started" || retry.json["status"] == "queued",
        "approved peer result status: {}",
        retry.json
    );
    let other_pid = retry.json["peer_message_id"]
        .as_str()
        .expect("other peer id")
        .to_owned();
    assert_eq!(
        retry.json["thread"]["id"].as_u64(),
        Some(other_child),
        "approved peer result thread: {}",
        retry.json
    );
    assert!(
        retry.json.get("queue_entry").is_some(),
        "approved peer result queue_entry field: {}",
        retry.json
    );
    wait_until(
        "other-workspace child receives peer prompt",
        TIMEOUT,
        || {
            let thread = host.thread(other_child);
            let rows = peer_rows_in_thread(&thread, &other_pid);
            (rows.len() == 1 && rows[0]["peer"]["direction"] == "incoming").then_some(())
        },
    );
    let other_thread = host.thread(other_child);
    let other_incoming = peer_rows_in_thread(&other_thread, &other_pid)
        .into_iter()
        .next()
        .expect("other incoming");
    assert_eq!(other_incoming["origin"]["kind"], "agent");
    assert_eq!(other_incoming["origin"]["thread"].as_u64(), Some(chat_a));
    assert_eq!(other_incoming["origin"]["agent"], "opencode");
    assert_eq!(
        other_incoming["peer"]["recipient_thread"].as_u64(),
        Some(other_child)
    );
}

#[test]
fn b2_hop_lineage_records_origin_and_increments_from_peer_turn() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let relay_dir = layout.repo.join("relay");
    let leaf_dir = relay_dir.join("leaf");
    std::fs::create_dir_all(&relay_dir).expect("relay dir");
    std::fs::create_dir_all(&leaf_dir).expect("leaf dir");
    let marker_b = host.profile.join("hop-b.marker");
    let release_b = host.profile.join("hop-b.release");
    let marker_c = host.profile.join("hop-c.marker");
    let release_c = host.profile.join("hop-c.release");
    let relay_agent = Agent::install_with_args(
        &host,
        "codex",
        "hop-b",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker_b.display(),
            release_b.display()
        ),
    );
    let relay = host.create_thread("codex", &relay_dir);
    rename_thread(&host, relay, "HOP_RELAY_B");
    let _leaf_agent = Agent::install_with_args(
        &host,
        "claude-code",
        "hop-c",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            marker_c.display(),
            release_c.display()
        ),
    );
    let leaf = host.create_thread("claude-code", &leaf_dir);
    let (sender_agent, sender) = Agent::start(&host, "opencode", "hop-a", &layout.repo);
    rename_thread(&host, sender, "HOP_SENDER_A");
    let first = send(&sender_agent, relay, "hop one to b");
    assert_eq!(first.code, Some(0), "first hop send: {}", first.json);
    assert_eq!(
        first.json["status"], "started",
        "first hop starts relay: {}",
        first.json
    );
    let pid1 = first.json["peer_message_id"]
        .as_str()
        .expect("hop1 peer id")
        .to_owned();
    wait_marker(&marker_b, "prompt:hop one to b");
    wait_until("relay processing peer turn", TIMEOUT, || {
        (host.thread(relay)["status"] == "running").then_some(())
    });
    relay_agent.wait_ready();
    let second = send(&relay_agent, leaf, "hop two to c");
    assert_eq!(second.code, Some(0), "onward hop send: {}", second.json);
    assert_eq!(
        second.json["status"], "started",
        "onward hop starts leaf: {}",
        second.json
    );
    let pid2 = second.json["peer_message_id"]
        .as_str()
        .expect("hop2 peer id")
        .to_owned();
    wait_marker(&marker_c, "prompt:hop two to c");
    wait_until("leaf processing peer turn", TIMEOUT, || {
        (host.thread(leaf)["status"] == "running").then_some(())
    });
    let relay_thread = host.thread(relay);
    let relay_rows = peer_rows_in_thread(&relay_thread, &pid1);
    assert_eq!(
        relay_rows.len(),
        1,
        "relay holds one incoming peer prompt: {relay_rows:?}"
    );
    let hop1 = &relay_rows[0];
    assert_eq!(hop1["peer"]["direction"], "incoming");
    assert_eq!(hop1["peer"]["recipient_thread"].as_u64(), Some(relay));
    assert_eq!(hop1["origin"]["kind"], "agent");
    assert_eq!(hop1["origin"]["thread"].as_u64(), Some(sender));
    assert_eq!(hop1["origin"]["title"], "HOP_SENDER_A");
    assert_eq!(hop1["origin"]["role"], Value::Null);
    assert_eq!(hop1["origin"]["agent"], "opencode");
    assert_eq!(hop1["peer_hops"], 1, "first hop count: {hop1}");
    assert_eq!(
        hop1["peer_chain"]
            .as_array()
            .map(|chain| chain.iter().filter_map(Value::as_u64).collect::<Vec<_>>()),
        Some(vec![sender, relay]),
        "first hop chain: {hop1}"
    );
    let leaf_thread = host.thread(leaf);
    let leaf_rows = peer_rows_in_thread(&leaf_thread, &pid2);
    assert_eq!(
        leaf_rows.len(),
        1,
        "leaf holds one incoming peer prompt: {leaf_rows:?}"
    );
    let hop2 = &leaf_rows[0];
    assert_eq!(hop2["peer"]["direction"], "incoming");
    assert_eq!(hop2["peer"]["recipient_thread"].as_u64(), Some(leaf));
    assert_eq!(hop2["origin"]["kind"], "agent");
    assert_eq!(hop2["origin"]["thread"].as_u64(), Some(relay));
    assert_eq!(hop2["origin"]["title"], "HOP_RELAY_B");
    assert_eq!(hop2["origin"]["role"], Value::Null);
    assert_eq!(hop2["origin"]["agent"], "codex");
    assert_eq!(
        hop2["peer_hops"], 2,
        "onward send from a peer turn increments the hop count: {hop2}"
    );
    assert_eq!(
        hop2["peer_chain"]
            .as_array()
            .map(|chain| chain.iter().filter_map(Value::as_u64).collect::<Vec<_>>()),
        Some(vec![sender, relay, leaf]),
        "onward hop chain: {hop2}"
    );
    let relay_out = peer_rows_in_thread(&relay_thread, &pid2);
    assert_eq!(
        relay_out.len(),
        1,
        "relay holds one outgoing receipt for its onward send: {relay_out:?}"
    );
    assert_eq!(relay_out[0]["peer"]["direction"], "outgoing");
    assert_eq!(
        relay_out[0]["peer"]["recipient_thread"].as_u64(),
        Some(leaf)
    );
    std::fs::write(&release_b, b"release").expect("release relay");
    std::fs::write(&release_c, b"release").expect("release leaf");
    wait_until("held hop turns complete", TIMEOUT, || {
        (host.thread(relay)["status"] == "idle" && host.thread(leaf)["status"] == "idle")
            .then_some(())
    });
}

#[test]
fn b2_linked_session_thread_only_for_unique_visible_chat() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.resolve",
            "threads.list",
            "threads.read",
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let repo = std::fs::canonicalize(&layout.repo).expect("repo");
    let other = std::fs::canonicalize(&layout.other).expect("other");
    let repo_s = repo.display().to_string();
    let other_s = other.display().to_string();
    let agent_a = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-alias",
        &format!("--list-cwd {repo_s} --list-session-id fixture-session"),
    );
    let chat_a = host.create_thread("opencode", &repo);
    host.send(chat_a, "list the sessions");
    agent_a.wait_ready();
    wait_until("chat a bound to fixture session", TIMEOUT, || {
        thread_bound_to_session(&host, chat_a, "fixture-session").then_some(())
    });
    let unique_state = owner_loaded_sessions(&host, "opencode");
    assert!(
        unique_state["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| {
                row["session_id"] == "fixture-session"
                    && row["workspace"].as_str() == Some(repo_s.as_str())
            })),
        "unique linked session row observed: {unique_state}"
    );
    let threads_resolved = agent_a.call(&format!("call threads.resolve '{{\"thread\":{chat_a}}}'"));
    assert_eq!(
        threads_resolved.code,
        Some(0),
        "own thread resolves: {}",
        threads_resolved.json
    );
    let params_a = format!(
        "{{\"agent\":\"opencode\",\"session_id\":\"fixture-session\",\"workspace\":\"{repo_s}\"}}"
    );
    let resolved = agent_a.call(&format!("call sessions.resolve '{params_a}'"));
    assert_eq!(
        resolved.code,
        Some(0),
        "unique linked session resolves: {}",
        resolved.json
    );
    let session = &resolved.json["session"];
    assert_eq!(session["agent"], "opencode");
    assert_eq!(session["session_id"], "fixture-session");
    assert_eq!(session["workspace"], repo_s);
    assert_eq!(
        session["thread"]["id"].as_u64(),
        Some(chat_a),
        "unique visible linked chat metadata: {}",
        resolved.json
    );
    assert_eq!(
        session["thread"], threads_resolved.json["thread"],
        "session.thread is the same metadata object as threads.resolve: {}",
        resolved.json
    );
    // Two chats bound to the same ACP session tuple are not unique.
    let _dup_agent = Agent::install_with_args(
        &host,
        "codex",
        "duplicate",
        "list-alias",
        &format!("--list-cwd {repo_s} --list-session-id fixture-session"),
    );
    let duplicate_one = host.create_thread("codex", &repo);
    let duplicate_two = host.create_thread("codex", &repo);
    host.send(duplicate_one, "duplicate seed one");
    host.send(duplicate_two, "duplicate seed two");
    for duplicate in [duplicate_one, duplicate_two] {
        wait_until("duplicate codex bound", TIMEOUT, || {
            thread_bound_to_session(&host, duplicate, "fixture-session").then_some(())
        });
    }
    let duplicate_state = owner_loaded_sessions(&host, "codex");
    assert!(
        duplicate_state["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| {
                row["session_id"] == "fixture-session"
                    && row["workspace"].as_str() == Some(repo_s.as_str())
            })),
        "duplicate codex session row observed: {duplicate_state}"
    );
    let duplicate_resolve = owner_json(
        &host.profile,
        &["sessions", "resolve", "codex", "fixture-session", &repo_s],
    );
    assert_eq!(
        duplicate_resolve["session"]["session_id"], "fixture-session",
        "duplicate row still resolves metadata: {duplicate_resolve}"
    );
    assert!(
        duplicate_resolve["session"]["thread"].is_null(),
        "a non-unique linked chat is omitted: {duplicate_resolve}"
    );
    // A uniquely linked foreign chat the caller may not independently see stays null.
    let _foreign_agent = Agent::install_with_args(
        &host,
        "claude-code",
        "foreign",
        "list-alias",
        &format!("--list-cwd {other_s} --list-session-id fixture-session"),
    );
    let foreign_chat = host.create_thread("claude-code", &other);
    host.send(foreign_chat, "foreign seed");
    wait_until("foreign chat bound", TIMEOUT, || {
        thread_bound_to_session(&host, foreign_chat, "fixture-session").then_some(())
    });
    let foreign_state = owner_loaded_sessions(&host, "claude-code");
    assert!(
        foreign_state["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| {
                row["session_id"] == "fixture-session"
                    && row["workspace"].as_str() == Some(other_s.as_str())
            })),
        "foreign session row observed: {foreign_state}"
    );
    let foreign_owner = owner_json(
        &host.profile,
        &[
            "sessions",
            "resolve",
            "claude-code",
            "fixture-session",
            &other_s,
        ],
    );
    assert_eq!(
        foreign_owner["session"]["thread"]["id"].as_u64(),
        Some(foreign_chat),
        "owner sees the unique foreign linked chat: {foreign_owner}"
    );
    let params_foreign = format!(
        "{{\"agent\":\"claude-code\",\"session_id\":\"fixture-session\",\"workspace\":\"{other_s}\"}}"
    );
    let request = agent_a.call(&format!("call sessions.resolve '{params_foreign}'"));
    let request_id = assert_pending(&request, "foreign session resolve pends");
    let scope = pending_scope(&host, &request_id);
    host.approve(&request_id, &scope);
    let approved = agent_a.call(&format!("call sessions.resolve '{params_foreign}'"));
    assert_eq!(
        approved.code,
        Some(0),
        "approved foreign session returns metadata: {}",
        approved.json
    );
    assert_eq!(
        approved.json["session"]["session_id"], "fixture-session",
        "approved foreign session metadata: {}",
        approved.json
    );
    assert!(
        approved.json["session"]["thread"].is_null(),
        "linked foreign chat metadata is not independently visible: {}",
        approved.json
    );
}

#[test]
fn b3_rate_limit_pairs_are_independent() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let relay_dir = layout.repo.join("relay");
    let unrelated_dir = layout.repo.join("unrelated");
    std::fs::create_dir_all(&relay_dir).expect("relay dir");
    std::fs::create_dir_all(&unrelated_dir).expect("unrelated dir");
    let (agent_a, chat_a) = Agent::start(&host, "opencode", "b3-a", &layout.repo);
    let (agent_b, chat_b) = Agent::start(&host, "codex", "b3-b", &relay_dir);
    let _agent_c = Agent::install(&host, "claude-code", "b3-c", "cancel");
    for n in 1..=5 {
        let sent = send(&agent_a, chat_b, &format!("forward burst {n}"));
        assert_eq!(
            sent.code,
            Some(0),
            "accepted forward send {n}: {}",
            sent.json
        );
        assert_eq!(
            sent.json["status"], "queued",
            "busy recipient queues {n}: {}",
            sent.json
        );
    }
    let sixth = send(&agent_a, chat_b, "forward burst six");
    assert_eq!(
        sixth.code,
        Some(5),
        "sixth forward rejected: {}",
        sixth.json
    );
    assert_eq!(error_code(&sixth), "rate_limited");
    assert_eq!(sixth.json["error"]["reason"], "rate_limited");
    assert!(find_number(&sixth.json, -32014));
    let forward_retry = sixth.json["error"]["retry_after_ms"]
        .as_u64()
        .expect("forward retry time");
    assert!(
        (1..=60_000).contains(&forward_retry),
        "forward retry time is bounded: {forward_retry}"
    );
    let busy_b = host.thread(chat_b);
    assert_eq!(
        busy_b["queue"].as_array().map(Vec::len),
        Some(5),
        "the rejected forward send is not queued: {busy_b}"
    );
    let first_reverse = send(&agent_b, chat_a, "reverse burst one");
    let pending_id = assert_pending(&first_reverse, "reverse direction needs exact approval");
    let request = host
        .pending()
        .into_iter()
        .find(|request| request["id"] == pending_id.as_str())
        .expect("reverse pending request");
    assert_eq!(request["capability"], "threads.send");
    assert_eq!(request["target"], chat_a.to_string());
    assert_eq!(request["scope"], "thread");
    let scope = pending_scope(&host, &pending_id);
    host.approve(&pending_id, &scope);
    for n in 1..=5 {
        let reverse = send(&agent_b, chat_a, &format!("reverse burst {n}"));
        assert_eq!(
            reverse.code,
            Some(0),
            "reverse direction has its own bucket ({n}): {}",
            reverse.json
        );
        assert_eq!(
            reverse.json["status"], "queued",
            "busy reverse recipient queues ({n}): {}",
            reverse.json
        );
    }
    let reverse_sixth = send(&agent_b, chat_a, "reverse burst six");
    assert_eq!(
        reverse_sixth.code,
        Some(5),
        "reverse sixth is rejected by its own limit: {}",
        reverse_sixth.json
    );
    assert_eq!(error_code(&reverse_sixth), "rate_limited");
    assert_eq!(reverse_sixth.json["error"]["reason"], "rate_limited");
    let reverse_retry = reverse_sixth.json["error"]["retry_after_ms"]
        .as_u64()
        .expect("reverse retry time");
    assert!(
        (1..=60_000).contains(&reverse_retry),
        "reverse retry time is bounded: {reverse_retry}"
    );
    let busy_a = host.thread(chat_a);
    assert_eq!(
        busy_a["queue"].as_array().map(Vec::len),
        Some(5),
        "the rejected reverse send is not queued: {busy_a}"
    );
    let unrelated_target = host.create_thread("claude-code", &unrelated_dir);
    let unrelated = send(&agent_a, unrelated_target, "unrelated pair");
    assert_eq!(
        unrelated.code,
        Some(0),
        "an unrelated recipient has an independent bucket: {}",
        unrelated.json
    );
    assert_eq!(
        unrelated.json["status"], "started",
        "unrelated idle recipient starts: {}",
        unrelated.json
    );
    assert!(
        unrelated.json["peer_message_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "unrelated pair returns a peer receipt: {}",
        unrelated.json
    );
}

#[test]
fn b3_rejected_send_spends_no_slot_and_drop_does_not_extend_window() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent_a, chat_a) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let first = send(&agent_a, target, "cancel rate window 1");
    assert_eq!(first.code, Some(0), "first accepted: {}", first.json);
    assert_eq!(
        first.json["status"], "started",
        "first send starts: {}",
        first.json
    );
    wait_until("target busy for window", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    for n in 2..=5 {
        let accepted = send(&agent_a, target, &format!("rate window {n}"));
        assert_eq!(accepted.code, Some(0), "accepted {n}: {}", accepted.json);
        assert_eq!(
            accepted.json["status"], "queued",
            "queued {n}: {}",
            accepted.json
        );
    }
    wait_until("five window receipts", TIMEOUT, || {
        let read = agent_a.read(chat_a);
        if read.code != Some(0) {
            return None;
        }
        (peer_receipt_total(&read.json) == 5).then_some(())
    });
    std::thread::sleep(Duration::from_millis(150));
    let sixth = send(&agent_a, target, "rate window rejected six");
    assert_eq!(sixth.code, Some(5), "sixth rejected: {}", sixth.json);
    assert_eq!(error_code(&sixth), "rate_limited");
    assert_eq!(sixth.json["error"]["reason"], "rate_limited");
    let retry_six = sixth.json["error"]["retry_after_ms"]
        .as_u64()
        .expect("sixth retry time");
    assert!(
        (1..=60_000).contains(&retry_six),
        "sixth retry time is positive and bounded: {retry_six}"
    );
    let queue_after_six = host.thread(target)["queue"].clone();
    assert_eq!(queue_after_six.as_array().map(Vec::len), Some(4));
    std::thread::sleep(Duration::from_millis(60));
    let seventh = send(&agent_a, target, "rate window rejected seven");
    assert_eq!(seventh.code, Some(5), "seventh rejected: {}", seventh.json);
    assert_eq!(error_code(&seventh), "rate_limited");
    let retry_seven = seventh.json["error"]["retry_after_ms"]
        .as_u64()
        .expect("seventh retry time");
    assert!(
        retry_seven <= retry_six,
        "rejected sends spend no slot and do not extend the window: {retry_seven} > {retry_six}"
    );
    assert_eq!(
        host.thread(target)["queue"],
        queue_after_six,
        "rejected sends are not queued: {}",
        host.thread(target)
    );
    let read_after_rejects = agent_a.read(chat_a);
    assert_eq!(read_after_rejects.code, Some(0));
    assert_eq!(
        peer_receipt_total(&read_after_rejects.json),
        5,
        "rejected sends create no receipt: {}",
        read_after_rejects.json
    );
    owner_json(&host.profile, &["threads", "stop", &target.to_string()]);
    wait_until("queued peers drop on stop", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle" && thread["queue"].as_array().is_none_or(Vec::is_empty))
            .then_some(())
    });
    let dropped_read = agent_a.read(chat_a);
    assert_eq!(dropped_read.code, Some(0));
    let dropped_rows = dropped_read.json["thread"]["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|message| message["peer"]["status"] == "dropped")
        .count();
    assert_eq!(
        dropped_rows, 4,
        "four undelivered queued peers dropped: {}",
        dropped_read.json
    );
    let resumed = host.send(target, "resume target dispatch");
    assert_eq!(
        resumed["status"], "started",
        "explicit resume starts: {resumed}"
    );
    wait_until("target unpaused after resume", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && thread["dispatch_paused"] == false
            && thread["queue"].as_array().is_none_or(Vec::is_empty))
        .then_some(())
    });
    let after_drop = send(&agent_a, target, "rate window after drop");
    assert_eq!(
        after_drop.code,
        Some(5),
        "dropped sends keep their original admission window: {}",
        after_drop.json
    );
    assert_eq!(error_code(&after_drop), "rate_limited");
    let retry_after_drop = after_drop.json["error"]["retry_after_ms"]
        .as_u64()
        .expect("post-drop retry time");
    assert!(
        retry_after_drop <= retry_seven,
        "dropping undelivered sends does not extend the window: {retry_after_drop} > {retry_seven}"
    );
    assert!(
        host.thread(target)["queue"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "rejected post-drop send adds no queue entry"
    );
    assert!(
        !host.thread(target)["messages"]
            .as_array()
            .is_some_and(|messages| messages
                .iter()
                .any(|message| message["text"] == "rate window after drop")),
        "rejected post-drop send never prompts the recipient"
    );
    let final_read = agent_a.read(chat_a);
    assert_eq!(final_read.code, Some(0));
    assert_eq!(
        peer_receipt_total(&final_read.json),
        5,
        "no new receipt after rejected post-drop send: {}",
        final_read.json
    );
}

#[test]
fn b3_four_hop_chain_rejects_fifth_hop_as_loop() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_peer_transcripts(&host);
    let relay_dir = layout.repo.join("relay");
    let leaf_dir = relay_dir.join("leaf");
    std::fs::create_dir_all(&relay_dir).expect("relay dir");
    std::fs::create_dir_all(&leaf_dir).expect("leaf dir");
    let marker_a = host.profile.join("four-a.marker");
    let release_a = host.profile.join("four-a.release");
    let marker_b = host.profile.join("four-b.marker");
    let release_b = host.profile.join("four-b.release");
    let marker_c = host.profile.join("four-c.marker");
    let release_c = host.profile.join("four-c.release");
    let (agent_a, chat_a) = start_marker_chat(
        &host,
        "opencode",
        "chain-a",
        &layout.repo,
        &marker_a,
        &release_a,
    );
    let (agent_b, chat_b) =
        start_marker_chat(&host, "codex", "chain-b", &relay_dir, &marker_b, &release_b);
    let (agent_c, chat_c) = start_marker_chat(
        &host,
        "claude-code",
        "chain-c",
        &leaf_dir,
        &marker_c,
        &release_c,
    );
    let one = send(&agent_a, chat_b, "chain hop one");
    assert_eq!(one.code, Some(0), "hop one start: {}", one.json);
    assert_eq!(one.json["status"], "started");
    wait_marker(&marker_b, "prompt:chain hop one");
    wait_until("hop one active", TIMEOUT, || {
        (host.thread(chat_b)["status"] == "running").then_some(())
    });
    let two = send(&agent_b, chat_c, "chain hop two");
    assert_eq!(two.code, Some(0), "hop two start: {}", two.json);
    assert_eq!(two.json["status"], "started");
    wait_marker(&marker_c, "prompt:chain hop two");
    wait_until("hop two active", TIMEOUT, || {
        (host.thread(chat_c)["status"] == "running").then_some(())
    });
    std::fs::write(&release_b, b"release").expect("release hop one");
    wait_until("hop one turn released", TIMEOUT, || {
        (host.thread(chat_b)["status"] == "idle").then_some(())
    });
    std::fs::remove_file(&release_b).expect("hold next relay prompt");
    let three_pending = send(&agent_c, chat_a, "chain hop three");
    let pending_id = assert_pending(&three_pending, "cycle leg needs exact approval");
    let scope = pending_scope(&host, &pending_id);
    host.approve(&pending_id, &scope);
    let three = send(&agent_c, chat_a, "chain hop three");
    assert_eq!(
        three.code,
        Some(0),
        "hop three after approval: {}",
        three.json
    );
    assert_eq!(three.json["status"], "started");
    wait_marker(&marker_a, "prompt:chain hop three");
    wait_until("hop three active", TIMEOUT, || {
        (host.thread(chat_a)["status"] == "running").then_some(())
    });
    std::fs::write(&release_c, b"release").expect("release hop two");
    wait_until("hop two turn released", TIMEOUT, || {
        (host.thread(chat_c)["status"] == "idle").then_some(())
    });
    std::fs::remove_file(&release_c).expect("hold next leaf prompt");
    let four = send(&agent_a, chat_b, "chain hop four");
    assert_eq!(four.code, Some(0), "hop four start: {}", four.json);
    assert_eq!(four.json["status"], "started");
    let pid4 = four.json["peer_message_id"]
        .as_str()
        .expect("hop four peer id")
        .to_owned();
    wait_marker(&marker_b, "prompt:chain hop four");
    wait_until("hop four active", TIMEOUT, || {
        (host.thread(chat_b)["status"] == "running").then_some(())
    });
    std::fs::write(&release_a, b"release").expect("release hop three");
    wait_until("hop three turn released", TIMEOUT, || {
        (host.thread(chat_a)["status"] == "idle").then_some(())
    });
    let relay_thread = host.thread(chat_b);
    let hop4 = peer_rows_in_thread(&relay_thread, &pid4)
        .into_iter()
        .find(|message| message["peer"]["direction"] == "incoming")
        .expect("hop four incoming prompt");
    assert_eq!(hop4["peer_hops"], 4, "fourth hop count: {hop4}");
    let leaf_before = host.thread(chat_c);
    let relay_outgoing_before = relay_thread["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["peer"]["direction"] == "outgoing")
                .count()
        })
        .unwrap_or(0);
    let marker_c_before = std::fs::read_to_string(&marker_c).unwrap_or_default();
    let five = send(&agent_b, chat_c, "chain hop five");
    assert_eq!(five.code, Some(5), "fifth hop rejected: {}", five.json);
    assert_eq!(error_code(&five), "invalid_state");
    assert_eq!(five.json["error"]["reason"], "loop");
    assert!(
        find_number(&five.json, -32005),
        "fifth hop carries RPC -32005: {}",
        five.json
    );
    let leaf_after = host.thread(chat_c);
    assert!(
        leaf_after["queue"].as_array().is_none_or(Vec::is_empty),
        "rejected fifth hop is not queued: {leaf_after}"
    );
    assert_eq!(
        leaf_after["completed_turns"].as_array().map(Vec::len),
        leaf_before["completed_turns"].as_array().map(Vec::len),
        "rejected fifth hop starts no turn: {leaf_after}"
    );
    assert!(leaf_after["active_turn"].is_null());
    assert!(
        !leaf_after["messages"]
            .as_array()
            .is_some_and(|messages| messages
                .iter()
                .any(|message| message["text"] == "chain hop five")),
        "rejected fifth hop never prompts the recipient: {leaf_after}"
    );
    let marker_c_after = std::fs::read_to_string(&marker_c).unwrap_or_default();
    assert_eq!(
        marker_c_before, marker_c_after,
        "rejected fifth hop leaves no prompt marker for the recipient"
    );
    let relay_after = host.thread(chat_b);
    assert_eq!(
        relay_after["messages"].as_array().map(|messages| {
            messages
                .iter()
                .filter(|message| message["peer"]["direction"] == "outgoing")
                .count()
        }),
        Some(relay_outgoing_before),
        "rejected fifth hop creates no sender receipt: {relay_after}"
    );
    std::fs::write(&release_b, b"release").expect("release hop four");
    wait_until("hop four turn released", TIMEOUT, || {
        (host.thread(chat_b)["status"] == "idle").then_some(())
    });
}

#[test]
fn b3_rate_limit_resets_on_graceful_restart() {
    let dir = scratch();
    let layout = tree(dir.path());
    let mut host = Host::start(dir);
    allow_peer_transcripts(&host);
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent_a, chat_a) = Agent::start(&host, "opencode", "sender", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));
    let first = send(&agent_a, target, "cancel rate reset 1");
    assert_eq!(first.code, Some(0), "first accepted: {}", first.json);
    assert_eq!(first.json["status"], "started");
    wait_until("target busy before restart", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    for n in 2..=5 {
        let accepted = send(&agent_a, target, &format!("rate reset {n}"));
        assert_eq!(accepted.code, Some(0), "accepted {n}: {}", accepted.json);
        assert_eq!(accepted.json["status"], "queued");
    }
    let sixth = send(&agent_a, target, "rate reset six");
    assert_eq!(
        sixth.code,
        Some(5),
        "sixth rejected before restart: {}",
        sixth.json
    );
    assert_eq!(error_code(&sixth), "rate_limited");
    assert_eq!(sixth.json["error"]["reason"], "rate_limited");
    host.restart();
    wait_until("paused queue after restart", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && thread["dispatch_paused"] == true
            && thread["queue"].as_array().map(Vec::len) == Some(4))
        .then_some(())
    });
    let reattach = host.send(chat_a, "cancel reattach sender");
    assert_eq!(
        reattach["status"], "started",
        "sender reattached: {reattach}"
    );
    wait_until("sender running after restart", TIMEOUT, || {
        (host.thread(chat_a)["status"] == "running").then_some(())
    });
    agent_a.wait_ready();
    let resume = host.send(target, "resume target dispatch");
    assert_eq!(
        resume["status"], "started",
        "explicit resume starts: {resume}"
    );
    wait_until("target queue drains after restart", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && thread["dispatch_paused"] == false
            && thread["queue"].as_array().is_none_or(Vec::is_empty))
        .then_some(())
    });
    let after_restart = send(&agent_a, target, "rate reset accepted after restart");
    assert_eq!(
        after_restart.code,
        Some(0),
        "rate limiter resets on graceful restart: {}",
        after_restart.json
    );
    assert!(
        after_restart.json["status"] == "started" || after_restart.json["status"] == "queued",
        "post-restart peer result status: {}",
        after_restart.json
    );
    assert!(
        after_restart.json["peer_message_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "post-restart accepted send has a peer id: {}",
        after_restart.json
    );
}

// ---------------------------------------------------------------------------
// Public deletion persistence for active grants without queued peers.
// ---------------------------------------------------------------------------

struct PersistedGrantOnlyCase {
    store: Store,
    state: PersistedState,
    sender: ThreadId,
    recipient: ThreadId,
    parent: Option<ThreadId>,
}

fn persisted_grant_only_case(dir: &Path, with_parent: bool) -> PersistedGrantOnlyCase {
    let root = dir.join("persisted");
    let parent_workspace = root.join("parent");
    let child_workspace = parent_workspace.join("child");
    let sender_workspace = root.join("sender");
    for path in [&parent_workspace, &child_workspace, &sender_workspace] {
        std::fs::create_dir_all(path).expect("persisted workspace");
    }
    let parent_workspace = std::fs::canonicalize(&parent_workspace).expect("canonical parent");
    let child_workspace = std::fs::canonicalize(&child_workspace).expect("canonical child");
    let sender_workspace = std::fs::canonicalize(&sender_workspace).expect("canonical sender");

    let mut chat = ChatState::new();
    let sender = chat.create_thread("Persisted Sender", &sender_workspace, AgentId::OpenCode);
    let parent = with_parent
        .then(|| chat.create_thread("Persisted Parent", &parent_workspace, AgentId::OpenCode));
    let recipient_workspace = if with_parent {
        child_workspace
    } else {
        parent_workspace
    };
    let recipient = chat.create_thread("Persisted Recipient", &recipient_workspace, AgentId::Codex);
    if let Some(parent) = parent {
        chat.thread_mut(recipient).expect("recipient").subagent = Some(Subagent {
            parent,
            model: None,
            effort: None,
            stopped_by: None,
        });
    }
    let store = Store::new(root.join("state.json"));
    let state = PersistedState::from_chat(&chat, AgentSettings::default(), UiSettings::default());
    store.save(&state).expect("seed persisted grant-only state");
    PersistedGrantOnlyCase {
        store,
        state,
        sender,
        recipient,
        parent,
    }
}

fn read_json_file(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap_or_else(|error| {
        panic!("read {}: {error}", path.display());
    });
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!("parse {}: {error}", path.display());
    })
}

fn raw_approval_grant<'a>(raw: &'a Value, grant_id: &str) -> &'a Value {
    raw["grants"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == grant_id))
        .unwrap_or_else(|| panic!("persisted grant {grant_id} exists: {raw}"))
}

fn raw_target_deleted_events(raw: &Value) -> Vec<&Value> {
    raw["events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|event| event["actor"] == "system:target_deleted")
                .collect()
        })
        .unwrap_or_default()
}

fn raw_grant_invalidations<'a>(raw: &'a Value, grant_id: &str) -> Vec<&'a Value> {
    raw["events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|event| event["event"] == "invalidated" && event["grant_id"] == grant_id)
                .collect()
        })
        .unwrap_or_default()
}

fn assert_raw_grants_invalidated(
    raw: &Value,
    affected: &[SeededGrant],
    unaffected: &[SeededGrant],
    context: &str,
) {
    for grant in affected {
        let row = raw_approval_grant(raw, &grant.grant_id);
        assert_eq!(
            row["status"], "invalidated",
            "persisted grant {} ({}) invalidates after {context}: {row}",
            grant.grant_id, grant.capability
        );
        assert!(
            row.get("ended_at").is_some_and(|value| !value.is_null()),
            "persisted grant {} records ended_at after {context}: {row}",
            grant.grant_id
        );
        let invalidations = raw_grant_invalidations(raw, &grant.grant_id);
        assert_eq!(
            invalidations.len(),
            1,
            "one persisted invalidation event for grant {} after {context}: {invalidations:?}",
            grant.grant_id
        );
        assert_eq!(
            invalidations[0]["actor"], "system:target_deleted",
            "invalidation actor for grant {} after {context}: {:?}",
            grant.grant_id, invalidations[0]
        );
    }
    assert_eq!(
        raw_target_deleted_events(raw).len(),
        affected.len(),
        "one target-deleted event per affected grant after {context}: {raw}"
    );
    for grant in unaffected {
        let row = raw_approval_grant(raw, &grant.grant_id);
        assert_eq!(
            row["status"], "active",
            "unaffected grant {} stays active after {context}: {row}",
            grant.grant_id
        );
        assert!(
            row.get("ended_at").is_none_or(Value::is_null),
            "unaffected grant {} keeps a null ended_at after {context}: {row}",
            grant.grant_id
        );
        assert!(
            raw_grant_invalidations(raw, &grant.grant_id).is_empty(),
            "unaffected grant {} has no invalidation event after {context}",
            grant.grant_id
        );
    }
}

fn assert_raw_targets_removed(raw: &Value, targets: &[ThreadId], context: &str) {
    for target in targets {
        assert!(
            persisted_thread(raw, target.get()).is_none(),
            "persisted target {target:?} stays removed after {context}: {raw}"
        );
    }
}

fn run_public_grant_only_delete_immediate(dir: &Path, with_parent: bool) {
    let fixture = persisted_grant_only_case(dir, with_parent);
    let profile_dir = dir.join("profile");
    std::fs::create_dir_all(&profile_dir).expect("create profile directory");
    let profile = Profile::new(&profile_dir);
    let approvals_path = profile.approvals_path();
    let approvals = ApprovalStore::load(&approvals_path).expect("load approvals for seeding");
    let (affected, unaffected) = seed_delete_grants(
        &approvals,
        fixture.sender,
        fixture.recipient,
        fixture.parent,
    );
    drop(approvals);
    let removed_targets = if let Some(parent) = fixture.parent {
        vec![parent, fixture.recipient]
    } else {
        vec![fixture.recipient]
    };
    let delete_target = fixture.parent.unwrap_or(fixture.recipient);

    let mut server = akerflux::api::ApiServer::start(&profile).expect("start in-process API host");
    let mut controller = Controller::new(
        Some(fixture.store.clone()),
        fixture.state.clone(),
        None,
        missing_launch(),
    );
    server.apply_launch_environment(&mut controller);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let scenario_profile = profile.clone();
    let scenario_profile_dir = profile_dir.clone();
    let scenario_approvals = approvals_path.clone();
    let scenario_affected = affected.clone();
    let scenario_unaffected = unaffected.clone();
    let scenario_targets = removed_targets.clone();
    let scenario = std::thread::spawn(move || {
        let (code, json) = owner_profile_call(
            scenario_profile.dir(),
            &["threads", "delete", &delete_target.get().to_string()],
        );
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if code == Some(0) {
                for target in &scenario_targets {
                    let (read_code, read_json) = owner_profile_call(
                        &scenario_profile_dir,
                        &["threads", "read", &target.get().to_string()],
                    );
                    assert_eq!(
                        read_code,
                        Some(5),
                        "deleted grant-only target {target:?} is not readable: {read_json}"
                    );
                    assert_eq!(read_json["error"]["code"], "not_found");
                }
                assert_grants_invalidated_after_delete(
                    &scenario_profile_dir,
                    &scenario_approvals,
                    &scenario_affected,
                    &scenario_unaffected,
                    "public API immediate delete success",
                );
            }
        }));
        thread_done.store(true, Ordering::SeqCst);
        (code, json, outcome)
    });
    while !done.load(Ordering::SeqCst) && !server.shutdown_requested() {
        let worker_changed = controller.poll();
        let api_changed = server.poll(&mut controller);
        if worker_changed || api_changed {
            server.publish(&mut controller);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (code, json, outcome) = scenario.join().expect("public delete scenario thread");
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
    assert_eq!(
        code,
        Some(0),
        "public API delete with active grants and no queued peers succeeds: {json}"
    );
    assert_eq!(json["deleted"], Value::Bool(true));
    let raw_chat = read_persisted_json(&fixture.store);
    assert_raw_targets_removed(&raw_chat, &removed_targets, "public API immediate success");
    assert!(
        persisted_thread(&raw_chat, fixture.sender.get()).is_some(),
        "sender remains in the immediately persisted chat snapshot: {raw_chat}"
    );
    let raw_approvals = read_json_file(&approvals_path);
    assert_raw_grants_invalidated(
        &raw_approvals,
        &affected,
        &unaffected,
        "public API immediate success",
    );
    controller.shutdown();
}

#[test]
fn b2e_delete_active_grants_no_peer_public_api_commits_immediately() {
    let direct = scratch();
    run_public_grant_only_delete_immediate(direct.path(), false);
    let cascade = scratch();
    run_public_grant_only_delete_immediate(cascade.path(), true);
}

// ---------------------------------------------------------------------------
// B2e authority during recovery: unsettled deletion exact-grant gates.
// ---------------------------------------------------------------------------

const UNSETTLED_REMOVED_TITLE: &str = "UNSETTLED_REMOVED_SECRET_TITLE";
const UNSETTLED_REMOVED_PAYLOAD: &str = "UNSETTLED_REMOVED_SECRET_PAYLOAD";

fn seed_terminal_grant(
    approvals: &ApprovalStore,
    requester: &str,
    capability: &str,
    target: ThreadId,
) -> SeededGrant {
    let attempt = ApprovalAttempt {
        owning_thread: None,
        requester: requester.into(),
        capability: capability.into(),
        target: target.get().to_string(),
        scope: "thread".into(),
        reason: format!(
            "Independent recovery terminal grant for {capability} on thread {}.",
            target.get()
        ),
    };
    let (request, created) = approvals
        .request(attempt.clone())
        .unwrap_or_else(|error| panic!("request terminal grant {capability}: {error}"));
    assert!(created, "fresh terminal grant request for {capability}");
    let (_, grant) = approvals
        .decide(&request.id, "thread", true, "independent-owner")
        .unwrap_or_else(|error| panic!("approve terminal grant {capability}: {error}"));
    let grant = grant.expect("approved terminal grant");
    SeededGrant {
        attempt,
        grant_id: grant.id,
        request_id: request.id,
        target,
        capability: capability.into(),
    }
}

struct UnsettledAuthorityPaths {
    profile_dir: PathBuf,
    approvals_path: PathBuf,
    store: Store,
    sender: ThreadId,
    other: ThreadId,
    removed: ThreadId,
    affected: Vec<SeededGrant>,
    unaffected: Vec<SeededGrant>,
    terminal_token: String,
    parent_token_file: PathBuf,
    marker: PathBuf,
}

fn run_unsettled_deletion_fixture<F>(dir: &Path, scenario: F)
where
    F: FnOnce(UnsettledAuthorityPaths, StoreWriteBlock) + Send + 'static,
{
    let root = dir.join("recovered");
    let sender_workspace = root.join("sender");
    let other_workspace = root.join("other");
    let removed_workspace = root.join("removed-child");
    for path in [&sender_workspace, &other_workspace, &removed_workspace] {
        std::fs::create_dir_all(path).expect("recovered workspace");
    }
    let sender_workspace = std::fs::canonicalize(&sender_workspace).expect("canonical sender");
    let other_workspace = std::fs::canonicalize(&other_workspace).expect("canonical other");
    let removed_workspace = std::fs::canonicalize(&removed_workspace).expect("canonical removed");

    let mut chat = ChatState::new();
    let sender = chat.create_thread("Recovered Sender", &sender_workspace, AgentId::OpenCode);
    let other = chat.create_thread("Recovered Unaffected", &other_workspace, AgentId::Codex);
    let removed = chat.create_thread(UNSETTLED_REMOVED_TITLE, &removed_workspace, AgentId::Codex);
    let _ = chat.send(removed, UNSETTLED_REMOVED_PAYLOAD);
    assert!(
        chat.remove_thread(removed).is_some(),
        "remove recovered target"
    );
    chat.select(sender);
    let store = Store::new(root.join("chat-state.json"));
    let state = PersistedState::from_chat(&chat, AgentSettings::default(), UiSettings::default());
    store.save(&state).expect("seed recovered chat state");
    assert!(
        persisted_thread(&read_persisted_json(&store), removed.get()).is_none(),
        "the recovered chat store is already durable without the removed target"
    );

    let profile_dir = dir.join("profile");
    std::fs::create_dir_all(&profile_dir).expect("create recovered profile");
    let profile = Profile::new(&profile_dir);
    let approvals_path = profile.approvals_path();

    let mut grants = GrantStore::load(profile.grants_path()).expect("load grants for seeding");
    grants
        .set_policy(vec![
            "permissions.request".into(),
            "permissions.requests".into(),
            "permissions.status".into(),
        ])
        .expect("restrict terminal policy for exact-approval fallbacks");
    let terminal_grant = grants
        .issue(
            "recovered-terminal".into(),
            None,
            vec![
                "permissions.request".into(),
                "threads.select".into(),
                "queue.list".into(),
            ],
            None,
            None,
            false,
        )
        .expect("issue terminal grant");
    let terminal_token = terminal_grant.token.clone();
    let terminal_requester = format!("terminal:{}", terminal_grant.id);
    drop(grants);

    let approvals = ApprovalStore::load(&approvals_path).expect("load approvals for seeding");
    let mut affected = Vec::new();
    for capability in [
        "threads.send",
        "threads.read",
        "queue.list",
        "threads.resolve",
    ] {
        affected.push(seed_thread_grant(&approvals, sender, capability, removed));
    }
    for capability in ["threads.select", "queue.list"] {
        affected.push(seed_terminal_grant(
            &approvals,
            &terminal_requester,
            capability,
            removed,
        ));
    }
    let mut unaffected = Vec::new();
    for capability in ["threads.read", "threads.resolve"] {
        unaffected.push(seed_thread_grant(&approvals, sender, capability, other));
    }
    drop(approvals);

    // Synthesize the recovered state left after the chat commit and before
    // approval finalization: the target is absent from the chat store, the
    // active grants remain durable, and the pending deletion record is still
    // present in approvals.json.
    let mut raw_approvals = read_json_file(&approvals_path);
    raw_approvals["pending_deletions"] = json!([{
        "targets": [removed.get().to_string()]
    }]);
    std::fs::write(
        &approvals_path,
        serde_json::to_vec_pretty(&raw_approvals).expect("encode recovered approvals"),
    )
    .expect("persist recovered pending deletion");

    let token_file = root.join("parent-grant.token");
    let marker = root.join("parent.marker");
    let release = root.join("parent.release");
    let script = root.join("capture-parent-grant.sh");
    let script_body = format!(
        "#!/bin/sh\numask 077\n\
         printf '%s' \"$AKERFLUX_GRANT\" > '{token}.tmp'\n\
         mv '{token}.tmp' '{token}'\n\
         exec '{fixture}' --mode prompt-marker --marker-file '{marker}' --prompt-release-file '{release}' \"$@\"\n",
        token = token_file.display(),
        fixture = FIXTURE,
        marker = marker.display(),
        release = release.display(),
    );
    std::fs::write(&script, script_body).expect("write token capture launcher");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("token capture launcher mode");

    let mut server = akerflux::api::ApiServer::start(&profile).expect("start in-process API host");
    let launch_script = script.clone();
    let launch: LaunchProvider = Arc::new(move |_| Ok(Launch::new(launch_script.clone())));
    let mut controller = Controller::new(Some(store.clone()), state, None, launch);

    // Block approval finalization before startup attaches the approval store.
    // Normal recovery fails to persist and leaves the removed target blocked.
    let block = StoreWriteBlock::new(&profile_dir);
    server.apply_launch_environment(&mut controller);

    let paths = UnsettledAuthorityPaths {
        profile_dir: profile_dir.clone(),
        approvals_path,
        store,
        sender,
        other,
        removed,
        affected,
        unaffected,
        terminal_token,
        parent_token_file: token_file,
        marker,
    };
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let scenario = std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scenario(paths, block);
        }));
        thread_done.store(true, Ordering::SeqCst);
        outcome
    });
    while !done.load(Ordering::SeqCst) && !server.shutdown_requested() {
        let worker_changed = controller.poll();
        let api_changed = server.poll(&mut controller);
        if worker_changed || api_changed {
            server.publish(&mut controller);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let outcome = scenario.join().expect("recovered deletion scenario thread");
    controller.shutdown();
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

fn capture_parent_token(paths: &UnsettledAuthorityPaths) -> String {
    let sender = paths.sender.get().to_string();
    let (code, json) = owner_profile_call(
        &paths.profile_dir,
        &["threads", "send", &sender, "bootstrap parent credential"],
    );
    assert_eq!(
        code,
        Some(0),
        "owner bootstraps the sender worker for a parent credential: {json}"
    );
    let token = wait_until("captured parent grant token", TIMEOUT, || {
        std::fs::read_to_string(&paths.parent_token_file)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    });
    std::fs::remove_file(&paths.parent_token_file)
        .expect("remove temporary parent grant credential promptly");
    wait_marker(&paths.marker, "prompt:bootstrap parent credential");
    token
}

fn assert_store_error_result(result: &(Option<i32>, Value), label: &str) {
    let (code, json) = result;
    assert_eq!(*code, Some(5), "{label} returns exit 5: {json}");
    assert_eq!(
        json["error"]["code"], "store_error",
        "{label} uses store_error: {json}"
    );
    assert!(
        find_number(json, -32008),
        "{label} carries RPC -32008: {json}"
    );
    assert_no_target_content(json, label);
}

fn normalize_privacy_error(json: &Value) -> Value {
    let mut error = normalize_error(json);
    if let Some(message) = error["message"].as_str()
        && let Some(temp_start) = message.rfind("/.tmp")
        && let Some(temp_end) = message[temp_start..].find('"')
    {
        error["message"] = json!(format!(
            "{}/.tmpXXXXXX{}",
            &message[..temp_start],
            &message[temp_start + temp_end..]
        ));
    }
    error
}

fn store_error_mismatch(label: &str, result: &(Option<i32>, Value)) -> Option<String> {
    let (code, json) = result;
    let text = json.to_string();
    let clean = !text.contains(UNSETTLED_REMOVED_TITLE)
        && !text.contains(UNSETTLED_REMOVED_PAYLOAD)
        && ["thread", "queue", "messages", "peer_message_id"]
            .iter()
            .all(|field| json.get(field).is_none());
    if *code == Some(5)
        && json["error"]["code"] == "store_error"
        && find_number(json, -32008)
        && clean
    {
        None
    } else {
        Some(format!(
            "{label}: expected exit 5 store_error RPC -32008 without target content, got exit {:?} {}",
            code, json
        ))
    }
}

fn assert_no_target_content(json: &Value, label: &str) {
    let text = json.to_string();
    assert!(
        !text.contains(UNSETTLED_REMOVED_TITLE),
        "{label} discloses the removed target title: {json}"
    );
    assert!(
        !text.contains(UNSETTLED_REMOVED_PAYLOAD),
        "{label} discloses the removed target content: {json}"
    );
    for field in ["thread", "queue", "messages", "peer_message_id"] {
        assert!(
            json.get(field).is_none(),
            "{label} has no protected {field} payload: {json}"
        );
    }
}

#[test]
fn b2e_unsettled_deletion_exact_grants_fail_closed_across_authority_paths() {
    let dir = scratch();
    run_unsettled_deletion_fixture(dir.path(), |paths, block| {
        let parent_token = capture_parent_token(&paths);
        let profile = &paths.profile_dir;
        let removed = paths.removed.get().to_string();
        let other = paths.other.get().to_string();
        let sender = paths.sender.get().to_string();

        let raw_approvals_before = read_json_file(&paths.approvals_path);
        let sender_before = owner_profile_call(profile, &["threads", "read", &sender]).1;
        let sender_messages_before = sender_before["thread"]["messages"]
            .as_array()
            .map_or(0, Vec::len);
        let sender_queue_before = sender_before["thread"]["queue"]
            .as_array()
            .map_or(0, Vec::len);
        let sender_peers_before = peer_receipt_total(&sender_before);

        // Chat-bound exact grants: peer send, transcript, queue and metadata.
        let mut mismatches = Vec::new();
        {
            let mut check = |label: &str, result: &(Option<i32>, Value)| {
                if let Some(mismatch) = store_error_mismatch(label, result) {
                    mismatches.push(mismatch);
                }
            };
            let peer_send = grant_call(
                profile,
                &parent_token,
                &["threads", "send", &removed, "unsettled peer send"],
            );
            check("unsettled parent threads.send", &peer_send);
            let transcript = grant_call(profile, &parent_token, &["threads", "read", &removed]);
            check("unsettled parent threads.read", &transcript);
            let queue = grant_call(profile, &parent_token, &["queue", "list", &removed]);
            check("unsettled parent queue.list", &queue);
            let metadata = grant_call(profile, &parent_token, &["threads", "resolve", &removed]);
            check("unsettled parent threads.resolve", &metadata);

            // Generic exact-approval evaluator with a terminal credential whose
            // profile allowlist omits these operations.
            let target = json!({ "thread": removed.parse::<u64>().expect("thread id") });
            let generic = |method| {
                crate::support::token_call(profile, &paths.terminal_token, method, target.clone())
            };
            check("unsettled generic threads.select", &generic("threads.select"));
            let generic_queue = generic("queue.list");
            check("unsettled generic queue.list", &generic_queue);
        }

        let sender_after = owner_profile_call(profile, &["threads", "read", &sender]).1;
        assert_eq!(
            sender_after["thread"]["messages"]
                .as_array()
                .map_or(0, Vec::len),
            sender_messages_before,
            "rejected affected calls add no sender message or receipt: {sender_after}"
        );
        assert_eq!(
            sender_after["thread"]["queue"]
                .as_array()
                .map_or(0, Vec::len),
            sender_queue_before,
            "rejected affected calls add no queue entry: {sender_after}"
        );
        assert_eq!(
            peer_receipt_total(&sender_after),
            sender_peers_before,
            "rejected affected calls create no peer receipt: {sender_after}"
        );
        assert_eq!(
            read_json_file(&paths.approvals_path),
            raw_approvals_before,
            "blocked exact-grant rejection writes no approval state while finalization fails"
        );
        let raw_chat = read_persisted_json(&paths.store);
        assert!(
            persisted_thread(&raw_chat, paths.removed.get()).is_none(),
            "rejected affected calls add no removed target to the chat store: {raw_chat}"
        );

        // A known unaffected grant keeps working while recovery is blocked.
        let allowed_read = grant_call(profile, &parent_token, &["threads", "read", &other]);
        assert_eq!(
            allowed_read.0,
            Some(0),
            "unaffected threads.read grant still works: {}",
            allowed_read.1
        );
        assert_eq!(
            allowed_read.1["thread"]["id"].as_u64(),
            Some(paths.other.get())
        );
        let allowed_metadata = grant_call(profile, &parent_token, &["threads", "resolve", &other]);
        assert_eq!(
            allowed_metadata.0,
            Some(0),
            "unaffected threads.resolve grant still works: {}",
            allowed_metadata.1
        );
        assert_eq!(
            allowed_metadata.1["thread"]["id"].as_u64(),
            Some(paths.other.get())
        );

        // Owner retry of Delete reports the blocked finalization as store_error
        // without changing approvals or grants.
        let failed_delete = owner_profile_call(profile, &["threads", "delete", &removed]);
        assert_store_error_result(
            &failed_delete,
            "owner retry Delete while finalization fails",
        );
        assert_eq!(
            read_json_file(&paths.approvals_path),
            raw_approvals_before,
            "failed owner Delete retry leaves durable grants and audit unchanged"
        );

        drop(block);
        let recovered_delete = owner_profile_call(profile, &["threads", "delete", &removed]);
        assert_eq!(
            recovered_delete.0,
            Some(5),
            "owner retry after recovery reports generic not_found: {}",
            recovered_delete.1
        );
        assert_eq!(recovered_delete.1["error"]["code"], "not_found");
        assert!(
            find_number(&recovered_delete.1, -32002),
            "recovered Delete retry carries generic RPC -32002: {}",
            recovered_delete.1
        );
        assert_no_target_content(&recovered_delete.1, "recovered Delete retry");

        let raw_approvals_after = read_json_file(&paths.approvals_path);
        assert!(
            raw_approvals_after["pending_deletions"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "successful settlement clears the pending deletion: {raw_approvals_after}"
        );
        assert_raw_grants_invalidated(
            &raw_approvals_after,
            &paths.affected,
            &paths.unaffected,
            "unsettled deletion settlement recovery",
        );

        let repeated_delete = owner_profile_call(profile, &["threads", "delete", &removed]);
        assert_eq!(
            repeated_delete.0,
            Some(5),
            "repeated Delete retry stays generic not_found: {}",
            repeated_delete.1
        );
        assert_eq!(repeated_delete.1["error"]["code"], "not_found");
        assert!(
            find_number(&repeated_delete.1, -32002),
            "repeated Delete retry carries generic RPC -32002: {}",
            repeated_delete.1
        );
        assert_raw_grants_invalidated(
            &read_json_file(&paths.approvals_path),
            &paths.affected,
            &paths.unaffected,
            "repeated Delete retry settlement",
        );

        assert!(
            mismatches.is_empty(),
            "unsettled deletion exact grants bypassed blocked finalization:\n{}",
            mismatches.join("\n")
        );
    });
}

#[test]
fn b2e_unsettled_deletion_unapproved_requests_keep_existence_privacy() {
    let dir = scratch();
    run_unsettled_deletion_fixture(dir.path(), |paths, block| {
        let parent_token = capture_parent_token(&paths);
        let profile = &paths.profile_dir;
        let removed = paths.removed.get().to_string();
        let unknown = 9_999_999_u64.to_string();
        let raw_approvals_before = read_json_file(&paths.approvals_path);

        let removed_stop = grant_call(profile, &parent_token, &["threads", "stop", &removed]);
        let unknown_stop = grant_call(profile, &parent_token, &["threads", "stop", &unknown]);
        assert_store_error_result(&removed_stop, "unapproved removed target while blocked");
        assert_store_error_result(&unknown_stop, "unapproved unknown target while blocked");
        assert_eq!(
            normalize_privacy_error(&removed_stop.1),
            normalize_privacy_error(&unknown_stop.1),
            "unapproved removed and unknown targets have equivalent disclosure: removed={} unknown={}",
            removed_stop.1,
            unknown_stop.1
        );
        assert_eq!(
            read_json_file(&paths.approvals_path),
            raw_approvals_before,
            "equivalent unapproved requests create no persisted approval record while blocked"
        );
        drop(block);
    });
}

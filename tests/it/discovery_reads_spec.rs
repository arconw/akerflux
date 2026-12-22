//! Independent spec tests for issue #8: discovery and reads.
//!
//! Oracle: issue #8, the #17 authority rules, the #19 approval lifecycle and the
//! public CLI/API. Agent calls run through a launcher the host starts as the
//! chat's ACP agent, so they carry the owning chat's injected identity.
//!
//! Run:
//!   cargo test --test discovery_reads_spec -- --test-threads=1
//! Single scenario:
//!   cargo test --test discovery_reads_spec <test_name> -- --test-threads=1

#![allow(clippy::too_many_lines)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Host and CLI helpers
// ---------------------------------------------------------------------------

fn scratch_root() -> PathBuf {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/08-discovery-reads");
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
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\nif [ -n \"$AKERFLUX_CALLER\" ] && {{ [ ! -f \"$DIR/caller-cwd\" ] || [ \"$(pwd -P)\" = \"$(cat \"$DIR/caller-cwd\")\" ]; }}; then\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nLOOP=$!\nfi\n{command} \"$@\"; code=$?\nif [ -n \"$LOOP\" ]; then kill $LOOP; fi\nexit $code\n",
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
        let staging = self.dir.join(format!("command-{id}"));
        std::fs::write(&staging, args).expect("write agent command");
        std::fs::rename(staging, self.dir.join("q").join(&id)).expect("publish agent command");
        id
    }

    fn finish_call(&self, id: &str, args: &str) -> AgentCall {
        let result = self.dir.join("r");
        let description = format!("{} command {id} ({args})", self.dir.display());
        let code = wait_until(&description, TIMEOUT, || {
            let code = std::fs::read_to_string(result.join(format!("{id}.code"))).ok()?;
            code.trim().parse::<i32>().ok()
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
        self.finish_call(&id, args)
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
        .arg("--grant")
        .arg(token)
        .args(args)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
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
fn discovery_is_scoped_to_authority() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let in_scope = host.create_thread("opencode", &layout.repo.join("child"));
    rename_thread(&host, in_scope, "IN_SCOPE_TITLE_XYZ");
    let foreign = host.create_thread("opencode", &layout.other);
    rename_thread(&host, foreign, "FOREIGN_TITLE_XYZ");

    let listing = agent.call("call threads.list '{}'");
    assert_eq!(listing.code, Some(0), "listing works: {}", listing.json);
    let text = listing.json.to_string();
    assert!(
        text.contains("IN_SCOPE_TITLE_XYZ"),
        "an in-scope chat is discoverable: {text}"
    );
    assert!(
        !text.contains("FOREIGN_TITLE_XYZ"),
        "a foreign chat title must not appear: {text}"
    );
    assert!(json_has_thread(&listing.json, in_scope));
    assert!(
        !json_has_thread(&listing.json, foreign),
        "a foreign chat row must not appear: {text}"
    );

    // A filtered list exposes the selection only when that thread is visible.
    owner_json(&host.profile, &["threads", "select", &foreign.to_string()]);
    let filtered = agent.call("call threads.list '{}'");
    assert_eq!(filtered.code, Some(0), "listing works: {}", filtered.json);
    assert_ne!(
        filtered.json["selection"].as_u64(),
        Some(foreign),
        "the selection must not reveal a foreign chat: {}",
        filtered.json
    );

    assert_allowed(&agent.read(in_scope), in_scope, "in-scope read");
    assert_pending(&agent.read(foreign), "foreign read pends");
}

#[test]
fn listing_never_exposes_transcript_queue_or_diff() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let workspace = layout.repo.join("child");
    seed_git_workspace(&workspace);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let visible = host.create_thread("codex", &workspace);
    rename_thread(&host, visible, "VISIBLE_TITLE_XYZ");
    host.send(visible, "cancel SECRET_TRANSCRIPT_TEXT_XYZ");
    wait_until("visible chat running", TIMEOUT, || {
        (host.thread(visible)["status"] == "running").then_some(())
    });
    host.send(visible, "SECRET_QUEUE_TEXT_XYZ");
    wait_until("visible chat queue", TIMEOUT, || {
        (host.thread(visible)["queue"]
            .as_array()
            .is_some_and(|queue| !queue.is_empty()))
        .then_some(())
    });
    let foreign = host.create_thread("opencode", &layout.other);
    rename_thread(&host, foreign, "FOREIGN_TITLE_XYZ");

    let listing = agent.call("call threads.list '{}'");
    assert_eq!(listing.code, Some(0), "listing works: {}", listing.json);
    let text = listing.json.to_string();
    for secret in [
        "SECRET_TRANSCRIPT_TEXT_XYZ",
        "SECRET_QUEUE_TEXT_XYZ",
        "SECRET_DIFF_LINE_XYZ",
        "FOREIGN_TITLE_XYZ",
    ] {
        assert!(
            !text.contains(secret),
            "discovery must not expose {secret}: {text}"
        );
    }
}

#[test]
fn targeted_read_pends_identically_and_denial_is_final() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let existing = host.create_thread("opencode", &layout.other);
    let missing: u64 = 9_999_999;

    let existing_call = agent.read(existing);
    let missing_call = agent.read(missing);
    let existing_id = assert_pending(&existing_call, "existing foreign target");
    assert_pending(&missing_call, "missing foreign target");
    assert_eq!(
        normalize_error(&existing_call.json),
        normalize_error(&missing_call.json),
        "existing and missing targets look identical: {existing_call:?} / {missing_call:?}"
    );
    assert!(
        !existing_call.json.to_string().contains("not_found")
            && !missing_call.json.to_string().contains("not_found"),
        "no existence leak"
    );

    host.deny(&existing_id, "thread");
    for attempt in 0..2 {
        let retry = agent.read(existing);
        assert_eq!(retry.code, Some(4));
        assert_eq!(
            error_code(&retry),
            "permission_request_denied",
            "denial is final on retry {attempt}: {}",
            retry.json
        );
        assert!(find_number(&retry.json, -32012));
    }
    assert_pending(&agent.read(missing), "the missing target is still pending");
}

#[test]
fn resolve_is_metadata_only_and_separate_from_the_read_gate() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.resolve",
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let foreign = host.create_thread("codex", &layout.other);
    host.send(foreign, "SECRET_RESOLVE_TEXT_XYZ");
    wait_until("foreign transcript", TIMEOUT, || {
        host.thread(foreign)["messages"]
            .as_array()
            .is_some_and(|messages| !messages.is_empty())
            .then_some(())
    });

    let resolve = format!("call threads.resolve '{{\"thread\":{foreign}}}'");
    let request = assert_pending(
        &agent.call(&resolve),
        "an out-of-scope resolve creates a request",
    );
    let scope = pending_scope(&host, &request);
    host.approve(&request, &scope);
    let metadata = agent.call(&resolve);
    assert_eq!(
        metadata.code,
        Some(0),
        "the approved resolve returns metadata: {}",
        metadata.json
    );
    let text = metadata.json.to_string();
    assert!(
        !text.contains("SECRET_RESOLVE_TEXT_XYZ"),
        "resolve is metadata only and never returns the transcript: {text}"
    );
    assert!(
        metadata.json["thread"]["messages"].is_null(),
        "resolve carries no messages field: {text}"
    );

    // Resolving metadata does not satisfy the separate transcript read gate.
    assert_pending(&agent.read(foreign), "the read gate is separate");
}

#[test]
fn session_resolution_pends_for_other_missing_and_out_of_scope() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.resolve",
            "sessions.list",
            "sessions.state",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let canonical = std::fs::canonicalize(&layout.repo).expect("canonical workspace");
    let workspace = canonical.display().to_string();
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let resolve = |session_id: &str, workspace: &str| {
        agent.call(&format!(
            "call sessions.resolve '{{\"agent\":\"opencode\",\"session_id\":\"{session_id}\",\"workspace\":\"{workspace}\"}}'"
        ))
    };

    // Another session id in the caller's directory pends, without revealing
    // whether it exists.
    let other = resolve("other-session", &workspace);
    assert_pending(&other, "another session id in the own directory pends");
    let missing = resolve("missing-session", &workspace);
    assert_pending(&missing, "a missing session id looks the same");
    assert!(
        !other.json.to_string().contains("not_found")
            && !missing.json.to_string().contains("not_found"),
        "session existence must not leak"
    );

    // An out-of-scope workspace pends.
    let outside = resolve("fixture-session", &layout.other.display().to_string());
    assert_pending(&outside, "an out-of-scope workspace pends");
}

#[test]
fn in_scope_read_returns_content() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let descendant = host.create_thread("opencode", &layout.repo.join("child"));

    assert_allowed(&agent.read(descendant), descendant, "in-scope read");
    assert!(
        host.pending().is_empty(),
        "an in-scope read needs no request: {:?}",
        host.pending()
    );
}

#[test]
fn session_collision_does_not_select_foreign_chat() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "sessions.reconnect",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let own = host.create_thread("codex", &layout.repo.join("child"));
    let foreign = host.create_thread("codex", &layout.other);
    host.send(own, "cancel own turn");
    host.send(foreign, "cancel foreign turn");
    for thread in [own, foreign] {
        wait_until("chat session running", TIMEOUT, || {
            (host.thread(thread)["status"] == "running").then_some(())
        });
    }
    let own_session = host.thread(own)["session_id"].clone();
    let foreign_session = host.thread(foreign)["session_id"].clone();
    assert_eq!(
        own_session, foreign_session,
        "the fixture forces a session id collision"
    );

    // Reconnect is outside the default authority cut: both attempts pend and no
    // chat is rebound or selected.
    assert_pending(
        &agent.call(&format!("call sessions.reconnect '{{\"thread\":{own}}}'")),
        "reconnect of the own chat pends",
    );
    assert_pending(
        &agent.call(&format!(
            "call sessions.reconnect '{{\"thread\":{foreign}}}'"
        )),
        "reconnect of the foreign chat pends",
    );
    assert_eq!(
        host.thread(own)["session_id"],
        own_session,
        "the own chat keeps its binding"
    );
    assert_eq!(
        host.thread(foreign)["session_id"],
        foreign_session,
        "the foreign chat is never rebound by the collision"
    );
}

#[test]
fn sessions_pagination_does_not_leak_foreign_rows() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "sessions.list",
            "sessions.state",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _target_agent = Agent::install(&host, "codex", "target", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let own = host.create_thread("codex", &layout.repo.join("child"));
    let foreign = host.create_thread("codex", &layout.other);
    host.send(own, "cancel own turn");
    host.send(foreign, "cancel foreign turn");
    for thread in [own, foreign] {
        wait_until("chat session running", TIMEOUT, || {
            (host.thread(thread)["status"] == "running").then_some(())
        });
    }
    rename_thread(&host, foreign, "FOREIGN_TITLE_XYZ");

    for more in [false, true] {
        let response = agent.call(&format!(
            "call sessions.list '{{\"agent\":\"codex\",\"more\":{more}}}'"
        ));
        assert_eq!(
            response.code,
            Some(0),
            "sessions page works (more={more}): {}",
            response.json
        );
        let text = response.json.to_string();
        assert!(
            !text.contains("FOREIGN_TITLE_XYZ"),
            "a page must not leak the foreign title: {text}"
        );
        assert!(
            !text.contains(&format!("\"thread\":{foreign}")),
            "a page must not leak the foreign thread id: {text}"
        );
    }
}

#[test]
fn pagination_cursor_hides_when_no_visible_rows() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    // The adapter reports sessions in an out-of-scope workspace only.
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "reader",
        "list-pages",
        &format!("--list-cwd {}", layout.other.display()),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();

    let page = loaded_sessions(&agent, "opencode", false);
    assert!(
        page["sessions"]
            .as_array()
            .is_some_and(|rows| rows.is_empty()),
        "no visible rows: {page}"
    );
    assert!(
        page["next_cursor"].is_null(),
        "no cursor may imply hidden rows: {page}"
    );
}

#[test]
fn pagination_pages_only_visible_rows() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let workspace = std::fs::canonicalize(&layout.repo)
        .expect("canonical workspace")
        .display()
        .to_string();
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "reader",
        "list-pages",
        &format!("--list-cwd {workspace}"),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();

    let first = loaded_sessions(&agent, "opencode", false);
    let rows = first["sessions"].as_array().cloned().unwrap_or_default();
    assert!(!rows.is_empty(), "visible rows exist: {first}");
    for row in &rows {
        assert_eq!(
            row["workspace"].as_str(),
            Some(workspace.as_str()),
            "the result contains only visible rows: {first}"
        );
    }
    if first["next_cursor"].as_str().is_some() {
        // If a cursor is exposed, its page must also contain only visible rows
        // and must end with no further cursor.
        let second = loaded_sessions(&agent, "opencode", true);
        let next_rows = second["sessions"].as_array().cloned().unwrap_or_default();
        for row in &next_rows {
            assert_eq!(
                row["workspace"].as_str(),
                Some(workspace.as_str()),
                "the next page contains only visible rows: {second}"
            );
        }
        assert!(
            second["next_cursor"].is_null(),
            "the last page has no cursor: {second}"
        );
    } else {
        // The host aggregates the visible pages: every adapter row is present
        // and no cursor implies hidden rows.
        assert_eq!(
            rows.len(),
            3,
            "all visible adapter rows are present: {first}"
        );
    }
}

#[test]
fn workspace_oracle_missing_vs_out_of_scope() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let resolve = |workspace: &str| {
        agent.call(&format!(
            "call sessions.resolve '{{\"agent\":\"opencode\",\"session_id\":\"fixture-session\",\"workspace\":\"{workspace}\"}}'"
        ))
    };

    let out_of_scope = resolve(
        &std::fs::canonicalize(&layout.other)
            .expect("canonical other")
            .display()
            .to_string(),
    );
    let missing_outside = resolve("/nonexistent/akerflux-spec-workspace");
    let _outside_request =
        assert_pending(&out_of_scope, "an existing out-of-scope workspace pends");
    let missing_request =
        assert_pending(&missing_outside, "a missing out-of-scope workspace pends");
    assert_eq!(
        normalize_error(&out_of_scope.json),
        normalize_error(&missing_outside.json),
        "the workspace oracle does not reveal existence: {out_of_scope:?} / {missing_outside:?}"
    );

    // Approving a selector with no target grants no future access: the retry
    // resolves to not_found.
    let scope = pending_scope(&host, &missing_request);
    host.approve(&missing_request, &scope);
    let retried = resolve("/nonexistent/akerflux-spec-workspace");
    assert_eq!(
        retried.code,
        Some(5),
        "a missing target after approval is not_found: {}",
        retried.json
    );
    assert_eq!(error_code(&retried), "not_found");

    let missing_inside = resolve(&layout.repo.join("absent").display().to_string());
    assert_eq!(
        missing_inside.code,
        Some(2),
        "a missing in-scope workspace is invalid: {}",
        missing_inside.json
    );
    assert_eq!(error_code(&missing_inside), "invalid_argument");
}

#[test]
fn canonical_import_does_not_duplicate() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::allow_in_folders(&host.profile, host._dir.path(), &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    // The adapter reports a non-canonical path that resolves to the chat.
    let link = layout.repo.parent().expect("tree root").join("repo-link");
    std::os::unix::fs::symlink(&layout.repo, &link).expect("symlink");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "reader",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            link.display()
        ),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("chat session binding", TIMEOUT, || {
        host.thread(chat)["segments"]
            .as_array()
            .and_then(|segments| segments.first())
            .and_then(|segment| segment["session_id"].as_str())
            .is_some_and(|session| session == "fixture-session")
            .then_some(())
    });
    wait_until("first turn completed", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|turns| !turns.is_empty())
            .then_some(())
    });
    let rows = loaded_sessions(&agent, "opencode", false);
    let sessions = rows["sessions"].as_array().cloned().unwrap_or_default();
    // The alias row may be filtered before import; when it is visible, importing
    // it must bind without duplicating the chat or the binding.
    let own_index = sessions
        .iter()
        .position(|row| row["session_id"] == "fixture-session")
        .unwrap_or_else(|| panic!("the authorized alias row is visible: {rows}"));

    let threads_before = host.thread(chat);
    let before_ids: Vec<String> = threads_before["segments"]
        .as_array()
        .map(|segments| {
            segments
                .iter()
                .filter_map(|segment| segment["session_id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let thread_count = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);

    let listing_id = rows["listing_id"].as_str().expect("owner listing id");
    let imported = agent.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{listing_id}\",\"index\":{own_index}}}'"
    ));
    assert_eq!(
        imported.code,
        Some(0),
        "canonical import succeeds: {}",
        imported.json
    );
    assert_eq!(
        imported.json["thread"]["id"].as_u64(),
        Some(chat),
        "the import reuses the existing chat: {}",
        imported.json
    );

    let thread_count_after = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    assert_eq!(
        thread_count_after, thread_count,
        "a canonical path must not create a second chat"
    );
    let after = host.thread(chat);
    let after_ids: Vec<String> = after["segments"]
        .as_array()
        .map(|segments| {
            segments
                .iter()
                .filter_map(|segment| segment["session_id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut unique = after_ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        after_ids.len(),
        "the import must not duplicate the binding: {after_ids:?}"
    );
    for session in &before_ids {
        assert!(
            after_ids.contains(session),
            "the existing binding survives the import: {after_ids:?}"
        );
    }
}

#[test]
fn unbound_credential_is_scoped_to_its_requests() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "threads.read",
            "sessions.list",
            "sessions.state",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let seeded = host.create_thread("opencode", &layout.repo.join("child"));
    rename_thread(&host, seeded, "UNBOUND_SEEDED_TITLE");
    let grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "unbound-spec",
            "--allow",
            "threads.list",
            "--allow",
            "threads.read",
            "--allow",
            "sessions.list",
        ],
    );
    let token = grant["token"].as_str().expect("grant token").to_owned();

    // Lists stay empty for an unbound credential.
    let (code, listing) = grant_call(&host.profile, &token, &["threads", "list"]);
    assert_eq!(code, Some(0), "the unbound list succeeds: {listing}");
    assert_eq!(
        listing["threads"].as_array().map(Vec::len),
        Some(0),
        "no chats for an unbound credential: {listing}"
    );
    assert!(
        listing["selection"].is_null(),
        "no selection for an unbound credential: {listing}"
    );
    assert!(!listing.to_string().contains("UNBOUND_SEEDED_TITLE"));
    let (code, sessions) = grant_call(
        &host.profile,
        &token,
        &[
            "call",
            "sessions.list",
            "{\"agent\":\"opencode\",\"more\":false}",
        ],
    );
    assert_eq!(
        code,
        Some(0),
        "the unbound session list succeeds: {sessions}"
    );
    assert_eq!(
        sessions["sessions"].as_array().map(Vec::len),
        Some(0),
        "no sessions for an unbound credential: {sessions}"
    );

    // A targeted read creates a request with no owning chat.
    let existing = seeded.to_string();
    let (existing_code, existing_json) =
        grant_call(&host.profile, &token, &["threads", "read", &existing]);
    let (missing_code, missing_json) =
        grant_call(&host.profile, &token, &["threads", "read", "9999999"]);
    assert_eq!(existing_code, Some(4));
    assert_eq!(missing_code, Some(4));
    assert_eq!(existing_json["error"]["code"], "permission_request_pending");
    assert_eq!(
        normalize_error(&existing_json),
        normalize_error(&missing_json),
        "existing and missing targets look identical: {existing_json:?} / {missing_json:?}"
    );
    let pending = host.pending();
    assert_eq!(pending.len(), 2, "two requests: {pending:?}");
    for request in &pending {
        assert!(
            request.get("owning_thread").is_none_or(Value::is_null),
            "the request has no owning chat: {request}"
        );
    }

    for request in &pending {
        let id = request["id"].as_str().expect("request id");
        let scope = pending_scope(&host, id);
        host.approve(id, &scope);
    }
    let (code, content) = grant_call(&host.profile, &token, &["threads", "read", &existing]);
    assert_eq!(
        code,
        Some(0),
        "the approved read returns content: {content}"
    );
    assert_eq!(content["thread"]["id"].as_u64(), Some(seeded));
    let (code, missing) = grant_call(&host.profile, &token, &["threads", "read", "9999999"]);
    assert_eq!(code, Some(5), "a missing target is not_found: {missing}");
    assert_eq!(missing["error"]["code"], "not_found");
}

#[test]
fn paging_is_finite_on_endless_and_repeated_cursors() {
    for mode in ["list-endless", "list-repeat"] {
        let dir = scratch();
        let layout = tree(dir.path());
        let host = Host::start(dir);
        allow_capabilities(
            &host,
            &[
                "sessions.list",
                "sessions.state",
                "threads.list",
                "permissions.request",
                "permissions.requests",
                "permissions.status",
            ],
        );
        let agent = Agent::install_with_args(&host, "opencode", mode, mode, "");
        let chat = host.create_thread("opencode", &layout.repo);
        host.send(chat, "list the sessions");
        agent.wait_ready();
        let page = loaded_sessions(&agent, "opencode", false);
        assert_eq!(
            page["loading"].as_bool(),
            Some(false),
            "{mode} completes finitely: {page}"
        );
        let visible = std::fs::canonicalize(&layout.repo)
            .expect("visible")
            .display()
            .to_string();
        for row in page["sessions"].as_array().cloned().unwrap_or_default() {
            assert_eq!(
                row["workspace"].as_str(),
                Some(visible.as_str()),
                "{mode} returns only visible rows: {page}"
            );
        }
        let list = agent.call("call threads.list '{}'");
        assert_eq!(
            list.code,
            Some(0),
            "{mode} keeps the host responsive: {}",
            list.json
        );
    }
}

#[test]
fn paging_survives_a_failed_page() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let agent = Agent::install_with_args(&host, "opencode", "list-error", "list-error", "");
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    let page = loaded_sessions(&agent, "opencode", false);
    assert_eq!(
        page["loading"].as_bool(),
        Some(false),
        "a failing page completes finitely: {page}"
    );
    let list = agent.call("call threads.list '{}'");
    assert_eq!(
        list.code,
        Some(0),
        "the host stays responsive: {}",
        list.json
    );
}

#[test]
fn canonical_import_stores_canonical_workspace() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::allow_in_folders(&host.profile, host._dir.path(), &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let new_dir = layout.repo.join("newchild");
    std::fs::create_dir_all(&new_dir).expect("new workspace");
    let link = layout.repo.parent().expect("tree root").join("new-link");
    std::os::unix::fs::symlink(&new_dir, &link).expect("symlink");
    let canonical = std::fs::canonicalize(&new_dir).expect("canonical new");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "reader",
        "list-pages",
        &format!("--list-cwd {}", link.display()),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("first turn completed", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|turns| !turns.is_empty())
            .then_some(())
    });
    let rows = loaded_sessions(&agent, "opencode", false);
    assert!(
        rows["sessions"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "adapter rows exist: {rows}"
    );
    let before = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let listing_id = rows["listing_id"].as_str().expect("owner listing id");
    let imported = agent.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{listing_id}\",\"index\":0}}'"
    ));
    assert_eq!(
        imported.code,
        Some(0),
        "the new import succeeds: {}",
        imported.json
    );
    let threads = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(threads.len(), before + 1, "the new import creates one chat");
    let created = threads
        .iter()
        .find(|thread| thread["id"].as_u64() != Some(chat))
        .unwrap_or_else(|| panic!("the imported chat exists: {threads:?}"));
    assert_eq!(
        created["workspace"].as_str(),
        Some(canonical.display().to_string().as_str()),
        "the new import stores the canonical workspace: {created}"
    );
}

#[test]
fn unbound_resolve_requires_exact_approval() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "threads.read",
            "threads.resolve",
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let workspace = layout.repo.clone();
    let link = layout
        .repo
        .parent()
        .expect("tree root")
        .join("resolve-link");
    std::os::unix::fs::symlink(&layout.repo, &link).expect("symlink");
    let canonical = std::fs::canonicalize(&workspace).expect("canonical");
    let target_agent = Agent::install_with_args(
        &host,
        "codex",
        "target",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            canonical.display()
        ),
    );
    let seeded = host.create_thread("codex", &workspace);
    host.send(seeded, "list the sessions");
    wait_until("seeded session", TIMEOUT, || {
        host.thread(seeded)["segments"]
            .as_array()
            .and_then(|segments| segments.first())
            .and_then(|segment| segment["session_id"].as_str())
            .is_some_and(|session| session == "fixture-session")
            .then_some(())
    });

    // Populate the import state: sessions.list is only populated by the list
    // route; resolve reads it.
    target_agent.wait_ready();
    wait_until("seeded turn completed", TIMEOUT, || {
        host.thread(seeded)["completed_turns"]
            .as_array()
            .is_some_and(|turns| !turns.is_empty())
            .then_some(())
    });
    let listed = owner_loaded_sessions(&host, "codex");
    assert!(
        listed["sessions"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["session_id"] == "fixture-session")
        }),
        "the import list contains the authorized tuple: {listed}"
    );

    // Control: the owner resolves the exact tuple before any grant. A failure
    // here means the fixture lacks the row; success followed by an approved
    // unbound failure means the product is at fault.
    let control_params = format!(
        "{{\"agent\":\"codex\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}",
        canonical.display()
    );
    let owner_output = cli_raw(
        &host.profile,
        true,
        &["call", "sessions.resolve", &control_params],
    );
    let owner_control = parse_json(&owner_output.stdout);
    eprintln!("[discovery] owner session control: {owner_control}");
    assert!(
        owner_output.status.success(),
        "control: the owner must resolve the same tuple; failing here means the fixture lacks the row: {owner_control}"
    );

    let grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "unbound-resolve",
            "--allow",
            "threads.list",
            "--allow",
            "threads.read",
            "--allow",
            "threads.resolve",
            "--allow",
            "sessions.list",
            "--allow",
            "sessions.resolve",
        ],
    );
    let token = grant["token"].as_str().expect("grant token").to_owned();

    // Lists stay empty for the unbound credential.
    let (code, listing) = grant_call(&host.profile, &token, &["threads", "list"]);
    assert_eq!(code, Some(0), "{listing}");
    assert_eq!(listing["threads"].as_array().map(Vec::len), Some(0));

    // Resolve pends for an existing and a missing target without an existence
    // hint; the explicit allow does not grant target authority.
    let existing = seeded.to_string();
    let (code_existing, existing_json) =
        grant_call(&host.profile, &token, &["threads", "resolve", &existing]);
    let (code_missing, missing_json) =
        grant_call(&host.profile, &token, &["threads", "resolve", "9999999"]);
    assert_eq!(code_existing, Some(4));
    assert_eq!(code_missing, Some(4));
    assert_eq!(existing_json["error"]["code"], "permission_request_pending");
    assert_eq!(
        normalize_error(&existing_json),
        normalize_error(&missing_json),
        "no existence hint before approval"
    );

    let session_params = format!(
        "{{\"agent\":\"codex\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}",
        canonical.display()
    );
    let (code_session, session_json) = grant_call(
        &host.profile,
        &token,
        &["call", "sessions.resolve", &session_params],
    );
    assert_eq!(
        code_session,
        Some(4),
        "session resolve pends: {session_json}"
    );
    let pending = host.pending();
    assert_eq!(pending.len(), 3, "three exact requests: {pending:?}");
    for request in &pending {
        assert!(
            request.get("owning_thread").is_none_or(Value::is_null),
            "no owning chat: {request}"
        );
    }
    for request in &pending {
        let id = request["id"].as_str().expect("request id");
        let scope = pending_scope(&host, id);
        host.approve(id, &scope);
    }

    let (code, metadata) = grant_call(&host.profile, &token, &["threads", "resolve", &existing]);
    assert_eq!(
        code,
        Some(0),
        "approved resolve returns metadata: {metadata}"
    );
    assert_eq!(metadata["thread"]["id"].as_u64(), Some(seeded));
    let (code, missing) = grant_call(&host.profile, &token, &["threads", "resolve", "9999999"]);
    assert_eq!(code, Some(5), "missing target after approval: {missing}");
    assert_eq!(missing["error"]["code"], "not_found");
    let (code, session) = grant_call(
        &host.profile,
        &token,
        &["call", "sessions.resolve", &session_params],
    );
    assert_eq!(
        code,
        Some(0),
        "approved session resolve returns metadata: {session}"
    );

    // The filtered lists stay empty for the unbound credential.
    let (code, listing) = grant_call(&host.profile, &token, &["threads", "list"]);
    assert_eq!(code, Some(0), "{listing}");
    assert_eq!(listing["threads"].as_array().map(Vec::len), Some(0));
}

#[test]
fn listing_id_fences_imports() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let link = layout.repo.parent().expect("tree root").join("fence-link");
    std::os::unix::fs::symlink(&layout.repo, &link).expect("symlink");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "reader",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fence-session",
            link.display()
        ),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("chat ready", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });

    let owner_result = |args: &[&str]| {
        let out = cli_raw(&host.profile, true, args);
        (out.status.code(), parse_json(&out.stdout))
    };
    let first = owner_loaded_sessions(&host, "opencode");
    let first_id = first["listing_id"]
        .as_str()
        .expect("owner listing id")
        .to_owned();
    let before_threads = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let before_selection = owner_json(&host.profile, &["threads", "list"])["selection"].clone();

    // Malformed: missing listing id.
    let malformed_params = "{\"index\":0}".to_owned();
    let (code, malformed) = owner_result(&["call", "sessions.import", &malformed_params]);
    assert_eq!(code, Some(2), "malformed import: {malformed}");
    assert_eq!(malformed["error"]["code"], "invalid_argument");
    // Well-formed index absent from the view.
    let absent_params = format!("{{\"listing_id\":\"{first_id}\",\"index\":9999}}");
    let (code, absent) = owner_result(&["call", "sessions.import", &absent_params]);
    assert_eq!(code, Some(5), "absent index: {absent}");
    assert_eq!(absent["error"]["code"], "not_found");
    // Replace the listing; the old id is stale -> conflict with exact message.
    let _second = owner_loaded_sessions(&host, "opencode");
    let stale_params = format!("{{\"listing_id\":\"{first_id}\",\"index\":0}}");
    let (code, stale) = owner_result(&["call", "sessions.import", &stale_params]);
    assert_eq!(code, Some(5), "stale listing: {stale}");
    assert_eq!(stale["error"]["code"], "conflict");
    assert_eq!(
        stale["error"]["message"],
        "Session listing changed or expired. List sessions again."
    );
    // Foreign/unknown id -> same conflict.
    let foreign_params = "{\"listing_id\":\"foreign-listing-id\",\"index\":0}".to_owned();
    let (code, foreign) = owner_result(&["call", "sessions.import", &foreign_params]);
    assert_eq!(code, Some(5), "foreign listing: {foreign}");
    assert_eq!(foreign["error"]["code"], "conflict");

    assert_eq!(
        owner_json(&host.profile, &["threads", "list"])["threads"]
            .as_array()
            .map(Vec::len),
        Some(before_threads),
        "no chat change"
    );
    assert_eq!(
        owner_json(&host.profile, &["threads", "list"])["selection"],
        before_selection,
        "no selection change"
    );
}

#[test]
fn chat_bound_caller_gets_its_own_listing() {
    // Product defect reproduction: a chat-bound caller (the Agent handle carries
    // the chat-injected credentials) must start/join its own bounded listing and
    // return listing_id + rows promptly. This hangs on product 597cf683; keep it
    // failing loudly until the coder's fix lands.
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let link = layout.repo.parent().expect("tree root").join("chat-link");
    std::os::unix::fs::symlink(&layout.repo, &link).expect("symlink");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "chat-reader",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            link.display()
        ),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    let listing = loaded_sessions(&agent, "opencode", false);
    assert!(
        listing["listing_id"].as_str().is_some(),
        "the chat-bound caller gets its own listing_id: {listing}"
    );
    assert!(
        listing["sessions"].as_array().is_some_and(|rows| rows
            .iter()
            .any(|row| row["session_id"] == "fixture-session")),
        "the chat-bound caller sees its row: {listing}"
    );
}

#[test]
fn approval_survives_another_callers_listing() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::allow_in_folders(&host.profile, host._dir.path(), &[
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let link = layout.repo.parent().expect("root").join("retarget-link");
    let dir_a = layout.other.clone();
    let dir_b = layout.other.join("next");
    std::fs::create_dir_all(&dir_b).expect("target b");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&dir_a, &link).expect("alias a");
    let canonical = link.clone();
    let agent_a = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            canonical.display()
        ),
    );
    let chat_a = host.create_thread("opencode", &layout.repo);
    host.send(chat_a, "list the sessions");
    agent_a.wait_ready();
    wait_until("chat A ready", TIMEOUT, || {
        host.thread(chat_a)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });
    let _ = owner_loaded_sessions(&host, "opencode");
    let params = format!(
        "{{\"agent\":\"opencode\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}",
        canonical.display()
    );
    let request = agent_a.call(&format!("call sessions.resolve '{params}'"));
    let request_id = assert_pending(&request, "session resolve pends");
    let scope = pending_scope(&host, &request_id);
    host.approve(&request_id, &scope);
    let grants = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let grant_id = grants
        .iter()
        .find(|g| g["request_id"] == request_id.as_str() && g["status"] == "active")
        .and_then(|g| g["id"].as_str())
        .expect("active grant")
        .to_owned();
    let pending_before = host.pending().len();
    let audit_before = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);

    // Chat B holds a replacement scan open; A's lookup still returns its pinned tuple.
    let agent_b = Agent::install_with_args(
        &host,
        "codex",
        "chat-b",
        "list-delay-pages",
        &format!(
            "--list-cwd {}",
            std::fs::canonicalize(&layout.other).expect("cb").display()
        ),
    );
    let chat_b = host.create_thread("codex", &layout.other);
    host.send(chat_b, "list the sessions");
    agent_b.wait_ready();
    let b_listing = loaded_sessions(&agent_b, "codex", false);
    let b_listing_id = b_listing["listing_id"]
        .as_str()
        .expect("B listing id")
        .to_owned();
    assert!(
        b_listing["sessions"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "B has rows: {b_listing}"
    );
    let first = agent_a.call(&format!("call sessions.resolve '{params}'"));
    assert_eq!(
        first.code,
        Some(0),
        "A resolves while B scans: {}",
        first.json
    );
    assert_eq!(first.json["session"]["session_id"], "fixture-session");
    assert_eq!(
        owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
            .as_array()
            .map(|g| g
                .iter()
                .filter(|g| g["id"] == grant_id.as_str() && g["status"] == "active")
                .count()),
        Some(1)
    );

    // B imports one of its own rows and closes its listing; A still resolves.
    let b_import = agent_b.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{b_listing_id}\",\"index\":0}}'"
    ));
    assert_eq!(
        b_import.code,
        Some(0),
        "B imports its own row: {}",
        b_import.json
    );
    let second = agent_a.call(&format!("call sessions.resolve '{params}'"));
    assert_eq!(
        second.code,
        Some(0),
        "A resolves after B's listing: {}",
        second.json
    );
    assert_eq!(second.json["session"]["session_id"], "fixture-session");
    let grants_after = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        grants_after
            .iter()
            .filter(|g| g["id"] == grant_id.as_str() && g["status"] == "active")
            .count(),
        1,
        "the same active grant id survives"
    );
    assert_eq!(host.pending().len(), pending_before, "no new request");
    let audit_after = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);
    assert_eq!(audit_after, audit_before, "no invalidation audit event");

    // Positive retarget: point the alias at a directory the adapter lists.
    std::fs::remove_file(&link).expect("remove alias");
    std::os::unix::fs::symlink(&dir_b, &link).expect("alias b");
    // Positively observe the new tuple by listing the adapter row at dir_b.
    let _ = owner_loaded_sessions(&host, "opencode");
    let _retarget = agent_a.call(&format!("call sessions.resolve '{params}'"));
    let grants_retarget = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let invalidated = grants_retarget
        .iter()
        .filter(|g| g["id"] == grant_id.as_str() && g["status"] == "invalidated")
        .count();
    assert_eq!(
        invalidated, 1,
        "the verified retarget invalidates the grant once: {grants_retarget:?}"
    );
    let old_grant = grants_retarget
        .iter()
        .find(|g| g["id"] == grant_id.as_str())
        .expect("old grant");
    assert!(
        old_grant["ended_at"].is_i64(),
        "ended_at is set: {old_grant}"
    );
    let audit_retarget = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);
    assert_eq!(
        audit_retarget,
        audit_before + 1,
        "one invalidation audit event"
    );
    assert!(
        host.pending().len() > pending_before,
        "a fresh request is opened after invalidation"
    );
}
#[test]
fn owner_listing_is_independent_of_chat_listings() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::allow_in_folders(&host.profile, host._dir.path(), &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let ca = std::fs::canonicalize(&layout.repo)
        .expect("ca")
        .display()
        .to_string();
    let cb = std::fs::canonicalize(&layout.other)
        .expect("cb")
        .display()
        .to_string();
    let a = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-delay-pages",
        &format!("--list-cwd {ca}"),
    );
    let chat_a = host.create_thread("opencode", &layout.repo);
    host.send(chat_a, "list the sessions");
    a.wait_ready();
    let b = Agent::install_with_args(
        &host,
        "codex",
        "chat-b",
        "list-delay-pages",
        &format!("--list-cwd {cb}"),
    );
    let chat_b = host.create_thread("codex", &layout.other);
    host.send(chat_b, "list the sessions");
    b.wait_ready();
    // Both chat callers must be bound chats: created, prompted and holding a
    // session binding before any agent-handle call is made.
    wait_until("chats ready", TIMEOUT, || {
        let bound = |chat: u64| {
            host.thread(chat)["segments"]
                .as_array()
                .and_then(|segments| segments.first())
                .and_then(|segment| segment["session_id"].as_str())
                .is_some_and(|session| !session.is_empty())
                && host.thread(chat)["completed_turns"]
                    .as_array()
                    .is_some_and(|t| !t.is_empty())
        };
        (bound(chat_a) && bound(chat_b)).then_some(())
    });
    // Owner manual listing held at the first page boundary.
    let more = "{\"agent\":\"opencode\",\"more\":false}".to_owned();
    let first = owner_json(&host.profile, &["call", "sessions.list", &more]);
    let owner_id = first["listing_id"].as_str().expect("owner id").to_owned();
    // Two chat callers list independently (each uses its own listing).
    let la = loaded_sessions(&a, "opencode", false);
    let lb = loaded_sessions(&b, "codex", false);
    assert!(
        la["sessions"].as_array().is_some_and(|r| !r.is_empty()),
        "chat A rows: {la}"
    );
    assert!(
        lb["sessions"].as_array().is_some_and(|r| !r.is_empty()),
        "chat B rows: {lb}"
    );
    // Owner advances with --more; continuation completes.
    let cont = owner_json(
        &host.profile,
        &[
            "call",
            "sessions.list",
            &"{\"agent\":\"opencode\",\"more\":true}".to_owned(),
        ],
    );
    assert_eq!(
        cont["status"], "loading-more",
        "owner continuation starts: {cont}"
    );
    let settled = wait_until("owner continuation", TIMEOUT, || {
        let st = owner_json(&host.profile, &["call", "sessions.state", "{}"]);
        (st["loading"].as_bool() == Some(false)).then_some(st)
    });
    assert!(
        settled["sessions"]
            .as_array()
            .is_some_and(|r| !r.is_empty()),
        "owner continuation completes: {settled}"
    );
    // B refreshes; A's saved listing id and index still import successfully.
    let a_id = la["listing_id"].as_str().expect("A id").to_owned();
    let _ = loaded_sessions(&b, "codex", false);
    let ok = a.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{a_id}\",\"index\":0}}'"
    ));
    assert_eq!(ok.code, Some(0), "A imports after B refreshes: {}", ok.json);
    // Baseline for the conflict: after the successful import.
    let before_threads = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let before_sel = owner_json(&host.profile, &["threads", "list"])["selection"].clone();
    // Replace A's listing; repeating the old import conflicts with the exact message.
    let _ = loaded_sessions(&a, "opencode", false);
    let old = a.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{a_id}\",\"index\":0}}'"
    ));
    assert_eq!(
        old.code,
        Some(5),
        "replaced listing conflicts: {}",
        old.json
    );
    assert_eq!(error_code(&old), "conflict");
    assert_eq!(
        old.json["error"]["message"],
        "Session listing changed or expired. List sessions again."
    );
    assert_eq!(
        owner_json(&host.profile, &["threads", "list"])["threads"]
            .as_array()
            .map(Vec::len),
        Some(before_threads)
    );
    assert_eq!(
        owner_json(&host.profile, &["threads", "list"])["selection"],
        before_sel
    );
    let _ = owner_id;
}

#[test]
fn unavailable_binding_invalidates_when_tuple_appears() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let link = layout.repo.parent().expect("root").join("unavail-link");
    let target = layout.other.join("later");
    // Dangling symlink: list-alias reports the cwd, but it does not canonicalize yet.
    let _ = std::fs::remove_dir_all(&target);
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&target, &link).expect("a");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            link.display()
        ),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("ready", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });
    let params = format!(
        "{{\"agent\":\"opencode\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}",
        link.display()
    );
    let req = agent.call(&format!("call sessions.resolve '{params}'"));
    let id = assert_pending(&req, "pends");
    let scope = pending_scope(&host, &id);
    host.approve(&id, &scope);
    let grants = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let gid = grants
        .iter()
        .find(|g| g["request_id"] == id.as_str() && g["status"] == "active")
        .and_then(|g| g["id"].as_str())
        .expect("grant")
        .to_owned();
    let retry = agent.call(&format!("call sessions.resolve '{params}'"));
    assert_eq!(
        retry.code,
        Some(5),
        "unavailable target is not_found: {}",
        retry.json
    );
    assert_eq!(error_code(&retry), "not_found");
    let intact = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        intact
            .iter()
            .filter(|g| g["id"] == gid.as_str() && g["status"] == "active")
            .count(),
        1,
        "grant intact while unavailable"
    );
    // Now the row becomes resolvable and is observed by a listing.
    std::fs::create_dir_all(&target).expect("target");
    let _ = owner_loaded_sessions(&host, "opencode");
    let observed = agent.call(&format!("call sessions.resolve '{params}'"));
    let after = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        after
            .iter()
            .filter(|g| g["id"] == gid.as_str() && g["status"] == "invalidated")
            .count(),
        1,
        "invalidates once: {after:?}"
    );
    let old = after.iter().find(|g| g["id"] == gid.as_str()).expect("old");
    assert!(old["ended_at"].is_i64(), "ended_at set: {old}");
    let invalidated_events = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);
    assert_eq!(invalidated_events, 1, "one invalidated audit event");
    // Next attempt requests fresh approval.
    let fresh = agent.call(&format!("call sessions.resolve '{params}'"));
    let fresh_id = assert_pending(&fresh, "fresh approval after invalidation");
    assert_ne!(fresh_id, id, "a new request id is issued: {observed:?}");
}
#[test]
fn retired_view_on_prefix_change_conflicts_on_import() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::allow_in_folders(&host.profile, host._dir.path(), &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let repo = std::fs::canonicalize(&layout.repo).expect("repo");
    let a = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-pages",
        &format!("--list-cwd {}", repo.display()),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    a.wait_ready();
    wait_until("chat ready", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });
    let mine = loaded_sessions(&a, "opencode", false);
    let my_id = mine["listing_id"]
        .as_str()
        .expect("A listing id")
        .to_owned();
    let rows = mine["sessions"].as_array().cloned().unwrap_or_default();
    assert!(!rows.is_empty(), "chat A lists rows: {mine}");
    let idx = 0usize;
    // Owner imports the same unbound row through a separate owner listing.
    let owner = owner_loaded_sessions(&host, "opencode");
    assert!(
        owner["sessions"].as_array().is_some_and(|r| !r.is_empty()),
        "owner listing rows: {owner}"
    );
    let owner_id = owner["listing_id"]
        .as_str()
        .expect("owner listing id")
        .to_owned();
    let owner_import = owner_json(
        &host.profile,
        &[
            "call",
            "sessions.import",
            &format!("{{\"listing_id\":\"{owner_id}\",\"index\":{idx}}}"),
        ],
    );
    assert!(
        owner_import["thread"]["id"].as_u64().is_some(),
        "owner import creates a chat: {owner_import}"
    );
    let threads_before = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let sel_before = owner_json(&host.profile, &["threads", "list"])["selection"].clone();
    // Retry A's saved import without refreshing A's listing: the issued prefix changed.
    let conflict = a.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{my_id}\",\"index\":{idx}}}'"
    ));
    assert_eq!(
        conflict.code,
        Some(5),
        "retired view conflicts: {}",
        conflict.json
    );
    assert_eq!(error_code(&conflict), "conflict");
    assert_eq!(
        conflict.json["error"]["message"],
        "Session listing changed or expired. List sessions again."
    );
    assert_eq!(
        owner_json(&host.profile, &["threads", "list"])["threads"]
            .as_array()
            .map(Vec::len),
        Some(threads_before),
        "chat count unchanged"
    );
    assert_eq!(
        owner_json(&host.profile, &["threads", "list"])["selection"],
        sel_before,
        "selection unchanged"
    );
}
#[test]
fn retarget_without_observed_row_keeps_grant() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let link = layout.repo.parent().expect("root").join("unseen-link");
    let dir_a = layout.other.clone();
    let dir_b = layout.other.join("unseen-b");
    std::fs::create_dir_all(&dir_b).expect("b");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&dir_a, &link).expect("a");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            link.display()
        ),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("chat ready", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });
    let _ = owner_loaded_sessions(&host, "opencode");
    let params = format!(
        "{{\"agent\":\"opencode\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}",
        link.display()
    );
    let req = agent.call(&format!("call sessions.resolve '{params}'"));
    let id = assert_pending(&req, "pends");
    let scope = pending_scope(&host, &id);
    host.approve(&id, &scope);
    let grants = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let gid = grants
        .iter()
        .find(|g| g["request_id"] == id.as_str() && g["status"] == "active")
        .and_then(|g| g["id"].as_str())
        .expect("grant")
        .to_owned();
    let audit0 = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);
    std::fs::remove_file(&link).expect("rm");
    std::os::unix::fs::symlink(&dir_b, &link).expect("b");
    let retry = agent.call(&format!("call sessions.resolve '{params}'"));
    assert_eq!(
        retry.code,
        Some(5),
        "unobserved retarget is not_found: {}",
        retry.json
    );
    assert_eq!(error_code(&retry), "not_found");
    let grants2 = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        grants2
            .iter()
            .filter(|g| g["id"] == gid.as_str() && g["status"] == "active")
            .count(),
        1,
        "grant stays active"
    );
    let audit1 = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);
    assert_eq!(audit1, audit0, "no invalidation event");
}

#[test]
fn listing_ids_are_fenced_across_callers_and_replays() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::allow_in_folders(&host.profile, host._dir.path(), &[
            "sessions.list",
            "sessions.state",
            "sessions.import",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let link = layout.repo.parent().expect("root").join("fence-link");
    let imported_workspace = layout.repo.join("imported");
    std::fs::create_dir(&imported_workspace).expect("import workspace");
    std::os::unix::fs::symlink(&imported_workspace, &link).expect("link");
    let a = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fence-session",
            link.display()
        ),
    );
    // Import starts another process for the same connector. Keep the queue
    // attached to chat A so that the replay uses the original caller identity.
    std::fs::write(
        a.dir.join("caller-cwd"),
        layout
            .repo
            .canonicalize()
            .expect("chat A workspace")
            .as_os_str()
            .as_encoded_bytes(),
    )
    .expect("bind the test command queue to chat A");
    let chat_a = host.create_thread("opencode", &layout.repo);
    host.send(chat_a, "list the sessions");
    a.wait_ready();
    wait_until("chat A ready", TIMEOUT, || {
        host.thread(chat_a)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });
    let owner = owner_loaded_sessions(&host, "opencode");
    let owner_id = owner["listing_id"].as_str().expect("owner id").to_owned();
    let b = Agent::install_with_args(
        &host,
        "codex",
        "chat-b",
        "list-alias",
        &format!("--list-cwd {}", layout.other.display()),
    );
    let chat_b = host.create_thread("codex", &layout.other);
    host.send(chat_b, "list the sessions");
    b.wait_ready();
    let b_list = loaded_sessions(&b, "codex", false);
    let b_id = b_list["listing_id"].as_str().expect("B id").to_owned();

    // Another chat's listing id and the owner's listing id are foreign to A.
    for foreign in [&b_id, &owner_id] {
        let r = a.call(&format!(
            "call sessions.import '{{\"listing_id\":\"{foreign}\",\"index\":0}}'"
        ));
        assert_eq!(r.code, Some(5), "foreign listing: {}", r.json);
        assert_eq!(error_code(&r), "conflict");
    }
    // A imports from its own listing, then replays the same id: conflict.
    let own = loaded_sessions(&a, "opencode", false);
    let own_id = own["listing_id"].as_str().expect("A id").to_owned();
    let first = a.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{own_id}\",\"index\":0}}'"
    ));
    assert_eq!(first.code, Some(0), "first import succeeds: {}", first.json);
    assert_ne!(first.json["thread"]["id"], chat_a, "imports another chat");
    let replay = a.call(&format!(
        "call sessions.import '{{\"listing_id\":\"{own_id}\",\"index\":0}}'"
    ));
    assert_eq!(replay.code, Some(5), "replayed listing id: {}", replay.json);
    assert_eq!(error_code(&replay), "conflict");
}

#[test]
fn observed_row_outlives_picker_replacement() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let target = layout.other.join("picker-only");
    std::fs::create_dir_all(&target).expect("target");
    let canonical = std::fs::canonicalize(&target).expect("canonical target");
    let agent = Agent::install_with_args(
        &host,
        "opencode",
        "chat-a",
        "list-alias",
        &format!(
            "--list-cwd {} --list-session-id fixture-session",
            canonical.display()
        ),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("chat ready", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
            .then_some(())
    });
    // 1. List the exact adapter row first: it is observed at page ingestion.
    let first = owner_loaded_sessions(&host, "opencode");
    assert!(
        first["sessions"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "the row is ingested: {first}"
    );
    // 2. Replace the picker view with a listing that no longer carries the row.
    let _empty = Agent::install_with_args(&host, "opencode", "chat-empty", "list-empty", "");
    let replaced = owner_loaded_sessions(&host, "opencode");
    assert!(
        replaced["sessions"]
            .as_array()
            .is_some_and(|rows| rows.is_empty()),
        "the picker no longer lists the row: {replaced}"
    );
    assert_ne!(
        replaced["listing_id"], first["listing_id"],
        "the picker view is replaced: {replaced}"
    );
    // 3. Create the request with the picker replaced, approve, retry: the ingestion
    // observation outlives the view, same metadata, same grant, no invalidation.
    let params = format!(
        "{{\"agent\":\"opencode\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}",
        canonical.display()
    );
    let request = agent.call(&format!("call sessions.resolve '{params}'"));
    let id = assert_pending(&request, "resolve pends");
    let scope = pending_scope(&host, &id);
    host.approve(&id, &scope);
    let grants = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let gid = grants
        .iter()
        .find(|g| g["request_id"] == id.as_str() && g["status"] == "active")
        .and_then(|g| g["id"].as_str())
        .expect("grant")
        .to_owned();
    let retry = agent.call(&format!("call sessions.resolve '{params}'"));
    assert_eq!(
        retry.code,
        Some(0),
        "approved retry resolves the observed row: {}",
        retry.json
    );
    assert_eq!(retry.json["session"]["session_id"], "fixture-session");
    assert_eq!(
        retry.json["session"]["workspace"].as_str(),
        Some(canonical.display().to_string().as_str())
    );
    assert_eq!(retry.json["session"]["title"], "Authorized alias session");
    let after = owner_json(&host.profile, &["grant", "list", "--approvals"])["grants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        after
            .iter()
            .filter(|g| g["id"] == gid.as_str() && g["status"] == "active")
            .count(),
        1,
        "same active grant: {after:?}"
    );
    let invalidated = owner_json(&host.profile, &["permissions", "audit"])["events"]
        .as_array()
        .map(|e| e.iter().filter(|e| e["event"] == "invalidated").count())
        .unwrap_or(0);
    assert_eq!(invalidated, 0, "no invalidation event");
}

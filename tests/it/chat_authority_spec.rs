//! Independent spec tests for issue #17: chat authority.
//!
//! Oracle: issue #17, the architect's focus list and the public CLI. The tests
//! drive real hosts; agent calls run through a launcher the host starts as the
//! chat's ACP agent, so they carry the owning chat's injected identity.
//!
//! Run:
//!   cargo test --test chat_authority_spec -- --test-threads=1
//! Single scenario:
//!   cargo test --test chat_authority_spec <test_name> -- --test-threads=1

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
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/17-chat-authority");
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

    fn grants(&self) -> Vec<Value> {
        owner_json(&self.profile, &["grant", "list", "--approvals"])["grants"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn audit(&self) -> Vec<Value> {
        owner_json(&self.profile, &["permissions", "audit"])["events"]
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

struct AgentCall {
    code: Option<i32>,
    json: Value,
    stderr: String,
}

struct Agent {
    dir: PathBuf,
    seq: AtomicU64,
}

#[derive(Clone, Copy, Default)]
struct FixtureListOptions<'a> {
    cwd: Option<&'a Path>,
    session_id: Option<&'a str>,
    marker_file: Option<&'a Path>,
    release_file: Option<&'a Path>,
}

impl Agent {
    fn install(host: &Host, agent_id: &str, name: &str, mode: &str) -> Self {
        Self::install_with_list_options(host, agent_id, name, mode, None, None)
    }

    fn install_with_list_options(
        host: &Host,
        agent_id: &str,
        name: &str,
        mode: &str,
        list_cwd: Option<&Path>,
        list_session_id: Option<&str>,
    ) -> Self {
        Self::install_with_fixture_options(
            host,
            agent_id,
            name,
            mode,
            FixtureListOptions {
                cwd: list_cwd,
                session_id: list_session_id,
                ..FixtureListOptions::default()
            },
        )
    }

    fn install_with_marker_list(
        host: &Host,
        agent_id: &str,
        name: &str,
        workspace: &Path,
        marker_file: &Path,
        release_file: &Path,
    ) -> Self {
        Self::install_with_fixture_options(
            host,
            agent_id,
            name,
            "list-marker-pages",
            FixtureListOptions {
                cwd: Some(workspace),
                marker_file: Some(marker_file),
                release_file: Some(release_file),
                ..FixtureListOptions::default()
            },
        )
    }

    fn install_with_fixture_options(
        host: &Host,
        agent_id: &str,
        name: &str,
        mode: &str,
        options: FixtureListOptions<'_>,
    ) -> Self {
        let dir = host.profile.join(format!("agent-{name}"));
        std::fs::create_dir_all(&dir).expect("agent dir");
        let script = dir.join("agent.sh");
        let mut fixture_args = String::new();
        if let Some(workspace) = options.cwd {
            fixture_args.push_str(&format!(
                "--list-cwd {} ",
                shell_quote(&workspace.display().to_string())
            ));
        }
        if let Some(session_id) = options.session_id {
            fixture_args.push_str(&format!("--list-session-id {} ", shell_quote(session_id)));
        }
        if let Some(marker_file) = options.marker_file {
            fixture_args.push_str(&format!(
                "--marker-file {} ",
                shell_quote(&marker_file.display().to_string())
            ));
        }
        if let Some(release_file) = options.release_file {
            fixture_args.push_str(&format!(
                "--list-release-file {} ",
                shell_quote(&release_file.display().to_string())
            ));
        }
        let body = format!(
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nLOOP=$!\n'{fixture}' --mode {mode} {fixture_args}\"$@\"\ncode=$?\nkill \"$LOOP\" 2>/dev/null\nwait \"$LOOP\" 2>/dev/null\nexit \"$code\"\n",
            dir = dir.display(),
            bin = BIN,
            fixture = FIXTURE,
            mode = mode,
            fixture_args = fixture_args,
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

    fn finish_call_before(&self, id: &str, timeout: Duration) -> AgentCall {
        let result = self.dir.join("r");
        let code = wait_until("agent call response", timeout, || {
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

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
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
fn allow_read_capability(host: &Host) {
    owner_json(
        &host.profile,
        &[
            "terminal",
            "set",
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let policy = owner_json(&host.profile, &["terminal", "policy"]);
    let allow = policy["allow"]
        .as_array()
        .unwrap_or_else(|| panic!("policy has no allow list: {policy}"));
    assert!(
        allow
            .iter()
            .any(|value| value.as_str() == Some("threads.read")),
        "the profile allowlist must include threads.read: {policy}"
    );
}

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
    child: PathBuf,
    deep: PathBuf,
    repo2: PathBuf,
    other: PathBuf,
    root: PathBuf,
    link: PathBuf,
}

fn tree(dir: &Path) -> Tree {
    let root = dir.join("tree");
    let repo = root.join("repo");
    let child = repo.join("child");
    let deep = repo.join("sub").join("deep");
    let repo2 = root.join("repo2");
    let other = root.join("other");
    let link = root.join("link");
    for path in [&repo, &child, &deep, &repo2, &other] {
        std::fs::create_dir_all(path).expect("create tree");
    }
    std::os::unix::fs::symlink(&child, &link).expect("create symlink");
    Tree {
        repo,
        child,
        deep,
        repo2,
        other,
        root,
        link,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn descendants_symlinks_and_aliases_are_allowed_without_approval() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_read_capability(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let descendant = host.create_thread("opencode", &layout.child);
    let deeper = host.create_thread("opencode", &layout.deep);
    let symlinked = host.create_thread("opencode", &layout.link);
    let dotted = host.create_thread("opencode", &layout.repo.join(".").join("child"));
    let dotdot = host.create_thread("opencode", &layout.child.join("..").join("child"));
    let dotdot_parent = host.create_thread(
        "opencode",
        &layout.repo.join("..").join("repo").join("child"),
    );
    let symlink_dotdot = host.create_thread(
        "opencode",
        &layout.link.join("..").join("repo").join("child"),
    );

    assert_allowed(&agent.read(descendant), descendant, "strict descendant");
    assert_allowed(&agent.read(deeper), deeper, "deeper descendant");
    assert_allowed(&agent.read(symlinked), symlinked, "symlinked descendant");
    assert_allowed(&agent.read(dotted), dotted, "dotted-path descendant");
    assert_allowed(&agent.read(dotdot), dotdot, "child/../child descendant");
    assert_allowed(
        &agent.read(dotdot_parent),
        dotdot_parent,
        "repo/../repo/child descendant",
    );
    assert_allowed(
        &agent.read(symlink_dotdot),
        symlink_dotdot,
        "symlink/../repo/child descendant",
    );
    assert!(
        host.pending().is_empty(),
        "in-authority reads must not create requests: {:?}",
        host.pending()
    );
}

#[test]
fn siblings_ancestors_and_prefix_paths_need_approval() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_read_capability(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let prefix = host.create_thread("opencode", &layout.repo2);
    let sibling = host.create_thread("opencode", &layout.other);
    let ancestor = host.create_thread("opencode", &layout.root);
    let prefix_dotdot = host.create_thread("opencode", &layout.repo.join("..").join("repo2"));
    let sibling_dotdot = host.create_thread(
        "opencode",
        &layout.repo.join("sub").join("..").join("..").join("other"),
    );

    let prefix_id = assert_pending(&agent.read(prefix), "repo2 is not below repo");
    assert_pending(&agent.read(sibling), "sibling directory is denied");
    assert_pending(&agent.read(ancestor), "ancestor directory is denied");
    assert_pending(
        &agent.read(prefix_dotdot),
        "repo/../repo2 is not below repo",
    );
    assert_pending(
        &agent.read(sibling_dotdot),
        "repo/sub/../../other is not below repo",
    );
    assert_eq!(host.pending().len(), 5);

    // Approval gives exactly the requested scope and the retry succeeds.
    let approved = host.approve(&prefix_id, "thread");
    assert_eq!(approved["grant"]["capability"], "threads.read");
    assert_eq!(approved["grant"]["target"], prefix.to_string());
    assert_eq!(approved["grant"]["scope"], "thread");
    assert_eq!(approved["grant"]["status"], "active");
    assert_allowed(&agent.read(prefix), prefix, "approved repo2 read");

    // The other pending targets stay blocked.
    assert_eq!(host.pending().len(), 4);
}

#[test]
fn same_directory_subchat_is_allowed_and_peer_top_level_is_not() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "subagents.create",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _unused = Agent::install(&host, "codex", "child-agent", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    // A subchat created by this chat lives in the same directory.
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(created.code, Some(0), "subchat creation: {}", created.json);
    let subchat = created.json["thread"]["id"].as_u64().expect("subchat id");
    assert_allowed(
        &agent.read(subchat),
        subchat,
        "same-directory subchat is allowed",
    );
    assert!(host.pending().is_empty());

    // A peer top-level chat in the same directory gets no implicit authority.
    let peer = host.create_thread("opencode", &layout.repo);
    assert_pending(&agent.read(peer), "peer top-level chat is denied");
}

#[test]
fn outside_access_denial_is_final_and_revocation_is_immediate() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_read_capability(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let denied_id = assert_pending(&agent.read(target), "outside target");
    host.deny(&denied_id, "thread");
    let denied = agent.read(target);
    assert_eq!(denied.code, Some(4));
    assert_eq!(error_code(&denied), "permission_request_denied");
    assert!(find_number(&denied.json, -32012));

    let reopened = agent.call(&format!(
        "permissions request --capability threads.read --target {target} --scope thread --reason 'outside access'"
    ));
    assert_eq!(reopened.code, Some(0), "{}", reopened.json);
    let reopened_id = reopened.json["request"]["id"]
        .as_str()
        .expect("reopened id")
        .to_owned();
    let grant = host.approve(&reopened_id, "thread");
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    assert_allowed(&agent.read(target), target, "approved outside read");

    owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    let revoked = agent.read(target);
    assert_eq!(revoked.code, Some(4), "revocation is immediate");
    assert_eq!(error_code(&revoked), "grant_revoked");
    assert!(find_number(&revoked.json, -32013));
}

#[test]
fn subchat_requests_access_and_gets_exactly_the_approved_scope() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "subagents.create",
            "subagents.send",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );

    // The parent chat runs the fixture parent mode; its subchat runs our
    // launcher, so the subchat can make authenticated calls of its own.
    host.configure("opencode", &fixture_path());
    owner_json(
        &host.profile,
        &[
            "agents",
            "config",
            "opencode",
            "--args",
            "--mode subagent-parent",
        ],
    );
    let subchat_agent = Agent::install(&host, "codex", "subchat", "subagent-child");
    let parent = host.create_thread("opencode", &layout.repo.join("sub"));
    host.send(parent, "go");
    let update = wait_until("subchat creation", TIMEOUT, || {
        host.thread(parent)["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find_map(|message| {
                    message["text"]
                        .as_str()
                        .and_then(|text| text.strip_prefix("subagent:"))
                        .and_then(|id| id.parse::<u64>().ok())
                })
            })
    });
    subchat_agent.wait_ready();

    // The subchat's workspace is the parent's directory; a sibling target is
    // outside its authority and must go through approval.
    let target = host.create_thread("opencode", &layout.other);
    let request = assert_pending(&subchat_agent.read(target), "subchat outside read");
    let pending = host.pending();
    let request_entry = pending
        .iter()
        .find(|entry| entry["id"] == request)
        .unwrap_or_else(|| panic!("request missing: {pending:?}"));
    assert_eq!(
        request_entry["owning_thread"].as_u64(),
        Some(update),
        "the request belongs to the subchat: {request_entry}"
    );

    let approved = host.approve(&request, "thread");
    assert_eq!(approved["grant"]["capability"], "threads.read");
    assert_eq!(approved["grant"]["target"], target.to_string());
    assert_eq!(approved["grant"]["scope"], "thread");
    assert_allowed(
        &subchat_agent.read(target),
        target,
        "approved subchat outside read",
    );
}

#[test]
fn owner_and_terminal_gates_are_unchanged_by_authority() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_read_capability(&host);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    // An approved chat grant does not transfer owner identity.
    let request = assert_pending(&agent.read(target), "outside target");
    host.approve(&request, "thread");
    assert_allowed(&agent.read(target), target, "approved outside read");

    // Owner-only operations are requestable, but approval never transfers owner
    // identity: after approval the agent still cannot perform them.
    let grant_request = assert_pending(
        &agent.call("grant issue --caller probe --allow threads.read"),
        "owner-only grant issuance is requestable",
    );
    let terminal_request = assert_pending(
        &agent.call("terminal set --all"),
        "owner-only terminal policy is requestable",
    );
    assert_eq!(host.pending().len(), 2, "two owner-only requests");
    let grant_scope = pending_scope(&host, &grant_request);
    let terminal_scope = pending_scope(&host, &terminal_request);
    host.approve(&grant_request, &grant_scope);
    host.approve(&terminal_request, &terminal_scope);
    for attempt in [
        agent.call("grant issue --caller probe --allow threads.read"),
        agent.call("terminal set --all"),
    ] {
        assert_eq!(
            attempt.code,
            Some(4),
            "approval never transfers owner identity: {}",
            attempt.json
        );
        assert_eq!(error_code(&attempt), "permission_denied");
    }

    // The owner still performs both separately.
    let owner_grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "probe",
            "--allow",
            "threads.read",
        ],
    );
    assert!(owner_grant["grant"]["id"].is_string());
    owner_json(
        &host.profile,
        &[
            "terminal",
            "set",
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let policy = owner_json(&host.profile, &["terminal", "policy"]);
    assert!(
        policy["allow"]
            .as_array()
            .is_some_and(|allow| allow.iter().any(|value| value == "threads.read")),
        "the owner still sets the policy: {policy}"
    );
}

#[test]
fn subchat_create_is_in_scope_but_top_level_create_pends() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "subagents.create",
            "threads.create",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _child_agent = Agent::install(&host, "codex", "child-agent", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    // A same-directory subchat is inside the agent's authority: allowed with no
    // request and no approval audit event, even though the capability is only
    // permitted by the profile allowlist.
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(
        created.code,
        Some(0),
        "an in-scope subchat create proceeds: {}",
        created.json
    );
    assert!(created.json["thread"]["id"].as_u64().is_some());
    assert!(
        host.pending().is_empty(),
        "an in-scope subchat create makes no request: {:?}",
        host.pending()
    );
    assert!(
        host.audit().is_empty(),
        "an in-scope subchat create records no approval event: {:?}",
        host.audit()
    );

    // A top-level chat in an independent workspace is outside authority and
    // still needs approval.
    let independent = layout.root.join("independent");
    std::fs::create_dir_all(&independent).expect("independent workspace");
    let request = assert_pending(
        &agent.call(&format!(
            "call threads.create '{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}'",
            independent.display()
        )),
        "an independent top-level create pends",
    );
    let pending = host.pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0]["id"], request);
    assert_eq!(pending[0]["capability"], "threads.create");
    let audit = host.audit();
    assert_eq!(
        audit.len(),
        1,
        "the pending top-level create records one request: {audit:?}"
    );
    assert_eq!(audit[0]["event"], "requested");
}

#[test]
fn subchat_subagent_routes_follow_authority_and_depth_limit() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "subagents.create",
            "subagents.list",
            "subagents.connectors",
            "subagents.send",
            "events.subscribe",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    host.configure("opencode", &fixture_path());
    owner_json(
        &host.profile,
        &[
            "agents",
            "config",
            "opencode",
            "--args",
            "--mode subagent-parent",
        ],
    );
    let subchat_agent = Agent::install(&host, "codex", "subchat", "subagent-child");
    let parent = host.create_thread("opencode", &layout.repo.join("sub"));
    host.send(parent, "go");
    wait_until("subchat creation", TIMEOUT, || {
        host.thread(parent)["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find_map(|message| {
                    message["text"]
                        .as_str()
                        .and_then(|text| text.strip_prefix("subagent:"))
                        .and_then(|id| id.parse::<u64>().ok())
                })
            })
    });
    subchat_agent.wait_ready();
    let pending_before_depth_check = host.pending();
    let audit_before_depth_check = host.audit();

    // The depth-1 invariant stands: a subchat cannot create a subagent, and
    // approval cannot change that. It is ApiError::invalid_state: exit 5,
    // invalid_state, RPC -32005, with no request.
    let created = subchat_agent.call("subagents create codex 'Grandchild'");
    assert_eq!(
        created.code,
        Some(5),
        "the depth limit is an invalid-state failure: {}",
        created.json
    );
    assert_eq!(
        error_code(&created),
        "invalid_state",
        "the depth limit reports invalid_state: {}",
        created.json
    );
    assert!(
        find_number(&created.json, -32005),
        "the depth limit carries RPC -32005: {}",
        created.json
    );
    let message = created.json["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        message.contains("subchat") && message.contains("subagent") && message.contains("cannot"),
        "the message says a subchat cannot create a subagent: {}",
        created.json
    );
    assert_eq!(
        host.pending(),
        pending_before_depth_check,
        "the depth limit creates no request"
    );
    assert_eq!(
        host.audit(),
        audit_before_depth_check,
        "the depth limit records no approval event"
    );

    // Untargeted subagent routes work inside the subchat's own context.
    let listed = subchat_agent.call("subagents list");
    assert_eq!(listed.code, Some(0), "list: {}", listed.json);
    let connectors = subchat_agent.call("subagents connectors");
    assert_eq!(connectors.code, Some(0), "connectors: {}", connectors.json);

    // wait follows normal authority: an in-scope chat works, an out-of-scope
    // chat pends instead of being denied outright.
    let in_scope = host.create_thread("opencode", &layout.repo.join("sub").join("deep"));
    let out_of_scope = host.create_thread("opencode", &layout.other);
    let waited = subchat_agent.call(&format!("subagents wait {in_scope} --timeout 2"));
    assert_eq!(
        waited.code,
        Some(0),
        "wait on an in-scope chat works: {}",
        waited.json
    );
    let outside_wait = subchat_agent.call(&format!("subagents wait {out_of_scope} --timeout 2"));
    assert_pending(&outside_wait, "wait on an out-of-scope chat pends");
}

#[test]
fn agent_created_chat_creates_child_and_inherits_nothing() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.create",
            "threads.read",
            "subagents.create",
            "subagents.send",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let creator = Agent::install(&host, "opencode", "creator", "cancel");
    let created_agent = Agent::install(&host, "codex", "created", "cancel");
    let creator_chat = host.create_thread("opencode", &layout.repo);
    host.send(creator_chat, "cancel creator turn");
    creator.wait_ready();

    // Top-level threads.create is approval-only even when the destination is a
    // descendant workspace; only subagents.create inside authority is automatic.
    let create_call = format!(
        "call threads.create '{{\"agent\":\"codex\",\"workspace\":\"{}\"}}'",
        layout.repo.join("child").display()
    );
    let request = assert_pending(
        &creator.call(&create_call),
        "top-level create in a descendant pends",
    );
    let scope = pending_scope(&host, &request);
    host.approve(&request, &scope);
    let created = creator.call(&create_call);
    assert_eq!(
        created.code,
        Some(0),
        "the approved top-level create works: {}",
        created.json
    );
    let created_chat = created.json["thread"]["id"]
        .as_u64()
        .expect("created chat id");
    assert!(host.pending().is_empty());

    host.send(created_chat, "cancel created turn");
    created_agent.wait_ready();

    // The agent-created chat creates its own child in its authority: allowed.
    let child = created_agent.call("subagents create codex 'Grandchild'");
    assert_eq!(
        child.code,
        Some(0),
        "an agent-created chat creates an in-scope child: {}",
        child.json
    );
    assert!(host.pending().is_empty());

    // It inherits nothing: the creator's approved grant does not cover it.
    let outside = host.create_thread("opencode", &layout.other);
    let creator_request = assert_pending(&creator.read(outside), "creator outside read");
    host.approve(&creator_request, "thread");
    assert_allowed(
        &creator.read(outside),
        outside,
        "creator approved outside read",
    );
    let inherited = created_agent.read(outside);
    assert_pending(
        &inherited,
        "the agent-created chat does not inherit the creator's grant",
    );
    assert_ne!(error_code(&inherited), "permission_denied");
}

#[test]
fn untargeted_permissions_list_respects_the_allowlist() {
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
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    // The allowlist omits permissions.list: the untargeted call is gated the
    // same way a targeted call is, and it must not return adapter data.
    let gated = agent.call("permissions list");
    assert_eq!(
        gated.code,
        Some(4),
        "an untargeted call must not bypass the allowlist: {}",
        gated.json
    );
    assert_eq!(error_code(&gated), "permission_request_pending");
    assert!(find_number(&gated.json, -32011));
    assert!(gated.json["permissions"].is_null());

    // With the capability allowed, the same call returns its payload.
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "permissions.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
            "threads.read",
            "permissions.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let allowed = agent.call("permissions list");
    assert_eq!(
        allowed.code,
        Some(0),
        "the allowed untargeted call returns its payload: {}",
        allowed.json
    );
    assert!(allowed.json["permissions"].is_array());
}

#[test]
fn destination_binding_is_per_target() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.create",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let dest_a = layout.root.join("dest-a");
    let dest_b = layout.root.join("dest-b");
    let dest_c = layout.root.join("dest-c");
    let dest_d = layout.root.join("dest-d");
    for destination in [&dest_a, &dest_b, &dest_c, &dest_d] {
        std::fs::create_dir_all(destination).expect("destination");
    }

    // Approval for destination A does not authorize destination B.
    let request_a = assert_pending(&create_call(&agent, &dest_a), "create at destination A");
    let scope = pending_scope(&host, &request_a);
    host.approve(&request_a, &scope);
    let created_a = create_call(&agent, &dest_a);
    assert_eq!(
        created_a.code,
        Some(0),
        "the approved destination A works: {}",
        created_a.json
    );
    let request_b = assert_pending(&create_call(&agent, &dest_b), "create at destination B");
    assert_ne!(request_b, request_a, "destination B needs its own request");
    let scope_b = pending_scope(&host, &request_b);
    host.approve(&request_b, &scope_b);
    assert_eq!(
        create_call(&agent, &dest_b).code,
        Some(0),
        "the approved destination B works"
    );
    let grants = host.grants();
    let active: Vec<&Value> = grants
        .iter()
        .filter(|grant| grant["status"] == "active")
        .collect();
    assert_eq!(active.len(), 2, "one grant per destination: {grants:?}");
    assert!(
        active.iter().any(|grant| {
            grant["scope"]
                .as_str()
                .is_some_and(|scope| scope.starts_with("workspace:") && scope.ends_with("dest-a"))
        }),
        "a grant is bound to destination A: {grants:?}"
    );
    assert!(
        active.iter().any(|grant| {
            grant["scope"]
                .as_str()
                .is_some_and(|scope| scope.starts_with("workspace:") && scope.ends_with("dest-b"))
        }),
        "a grant is bound to destination B: {grants:?}"
    );

    // A denial for C does not block D.
    let request_c = assert_pending(&create_call(&agent, &dest_c), "create at destination C");
    let scope_c = pending_scope(&host, &request_c);
    host.deny(&request_c, &scope_c);
    let request_d = assert_pending(
        &create_call(&agent, &dest_d),
        "destination D is not blocked by C's denial",
    );
    assert_ne!(request_d, request_c);
    let scope_d = pending_scope(&host, &request_d);
    host.approve(&request_d, &scope_d);
    assert_eq!(
        create_call(&agent, &dest_d).code,
        Some(0),
        "the approved destination D works"
    );
}

#[test]
fn destination_binding_move_is_per_target() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "workspace.set",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.repo.join("movable"));

    let dest_a = layout.root.join("move-a");
    let dest_b = layout.root.join("move-b");
    let dest_c = layout.root.join("move-c");
    let dest_d = layout.root.join("move-d");
    for destination in [&dest_a, &dest_b, &dest_c, &dest_d] {
        std::fs::create_dir_all(destination).expect("destination");
    }
    let move_to = |destination: &Path| {
        agent.call(&format!(
            "call workspace.set '{{\"thread\":{target},\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    // Approval for destination A does not authorize destination B.
    let request_a = assert_pending(&move_to(&dest_a), "move to destination A");
    let scope = pending_scope(&host, &request_a);
    host.approve(&request_a, &scope);
    let moved_a = move_to(&dest_a);
    assert_eq!(
        moved_a.code,
        Some(0),
        "the approved move to A works: {}",
        moved_a.json
    );
    assert!(
        host.thread(target)["workspace"]
            .as_str()
            .is_some_and(|workspace| workspace.ends_with("move-a")),
        "the thread moved to A: {}",
        host.thread(target)
    );

    let request_b = assert_pending(&move_to(&dest_b), "move to destination B");
    assert_ne!(request_b, request_a, "destination B needs its own request");
    let scope_b = pending_scope(&host, &request_b);
    host.approve(&request_b, &scope_b);
    assert_eq!(
        move_to(&dest_b).code,
        Some(0),
        "the approved move to B works"
    );
    assert!(
        host.thread(target)["workspace"]
            .as_str()
            .is_some_and(|workspace| workspace.ends_with("move-b")),
        "the thread moved to B: {}",
        host.thread(target)
    );

    let grants = host.grants();
    let active: Vec<&Value> = grants
        .iter()
        .filter(|grant| grant["status"] == "active")
        .collect();
    assert!(
        active.iter().any(|grant| {
            grant["scope"]
                .as_str()
                .is_some_and(|scope| scope.starts_with("workspace:") && scope.ends_with("move-a"))
        }),
        "a grant is bound to destination A: {grants:?}"
    );
    assert!(
        active.iter().any(|grant| {
            grant["scope"]
                .as_str()
                .is_some_and(|scope| scope.starts_with("workspace:") && scope.ends_with("move-b"))
        }),
        "a grant is bound to destination B: {grants:?}"
    );

    // A denial for C does not block D.
    let request_c = assert_pending(&move_to(&dest_c), "move to destination C");
    let scope_c = pending_scope(&host, &request_c);
    host.deny(&request_c, &scope_c);
    let request_d = assert_pending(
        &move_to(&dest_d),
        "destination D is not blocked by C's denial",
    );
    assert_ne!(request_d, request_c);
    let scope_d = pending_scope(&host, &request_d);
    host.approve(&request_d, &scope_d);
    assert_eq!(
        move_to(&dest_d).code,
        Some(0),
        "the approved move to D works"
    );
}

#[test]
fn metadata_lookup_is_separate_from_transcript_read_and_hides_target_existence() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "threads.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let visible = host.create_thread("opencode", &layout.child);
    let foreign = host.create_thread("opencode", &layout.other);
    owner_json(
        &host.profile,
        &[
            "threads",
            "rename",
            &visible.to_string(),
            "VISIBLE_METADATA_TITLE",
        ],
    );
    owner_json(
        &host.profile,
        &[
            "threads",
            "rename",
            &foreign.to_string(),
            "FOREIGN_METADATA_TITLE",
        ],
    );

    let listing = agent.call("call threads.list '{}'");
    assert_eq!(listing.code, Some(0), "listing works: {}", listing.json);
    let has_thread = |id| {
        listing.json["threads"]
            .as_array()
            .is_some_and(|threads| threads.iter().any(|thread| thread["id"] == id))
    };
    assert!(has_thread(visible));
    assert!(!has_thread(foreign));
    assert!(!listing.json.to_string().contains("FOREIGN_METADATA_TITLE"));

    let resolved = agent.call(&format!("threads resolve {visible}"));
    assert_eq!(
        resolved.code,
        Some(0),
        "metadata resolution: {}",
        resolved.json
    );
    assert_eq!(resolved.json["thread"]["id"], visible);
    assert_eq!(resolved.json["thread"]["title"], "VISIBLE_METADATA_TITLE");
    for content_field in ["messages", "queue", "diff", "anchors"] {
        assert!(
            resolved.json["thread"].get(content_field).is_none(),
            "metadata lookup must omit {content_field}: {}",
            resolved.json
        );
    }

    assert_pending(
        &agent.read(visible),
        "metadata resolution does not authorize transcript reads",
    );

    let foreign_lookup = agent.call(&format!("call threads.resolve '{{\"thread\":{foreign}}}'"));
    let missing_lookup = agent.call("call threads.resolve '{\"thread\":9999999}'");
    let foreign_request = assert_pending(&foreign_lookup, "foreign metadata target");
    assert_pending(&missing_lookup, "missing metadata target");
    let error_keys = |call: &AgentCall| {
        let mut keys = call.json["error"]
            .as_object()
            .expect("error object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        keys
    };
    assert_eq!(error_keys(&foreign_lookup), error_keys(&missing_lookup));
    assert!(
        !foreign_lookup
            .json
            .to_string()
            .contains("FOREIGN_METADATA_TITLE")
    );

    host.approve(&foreign_request, "thread");
    let approved = agent.call(&format!("threads resolve {foreign}"));
    assert_eq!(
        approved.code,
        Some(0),
        "approved metadata: {}",
        approved.json
    );
    assert_eq!(approved.json["thread"]["title"], "FOREIGN_METADATA_TITLE");
    assert!(approved.json["thread"].get("messages").is_none());
}

#[test]
fn session_metadata_is_filtered_and_resolution_never_selects_a_chat() {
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
    let _listing_agent = Agent::install(&host, "codex", "listing", "list-pages");
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let started = agent.call("sessions list codex");
    assert_eq!(
        started.code,
        Some(0),
        "start session listing: {}",
        started.json
    );
    let caller_listing = wait_until("caller-filtered session list", TIMEOUT, || {
        let state = agent.call("sessions state");
        (state.code == Some(0) && state.json["loading"] == false).then_some(state.json)
    });
    assert!(caller_listing["sessions"].as_array().unwrap().is_empty());

    let owner_started = owner_json(&host.profile, &["sessions", "list", "codex"]);
    assert_eq!(owner_started["started"], true);
    let owner_page_one = wait_until("owner session page one", TIMEOUT, || {
        let state = owner_json(&host.profile, &["sessions", "state"]);
        (state["loading"] == false
            && state["next_cursor"] == "page-2"
            && state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.len() == 2))
        .then_some(state)
    });
    assert!(owner_page_one["listing_id"].as_str().is_some());
    let owner_more = owner_json(&host.profile, &["sessions", "list", "codex", "--more"]);
    assert_eq!(owner_more["started"], true);
    let deadline = Instant::now() + TIMEOUT;
    let complete = loop {
        let state = owner_json(&host.profile, &["sessions", "state"]);
        if state["loading"] == false
            && state["sessions"]
                .as_array()
                .is_some_and(|sessions| sessions.len() == 3)
        {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session metadata list; last state: {state}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let workspace = complete["sessions"][0]["workspace"]
        .as_str()
        .expect("listed workspace")
        .to_owned();
    let canonical_workspace = std::fs::canonicalize(&workspace).unwrap();

    let state = agent.call("call sessions.state '{}'");
    assert_eq!(
        state.code,
        Some(0),
        "filtered session state: {}",
        state.json
    );
    assert!(state.json["sessions"].as_array().unwrap().is_empty());
    assert!(!state.json.to_string().contains("First imported"));
    assert!(!state.json.to_string().contains("Second imported"));

    let args = |session_id: &str| {
        format!(
            "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"{session_id}\",\"workspace\":\"{}\"}}'",
            canonical_workspace.display()
        )
    };
    let missing_in_scope_workspace = layout.repo.join("not-created-session-workspace");
    let invalid_in_scope_workspace = agent.call(&format!(
        "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"irrelevant\",\"workspace\":\"{}\"}}'",
        missing_in_scope_workspace.display()
    ));
    assert_eq!(invalid_in_scope_workspace.code, Some(2));
    assert_eq!(error_code(&invalid_in_scope_workspace), "invalid_argument");

    let existing = agent.call(&args("list-a"));
    let missing = agent.call(&args("missing-id"));
    let request_id = assert_pending(&existing, "out-of-scope ACP session");
    assert_pending(&missing, "missing ACP session");
    let error_keys = |call: &AgentCall| {
        let mut keys = call.json["error"]
            .as_object()
            .expect("error object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        keys
    };
    assert_eq!(error_keys(&existing), error_keys(&missing));
    let missing_workspace = layout.root.join("not-created-workspace");
    let missing_workspace_lookup = agent.call(&format!(
        "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"list-a\",\"workspace\":\"{}\"}}'",
        missing_workspace.display()
    ));
    assert_pending(&missing_workspace_lookup, "missing out-of-scope workspace");
    assert_eq!(missing_workspace_lookup.code, existing.code);
    assert_eq!(error_code(&missing_workspace_lookup), error_code(&existing));
    let pending = host
        .pending()
        .into_iter()
        .find(|request| request["id"] == request_id)
        .expect("session resolution request");
    let scope = pending["scope"].as_str().expect("workspace scope");
    assert!(scope.starts_with("workspace:"));

    let selection_before = owner_json(&host.profile, &["threads", "list"]);
    host.approve(&request_id, scope);
    let resolved = agent.call(&args("list-a"));
    assert_eq!(
        resolved.code,
        Some(0),
        "approved session metadata: {}",
        resolved.json
    );
    assert_eq!(resolved.json["session"]["session_id"], "list-a");
    assert_eq!(resolved.json["session"]["title"], "First imported");
    assert!(resolved.json["session"].get("messages").is_none());
    let selection_after = owner_json(&host.profile, &["threads", "list"]);
    assert_eq!(selection_after["selection"], selection_before["selection"]);
    assert!(selection_after["threads"].as_array().unwrap().len() == 1);
    assert_eq!(selection_after["selection"], chat);
}

#[test]
fn parent_session_paging_is_bounded_and_does_not_block_host_calls() {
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
    let _listing_agent = Agent::install_with_list_options(
        &host,
        "codex",
        "slow-listing",
        "list-delay-pages",
        Some(&layout.repo),
        None,
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let started_at = Instant::now();
    let started = agent.call("sessions list codex");
    assert_eq!(started.code, Some(0), "start listing: {}", started.json);
    assert!(
        started_at.elapsed() < Duration::from_millis(250),
        "session list dispatch must not wait for delayed adapter pages: {:?}",
        started_at.elapsed()
    );

    let call_started = Instant::now();
    let threads = agent.call("threads list");
    assert_eq!(
        threads.code,
        Some(0),
        "host remains responsive: {}",
        threads.json
    );
    assert!(
        call_started.elapsed() < Duration::from_millis(250),
        "an unrelated request must not wait for adapter paging: {:?}",
        call_started.elapsed()
    );

    let deadline = Instant::now() + TIMEOUT;
    let complete = loop {
        let state = agent.call("sessions state");
        assert_eq!(state.code, Some(0), "read listing state: {}", state.json);
        assert!(
            state.json["error"].is_null(),
            "bounded listing failed: {}",
            state.json
        );
        if state.json["loading"] == false {
            break state.json;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for bounded session listing; last state: {}",
            state.json
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let rows = complete["sessions"].as_array().expect("filtered rows");
    assert_eq!(
        rows.len(),
        2,
        "both adapter pages are collected: {complete}"
    );
    assert!(rows.iter().any(|row| row["session_id"] == "slow-page-a"));
    assert!(rows.iter().any(|row| row["session_id"] == "slow-page-b"));
    assert!(complete["next_cursor"].is_null());
}

#[test]
fn repeated_sessions_list_joins_active_bounded_scan() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(&host, &["sessions.list", "sessions.state", "threads.list"]);
    let marker_file = host.profile.join("held-list.markers");
    let release_file = host.profile.join("release-list");
    let _listing_agent = Agent::install_with_marker_list(
        &host,
        "codex",
        "held-listing",
        &layout.repo,
        &marker_file,
        &release_file,
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let start = Instant::now();
    let started_id = agent.start_call("sessions list codex");
    let started = agent.finish_call_before(&started_id, Duration::from_secs(2));
    assert_eq!(started.code, Some(0), "start list: {}", started.json);
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "chat-bound list starts without waiting for adapter pages: {:?}",
        start.elapsed()
    );
    assert_eq!(started.json["started"], true);
    assert_eq!(started.json["loading"], true);
    let listing_id = started.json["listing_id"].clone();
    assert!(listing_id.as_str().is_some());

    let first_page_seen = wait_until("held first adapter page", TIMEOUT, || {
        let contents = std::fs::read_to_string(&marker_file).unwrap_or_default();
        let calls = contents
            .lines()
            .filter(|line| *line == "session/list")
            .count();
        (calls > 0).then_some(calls)
    });
    assert_eq!(first_page_seen, 1, "one bounded scan reaches its held page");

    let join_started = Instant::now();
    let joined_id = agent.start_call("sessions list codex");
    let joined = agent.finish_call_before(&joined_id, Duration::from_secs(2));
    assert_eq!(joined.code, Some(0), "join list: {}", joined.json);
    assert!(
        join_started.elapsed() < Duration::from_millis(250),
        "joining a chat-bound list must not wait for adapter pages: {:?}",
        join_started.elapsed()
    );
    assert_eq!(joined.json["started"], false);
    assert_eq!(joined.json["loading"], true);
    assert_eq!(joined.json["listing_id"], listing_id);
    assert_eq!(
        std::fs::read_to_string(&marker_file)
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == "session/list")
            .count(),
        1,
        "joining a held scan must not start another adapter request"
    );

    std::fs::write(&release_file, "release").expect("release held listing");
    let complete = wait_until("original bounded scan to settle", TIMEOUT, || {
        let state = agent.call("sessions state");
        (state.code == Some(0) && state.json["loading"] == false).then_some(state.json)
    });
    let rows = complete["sessions"].as_array().expect("filtered rows");
    assert_eq!(
        rows.len(),
        2,
        "original two-page scan completes: {complete}"
    );
    assert!(rows.iter().any(|row| row["session_id"] == "marker-page-a"));
    assert!(rows.iter().any(|row| row["session_id"] == "marker-page-b"));

    wait_until("listing adapter to close", TIMEOUT, || {
        let contents = std::fs::read_to_string(&marker_file).unwrap_or_default();
        let closed = contents.lines().filter(|line| *line == "closed").count();
        (closed > 0).then_some(closed)
    });
    let contents = std::fs::read_to_string(&marker_file).unwrap_or_default();
    assert_eq!(
        contents
            .lines()
            .filter(|line| *line == "session/list")
            .count(),
        2,
        "one scan requests exactly its two pages"
    );
    assert_eq!(
        contents.lines().filter(|line| *line == "closed").count(),
        1,
        "exactly one adapter process settles the bounded scan"
    );
}

#[test]
fn chat_bound_sessions_list_returns_own_listing_after_owner_list() {
    let dir = scratch();
    let layout = tree(dir.path());
    let alias = layout.root.join("list-alias");
    std::os::unix::fs::symlink(&layout.repo, &alias).expect("session workspace alias");
    let host = Host::start(dir);
    allow_capabilities(&host, &["sessions.list", "sessions.state", "threads.list"]);
    let agent = Agent::install_with_list_options(
        &host,
        "opencode",
        "chat-listing",
        "list-alias",
        Some(&alias),
        Some("fence-session"),
    );
    let chat = host.create_thread("opencode", &layout.repo);
    host.send(chat, "list the sessions");
    agent.wait_ready();
    wait_until("chat setup turn to complete", TIMEOUT, || {
        host.thread(chat)["completed_turns"]
            .as_array()
            .is_some_and(|turns| !turns.is_empty())
            .then_some(())
    });

    let owner_started = owner_json(&host.profile, &["sessions", "list", "opencode"]);
    assert_eq!(owner_started["started"], true);
    let owner_complete = wait_until("owner listing row", TIMEOUT, || {
        let state = owner_json(&host.profile, &["sessions", "state"]);
        (state["loading"] == false
            && state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "fence-session")))
        .then_some(state)
    });
    assert!(owner_complete["listing_id"].as_str().is_some());

    let start = Instant::now();
    let call_id = agent.start_call("call sessions.list '{\"agent\":\"opencode\",\"more\":false}'");
    let started = agent.finish_call_before(&call_id, Duration::from_secs(2));
    assert_eq!(started.code, Some(0), "chat list: {}", started.json);
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "chat-bound sessions.list must return without waiting for pages: {:?}",
        start.elapsed()
    );
    assert_eq!(started.json["started"], true);
    assert!(started.json["listing_id"].as_str().is_some());
    assert_ne!(started.json["listing_id"], owner_complete["listing_id"]);

    let caller_listing_id = started.json["listing_id"].clone();
    let caller_complete = wait_until("chat listing row", TIMEOUT, || {
        let state = agent.call("call sessions.state '{}'");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["listing_id"] == caller_listing_id
            && state.json["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "fence-session")))
        .then_some(state.json)
    });
    assert_eq!(caller_complete["sessions"].as_array().unwrap().len(), 1);
}

#[test]
fn session_approval_survives_other_chat_listing_and_import() {
    let dir = scratch();
    let layout = tree(dir.path());
    let target_workspace = layout.root.join("approved-session-workspace");
    std::fs::create_dir_all(&target_workspace).unwrap();
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "sessions.import",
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
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);

    let marker_file = host.profile.join("approval-list.markers");
    let release_file = host.profile.join("release-approval-list");
    std::fs::write(&release_file, "release").unwrap();
    let _listing_agent = Agent::install_with_marker_list(
        &host,
        "codex",
        "approval-listing",
        &target_workspace,
        &marker_file,
        &release_file,
    );
    owner_json(&host.profile, &["sessions", "list", "codex"]);
    let owner_state = wait_until("owner session row for decision binding", TIMEOUT, || {
        let state = owner_json(&host.profile, &["sessions", "state"]);
        (state["loading"] == false
            && state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "marker-page-a")))
        .then_some(state)
    });
    assert!(owner_state["listing_id"].as_str().is_some());

    let (chat_a, _thread_a) = Agent::start(&host, "opencode", "approval-owner-a", &layout.repo);
    let (chat_b, _thread_b) =
        Agent::start(&host, "opencode", "approval-owner-b", &target_workspace);
    let resolve = || {
        chat_a.call(&format!(
            "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"marker-page-a\",\"workspace\":\"{}\"}}'",
            target_workspace.display()
        ))
    };
    let pending = resolve();
    let request_id = assert_pending(&pending, "chat A requests the foreign session");
    let scope = pending_scope(&host, &request_id);
    host.approve(&request_id, &scope);
    let first = resolve();
    assert_eq!(first.code, Some(0), "first approved retry: {}", first.json);
    assert_eq!(first.json["session"]["session_id"], "marker-page-a");
    assert_eq!(first.json["session"]["title"], "Marker page A");
    let first_status = owner_json(&host.profile, &["permissions", "status", &request_id]);
    let grant_id = first_status["request"]["grant_id"]
        .as_str()
        .expect("approved request has a grant ID")
        .to_owned();
    assert_eq!(first_status["request"]["grant_status"], "active");

    let b_initial_start = chat_b.call("sessions list codex");
    assert_eq!(b_initial_start.code, Some(0));
    let b_initial = wait_until("chat B's initial listing", TIMEOUT, || {
        let state = chat_b.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "marker-page-a")))
        .then_some(state.json)
    });
    let initial_listing_id = b_initial["listing_id"].as_str().unwrap().to_owned();

    std::fs::remove_file(&release_file).unwrap();
    let started = chat_b.call("sessions list codex");
    assert_eq!(
        started.code,
        Some(0),
        "chat B replaces its own listing with a new scan: {}",
        started.json
    );
    assert_eq!(started.json["started"], true);
    let held_count = wait_until("chat B held adapter page", TIMEOUT, || {
        let marker_text = std::fs::read_to_string(&marker_file).unwrap_or_default();
        let calls = marker_text
            .lines()
            .filter(|line| *line == "session/list")
            .count();
        (calls >= 4).then_some(calls)
    });
    assert_eq!(
        held_count, 4,
        "chat B's replacement scan owns its held page"
    );
    assert_ne!(started.json["listing_id"], initial_listing_id);

    let while_held = resolve();
    assert_eq!(
        while_held.code,
        Some(0),
        "chat A retry during B scan: {}",
        while_held.json
    );
    assert_eq!(while_held.json["session"]["title"], "Marker page A");
    let active_while_held = owner_json(&host.profile, &["permissions", "status", &request_id]);
    assert_eq!(active_while_held["request"]["grant_id"], grant_id);
    assert_eq!(active_while_held["request"]["grant_status"], "active");
    assert!(
        !host
            .audit()
            .iter()
            .any(|event| { event["event"] == "invalidated" && event["request_id"] == request_id })
    );

    std::fs::write(&release_file, "release").unwrap();
    let b_state = wait_until("chat B listing completes", TIMEOUT, || {
        let state = chat_b.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "marker-page-a")))
        .then_some(state.json)
    });
    let listing_id = b_state["listing_id"]
        .as_str()
        .expect("chat B listing has an opaque ID");
    assert_ne!(listing_id, initial_listing_id);
    let index = b_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .position(|row| row["session_id"] == "marker-page-a")
        .unwrap();
    let imported = chat_b.call(&format!(
        "call sessions.import '{{\"index\":{index},\"listing_id\":\"{listing_id}\"}}'"
    ));
    assert_eq!(
        imported.code,
        Some(0),
        "chat B imports its row: {}",
        imported.json
    );
    assert_eq!(
        imported.json["thread"]["workspace"],
        target_workspace.display().to_string()
    );

    let after_import = resolve();
    assert_eq!(
        after_import.code,
        Some(0),
        "chat A retry after B import: {}",
        after_import.json
    );
    assert_eq!(after_import.json["session"]["title"], "Marker page A");
    let final_status = owner_json(&host.profile, &["permissions", "status", &request_id]);
    assert_eq!(final_status["request"]["grant_id"], grant_id);
    assert_eq!(final_status["request"]["grant_status"], "active");
    assert_eq!(
        host.audit()
            .iter()
            .filter(|event| event["event"] == "invalidated" && event["request_id"] == request_id)
            .count(),
        0
    );
    assert!(host.pending().is_empty());
}

#[test]
fn caller_session_listings_are_isolated_and_import_ids_expire() {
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

    let _codex_listing = Agent::install_with_list_options(
        &host,
        "codex",
        "isolated-codex-list",
        "list-pages",
        Some(&layout.repo2),
        None,
    );
    let _claude_listing = Agent::install_with_list_options(
        &host,
        "claude-code",
        "isolated-claude-list",
        "list-alias",
        Some(&layout.repo),
        Some("chat-a-session"),
    );
    let (agent_a, _chat_a_thread) =
        Agent::start(&host, "opencode", "isolated-chat-a", &layout.repo);
    let (agent_b, _chat_b_thread) =
        Agent::start(&host, "opencode", "isolated-chat-b", &layout.repo2);

    let owner_first = owner_json(&host.profile, &["sessions", "list", "codex"]);
    assert_eq!(owner_first["started"], true);
    let owner_page_one = wait_until("owner manual first page", TIMEOUT, || {
        let state = owner_json(&host.profile, &["sessions", "state"]);
        (state["loading"] == false
            && state["next_cursor"] == "page-2"
            && state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.len() == 2))
        .then_some(state)
    });
    let owner_listing_id = owner_page_one["listing_id"].as_str().unwrap().to_owned();

    let a_started = agent_a.call("sessions list claude-code");
    assert_eq!(a_started.code, Some(0), "chat A starts: {}", a_started.json);
    let a_first = wait_until("chat A filtered row", TIMEOUT, || {
        let state = agent_a.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "chat-a-session")))
        .then_some(state.json)
    });
    assert_eq!(a_first["sessions"].as_array().unwrap().len(), 1);
    let a_listing_id = a_first["listing_id"].as_str().unwrap().to_owned();
    let a_index = a_first["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .position(|row| row["session_id"] == "chat-a-session")
        .unwrap();

    let b_started = agent_b.call("sessions list codex");
    assert_eq!(b_started.code, Some(0), "chat B starts: {}", b_started.json);
    let b_first = wait_until("chat B filtered rows", TIMEOUT, || {
        let state = agent_b.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"]
                .as_array()
                .is_some_and(|rows| rows.len() == 3))
        .then_some(state.json)
    });
    assert!(b_first["sessions"].as_array().unwrap().iter().all(|row| {
        row["workspace"]
            == std::fs::canonicalize(&layout.repo2)
                .unwrap()
                .display()
                .to_string()
    }));

    let owner_more = owner_json(&host.profile, &["sessions", "list", "codex", "--more"]);
    assert_eq!(owner_more["started"], true);
    let owner_complete = wait_until("owner manual continuation completes", TIMEOUT, || {
        let state = owner_json(&host.profile, &["sessions", "state"]);
        (state["loading"] == false
            && state["listing_id"] == owner_listing_id
            && state["next_cursor"].is_null()
            && state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.len() == 3))
        .then_some(state)
    });
    assert_eq!(owner_complete["sessions"][2]["session_id"], "list-c");

    let b_refresh = agent_b.call("sessions list codex");
    assert_eq!(
        b_refresh.code,
        Some(0),
        "chat B refreshes: {}",
        b_refresh.json
    );
    assert_eq!(b_refresh.json["started"], true);
    let b_refreshed = wait_until("chat B replacement listing", TIMEOUT, || {
        let state = agent_b.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"]
                .as_array()
                .is_some_and(|rows| rows.len() == 3)
            && state.json["listing_id"] != b_first["listing_id"])
            .then_some(state.json)
    });
    assert_ne!(b_refreshed["listing_id"], b_first["listing_id"]);

    let imported = agent_a.call(&format!(
        "call sessions.import '{{\"index\":{a_index},\"listing_id\":\"{a_listing_id}\"}}'"
    ));
    assert_eq!(
        imported.code,
        Some(0),
        "chat A imports saved view: {}",
        imported.json
    );
    assert_eq!(
        imported.json["thread"]["workspace"],
        std::fs::canonicalize(&layout.repo)
            .unwrap()
            .display()
            .to_string()
    );

    let a_replacement = agent_a.call("sessions list claude-code");
    assert_eq!(
        a_replacement.code,
        Some(0),
        "chat A replaces its own listing: {}",
        a_replacement.json
    );
    let a_replaced = wait_until("chat A replacement listing", TIMEOUT, || {
        let state = agent_a.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["listing_id"] != a_listing_id)
            .then_some(state.json)
    });
    assert_ne!(a_replaced["listing_id"], a_listing_id);

    let before_stale_import = owner_json(&host.profile, &["threads", "list"]);
    let selection_before = before_stale_import["selection"].clone();
    let count_before = before_stale_import["threads"].as_array().unwrap().len();
    let stale = agent_a.call(&format!(
        "call sessions.import '{{\"index\":{a_index},\"listing_id\":\"{a_listing_id}\"}}'"
    ));
    assert_eq!(
        stale.code,
        Some(5),
        "stale listing ID conflicts: {}",
        stale.json
    );
    assert_eq!(error_code(&stale), "conflict");
    assert_eq!(
        stale.json["error"]["message"],
        "Session listing changed or expired. List sessions again."
    );
    let after_stale_import = owner_json(&host.profile, &["threads", "list"]);
    assert_eq!(after_stale_import["selection"], selection_before);
    assert_eq!(
        after_stale_import["threads"].as_array().unwrap().len(),
        count_before
    );
    let owner_still_complete = owner_json(&host.profile, &["sessions", "state"]);
    assert_eq!(owner_still_complete["listing_id"], owner_listing_id);
    assert_eq!(
        owner_still_complete["sessions"].as_array().unwrap().len(),
        3
    );
}

#[test]
fn approved_session_alias_cannot_be_retargeted() {
    let dir = scratch();
    let layout = tree(dir.path());
    let target_a = layout.root.join("target-a");
    let target_b = layout.root.join("target-b");
    std::fs::create_dir_all(&target_a).unwrap();
    std::fs::create_dir_all(&target_b).unwrap();
    let alias = layout.root.join("session-alias");
    std::os::unix::fs::symlink(&target_a, &alias).expect("session alias");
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
    let _listing_agent = Agent::install_with_list_options(
        &host,
        "codex",
        "alias-listing",
        "list-alias",
        Some(&alias),
        Some("alias-session"),
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let load_alias = || {
        owner_json(&host.profile, &["sessions", "list", "codex"]);
        wait_until("alias import row", TIMEOUT, || {
            let state = owner_json(&host.profile, &["sessions", "state"]);
            let found = state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "alias-session"));
            (state["loading"] == false && found).then_some(state)
        })
    };
    let first_state = load_alias();
    let first_canonical = std::fs::canonicalize(&target_a).unwrap();
    assert_eq!(
        first_state["sessions"][0]["workspace"],
        first_canonical.display().to_string()
    );

    let resolve = || {
        agent.call(&format!(
            "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"alias-session\",\"workspace\":\"{}\"}}'",
            alias.display()
        ))
    };
    let pending = resolve();
    let first_request = assert_pending(&pending, "out-of-scope alias needs exact approval");
    let first_scope = pending_scope(&host, &first_request);
    host.approve(&first_request, &first_scope);
    let resolved = resolve();
    assert_eq!(
        resolved.code,
        Some(0),
        "approved alias resolves: {}",
        resolved.json
    );
    assert_eq!(
        resolved.json["session"]["workspace"],
        first_canonical.display().to_string()
    );

    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&target_b, &alias).expect("retarget alias");
    let second_state = load_alias();
    let second_canonical = std::fs::canonicalize(&target_b).unwrap();
    assert_eq!(
        second_state["sessions"][0]["workspace"],
        second_canonical.display().to_string()
    );

    let retargeted = resolve();
    let second_request = assert_pending(
        &retargeted,
        "retargeting an approved alias requires a new decision",
    );
    assert_ne!(second_request, first_request);
    let old_status = owner_json(&host.profile, &["permissions", "status", &first_request]);
    assert_eq!(old_status["request"]["grant_status"], "invalidated");
    let old_grant_id = old_status["request"]["grant_id"]
        .as_str()
        .expect("invalidated grant ID");
    let old_grant = host
        .grants()
        .into_iter()
        .find(|grant| grant["id"] == old_grant_id)
        .expect("the old grant remains auditable");
    assert_eq!(old_grant["status"], "invalidated");
    assert!(old_grant["ended_at"].as_u64().is_some());
    assert!(
        host.audit().iter().any(|event| {
            event["event"] == "invalidated" && event["request_id"] == first_request
        })
    );
    assert!(retargeted.json.get("session").is_none());

    let second_scope = pending_scope(&host, &second_request);
    host.approve(&second_request, &second_scope);
    let resolved_second = resolve();
    assert_eq!(
        resolved_second.code,
        Some(0),
        "the replacement decision resolves the new target: {}",
        resolved_second.json
    );
    assert_eq!(
        resolved_second.json["session"]["workspace"],
        second_canonical.display().to_string()
    );

    let target_c = layout.root.join("target-c");
    let missing_alias = layout.root.join("missing-alias");
    std::os::unix::fs::symlink(&target_c, &missing_alias).expect("dangling session alias");
    let _missing_listing_agent = Agent::install_with_list_options(
        &host,
        "codex",
        "missing-alias-listing",
        "list-alias",
        Some(&missing_alias),
        Some("future-session"),
    );
    let load_future = || {
        owner_json(&host.profile, &["sessions", "list", "codex"]);
        wait_until("future session import row", TIMEOUT, || {
            let state = owner_json(&host.profile, &["sessions", "state"]);
            let found = state["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["session_id"] == "future-session"));
            (state["loading"] == false && found).then_some(state)
        })
    };
    load_future();
    let resolve_future = || {
        agent.call(&format!(
            "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"future-session\",\"workspace\":\"{}\"}}'",
            missing_alias.display()
        ))
    };
    let unavailable = resolve_future();
    let unavailable_request = assert_pending(
        &unavailable,
        "unavailable target has the same pending result",
    );
    let unavailable_scope = pending_scope(&host, &unavailable_request);
    host.approve(&unavailable_request, &unavailable_scope);
    let missing_after_approval = resolve_future();
    assert_eq!(
        missing_after_approval.code,
        Some(5),
        "approved unavailable target resolves to not_found: {}",
        missing_after_approval.json
    );
    assert_eq!(error_code(&missing_after_approval), "not_found");
    let still_unavailable = owner_json(
        &host.profile,
        &["permissions", "status", &unavailable_request],
    );
    assert_eq!(still_unavailable["request"]["grant_status"], "active");
    assert_eq!(
        host.audit()
            .iter()
            .filter(|event| {
                event["event"] == "invalidated" && event["request_id"] == unavailable_request
            })
            .count(),
        0,
        "unavailability alone must not invalidate the approved grant"
    );

    std::fs::create_dir_all(&target_c).unwrap();
    load_future();
    let replacement = resolve_future();
    assert_eq!(
        replacement.code,
        Some(4),
        "a newly observed target requires fresh approval: {}",
        replacement.json
    );
    assert_eq!(error_code(&replacement), "permission_request_pending");
    assert!(replacement.json.get("session").is_none());
    let replacement_request = replacement.json["error"]["request_id"]
        .as_str()
        .expect("fresh request ID");
    assert_ne!(replacement_request, unavailable_request);
    let unavailable_status = owner_json(
        &host.profile,
        &["permissions", "status", &unavailable_request],
    );
    assert_eq!(unavailable_status["request"]["grant_status"], "invalidated");
    let old_grant_id = unavailable_status["request"]["grant_id"]
        .as_str()
        .expect("invalidated grant ID");
    let old_grant = host
        .grants()
        .into_iter()
        .find(|grant| grant["id"] == old_grant_id)
        .expect("unavailable grant remains auditable");
    assert_eq!(old_grant["status"], "invalidated");
    assert!(old_grant["ended_at"].as_u64().is_some());
    assert_eq!(
        host.audit()
            .iter()
            .filter(|event| {
                event["event"] == "invalidated" && event["request_id"] == unavailable_request
            })
            .count(),
        1,
        "a newly observed target invalidates its unavailable grant exactly once"
    );
    let replacement_scope = pending_scope(&host, replacement_request);
    host.approve(replacement_request, &replacement_scope);
    let resolved_future = resolve_future();
    assert_eq!(
        resolved_future.code,
        Some(0),
        "freshly approved target resolves: {}",
        resolved_future.json
    );
    assert_eq!(
        resolved_future.json["session"]["session_id"],
        "future-session"
    );
}

#[test]
fn known_same_directory_subchat_session_resolves_in_scope() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "subagents.create",
            "sessions.list",
            "sessions.state",
            "sessions.resolve",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _listing_agent = Agent::install_with_list_options(
        &host,
        "codex",
        "subchat-listing",
        "list-alias",
        Some(&layout.repo),
        Some("fixture-session"),
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(
        created.code,
        Some(0),
        "create same-directory subchat: {}",
        created.json
    );
    let child = created.json["thread"]["id"].as_u64().expect("child ID");
    wait_until("subchat session binding", TIMEOUT, || {
        host.thread(child)["segments"]
            .as_array()
            .and_then(|segments| segments.first())
            .and_then(|segment| segment["session_id"].as_str())
            .is_some_and(|session| session == "fixture-session")
            .then_some(())
    });

    let started = agent.call("sessions list codex");
    assert_eq!(
        started.code,
        Some(0),
        "load child metadata: {}",
        started.json
    );
    let complete = wait_until("same-directory subchat metadata", TIMEOUT, || {
        let state = agent.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["session_id"] == "fixture-session")
            }))
        .then_some(state.json)
    });
    let workspace = std::fs::canonicalize(&layout.repo).unwrap();
    assert!(complete["sessions"].as_array().unwrap().iter().any(|row| {
        row["session_id"] == "fixture-session"
            && row["workspace"] == workspace.display().to_string()
    }));

    let resolved = agent.call(&format!(
        "call sessions.resolve '{{\"agent\":\"codex\",\"session_id\":\"fixture-session\",\"workspace\":\"{}\"}}'",
        workspace.display()
    ));
    assert_eq!(
        resolved.code,
        Some(0),
        "known child session resolves: {}",
        resolved.json
    );
    assert_eq!(resolved.json["session"]["session_id"], "fixture-session");
    assert!(host.pending().is_empty(), "known child lookup is in scope");
}

#[test]
fn canonical_alias_import_reuses_chat_and_stores_new_import_canonically() {
    let dir = scratch();
    let layout = tree(dir.path());
    let existing_alias = layout.root.join("repo-alias");
    std::os::unix::fs::symlink(&layout.repo, &existing_alias).expect("existing alias");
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
    let agent = Agent::install_with_list_options(
        &host,
        "codex",
        "canonical-import",
        "list-alias",
        Some(&existing_alias),
        Some("fixture-session"),
    );
    let chat = host.create_thread("codex", &layout.repo);
    host.send(chat, "establish the existing session");
    agent.wait_ready();
    wait_until("existing imported session binding", TIMEOUT, || {
        host.thread(chat)["segments"]
            .as_array()
            .and_then(|segments| segments.first())
            .and_then(|segment| segment["session_id"].as_str())
            .is_some_and(|session| session == "fixture-session")
            .then_some(())
    });

    let listed = agent.call("sessions list codex");
    assert_eq!(
        listed.code,
        Some(0),
        "start canonical alias listing: {}",
        listed.json
    );
    let state = wait_until("canonical alias row", TIMEOUT, || {
        let state = agent.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["session_id"] == "fixture-session")
            }))
        .then_some(state.json)
    });
    let canonical_repo = std::fs::canonicalize(&layout.repo).unwrap();
    let index = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .position(|row| {
            row["session_id"] == "fixture-session"
                && row["workspace"] == canonical_repo.display().to_string()
        })
        .expect("canonical alias of the existing chat is visible");
    let before_count = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap();
    let listing_id = state["listing_id"]
        .as_str()
        .expect("visible import view has an opaque ID");
    let imported = agent.call(&format!(
        "call sessions.import '{{\"index\":{index},\"listing_id\":\"{listing_id}\"}}'"
    ));
    assert_eq!(
        imported.code,
        Some(0),
        "canonical alias import: {}",
        imported.json
    );
    assert_eq!(imported.json["thread"]["id"], chat);
    let after_reuse = owner_json(&host.profile, &["threads", "list"])["threads"]
        .as_array()
        .map(Vec::len)
        .unwrap();
    assert_eq!(after_reuse, before_count, "reuse creates no duplicate chat");

    let new_alias = layout.root.join("new-workspace-alias");
    std::os::unix::fs::symlink(&layout.child, &new_alias).expect("new workspace alias");
    let _new_listing_agent = Agent::install_with_list_options(
        &host,
        "codex",
        "canonical-new-import",
        "list-alias",
        Some(&new_alias),
        Some("new-import-session"),
    );
    let listed_new = agent.call("sessions list codex");
    assert_eq!(
        listed_new.code,
        Some(0),
        "start new alias listing: {}",
        listed_new.json
    );
    let new_state = wait_until("new canonical import row", TIMEOUT, || {
        let state = agent.call("sessions state");
        (state.code == Some(0)
            && state.json["loading"] == false
            && state.json["sessions"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["session_id"] == "new-import-session")
            }))
        .then_some(state.json)
    });
    let new_index = new_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .position(|row| row["session_id"] == "new-import-session")
        .expect("new authorized row");
    let new_listing_id = new_state["listing_id"]
        .as_str()
        .expect("replacement import view has an opaque ID");
    let imported_new = agent.call(&format!(
        "call sessions.import '{{\"index\":{new_index},\"listing_id\":\"{new_listing_id}\"}}'"
    ));
    assert_eq!(
        imported_new.code,
        Some(0),
        "new canonical import: {}",
        imported_new.json
    );
    let canonical_child = std::fs::canonicalize(&layout.child).unwrap();
    assert_eq!(
        imported_new.json["thread"]["workspace"],
        canonical_child.display().to_string()
    );
}

#[test]
fn default_authority_cuts_are_narrow() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.rename",
            "threads.edit",
            "threads.fork",
            "threads.delete",
            "workspace.set",
            "queue.edit",
            "queue.remove",
            "sessions.reconnect",
            "threads.switch",
            "threads.select",
            "threads.list",
            "threads.stop",
            "session.options",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = |name: &str| host.create_thread("opencode", &layout.repo.join(name));
    let t1 = target("t1");
    let t2 = target("t2");
    let t3 = target("t3");
    let t4 = target("t4");
    let t5 = target("t5");
    let t6 = target("t6");
    let t7 = target("t7");
    let t8 = target("t8");
    let t9 = target("t9");
    let t10 = target("t10");
    // Stop and session options are prompt-free; give them a live session.
    let _options_agent = Agent::install(&host, "codex", "options-agent", "cancel");
    let t_stop = host.create_thread("codex", &layout.repo.join("t-stop"));
    let t_options = host.create_thread("codex", &layout.repo.join("t-options"));
    host.send(t_stop, "cancel stop turn");
    host.send(t_options, "cancel options turn");
    for running in [t_stop, t_options] {
        wait_until("prompt-free target running", TIMEOUT, || {
            (host.thread(running)["status"] == "running").then_some(())
        });
    }

    let in_scope = [
        (
            "threads.rename",
            format!("{{\"thread\":{t1},\"title\":\"x\"}}"),
        ),
        (
            "threads.edit",
            format!("{{\"thread\":{t2},\"title\":\"x\"}}"),
        ),
        ("threads.fork", format!("{{\"thread\":{t3},\"anchor\":1}}")),
        ("threads.delete", format!("{{\"thread\":{t4}}}")),
        (
            "workspace.set",
            format!(
                "{{\"thread\":{t5},\"workspace\":\"{}\"}}",
                layout.child.display()
            ),
        ),
        (
            "queue.edit",
            format!("{{\"thread\":{t6},\"entry\":1,\"text\":\"x\"}}"),
        ),
        ("queue.remove", format!("{{\"thread\":{t7},\"entry\":1}}")),
        ("sessions.reconnect", format!("{{\"thread\":{t8}}}")),
        (
            "threads.switch",
            format!("{{\"thread\":{t9},\"agent\":\"opencode\"}}"),
        ),
        ("threads.select", format!("{{\"thread\":{t10}}}")),
    ];
    for (op, json) in in_scope {
        let call = agent.call(&format!("call {op} '{json}'"));
        assert_pending(
            &call,
            &format!("{op} inside authority but outside the default cut"),
        );
    }

    let before = host.pending().len();
    let list = agent.call("call threads.list '{}'");
    assert_eq!(list.code, Some(0), "listing is prompt-free: {}", list.json);
    let stop = agent.call(&format!("call threads.stop '{{\"thread\":{t_stop}}}'"));
    assert_eq!(stop.code, Some(0), "stop is prompt-free: {}", stop.json);
    let options = agent.call(&format!(
        "call session.options '{{\"thread\":{t_options}}}'"
    ));
    assert_eq!(
        options.code,
        Some(0),
        "session options are prompt-free: {}",
        options.json
    );
    assert_eq!(
        host.pending().len(),
        before,
        "prompt-free operations add no requests"
    );
}

#[test]
fn allowlist_gates_in_scope_controls() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    // threads.stop is allowed by authority but omitted from the profile allowlist.
    allow_capabilities(
        &host,
        &[
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.repo.join("child"));

    let stop = agent.call(&format!("call threads.stop '{{\"thread\":{target}}}'"));
    let request = assert_pending(&stop, "stop omitted from the allowlist");
    let scope = pending_scope(&host, &request);
    host.approve(&request, &scope);
    let retry = agent.call(&format!("call threads.stop '{{\"thread\":{target}}}'"));
    assert_eq!(
        retry.code,
        Some(0),
        "the exact approval satisfies the operation: {}",
        retry.json
    );
}

#[test]
fn owner_threads_ops_on_subchat_stay_denied() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "threads.read",
            "subagents.create",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _unused = Agent::install(&host, "codex", "child-agent", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let created = agent.call("subagents create codex 'Child'");
    assert_eq!(created.code, Some(0), "subchat creation: {}", created.json);
    let subchat = created.json["thread"]["id"]
        .as_u64()
        .expect("subchat id")
        .to_string();

    for args in [
        vec!["threads", "stop", subchat.as_str()],
        vec!["threads", "send", subchat.as_str(), "x"],
    ] {
        let (code, json) = owner_error(&host.profile, &args);
        assert_eq!(
            code,
            Some(4),
            "owner threads.* on a subchat stays denied: {args:?} -> {json}"
        );
        assert_eq!(json["error"]["code"], "permission_denied");
    }
}

#[test]
fn transcript_gate_covers_queue_diff_and_fork() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "queue.list",
            "diff.get",
            "threads.fork",
            "threads.list",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let _target_agent = Agent::install(&host, "codex", "target-agent", "cancel");
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.repo.join("child"));

    host.send(target, "cancel target turn");
    wait_until("target running", TIMEOUT, || {
        (host.thread(target)["status"] == "running").then_some(())
    });
    host.send(target, "secret queued prompt");
    wait_until("target queue", TIMEOUT, || {
        (host.thread(target)["queue"]
            .as_array()
            .is_some_and(|queue| !queue.is_empty()))
        .then_some(())
    });

    for (op, json) in [
        ("queue.list", format!("{{\"thread\":{target}}}")),
        ("diff.get", format!("{{\"thread\":{target}}}")),
        (
            "threads.fork",
            format!("{{\"thread\":{target},\"anchor\":1}}"),
        ),
    ] {
        let call = agent.call(&format!("call {op} '{json}'"));
        assert_pending(&call, &format!("{op} requires the transcript gate"));
    }

    let list = agent.call("call threads.list '{}'");
    assert_eq!(list.code, Some(0), "listing is prompt-free: {}", list.json);
    assert!(
        !list.json.to_string().contains("secret queued prompt"),
        "a parent listing must not expose queued prompt text: {}",
        list.json
    );
}

fn owner_error(profile: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let output = cli_raw(profile, true, args);
    (output.status.code(), parse_json(&output.stdout))
}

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

fn create_call(agent: &Agent, workspace: &Path) -> AgentCall {
    agent.call(&format!(
        "call threads.create '{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}'",
        workspace.display()
    ))
}

fn fixture_path() -> PathBuf {
    PathBuf::from(FIXTURE)
}

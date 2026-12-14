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

impl Agent {
    fn install(host: &Host, agent_id: &str, name: &str, mode: &str) -> Self {
        let dir = host.profile.join(format!("agent-{name}"));
        std::fs::create_dir_all(&dir).expect("agent dir");
        let script = dir.join("agent.sh");
        let body = format!(
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nexec '{fixture}' --mode {mode} \"$@\"\n",
            dir = dir.display(),
            bin = BIN,
            fixture = FIXTURE,
            mode = mode,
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

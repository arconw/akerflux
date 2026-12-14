//! Independent spec tests for issue #19 task 1: the approval lifecycle.
//!
//! Oracle: issue #19, the architect's CLI contract
//! (`~/.tmp/permissions-contract.md`), and the public CLI.
//!
//! Agent calls are made by a launcher script that the host starts as the chat's
//! ACP agent. The script inherits the host-injected credentials (endpoint,
//! profile, grant, caller) and exposes a tiny file-driven command loop, so each
//! call runs with the owning chat's authenticated identity. The ACP fixture
//! speaks the protocol in the foreground.
//!
//! Run:
//!   cargo test --test permissions_spec -- --test-threads=1
//! Single scenario:
//!   cargo test --test permissions_spec <test_name> -- --test-threads=1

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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/19-permissions");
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

    fn create_thread(&self, agent: &str, name: &str) -> u64 {
        let workspace = self._dir.path().join(name);
        self.create_thread_at(agent, &workspace)
    }

    fn create_thread_at(&self, agent: &str, workspace: &Path) -> u64 {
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

    fn workspace(&self, name: &str) -> PathBuf {
        self._dir.path().join(name)
    }

    fn send(&self, thread: u64, text: &str) -> Value {
        owner_json(
            &self.profile,
            &["threads", "send", &thread.to_string(), text],
        )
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
// Agent identity: the launcher the host starts as the chat's ACP agent.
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
    /// Writes the launcher, configures `agent_id` to use it, creates the owning
    /// chat and starts the agent process.
    fn start(host: &Host, agent_id: &str, name: &str) -> (Self, u64) {
        let dir = host.profile.join(format!("agent-{name}"));
        std::fs::create_dir_all(&dir).expect("agent dir");
        let script = dir.join("agent.sh");
        let body = format!(
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nexec '{fixture}' --mode cancel \"$@\"\n",
            dir = dir.display(),
            bin = BIN,
            fixture = FIXTURE,
        );
        std::fs::write(&script, body).expect("write launcher");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("launcher mode");
        host.configure(agent_id, &script);
        let thread = host.create_thread(agent_id, name);
        host.send(thread, "cancel the owning chat turn");
        let agent = Self {
            dir,
            seq: AtomicU64::new(0),
        };
        agent.wait_ready();
        (agent, thread)
    }

    fn wait_ready(&self) {
        // `permissions requests` needs the host-injected identity, so it also
        // proves the caller is bound to its owning chat rather than anonymous.
        let call = self.call("permissions requests");
        assert_eq!(
            call.code,
            Some(0),
            "the agent identity is not usable: {} / {}",
            call.json,
            call.stderr
        );
    }

    /// Queues a call and returns its id; `finish_call` collects the result.
    /// Queuing separately lets a test fire two calls at once.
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

fn owner_error(profile: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let output = cli_raw(profile, true, args);
    (output.status.code(), parse_json(&output.stdout))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn blocked_read_creates_one_request_and_approval_grants_exact_scope() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, chat) = Agent::start(&host, "opencode", "reader");
    let target = host.create_thread("opencode", "target");

    let first = agent.read(target);
    assert_eq!(
        first.code,
        Some(4),
        "a blocked read exits 4: {:?}",
        first.json
    );
    assert_eq!(error_code(&first), "permission_request_pending");
    assert!(
        find_number(&first.json, -32011),
        "the pending error carries RPC -32011: {}",
        first.json
    );
    let id = request_id(&first);

    let pending = host.pending();
    assert_eq!(pending.len(), 1, "exactly one request: {pending:?}");
    let request = &pending[0];
    assert_eq!(request["id"], id);
    assert_eq!(request["owning_thread"].as_u64(), Some(chat));
    assert_eq!(request["capability"], "threads.read");
    assert_eq!(request["target"], target.to_string());
    assert_eq!(request["scope"], "thread");
    assert_eq!(request["status"], "pending");
    assert!(
        request["reason"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    assert!(request["created_at"].as_i64().is_some());
    assert!(request["decided_at"].is_null());
    assert!(request["grant_id"].is_null());
    assert!(
        request["requester"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );

    // A duplicate attempt with a different reason reuses the same request.
    let duplicate = agent.call(&format!(
        "permissions request --capability threads.read --target {target} --scope thread --reason 'a different reason'"
    ));
    assert_eq!(duplicate.code, Some(0));
    assert_eq!(
        duplicate.json["request"]["id"], id,
        "a different reason must not create a second request: {}",
        duplicate.json
    );
    assert_eq!(host.pending().len(), 1);

    let agent_view = agent.call("permissions requests");
    assert_eq!(agent_view.code, Some(0));
    assert_eq!(
        agent_view.json["requests"].as_array().map(Vec::len),
        Some(1),
        "the agent sees its own request: {}",
        agent_view.json
    );

    // The agent cannot decide its own request. Decisions are the exception to
    // requestable owner-only operations: requesting a decision is circular, so
    // approve, deny and resolve are denied outright and create no request.
    let audit_before_decisions = host.audit();
    let decisions = [
        format!("permissions approve {id} --scope thread"),
        format!("permissions deny {id} --scope thread"),
        format!("call permissions.resolve '{{\"thread\":{chat},\"permission\":1,\"choice\":0}}'"),
    ];
    for decision in decisions {
        let attempt = agent.call(&decision);
        assert_eq!(
            attempt.code,
            Some(4),
            "a decision by an agent exits 4: {decision}"
        );
        assert_eq!(
            error_code(&attempt),
            "permission_denied",
            "a decision by an agent is denied: {decision} -> {}",
            attempt.json
        );
    }
    assert_eq!(host.pending().len(), 1, "no decision request was created");
    assert_eq!(
        host.audit(),
        audit_before_decisions,
        "decision attempts create no approval audit events"
    );
    assert_eq!(
        owner_json(&host.profile, &["permissions", "status", &id])["request"]["status"],
        "pending"
    );

    // Owner approval grants exactly the requested capability/target/scope.
    let approved = host.approve(&id, "thread");
    assert_eq!(approved["request"]["status"], "approved");
    let grant = &approved["grant"];
    assert_eq!(grant["request_id"], id);
    assert_eq!(grant["capability"], "threads.read");
    assert_eq!(grant["target"], target.to_string());
    assert_eq!(grant["scope"], "thread");
    assert_eq!(grant["status"], "active");
    assert!(grant["ended_at"].is_null());
    let grant_id = grant["id"].as_str().expect("grant id").to_owned();

    let retry = agent.read(target);
    assert_eq!(
        retry.code,
        Some(0),
        "the retry succeeds after approval: {}",
        retry.json
    );
    assert_eq!(retry.json["thread"]["id"].as_u64(), Some(target));

    // threads.read accepts only the thread scope; anything else is a usage error
    // and must not create a request.
    let pending_before_bad_scope = host.pending();
    let audit_before_bad_scope = host.audit();
    let bad_scope = agent.call(&format!(
        "permissions request --capability threads.read --target {target} --scope workspace --reason 'broader scope'"
    ));
    assert_eq!(
        bad_scope.code,
        Some(2),
        "a wrong scope is a usage error: {}",
        bad_scope.json
    );
    assert_eq!(error_code(&bad_scope), "invalid_argument");
    assert_eq!(
        host.pending(),
        pending_before_bad_scope,
        "a rejected scope must not create a request"
    );
    assert_eq!(
        host.audit(),
        audit_before_bad_scope,
        "a rejected scope must not add an audit event"
    );

    let grants = host.grants();
    let active: Vec<&Value> = grants
        .iter()
        .filter(|grant| grant["status"] == "active")
        .collect();
    assert_eq!(active.len(), 1, "approval granted nothing else: {grants:?}");
    assert_eq!(active[0]["id"], grant_id);
    assert_eq!(active[0]["scope"], "thread");
}

#[test]
fn approved_grant_overrides_the_profile_allowlist() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let target = host.create_thread("opencode", "allowlist-target");

    // Replace the profile allowlist with one that omits threads.read, keeping
    // the permission operations allowed so a blocked attempt can become a
    // request. This is explicit per test; nothing relies on a default.
    owner_json(
        &host.profile,
        &[
            "terminal",
            "set",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let policy = owner_json(&host.profile, &["terminal", "policy"]);
    eprintln!("[permissions_spec] profile policy before the attempt: {policy}");
    let allow = policy["allow"]
        .as_array()
        .unwrap_or_else(|| panic!("policy has no allow list: {policy}"));
    let allow: Vec<&str> = allow.iter().filter_map(Value::as_str).collect();
    assert!(
        !allow.contains(&"threads.read"),
        "the profile allowlist must omit threads.read: {policy}"
    );
    assert!(
        allow.contains(&"permissions.request"),
        "the profile allowlist must still allow submitting requests: {policy}"
    );

    // The allowlist omits threads.read: the attempt is requestable (a request,
    // not a hard rule denial) and returns no content.
    let blocked = agent.read(target);
    assert_eq!(
        blocked.code,
        Some(4),
        "the read is blocked: {}",
        blocked.json
    );
    assert_eq!(
        error_code(&blocked),
        "permission_request_pending",
        "the allowlist makes the attempt requestable: {}",
        blocked.json
    );
    assert!(find_number(&blocked.json, -32011));
    assert!(
        blocked.json["thread"].is_null(),
        "no thread content before approval: {}",
        blocked.json
    );
    let id = request_id(&blocked);

    // The allowlist decides that a request is needed. It must not cap what an
    // owner approval satisfies: the approved grant alone lets the retry through.
    host.approve(&id, "thread");
    let retry = agent.read(target);
    assert_eq!(
        retry.code,
        Some(0),
        "an owner-approved grant must satisfy the operation: {}",
        retry.json
    );
    assert_eq!(retry.json["thread"]["id"].as_u64(), Some(target));
    assert!(
        retry.json["thread"]["messages"].is_array(),
        "the retry returns content: {}",
        retry.json
    );
}

#[test]
fn explicit_policy_allow_skips_the_prompt() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    // #17: the target must be inside the caller's authority so this test
    // isolates the explicit allowlist from the workspace boundary.
    let target = host.create_thread_at("opencode", &host.workspace("reader").join("descendant"));

    // The profile allowlist explicitly includes threads.read, so the read is a
    // standing allow and must not prompt.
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
    eprintln!("[permissions_spec] profile policy with threads.read allowed: {policy}");
    let allow = policy["allow"]
        .as_array()
        .unwrap_or_else(|| panic!("policy has no allow list: {policy}"));
    let allow: Vec<&str> = allow.iter().filter_map(Value::as_str).collect();
    assert!(
        allow.contains(&"threads.read"),
        "the profile allowlist must include threads.read: {policy}"
    );

    let read = agent.read(target);
    assert_eq!(
        read.code,
        Some(0),
        "an explicitly allowed read returns content: {}",
        read.json
    );
    assert_eq!(read.json["thread"]["id"].as_u64(), Some(target));
    assert!(
        read.json["thread"]["messages"].is_array(),
        "the read returns thread content: {}",
        read.json
    );

    assert!(
        host.pending().is_empty(),
        "an explicitly allowed read must not create a request"
    );
    let agent_view = agent.call("permissions requests");
    assert_eq!(
        agent_view.json["requests"].as_array().map(Vec::len),
        Some(0),
        "the agent has no requests: {}",
        agent_view.json
    );
    assert!(
        host.audit().is_empty(),
        "an explicitly allowed read records no approval event: {:?}",
        host.audit()
    );
}

#[test]
fn denial_is_final_and_revocation_is_idempotent() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let denied_target = host.create_thread("opencode", "denied-target");
    let revoked_target = host.create_thread("opencode", "revoked-target");

    let denied = agent.read(denied_target);
    assert_eq!(denied.code, Some(4));
    let denied_id = request_id(&denied);
    host.deny(&denied_id, "thread");

    for attempt in 0..2 {
        let retry = agent.read(denied_target);
        assert_eq!(
            retry.code,
            Some(4),
            "a denied binding stays denied on retry {attempt}: {}",
            retry.json
        );
        assert_eq!(error_code(&retry), "permission_request_denied");
        assert!(
            find_number(&retry.json, -32012),
            "the denied error carries RPC -32012: {}",
            retry.json
        );
    }
    assert!(
        host.pending()
            .iter()
            .all(|request| request["id"] != denied_id),
        "a denied request is not pending"
    );
    let status = owner_json(&host.profile, &["permissions", "status", &denied_id]);
    assert_eq!(status["request"]["status"], "denied");

    // An explicit request reopens the binding; the implicit retry never does.
    let reopened = agent.call(&format!(
        "permissions request --capability threads.read --target {denied_target} --scope thread --reason 'reopen after denial'"
    ));
    assert_eq!(
        reopened.code,
        Some(0),
        "an explicit request reopens: {}",
        reopened.json
    );
    let reopened_id = reopened.json["request"]["id"]
        .as_str()
        .expect("reopened request id")
        .to_owned();
    assert_ne!(reopened_id, denied_id, "a new request id is issued");
    assert_eq!(host.pending().len(), 1);
    host.approve(&reopened_id, "thread");
    assert_eq!(
        agent.read(denied_target).code,
        Some(0),
        "the retry succeeds after the reopened request is approved"
    );

    let approved = agent.read(revoked_target);
    assert_eq!(approved.code, Some(4));
    let approved_id = request_id(&approved);
    let grant = host.approve(&approved_id, "thread");
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    assert_eq!(agent.read(revoked_target).code, Some(0));

    let revoked = owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    assert_eq!(revoked["grant"]["status"], "revoked");
    let retry = agent.read(revoked_target);
    assert_eq!(retry.code, Some(4), "a revoked grant blocks the read");
    assert_eq!(error_code(&retry), "grant_revoked");
    assert!(
        find_number(&retry.json, -32013),
        "the revoked error carries RPC -32013: {}",
        retry.json
    );

    let again = owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    assert_eq!(
        again["grant"]["status"], "revoked",
        "revocation is idempotent"
    );
    let still = agent.read(revoked_target);
    assert_eq!(still.code, Some(4));
    assert_eq!(error_code(&still), "grant_revoked");

    // The same reopen path exists after revocation.
    let reopened = agent.call(&format!(
        "permissions request --capability threads.read --target {revoked_target} --scope thread --reason 'reopen after revocation'"
    ));
    assert_eq!(reopened.code, Some(0));
    let reopened_id = reopened.json["request"]["id"]
        .as_str()
        .expect("reopened request id")
        .to_owned();
    assert_eq!(host.pending().len(), 1);
    host.approve(&reopened_id, "thread");
    assert_eq!(
        agent.read(revoked_target).code,
        Some(0),
        "the retry succeeds after the reopened request is approved"
    );
}

#[test]
fn thread_deletion_invalidates_the_grant_and_requires_new_approval() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let target = host.create_thread("opencode", "target");

    let blocked = agent.read(target);
    let thread_request = request_id(&blocked);
    let grant = host.approve(&thread_request, "thread");
    let grant_id = grant["grant"]["id"]
        .as_str()
        .expect("thread grant")
        .to_owned();
    assert_eq!(agent.read(target).code, Some(0));

    owner_json(&host.profile, &["threads", "delete", &target.to_string()]);

    let grants = host.grants();
    let old = grants
        .iter()
        .find(|grant| grant["id"] == grant_id)
        .unwrap_or_else(|| panic!("grant missing: {grants:?}"));
    assert_eq!(
        old["status"], "invalidated",
        "deleting the target invalidates the grant: {grants:?}"
    );
    assert!(
        old["ended_at"].as_i64().is_some(),
        "the invalidated grant records ended_at: {old}"
    );
    let audit = host.audit();
    let last = audit.last().expect("audit event");
    assert_eq!(last["event"], "invalidated");
    assert_eq!(last["grant_id"], grant_id);
    assert_eq!(last["request_id"], thread_request);

    // A later read needs a fresh request and does not reuse the old grant.
    let fresh = agent.read(target);
    assert_eq!(
        fresh.code,
        Some(4),
        "the read is blocked again: {}",
        fresh.json
    );
    assert_eq!(error_code(&fresh), "permission_request_pending");
    assert!(find_number(&fresh.json, -32011));
    let fresh_id = request_id(&fresh);
    assert_ne!(fresh_id, thread_request, "a new request id is issued");
    let pending = host.pending();
    assert_eq!(pending.len(), 1, "one fresh pending request: {pending:?}");
    assert_eq!(pending[0]["id"], fresh_id);
    assert!(
        pending[0]["grant_id"].is_null(),
        "the fresh request does not reuse the invalidated grant: {pending:?}"
    );
}

#[test]
fn audit_records_the_lifecycle_in_order_and_survives_restart() {
    let dir = scratch();
    let mut host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let approved_target = host.create_thread("opencode", "approved-target");
    let denied_target = host.create_thread("opencode", "denied-target");
    let pending_target = host.create_thread("opencode", "pending-target");

    let approved_id = request_id(&agent.read(approved_target));
    let grant_id = host.approve(&approved_id, "thread")["grant"]["id"]
        .as_str()
        .expect("grant id")
        .to_owned();
    let denied_id = request_id(&agent.read(denied_target));
    host.deny(&denied_id, "thread");
    owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    let pending_id = request_id(&agent.read(pending_target));

    let events = host.audit();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event["event"].as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "requested",
            "approved",
            "requested",
            "denied",
            "revoked",
            "requested"
        ],
        "audit records the lifecycle in order: {events:?}"
    );
    let mut previous = i64::MIN;
    for event in &events {
        let stamp = event["timestamp"]
            .as_i64()
            .unwrap_or_else(|| panic!("missing timestamp: {event}"));
        assert!(
            stamp >= previous,
            "timestamps are non-decreasing: {events:?}"
        );
        previous = stamp;
        assert!(
            event["actor"]
                .as_str()
                .is_some_and(|actor| !actor.is_empty()),
            "every event names an actor: {event}"
        );
        assert!(event["capability"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(event["target"].as_str().is_some());
        assert!(event["scope"].as_str().is_some());
    }
    assert_eq!(events[0]["request_id"], approved_id);
    assert_eq!(events[1]["request_id"], approved_id);
    assert_eq!(events[2]["request_id"], denied_id);
    assert_eq!(events[3]["request_id"], denied_id);
    assert_eq!(events[4]["grant_id"], grant_id);
    assert_eq!(events[5]["request_id"], pending_id);

    let grants_before = host.grants();
    let pending_before = host.pending();
    assert_eq!(pending_before.len(), 1);
    assert_eq!(pending_before[0]["id"], pending_id);

    host.restart();

    assert_eq!(
        host.audit(),
        events,
        "audit history survives a host restart unchanged"
    );
    assert_eq!(host.grants(), grants_before, "grants survive a restart");
    let pending_after = host.pending();
    assert_eq!(
        pending_after, pending_before,
        "pending requests survive a restart"
    );
    let status = owner_json(&host.profile, &["permissions", "status", &pending_id]);
    assert_eq!(status["request"]["status"], "pending");
}

#[test]
fn nonexistent_target_does_not_leak_existence() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let existing = host.create_thread("opencode", "existing-target");
    let missing: u64 = 9_999_999;

    let blocked_existing = agent.read(existing);
    let blocked_missing = agent.read(missing);
    for call in [&blocked_existing, &blocked_missing] {
        assert_eq!(call.code, Some(4), "the read is blocked: {}", call.json);
        assert_eq!(error_code(call), "permission_request_pending");
        assert!(
            find_number(&call.json, -32011),
            "the pending error is identical: {}",
            call.json
        );
        assert!(
            !call.json.to_string().contains("not_found"),
            "a missing target must not leak existence: {}",
            call.json
        );
    }

    let pending = host.pending();
    assert_eq!(pending.len(), 2, "both targets are pending: {pending:?}");
    let find = |target: u64| {
        pending
            .iter()
            .find(|request| request["target"] == target.to_string())
            .cloned()
            .unwrap_or_else(|| panic!("request for {target} missing: {pending:?}"))
    };
    let real = find(existing);
    let absent = find(missing);
    let mut real_keys: Vec<&String> = real.as_object().expect("request object").keys().collect();
    let mut absent_keys: Vec<&String> =
        absent.as_object().expect("request object").keys().collect();
    real_keys.sort();
    absent_keys.sort();
    assert_eq!(
        real_keys, absent_keys,
        "both requests expose the same fields: {real} / {absent}"
    );
    assert_eq!(real["capability"], absent["capability"]);
    assert_eq!(real["scope"], absent["scope"]);
    assert_eq!(real["status"], absent["status"]);
    assert_eq!(real["owning_thread"], absent["owning_thread"]);
    assert_eq!(real["requester"], absent["requester"]);
    assert!(real["decided_at"].is_null() && absent["decided_at"].is_null());
    assert!(real["grant_id"].is_null() && absent["grant_id"].is_null());

    let explicit = agent.call(&format!(
        "permissions request --capability threads.read --target {missing} --scope thread --reason 'probe'"
    ));
    assert_eq!(explicit.code, Some(0), "{}", explicit.json);
    assert_eq!(explicit.json["request"]["status"], "pending");
    assert_eq!(explicit.json["request"]["target"], missing.to_string());
}

#[test]
fn concurrent_blocked_attempts_create_one_request() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let target = host.create_thread("opencode", "target");

    let first = agent.start_call(&format!("threads read {target}"));
    let second = agent.start_call(&format!("threads read {target}"));
    let a = agent.finish_call(&first);
    let b = agent.finish_call(&second);

    for call in [&a, &b] {
        assert_eq!(
            call.code,
            Some(4),
            "both attempts are blocked: {}",
            call.json
        );
        assert_eq!(error_code(call), "permission_request_pending");
        assert!(find_number(&call.json, -32011));
    }
    assert_eq!(
        request_id(&a),
        request_id(&b),
        "both attempts share one request"
    );
    let pending = host.pending();
    assert_eq!(pending.len(), 1, "exactly one request: {pending:?}");
    assert_eq!(pending[0]["target"], target.to_string());
}

#[test]
fn unknown_foreign_and_settled_requests_are_rejected() {
    let dir = scratch();
    let host = Host::start(dir);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader");
    let (other, other_chat) = Agent::start(&host, "codex", "other-reader");
    let target = host.create_thread("opencode", "target");

    // Unknown request id: not_found / 5 for the owner and for an agent.
    for args in [
        vec![
            "permissions",
            "approve",
            "no-such-request",
            "--scope",
            "thread",
        ],
        vec![
            "permissions",
            "deny",
            "no-such-request",
            "--scope",
            "thread",
        ],
        vec!["permissions", "status", "no-such-request"],
    ] {
        let (code, json) = owner_error(&host.profile, &args);
        assert_eq!(code, Some(5), "unknown id exits 5: {args:?} -> {json}");
        assert_eq!(json["error"]["code"], "not_found");
    }
    let unknown = agent.call("permissions status no-such-request");
    assert_eq!(unknown.code, Some(5));
    assert_eq!(error_code(&unknown), "not_found");

    // A request owned by another chat is foreign to this agent.
    let foreign = other.read(target);
    assert_eq!(foreign.code, Some(4));
    let foreign_id = request_id(&foreign);
    let seen = agent.call(&format!("permissions status {foreign_id}"));
    assert_eq!(
        seen.code,
        Some(5),
        "another chat's request is not visible: {}",
        seen.json
    );
    assert_eq!(error_code(&seen), "not_found");
    assert_eq!(
        host.pending()
            .iter()
            .find(|request| request["id"] == foreign_id)
            .and_then(|request| request["owning_thread"].as_u64()),
        Some(other_chat)
    );

    // Re-deciding a settled request is a conflict / 5.
    let settled = request_id(&agent.read(target));
    host.approve(&settled, "thread");
    for args in [
        vec![
            "permissions",
            "approve",
            settled.as_str(),
            "--scope",
            "thread",
        ],
        vec!["permissions", "deny", settled.as_str(), "--scope", "thread"],
    ] {
        let (code, json) = owner_error(&host.profile, &args);
        assert_eq!(
            code,
            Some(5),
            "re-deciding a settled request exits 5: {args:?} -> {json}"
        );
        assert_eq!(json["error"]["code"], "conflict");
    }
}

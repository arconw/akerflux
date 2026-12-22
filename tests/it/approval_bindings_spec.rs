//! Independent spec tests for Wave 6.1: exact approval scope and destination.
//!
//! Oracle: `.agents/waves/wave-6/spec.md`, `.agents/waves/wave-6/tester-brief.md`,
//! and the public CLI/API. Isolated profiles live under `.tmp/`; owner calls use
//! `--owner`, chat callers use the host-injected ACP launcher identity, and
//! unbound callers use separately issued terminal grant tokens.
//!
//! Run:
//!   cargo test --test approval_bindings_spec -- --test-threads=1

#![allow(clippy::too_many_lines)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Host, CLI and state helpers
// ---------------------------------------------------------------------------

fn scratch_root() -> PathBuf {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/19-approval-bindings");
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

fn owner_result(profile: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let output = cli_raw(profile, true, args);
    (output.status.code(), parse_json(&output.stdout))
}

fn grant_result(profile: &Path, token: &str, args: &[&str]) -> (Option<i32>, Value) {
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

fn normalize_error(json: &Value) -> Value {
    let mut error = json["error"].clone();
    if let Some(fields) = error.as_object_mut() {
        fields.remove("request_id");
        fields.remove("grant_id");
    }
    error
}

fn error_code(json: &Value) -> &str {
    json["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("missing error code: {json}"))
}

fn request_id_from_json(json: &Value) -> String {
    json["error"]["request_id"]
        .as_str()
        .or_else(|| json["request"]["id"].as_str())
        .unwrap_or_else(|| panic!("missing request id: {json}"))
        .to_owned()
}

fn assert_pending_result(code: Option<i32>, json: &Value, context: &str) -> String {
    assert_eq!(
        code,
        Some(4),
        "{context}: expected pending exit 4, got {json}"
    );
    assert_eq!(
        error_code(json),
        "permission_request_pending",
        "{context}: {json}"
    );
    assert!(
        find_number(json, -32011),
        "{context}: pending error must carry RPC -32011: {json}"
    );
    request_id_from_json(json)
}

fn assert_error_result(
    code: Option<i32>,
    json: &Value,
    exit: i32,
    machine: &str,
    rpc: i64,
    context: &str,
) {
    assert_eq!(
        code,
        Some(exit),
        "{context}: expected exit {exit}, got {json}"
    );
    assert_eq!(error_code(json), machine, "{context}: {json}");
    assert!(
        find_number(json, rpc),
        "{context}: expected RPC {rpc}: {json}"
    );
}

fn make_dir(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).expect("create directory");
    std::fs::canonicalize(path).expect("canonical directory")
}

fn make_file(path: &Path) -> PathBuf {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create file parent");
    }
    std::fs::write(path, b"regular file destination").expect("create regular file");
    let canonical = std::fs::canonicalize(path).expect("canonical regular file");
    assert!(
        canonical.is_file(),
        "expected a regular file at {}",
        canonical.display()
    );
    canonical
}

fn workspace_scope(path: &Path) -> String {
    format!("workspace:{}", path.display())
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

    fn set_policy(&self, actions: &[&str]) {
        let mut args = vec!["terminal", "set"];
        args.extend_from_slice(actions);
        owner_json(&self.profile, &args);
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

    fn threads_list(&self) -> Value {
        owner_json(&self.profile, &["threads", "list"])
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

    fn status(&self, request: &str) -> Value {
        owner_json(&self.profile, &["permissions", "status", request])["request"].clone()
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

fn pending_request(host: &Host, id: &str) -> Value {
    host.pending()
        .into_iter()
        .find(|request| request["id"] == id)
        .unwrap_or_else(|| panic!("request {id} is not pending: {:?}", host.pending()))
}

fn pending_scope(host: &Host, id: &str) -> String {
    pending_request(host, id)["scope"]
        .as_str()
        .expect("pending scope")
        .to_owned()
}

fn thread_view(host: &Host) -> Value {
    let listing = host.threads_list();
    let threads: Vec<Value> = listing["threads"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|thread| {
            json!({
                "id": thread["id"],
                "workspace": thread["workspace"],
                "title": thread["title"],
                "status": thread["status"],
            })
        })
        .collect();
    json!({
        "threads": threads,
        "selection": listing["selection"],
    })
}

fn grant_by_id<'a>(grants: &'a [Value], id: &str) -> &'a Value {
    grants
        .iter()
        .find(|grant| grant["id"] == id)
        .unwrap_or_else(|| panic!("grant {id} missing: {grants:?}"))
}

fn terminal_grant(host: &Host, caller: &str, allow: &str) -> String {
    owner_json(
        &host.profile,
        &["grant", "issue", "--caller", caller, "--allow", allow],
    )["token"]
        .as_str()
        .expect("grant token")
        .to_owned()
}

// ---------------------------------------------------------------------------
// Agent launcher and layout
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

fn assert_pending_call(call: &AgentCall, context: &str) -> String {
    assert_pending_result(call.code, &call.json, context)
}

struct Tree {
    root: PathBuf,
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
    Tree { root, repo, other }
}

// ---------------------------------------------------------------------------
// 6.1a and 6.1d: binding registry, aliases, decisions
// ---------------------------------------------------------------------------

#[test]
fn binding_shapes_share_alias_connector_and_profile_identity() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
        "threads.read",
        "subagents.read",
    ]);
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let implicit = agent.call(&format!("subagents read {target}"));
    let read_id = assert_pending_call(&implicit, "implicit subagents.read alias");
    let pending = host.pending();
    assert_eq!(pending.len(), 1, "one request: {pending:?}");
    let read_request = pending_request(&host, &read_id);
    assert_eq!(read_request["capability"], "threads.read");
    assert_eq!(read_request["target"], target.to_string());
    assert_eq!(read_request["scope"], "thread");
    assert_eq!(read_request["owning_thread"].as_u64(), Some(chat));
    assert_eq!(read_request["requester"], "opencode");
    assert_eq!(read_request["status"], "pending");

    let explicit_alias = agent.call(&format!(
        "permissions request --capability subagents.read --target {target} --scope thread --reason 'explicit alias'"
    ));
    assert_eq!(
        explicit_alias.code,
        Some(0),
        "explicit alias request failed: {}",
        explicit_alias.json
    );
    assert_eq!(explicit_alias.json["request"]["id"], read_id.as_str());
    assert_eq!(explicit_alias.json["request"]["capability"], "threads.read");
    assert_eq!(host.pending().len(), 1, "alias must reuse the pending ID");

    let explicit_canonical = agent.call(&format!(
        "permissions request --capability threads.read --target {target} --scope thread --reason 'explicit canonical'"
    ));
    assert_eq!(
        explicit_canonical.code,
        Some(0),
        "explicit canonical request failed: {}",
        explicit_canonical.json
    );
    assert_eq!(explicit_canonical.json["request"]["id"], read_id.as_str());
    assert_eq!(host.pending().len(), 1, "canonical must reuse the alias ID");

    let connector_implicit = agent.call("call agents.config '{\"agent\":\"opencode\"}'");
    let connector_id = assert_pending_call(&connector_implicit, "implicit agents.config");
    let connector_request = pending_request(&host, &connector_id);
    assert_eq!(connector_request["capability"], "agents.config");
    assert_eq!(connector_request["target"], "opencode");
    assert_eq!(connector_request["scope"], "agent");
    assert_eq!(connector_request["owning_thread"].as_u64(), Some(chat));
    let connector_explicit = agent.call(
        "permissions request --capability agents.config --target opencode --scope agent --reason 'connector explicit'",
    );
    assert_eq!(
        connector_explicit.code,
        Some(0),
        "explicit connector request failed: {}",
        connector_explicit.json
    );
    assert_eq!(
        connector_explicit.json["request"]["id"],
        connector_id.as_str()
    );
    assert_eq!(host.pending().len(), 2, "connector binding deduplicates");

    let profile_implicit = agent.call("terminal set threads.read");
    let profile_id = assert_pending_call(&profile_implicit, "implicit terminal.set");
    let profile_request = pending_request(&host, &profile_id);
    assert_eq!(profile_request["capability"], "terminal.set");
    assert_eq!(profile_request["target"], "profile");
    assert_eq!(profile_request["scope"], "profile");
    assert_eq!(profile_request["owning_thread"].as_u64(), Some(chat));
    let profile_explicit = agent.call(
        "permissions request --capability terminal.set --target profile --scope profile --reason 'profile explicit'",
    );
    assert_eq!(
        profile_explicit.code,
        Some(0),
        "explicit profile request failed: {}",
        profile_explicit.json
    );
    assert_eq!(profile_explicit.json["request"]["id"], profile_id.as_str());
    assert_eq!(host.pending().len(), 3, "profile binding deduplicates");

    // A valid owner-only request still requires the owner to execute it.
    let policy_before = owner_json(&host.profile, &["terminal", "policy"]);
    let approved = host.approve(&profile_id, "profile");
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["capability"], "terminal.set");
    assert_eq!(approved["grant"]["target"], "profile");
    assert_eq!(approved["grant"]["scope"], "profile");
    assert_eq!(approved["grant"]["status"], "active");
    let retry = agent.call("terminal set threads.read");
    assert_eq!(
        retry.code,
        Some(4),
        "approval never transfers owner identity: {}",
        retry.json
    );
    assert_eq!(error_code(&retry.json), "permission_denied");
    assert_eq!(
        owner_json(&host.profile, &["terminal", "policy"]),
        policy_before,
        "the blocked agent retry changed no policy"
    );
    let owner_changed = owner_json(
        &host.profile,
        &["terminal", "set", "permissions.request", "threads.read"],
    );
    assert_ne!(
        owner_changed, policy_before,
        "the owner executes the operation separately"
    );
}

#[test]
fn invalid_bindings_and_decisions_leave_state_unchanged_then_settled_conflicts() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);
    let x = make_dir(&layout.root.join("invalid-x"));
    let x_scope = workspace_scope(&x);

    let valid = agent.call(&format!(
        "permissions request --capability threads.read --target {target} --scope thread --reason 'valid pending'"
    ));
    assert_eq!(valid.code, Some(0), "valid request: {}", valid.json);
    let id = valid.json["request"]["id"]
        .as_str()
        .expect("request id")
        .to_owned();

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let threads_before = thread_view(&host);

    let (code, json) = owner_result(
        &host.profile,
        &["permissions", "approve", &id, "--scope", "profile"],
    );
    assert_error_result(
        code,
        &json,
        2,
        "invalid_argument",
        -32602,
        "invalid scope on pending decision",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "pending decision was not recorded"
    );
    assert_eq!(
        host.grants(),
        grants_before,
        "invalid decision created no grant"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "invalid decision added no audit"
    );
    assert_eq!(thread_view(&host), threads_before);

    let approved = host.approve(&id, "thread");
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["status"], "active");
    let pending_settled = host.pending();
    let grants_settled = host.grants();
    let audit_settled = host.audit();

    let (code, json) = owner_result(
        &host.profile,
        &["permissions", "approve", &id, "--scope", "thread"],
    );
    assert_error_result(
        code,
        &json,
        5,
        "conflict",
        -32003,
        "second decision on settled request",
    );
    assert_eq!(host.pending(), pending_settled);
    assert_eq!(host.grants(), grants_settled);
    assert_eq!(host.audit(), audit_settled);

    let (code, json) = owner_result(
        &host.profile,
        &["permissions", "deny", &id, "--scope", "profile"],
    );
    assert_error_result(
        code,
        &json,
        5,
        "conflict",
        -32003,
        "conflicting different invalid scope on settled request",
    );
    assert_eq!(host.pending(), pending_settled);
    assert_eq!(host.grants(), grants_settled);
    assert_eq!(host.audit(), audit_settled);

    let pending_snapshot = host.pending();
    let grants_snapshot = host.grants();
    let audit_snapshot = host.audit();
    let threads_snapshot = thread_view(&host);
    let bad_cases = vec![
        (
            "terminal.set target must be profile",
            "permissions request --capability terminal.set --target opencode --scope profile --reason 'bad target'"
                .to_owned(),
        ),
        (
            "terminal.set scope must be profile",
            "permissions request --capability terminal.set --target profile --scope agent --reason 'bad scope'"
                .to_owned(),
        ),
        (
            "agents.config scope must be agent",
            "permissions request --capability agents.config --target 1 --scope thread --reason 'bad connector scope'"
                .to_owned(),
        ),
        (
            "workspace.set target must be a thread",
            format!(
                "permissions request --capability workspace.set --target profile --scope {x_scope} --reason 'bad move target'"
            ),
        ),
        (
            "subagents.read malformed thread target",
            "permissions request --capability subagents.read --target not-a-number --scope thread --reason 'bad target'"
                .to_owned(),
        ),
        (
            "threads.read zero thread target",
            "permissions request --capability threads.read --target 0 --scope thread --reason 'bad target'"
                .to_owned(),
        ),
    ];
    for (label, command) in bad_cases {
        let call = agent.call(&command);
        assert_error_result(call.code, &call.json, 2, "invalid_argument", -32602, label);
        assert_eq!(
            host.pending(),
            pending_snapshot,
            "{label}: rejected request must not create a pending record"
        );
        assert_eq!(
            host.grants(),
            grants_snapshot,
            "{label}: rejected request must not create a grant"
        );
        assert_eq!(
            host.audit(),
            audit_snapshot,
            "{label}: rejected request must not add audit"
        );
        assert_eq!(
            thread_view(&host),
            threads_snapshot,
            "{label}: rejected request must not change threads"
        );
    }
}

// ---------------------------------------------------------------------------
// 6.1b: workspace.set exact thread and canonical destination
// ---------------------------------------------------------------------------

#[test]
fn workspace_set_unbound_binds_thread_and_canonical_destination() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let x = make_dir(&layout.root.join("move-x"));
    let y = make_dir(&layout.root.join("move-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let a_dir = make_dir(&layout.other.join("move-a"));
    let b_dir = make_dir(&layout.other.join("move-b"));
    let a = host.create_thread("opencode", &a_dir);
    let b = host.create_thread("opencode", &b_dir);
    let grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "unbound-mover",
            "--allow",
            "threads.list",
        ],
    );
    let token = grant["token"].as_str().expect("grant token").to_owned();
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    let move_to = |thread: u64, destination: &Path| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "workspace.set",
                &format!(
                    "{{\"thread\":{thread},\"workspace\":\"{}\"}}",
                    destination.display()
                ),
            ],
        )
    };

    let view_before = thread_view(&host);
    let (code, json) = move_to(a, &x);
    let id_ax = assert_pending_result(code, &json, "unbound move A to X");
    let request = pending_request(&host, &id_ax);
    assert_eq!(request["capability"], "workspace.set");
    assert_eq!(request["target"], a.to_string());
    assert_eq!(request["scope"], scope_x);
    assert!(request["owning_thread"].is_null());
    assert_eq!(request["requester"], format!("terminal:{grant_id}"));
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending move changed no chat"
    );
    let audit = host.audit();
    assert_eq!(audit.len(), 1, "one requested audit event: {audit:?}");
    assert_eq!(audit[0]["event"], "requested");
    assert_eq!(audit[0]["request_id"], id_ax.as_str());
    assert_eq!(audit[0]["target"], a.to_string());
    assert_eq!(audit[0]["scope"], scope_x);

    let (code, json) = move_to(b, &x);
    let id_bx = assert_pending_result(code, &json, "unbound move B to X");
    assert_ne!(id_bx, id_ax, "different thread needs a different binding");
    let request = pending_request(&host, &id_bx);
    assert_eq!(request["target"], b.to_string());
    assert_eq!(request["scope"], scope_x);
    assert_eq!(host.pending().len(), 2);
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending B move changed no chat"
    );

    let (code, json) = move_to(a, &y);
    let id_ay = assert_pending_result(code, &json, "unbound move A to Y");
    assert_ne!(
        id_ay, id_ax,
        "different destination needs a different binding"
    );
    let request = pending_request(&host, &id_ay);
    assert_eq!(request["target"], a.to_string());
    assert_eq!(request["scope"], scope_y);
    assert_eq!(host.pending().len(), 3);
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending A->Y changed no chat"
    );

    let approved = host.approve(&id_ax, &scope_x);
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["capability"], "workspace.set");
    assert_eq!(approved["grant"]["target"], a.to_string());
    assert_eq!(approved["grant"]["scope"], scope_x);
    assert_eq!(approved["grant"]["status"], "active");

    let (code, json) = move_to(a, &x);
    assert_eq!(code, Some(0), "approved A->X retry: {json}");
    assert_eq!(
        PathBuf::from(host.thread(a)["workspace"].as_str().expect("workspace")),
        x
    );

    let (code, json) = move_to(b, &x);
    let repeated_bx = assert_pending_result(code, &json, "B->X stays unreferenced by A grant");
    assert_eq!(repeated_bx, id_bx, "existing B binding is reused");
    assert_eq!(
        PathBuf::from(host.thread(b)["workspace"].as_str().expect("workspace")),
        b_dir
    );

    let (code, json) = move_to(a, &y);
    let repeated_ay = assert_pending_result(code, &json, "A->Y stays unreferenced by A/X grant");
    assert_eq!(repeated_ay, id_ay, "existing A/Y binding is reused");
    assert_eq!(
        PathBuf::from(host.thread(a)["workspace"].as_str().expect("workspace")),
        x,
        "A stays at X after the uncovered A->Y attempt"
    );
    let grants = host.grants();
    let active: Vec<&Value> = grants
        .iter()
        .filter(|grant| grant["status"] == "active")
        .collect();
    assert_eq!(active.len(), 1, "one exact grant was created");
    assert_eq!(active[0]["target"], a.to_string());
    assert_eq!(active[0]["scope"], scope_x);
}

#[test]
fn workspace_set_chat_bound_alias_retarget_and_privacy() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "mover", &layout.repo);
    let x = make_dir(&layout.root.join("chat-move-x"));
    let y = make_dir(&layout.root.join("chat-move-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let alias = layout.root.join("chat-move-alias");
    std::os::unix::fs::symlink(&x, &alias).expect("create alias to X");
    let a_dir = make_dir(&layout.other.join("chat-move-a"));
    let b_dir = make_dir(&layout.other.join("chat-move-b"));
    let c_dir = make_dir(&layout.other.join("chat-move-c"));
    let hidden_dir = make_dir(&layout.other.join("chat-move-hidden"));
    let a = host.create_thread("opencode", &a_dir);
    let b = host.create_thread("opencode", &b_dir);
    let c = host.create_thread("opencode", &c_dir);
    let hidden = host.create_thread("opencode", &hidden_dir);
    let missing = 9_999_999_u64;
    let move_to = |thread: u64, destination: &Path| {
        agent.call(&format!(
            "call workspace.set '{{\"thread\":{thread},\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    let view_before = thread_view(&host);
    let first = move_to(a, &x);
    let id_ax = assert_pending_call(&first, "chat-bound move A to X");
    let request = pending_request(&host, &id_ax);
    assert_eq!(request["capability"], "workspace.set");
    assert_eq!(request["target"], a.to_string());
    assert_eq!(request["scope"], scope_x);
    assert_eq!(request["owning_thread"].as_u64(), Some(caller_chat));
    assert_eq!(request["requester"], "opencode");
    assert_eq!(thread_view(&host), view_before);

    let second = move_to(b, &x);
    let id_bx = assert_pending_call(&second, "chat-bound move B to X");
    assert_ne!(id_bx, id_ax);
    assert_eq!(pending_request(&host, &id_bx)["target"], b.to_string());
    assert_eq!(pending_request(&host, &id_bx)["scope"], scope_x);
    assert_eq!(thread_view(&host), view_before);

    let third = move_to(a, &y);
    let id_ay = assert_pending_call(&third, "chat-bound move A to Y");
    assert_ne!(id_ay, id_ax);
    assert_eq!(pending_request(&host, &id_ay)["target"], a.to_string());
    assert_eq!(pending_request(&host, &id_ay)["scope"], scope_y);
    assert_eq!(thread_view(&host), view_before);

    let approved = host.approve(&id_ax, &scope_x);
    assert_eq!(approved["grant"]["target"], a.to_string());
    assert_eq!(approved["grant"]["scope"], scope_x);
    let moved = move_to(a, &x);
    assert_eq!(
        moved.code,
        Some(0),
        "approved chat move A->X: {}",
        moved.json
    );
    assert_eq!(
        PathBuf::from(host.thread(a)["workspace"].as_str().expect("workspace")),
        x
    );
    let unchanged_b = move_to(b, &x);
    assert_eq!(
        assert_pending_call(&unchanged_b, "B->X still pending"),
        id_bx
    );
    assert_eq!(
        PathBuf::from(host.thread(b)["workspace"].as_str().expect("workspace")),
        b_dir
    );
    let unchanged_ay = move_to(a, &y);
    assert_eq!(
        assert_pending_call(&unchanged_ay, "A->Y still pending"),
        id_ay
    );
    assert_eq!(
        PathBuf::from(host.thread(a)["workspace"].as_str().expect("workspace")),
        x
    );

    // Alias resolves to X, is approved once, then retargets to Y.
    let alias_call = move_to(c, &alias);
    let id_cx = assert_pending_call(&alias_call, "alias move C to X");
    let request = pending_request(&host, &id_cx);
    assert_eq!(request["target"], c.to_string());
    assert_eq!(request["scope"], scope_x, "alias canonical scope is X");
    host.approve(&id_cx, &scope_x);
    std::fs::remove_file(&alias).expect("remove alias to X");
    std::os::unix::fs::symlink(&y, &alias).expect("retarget alias to Y");
    let view_before_retarget = thread_view(&host);
    let retargeted = move_to(c, &alias);
    let id_cy = assert_pending_call(&retargeted, "retargeted alias move C to Y");
    assert_ne!(id_cy, id_cx, "retargeted alias needs a fresh binding");
    let request = pending_request(&host, &id_cy);
    assert_eq!(request["target"], c.to_string());
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        view_before_retarget,
        "retargeted alias attempt changed no chat"
    );
    assert_eq!(
        PathBuf::from(host.thread(c)["workspace"].as_str().expect("workspace")),
        c_dir
    );
    let direct_x = move_to(c, &x);
    assert_eq!(
        direct_x.code,
        Some(0),
        "the X binding still authorizes canonical X only: {}",
        direct_x.json
    );
    assert_eq!(
        PathBuf::from(host.thread(c)["workspace"].as_str().expect("workspace")),
        x
    );

    // Hidden existing thread and missing numeric target look identical before
    // authorization and neither mutates anything.
    let view_before_privacy = thread_view(&host);
    let hidden_call = move_to(hidden, &y);
    let hidden_id = assert_pending_call(&hidden_call, "hidden thread move pends");
    let missing_call = move_to(missing, &y);
    let missing_id = assert_pending_call(&missing_call, "missing thread move pends");
    assert_eq!(
        normalize_error(&hidden_call.json),
        normalize_error(&missing_call.json),
        "hidden and missing numeric targets are indistinguishable"
    );
    assert_eq!(thread_view(&host), view_before_privacy);
    assert_eq!(
        pending_request(&host, &hidden_id)["target"],
        hidden.to_string()
    );
    assert_eq!(pending_request(&host, &hidden_id)["scope"], scope_y);
    assert_eq!(
        pending_request(&host, &missing_id)["target"],
        missing.to_string()
    );
    assert_eq!(pending_request(&host, &missing_id)["scope"], scope_y);

    let hidden_scope = pending_scope(&host, &hidden_id);
    assert_eq!(hidden_scope, scope_y);
    host.deny(&hidden_id, &scope_y);
    let last_event = host.audit().last().cloned().expect("denial audit event");
    assert_eq!(last_event["event"], "denied");
    assert_eq!(last_event["request_id"], hidden_id.as_str());
    let denied = move_to(hidden, &y);
    assert_eq!(denied.code, Some(4), "denied move: {}", denied.json);
    assert_eq!(error_code(&denied.json), "permission_request_denied");
    assert!(find_number(&denied.json, -32012));
    assert_eq!(
        thread_view(&host),
        view_before_privacy,
        "denied attempt changed no chat"
    );
    assert_eq!(
        PathBuf::from(
            host.thread(hidden)["workspace"]
                .as_str()
                .expect("workspace")
        ),
        hidden_dir
    );
}

// ---------------------------------------------------------------------------
// 6.1c: independent create destinations and creation exceptions
// ---------------------------------------------------------------------------

#[test]
fn independent_create_unbound_requires_exact_destination() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let x = make_dir(&layout.root.join("create-unbound-x"));
    let y = make_dir(&layout.root.join("create-unbound-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "unbound-creator",
            "--allow",
            "threads.create",
        ],
    );
    let token = grant["token"].as_str().expect("grant token").to_owned();
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    let create_at = |destination: &Path| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "threads.create",
                &format!(
                    "{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}",
                    destination.display()
                ),
            ],
        )
    };

    let view_before = thread_view(&host);
    let (code, json) = create_at(&x);
    let id_x = assert_pending_result(code, &json, "unbound create at X");
    let request = pending_request(&host, &id_x);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], "profile");
    assert_eq!(request["scope"], scope_x);
    assert!(request["owning_thread"].is_null());
    assert_eq!(request["requester"], format!("terminal:{grant_id}"));
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending create changed chat list"
    );
    let audit = host.audit();
    assert_eq!(audit.len(), 1, "one requested event: {audit:?}");
    assert_eq!(audit[0]["event"], "requested");
    assert_eq!(audit[0]["target"], "profile");
    assert_eq!(audit[0]["scope"], scope_x);

    let explicit = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "threads.create",
            "--target",
            "profile",
            "--scope",
            &scope_x,
            "--reason",
            "explicit same destination",
        ],
    );
    assert_eq!(
        explicit.0,
        Some(0),
        "explicit destination request failed: {}",
        explicit.1
    );
    assert_eq!(explicit.1["request"]["id"], id_x.as_str());
    assert_eq!(host.pending().len(), 1, "explicit request deduplicated");
    let (code, json) = create_at(&x);
    assert_eq!(
        assert_pending_result(code, &json, "implicit retry at X"),
        id_x
    );
    assert_eq!(host.pending().len(), 1, "implicit request deduplicated");
    assert_eq!(thread_view(&host), view_before);

    let approved = host.approve(&id_x, &scope_x);
    assert_eq!(approved["grant"]["capability"], "threads.create");
    assert_eq!(approved["grant"]["target"], "profile");
    assert_eq!(approved["grant"]["scope"], scope_x);
    let (code, json) = create_at(&x);
    assert_eq!(code, Some(0), "approved create at X failed: {json}");
    let created_id = json["thread"]["id"].as_u64().expect("created thread id");
    assert_eq!(
        PathBuf::from(json["thread"]["workspace"].as_str().expect("workspace")),
        x
    );
    let after_x = thread_view(&host);
    assert_eq!(
        after_x["selection"].as_u64(),
        Some(created_id),
        "approved create selects the new chat: {after_x}"
    );
    assert_eq!(
        after_x["threads"].as_array().map(Vec::len),
        view_before["threads"].as_array().map(|rows| rows.len() + 1)
    );
    assert!(host.pending().is_empty(), "approved binding is settled");

    let (code, json) = create_at(&y);
    let id_y = assert_pending_result(code, &json, "unapproved create at Y");
    assert_ne!(id_y, id_x, "destination Y needs a separate request");
    let request = pending_request(&host, &id_y);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], "profile");
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        after_x,
        "pending Y create changed no chat"
    );
}

#[test]
fn independent_create_chat_bound_and_creation_exceptions_preserved() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "subagents.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let _child_agent = Agent::install(&host, "codex", "child-install", "cancel");
    let (agent, caller_chat) = Agent::start(&host, "opencode", "creator", &layout.repo);

    // Owner creation remains direct and creates no approval state.
    let owner_dest = make_dir(&layout.root.join("owner-create"));
    let pending_before_owner = host.pending();
    let audit_before_owner = host.audit();
    let owner_created = owner_json(
        &host.profile,
        &[
            "threads",
            "create",
            "opencode",
            owner_dest.to_str().expect("owner destination"),
        ],
    );
    assert!(owner_created["thread"]["id"].as_u64().is_some());
    assert_eq!(host.pending(), pending_before_owner);
    assert_eq!(host.audit(), audit_before_owner);

    // The existing in-scope subagents.create exception remains automatic.
    let pending_before_sub = host.pending();
    let audit_before_sub = host.audit();
    let subordinate = agent.call("subagents create codex 'Child'");
    assert_eq!(
        subordinate.code,
        Some(0),
        "in-scope subordinate create failed: {}",
        subordinate.json
    );
    assert!(subordinate.json["thread"]["id"].as_u64().is_some());
    assert_eq!(host.pending(), pending_before_sub);
    assert_eq!(host.audit(), audit_before_sub);

    let x = make_dir(&layout.root.join("create-chat-bound-x"));
    let y = make_dir(&layout.root.join("create-chat-bound-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let create_at = |destination: &Path| {
        agent.call(&format!(
            "call threads.create '{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    let view_before = thread_view(&host);
    let first = create_at(&x);
    let id_x = assert_pending_call(&first, "chat-bound create at X");
    let request = pending_request(&host, &id_x);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], caller_chat.to_string());
    assert_eq!(request["scope"], scope_x);
    assert_eq!(request["owning_thread"].as_u64(), Some(caller_chat));
    assert_eq!(request["requester"], "opencode");
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending create changed chat list"
    );

    let explicit = agent.call(&format!(
        "permissions request --capability threads.create --target {caller_chat} --scope {scope_x} --reason 'same destination'"
    ));
    assert_eq!(
        explicit.code,
        Some(0),
        "explicit create request: {}",
        explicit.json
    );
    assert_eq!(explicit.json["request"]["id"], id_x.as_str());
    assert_eq!(host.pending().len(), 1, "explicit binding deduplicated");
    let repeat = create_at(&x);
    assert_eq!(assert_pending_call(&repeat, "implicit repeat at X"), id_x);
    assert_eq!(host.pending().len(), 1, "implicit binding deduplicated");
    assert_eq!(thread_view(&host), view_before);

    host.approve(&id_x, &scope_x);
    let created = create_at(&x);
    assert_eq!(
        created.code,
        Some(0),
        "approved chat create at X: {}",
        created.json
    );
    let created_id = created.json["thread"]["id"]
        .as_u64()
        .expect("created chat id");
    assert_eq!(
        PathBuf::from(
            created.json["thread"]["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x
    );
    let after_x = thread_view(&host);
    assert_eq!(after_x["selection"].as_u64(), Some(created_id));
    assert_eq!(
        after_x["threads"].as_array().map(Vec::len),
        view_before["threads"].as_array().map(|rows| rows.len() + 1)
    );
    assert!(host.pending().is_empty());

    let other = create_at(&y);
    let id_y = assert_pending_call(&other, "chat-bound create at Y");
    assert_ne!(id_y, id_x, "Y needs its own binding");
    let request = pending_request(&host, &id_y);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], caller_chat.to_string());
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        after_x,
        "pending Y create changed no chat"
    );
}

// ---------------------------------------------------------------------------
// 6.1e: legacy readability and under-bound safety
// ---------------------------------------------------------------------------

#[test]
fn legacy_records_stay_readable_and_exact_binding_executes() {
    let dir = scratch();
    let layout = tree(dir.path());
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (_agent, chat) = Agent::start(&host, "opencode", "legacy-reader", &layout.repo);
    let foreign = host.create_thread("opencode", &layout.other);
    let gone = make_dir(&layout.root.join("legacy-gone"));
    let gone_scope = workspace_scope(&gone);
    std::fs::remove_dir(&gone).expect("remove historical destination");
    assert!(!gone.exists());

    let requests = json!([
        {
            "id": "approval-legacy-exact",
            "owning_thread": chat,
            "requester": "opencode",
            "capability": "threads.read",
            "target": foreign.to_string(),
            "scope": "thread",
            "reason": "legacy exact read",
            "status": "approved",
            "created_at": 1_700_000_000_u64,
            "decided_at": 1_700_000_001_u64,
            "grant_id": "approval-grant-legacy-exact",
            "grant_status": "active"
        },
        {
            "id": "approval-legacy-gone",
            "owning_thread": chat,
            "requester": "opencode",
            "capability": "workspace.set",
            "target": foreign.to_string(),
            "scope": gone_scope,
            "reason": "legacy deleted destination",
            "status": "denied",
            "created_at": 1_700_000_002_u64,
            "decided_at": 1_700_000_003_u64,
            "grant_id": null,
            "grant_status": null
        },
        {
            "id": "approval-legacy-broad",
            "owning_thread": chat,
            "requester": "opencode",
            "capability": "agents.config",
            "target": "opencode",
            "scope": "profile",
            "reason": "legacy former broad shape",
            "status": "approved",
            "created_at": 1_700_000_004_u64,
            "decided_at": 1_700_000_005_u64,
            "grant_id": "approval-grant-legacy-broad",
            "grant_status": "active"
        }
    ]);
    let grants = json!([
        {
            "id": "approval-grant-legacy-exact",
            "request_id": "approval-legacy-exact",
            "requester": "opencode",
            "capability": "threads.read",
            "target": foreign.to_string(),
            "scope": "thread",
            "status": "active",
            "issued_at": 1_700_000_001_u64,
            "ended_at": null
        },
        {
            "id": "approval-grant-legacy-broad",
            "request_id": "approval-legacy-broad",
            "requester": "opencode",
            "capability": "agents.config",
            "target": "opencode",
            "scope": "profile",
            "status": "active",
            "issued_at": 1_700_000_005_u64,
            "ended_at": null
        }
    ]);
    let events = json!([
        {
            "event": "requested",
            "timestamp": 1_700_000_000_u64,
            "actor": "agent:opencode",
            "request_id": "approval-legacy-exact",
            "requester": "opencode",
            "capability": "threads.read",
            "target": foreign.to_string(),
            "scope": "thread",
            "grant_id": null
        },
        {
            "event": "approved",
            "timestamp": 1_700_000_001_u64,
            "actor": "user:owner",
            "request_id": "approval-legacy-exact",
            "requester": "opencode",
            "capability": "threads.read",
            "target": foreign.to_string(),
            "scope": "thread",
            "grant_id": "approval-grant-legacy-exact"
        },
        {
            "event": "requested",
            "timestamp": 1_700_000_002_u64,
            "actor": "agent:opencode",
            "request_id": "approval-legacy-gone",
            "requester": "opencode",
            "capability": "workspace.set",
            "target": foreign.to_string(),
            "scope": gone_scope,
            "grant_id": null
        },
        {
            "event": "denied",
            "timestamp": 1_700_000_003_u64,
            "actor": "user:owner",
            "request_id": "approval-legacy-gone",
            "requester": "opencode",
            "capability": "workspace.set",
            "target": foreign.to_string(),
            "scope": gone_scope,
            "grant_id": null
        },
        {
            "event": "requested",
            "timestamp": 1_700_000_004_u64,
            "actor": "agent:opencode",
            "request_id": "approval-legacy-broad",
            "requester": "opencode",
            "capability": "agents.config",
            "target": "opencode",
            "scope": "profile",
            "grant_id": null
        },
        {
            "event": "approved",
            "timestamp": 1_700_000_005_u64,
            "actor": "user:owner",
            "request_id": "approval-legacy-broad",
            "requester": "opencode",
            "capability": "agents.config",
            "target": "opencode",
            "scope": "profile",
            "grant_id": "approval-grant-legacy-broad"
        }
    ]);
    host.stop();
    std::fs::write(
        host.profile.join("approvals.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "requests": requests,
            "grants": grants,
            "events": events,
            "session_bindings": {}
        }))
        .expect("serialize legacy approvals"),
    )
    .expect("write legacy approvals");
    host.spawn();
    host.wait_ready();

    assert!(
        host.pending().is_empty(),
        "legacy store has no pending records: {:?}",
        host.pending()
    );
    let exact = host.status("approval-legacy-exact");
    assert_eq!(exact["status"], "approved");
    assert_eq!(exact["capability"], "threads.read");
    assert_eq!(exact["target"], foreign.to_string());
    assert_eq!(exact["scope"], "thread");
    assert_eq!(exact["owning_thread"].as_u64(), Some(chat));
    let gone_record = host.status("approval-legacy-gone");
    assert_eq!(gone_record["status"], "denied");
    assert_eq!(gone_record["scope"], gone_scope);
    assert_eq!(gone_record["capability"], "workspace.set");
    let broad = host.status("approval-legacy-broad");
    assert_eq!(broad["status"], "approved");
    assert_eq!(broad["capability"], "agents.config");
    assert_eq!(broad["target"], "opencode");
    assert_eq!(broad["scope"], "profile");
    let stored_grants = host.grants();
    assert_eq!(
        grant_by_id(&stored_grants, "approval-grant-legacy-exact")["status"],
        "active"
    );
    assert_eq!(
        grant_by_id(&stored_grants, "approval-grant-legacy-broad")["status"],
        "active"
    );
    assert_eq!(
        Value::Array(host.audit()),
        events,
        "legacy audit events must survive reload unchanged"
    );

    let agent = Agent::install(&host, "opencode", "legacy-reader-reloaded", "cancel");
    host.send(chat, "cancel the owning chat turn");
    agent.wait_ready();

    let read = agent.read(foreign);
    assert_eq!(
        read.code,
        Some(0),
        "the exact legacy grant still executes after reload: {}",
        read.json
    );
    assert_eq!(read.json["thread"]["id"].as_u64(), Some(foreign));

    // The former broad record does not satisfy the current exact shape for
    // agents.config, so the route pends for the connector/agent binding.
    let broader_attempt = agent.call("call agents.config '{\"agent\":\"opencode\"}'");
    let new_id = assert_pending_call(&broader_attempt, "agents.config exact binding pends");
    assert_ne!(new_id, "approval-legacy-broad");
    let request = pending_request(&host, &new_id);
    assert_eq!(request["capability"], "agents.config");
    assert_eq!(request["target"], "opencode");
    assert_eq!(request["scope"], "agent");
}

#[test]
fn under_bound_legacy_grant_does_not_authorize_moves() {
    let dir = scratch();
    let layout = tree(dir.path());
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let x = make_dir(&layout.root.join("legacy-move-x"));
    let scope_x = workspace_scope(&x);
    let a = host.create_thread("opencode", &make_dir(&layout.other.join("legacy-move-a")));
    let b = host.create_thread("opencode", &make_dir(&layout.other.join("legacy-move-b")));
    let grant = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "legacy-mover",
            "--allow",
            "threads.list",
        ],
    );
    let token = grant["token"].as_str().expect("grant token").to_owned();
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    let requester = format!("terminal:{grant_id}");
    let requests = json!([{
        "id": "approval-legacy-underbound",
        "owning_thread": null,
        "requester": requester,
        "capability": "workspace.set",
        "target": "profile",
        "scope": scope_x,
        "reason": "legacy under-bound move",
        "status": "approved",
        "created_at": 1_700_000_100_u64,
        "decided_at": 1_700_000_101_u64,
        "grant_id": "approval-grant-legacy-underbound",
        "grant_status": "active"
    }]);
    let grants = json!([{
        "id": "approval-grant-legacy-underbound",
        "request_id": "approval-legacy-underbound",
        "requester": requester,
        "capability": "workspace.set",
        "target": "profile",
        "scope": scope_x,
        "status": "active",
        "issued_at": 1_700_000_101_u64,
        "ended_at": null
    }]);
    let events = json!([
        {
            "event": "requested",
            "timestamp": 1_700_000_100_u64,
            "actor": format!("agent:{requester}"),
            "request_id": "approval-legacy-underbound",
            "requester": requester,
            "capability": "workspace.set",
            "target": "profile",
            "scope": scope_x,
            "grant_id": null
        },
        {
            "event": "approved",
            "timestamp": 1_700_000_101_u64,
            "actor": "user:owner",
            "request_id": "approval-legacy-underbound",
            "requester": requester,
            "capability": "workspace.set",
            "target": "profile",
            "scope": scope_x,
            "grant_id": "approval-grant-legacy-underbound"
        }
    ]);
    host.stop();
    std::fs::write(
        host.profile.join("approvals.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "requests": requests,
            "grants": grants,
            "events": events,
            "session_bindings": {}
        }))
        .expect("serialize under-bound approvals"),
    )
    .expect("write under-bound approvals");
    host.spawn();
    host.wait_ready();

    assert_eq!(
        host.status("approval-legacy-underbound")["status"],
        "approved"
    );
    let move_to = |thread: u64| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "workspace.set",
                &format!("{{\"thread\":{thread},\"workspace\":\"{}\"}}", x.display()),
            ],
        )
    };
    let view_before = thread_view(&host);
    let (code, json) = move_to(a);
    let id_a = assert_pending_result(code, &json, "under-bound grant must not move A");
    let request = pending_request(&host, &id_a);
    assert_eq!(request["capability"], "workspace.set");
    assert_eq!(request["target"], a.to_string());
    assert_eq!(request["scope"], scope_x);
    assert_eq!(thread_view(&host), view_before, "A must not move");

    let (code, json) = move_to(b);
    let id_b = assert_pending_result(code, &json, "under-bound grant must not move B");
    assert_ne!(id_b, id_a);
    let request = pending_request(&host, &id_b);
    assert_eq!(request["target"], b.to_string());
    assert_eq!(request["scope"], scope_x);
    assert_eq!(
        thread_view(&host),
        view_before,
        "under-bound grant moved neither live target"
    );
    assert_eq!(host.pending().len(), 2);
}

#[test]
fn under_bound_pending_decision_is_rejected_without_grant() {
    let dir = scratch();
    let layout = tree(dir.path());
    let mut host = Host::start(dir);
    let p = make_dir(&layout.root.join("legacy-pending-destination"));
    let scope_p = workspace_scope(&p);
    let requests = json!([{
        "id": "approval-legacy-pending",
        "owning_thread": null,
        "requester": "terminal:legacy-grant",
        "capability": "workspace.set",
        "target": "profile",
        "scope": scope_p,
        "reason": "legacy pending under-bound move",
        "status": "pending",
        "created_at": 1_700_000_200_u64,
        "decided_at": null,
        "grant_id": null,
        "grant_status": null
    }]);
    let events = json!([{
        "event": "requested",
        "timestamp": 1_700_000_200_u64,
        "actor": "agent:terminal:legacy-grant",
        "request_id": "approval-legacy-pending",
        "requester": "terminal:legacy-grant",
        "capability": "workspace.set",
        "target": "profile",
        "scope": scope_p,
        "grant_id": null
    }]);
    host.stop();
    std::fs::write(
        host.profile.join("approvals.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "requests": requests,
            "grants": [],
            "events": events,
            "session_bindings": {}
        }))
        .expect("serialize pending under-bound approvals"),
    )
    .expect("write pending under-bound approvals");
    host.spawn();
    host.wait_ready();

    let pending_before = host.pending();
    assert_eq!(pending_before.len(), 1, "{pending_before:?}");
    assert_eq!(pending_before[0]["id"], "approval-legacy-pending");
    let grants_before = host.grants();
    let audit_before = host.audit();

    for action in ["approve", "deny"] {
        let (code, json) = owner_result(
            &host.profile,
            &[
                "permissions",
                action,
                "approval-legacy-pending",
                "--scope",
                &scope_p,
            ],
        );
        assert_error_result(
            code,
            &json,
            2,
            "invalid_argument",
            -32602,
            &format!("under-bound pending {action}"),
        );
        assert_eq!(
            host.pending(),
            pending_before,
            "invalid {action} changed pending state"
        );
        assert_eq!(
            host.grants(),
            grants_before,
            "invalid {action} created a grant"
        );
        assert_eq!(
            host.audit(),
            audit_before,
            "invalid {action} added no audit event"
        );
        let status = host.status("approval-legacy-pending");
        assert_eq!(status["status"], "pending");
        assert!(status["decided_at"].is_null());
        assert!(status["grant_id"].is_null());
        assert!(status["grant_status"].is_null());
        assert_eq!(status["target"], "profile");
        assert_eq!(status["scope"], scope_p);
    }
}

// ---------------------------------------------------------------------------
// Regular-file destinations and stale pending decisions
// ---------------------------------------------------------------------------

#[test]
fn workspace_set_regular_file_destination_is_rejected() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let target = host.create_thread(
        "opencode",
        &make_dir(&layout.other.join("regular-file-move-target")),
    );
    let file = make_file(&layout.root.join("workspace-set-regular-file"));
    let scope = workspace_scope(&file);
    let token = terminal_grant(&host, "regular-file-mover", "threads.list");

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let threads_before = thread_view(&host);

    let (code, json) = grant_result(
        &host.profile,
        &token,
        &[
            "call",
            "workspace.set",
            &format!(
                "{{\"thread\":{target},\"workspace\":\"{}\"}}",
                file.display()
            ),
        ],
    );
    assert_error_result(
        code,
        &json,
        2,
        "invalid_argument",
        -32602,
        "workspace.set operation regular-file destination",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "rejected regular-file operation created a pending record"
    );
    assert_eq!(
        host.grants(),
        grants_before,
        "rejected regular-file operation created a grant"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "rejected regular-file operation added audit"
    );
    assert_eq!(
        thread_view(&host),
        threads_before,
        "rejected regular-file operation changed chats"
    );

    let (code, json) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "workspace.set",
            "--target",
            &target.to_string(),
            "--scope",
            &scope,
            "--reason",
            "regular file move request",
        ],
    );
    assert_error_result(
        code,
        &json,
        2,
        "invalid_argument",
        -32602,
        "workspace.set explicit regular-file destination",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "rejected regular-file explicit request created a pending record"
    );
    assert_eq!(
        host.grants(),
        grants_before,
        "rejected regular-file explicit request created a grant"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "rejected regular-file explicit request added audit"
    );
    assert_eq!(
        thread_view(&host),
        threads_before,
        "rejected regular-file explicit request changed chats"
    );
}

#[test]
fn threads_create_regular_file_destination_is_rejected() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let file = make_file(&layout.root.join("threads-create-regular-file"));
    let scope = workspace_scope(&file);
    let token = terminal_grant(&host, "regular-file-creator", "threads.create");

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let threads_before = thread_view(&host);

    let (code, json) = grant_result(
        &host.profile,
        &token,
        &[
            "call",
            "threads.create",
            &format!(
                "{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}",
                file.display()
            ),
        ],
    );
    assert_error_result(
        code,
        &json,
        2,
        "invalid_argument",
        -32602,
        "threads.create operation regular-file destination",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "rejected regular-file operation created a pending record"
    );
    assert_eq!(
        host.grants(),
        grants_before,
        "rejected regular-file operation created a grant"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "rejected regular-file operation added audit"
    );
    assert_eq!(
        thread_view(&host),
        threads_before,
        "rejected regular-file operation changed chats"
    );

    let (code, json) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "threads.create",
            "--target",
            "profile",
            "--scope",
            &scope,
            "--reason",
            "regular file create request",
        ],
    );
    assert_error_result(
        code,
        &json,
        2,
        "invalid_argument",
        -32602,
        "threads.create explicit regular-file destination",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "rejected regular-file explicit request created a pending record"
    );
    assert_eq!(
        host.grants(),
        grants_before,
        "rejected regular-file explicit request created a grant"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "rejected regular-file explicit request added audit"
    );
    assert_eq!(
        thread_view(&host),
        threads_before,
        "rejected regular-file explicit request changed chats"
    );
}

#[test]
fn workspace_set_stale_pending_decisions_require_current_directory() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let target = host.create_thread(
        "opencode",
        &make_dir(&layout.other.join("stale-move-target")),
    );
    let approve_dir = make_dir(&layout.root.join("stale-move-approve"));
    let deny_dir = make_dir(&layout.root.join("stale-move-deny"));
    let approve_scope = workspace_scope(&approve_dir);
    let deny_scope = workspace_scope(&deny_dir);
    let token = terminal_grant(&host, "stale-mover", "threads.list");

    let request = |scope: &str, reason: &str| -> String {
        let (code, json) = grant_result(
            &host.profile,
            &token,
            &[
                "permissions",
                "request",
                "--capability",
                "workspace.set",
                "--target",
                &target.to_string(),
                "--scope",
                scope,
                "--reason",
                reason,
            ],
        );
        assert_eq!(code, Some(0), "valid stale move request failed: {json}");
        json["request"]["id"]
            .as_str()
            .expect("stale move request id")
            .to_owned()
    };
    let approve_id = request(&approve_scope, "stale move approval case");
    let deny_id = request(&deny_scope, "stale move denial case");
    assert_ne!(
        approve_id, deny_id,
        "approval and denial cases need separate pending requests"
    );

    let pending_before = host.pending();
    assert_eq!(pending_before.len(), 2, "{pending_before:?}");
    let grants_before = host.grants();
    let audit_before = host.audit();
    let threads_before = thread_view(&host);

    std::fs::remove_dir(&approve_dir).expect("remove approve directory");
    std::fs::remove_dir(&deny_dir).expect("remove deny directory");
    assert!(!approve_dir.exists() && !deny_dir.exists());

    for stage in ["missing", "regular-file"] {
        if stage == "regular-file" {
            std::fs::write(&approve_dir, b"regular file").expect("replace approve with file");
            std::fs::write(&deny_dir, b"regular file").expect("replace deny with file");
        }
        let approve_result = owner_result(
            &host.profile,
            &[
                "permissions",
                "approve",
                &approve_id,
                "--scope",
                &approve_scope,
            ],
        );
        let deny_result = owner_result(
            &host.profile,
            &["permissions", "deny", &deny_id, "--scope", &deny_scope],
        );
        let mut failures = Vec::new();
        for (label, result) in [("approval", &approve_result), ("denial", &deny_result)] {
            let rejected = result.0 == Some(2)
                && result.1["error"]["code"].as_str() == Some("invalid_argument")
                && find_number(&result.1, -32602);
            if !rejected {
                failures.push(format!("{label}: exit {:?} {}", result.0, result.1));
            }
        }
        assert!(
            failures.is_empty(),
            "workspace.set {stage} stale decisions must fail invalid_argument: {}",
            failures.join("; ")
        );
        assert_eq!(
            host.pending(),
            pending_before,
            "workspace.set {stage} stale decisions changed pending state"
        );
        assert_eq!(
            host.grants(),
            grants_before,
            "workspace.set {stage} stale decisions created a grant"
        );
        assert_eq!(
            host.audit(),
            audit_before,
            "workspace.set {stage} stale decisions added audit"
        );
        assert_eq!(
            thread_view(&host),
            threads_before,
            "workspace.set {stage} stale decisions changed chats"
        );
        for (id, scope) in [(&approve_id, &approve_scope), (&deny_id, &deny_scope)] {
            let status = host.status(id);
            assert_eq!(status["status"], "pending", "{stage}: {status}");
            assert!(status["decided_at"].is_null(), "{stage}: {status}");
            assert!(status["grant_id"].is_null(), "{stage}: {status}");
            assert!(status["grant_status"].is_null(), "{stage}: {status}");
            assert_eq!(status["scope"], scope.as_str(), "{stage}: {status}");
        }
    }

    std::fs::remove_file(&approve_dir).expect("remove stale approve file");
    assert_eq!(make_dir(&approve_dir), approve_dir);
    let approved = host.approve(&approve_id, &approve_scope);
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["status"], "active");
    let pending_settled = host.pending();
    let grants_settled = host.grants();
    let audit_settled = host.audit();
    let threads_settled = thread_view(&host);

    std::fs::remove_dir(&approve_dir).expect("remove restored approve directory");
    let (code, json) = owner_result(
        &host.profile,
        &[
            "permissions",
            "approve",
            &approve_id,
            "--scope",
            &approve_scope,
        ],
    );
    assert_error_result(
        code,
        &json,
        5,
        "conflict",
        -32003,
        "workspace.set settled decision after directory disappears again",
    );
    assert_eq!(host.pending(), pending_settled);
    assert_eq!(host.grants(), grants_settled);
    assert_eq!(host.audit(), audit_settled);
    assert_eq!(thread_view(&host), threads_settled);
}

#[test]
fn threads_create_stale_pending_decisions_require_current_directory() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let approve_dir = make_dir(&layout.root.join("stale-create-approve"));
    let deny_dir = make_dir(&layout.root.join("stale-create-deny"));
    let approve_scope = workspace_scope(&approve_dir);
    let deny_scope = workspace_scope(&deny_dir);
    let token = terminal_grant(&host, "stale-creator", "threads.create");

    let request = |scope: &str, reason: &str| -> String {
        let (code, json) = grant_result(
            &host.profile,
            &token,
            &[
                "permissions",
                "request",
                "--capability",
                "threads.create",
                "--target",
                "profile",
                "--scope",
                scope,
                "--reason",
                reason,
            ],
        );
        assert_eq!(code, Some(0), "valid stale create request failed: {json}");
        json["request"]["id"]
            .as_str()
            .expect("stale create request id")
            .to_owned()
    };
    let approve_id = request(&approve_scope, "stale create approval case");
    let deny_id = request(&deny_scope, "stale create denial case");
    assert_ne!(
        approve_id, deny_id,
        "approval and denial cases need separate pending requests"
    );

    let pending_before = host.pending();
    assert_eq!(pending_before.len(), 2, "{pending_before:?}");
    let grants_before = host.grants();
    let audit_before = host.audit();
    let threads_before = thread_view(&host);

    std::fs::remove_dir(&approve_dir).expect("remove approve directory");
    std::fs::remove_dir(&deny_dir).expect("remove deny directory");
    assert!(!approve_dir.exists() && !deny_dir.exists());

    for stage in ["missing", "regular-file"] {
        if stage == "regular-file" {
            std::fs::write(&approve_dir, b"regular file").expect("replace approve with file");
            std::fs::write(&deny_dir, b"regular file").expect("replace deny with file");
        }
        let approve_result = owner_result(
            &host.profile,
            &[
                "permissions",
                "approve",
                &approve_id,
                "--scope",
                &approve_scope,
            ],
        );
        let deny_result = owner_result(
            &host.profile,
            &["permissions", "deny", &deny_id, "--scope", &deny_scope],
        );
        let mut failures = Vec::new();
        for (label, result) in [("approval", &approve_result), ("denial", &deny_result)] {
            let rejected = result.0 == Some(2)
                && result.1["error"]["code"].as_str() == Some("invalid_argument")
                && find_number(&result.1, -32602);
            if !rejected {
                failures.push(format!("{label}: exit {:?} {}", result.0, result.1));
            }
        }
        assert!(
            failures.is_empty(),
            "threads.create {stage} stale decisions must fail invalid_argument: {}",
            failures.join("; ")
        );
        assert_eq!(
            host.pending(),
            pending_before,
            "threads.create {stage} stale decisions changed pending state"
        );
        assert_eq!(
            host.grants(),
            grants_before,
            "threads.create {stage} stale decisions created a grant"
        );
        assert_eq!(
            host.audit(),
            audit_before,
            "threads.create {stage} stale decisions added audit"
        );
        assert_eq!(
            thread_view(&host),
            threads_before,
            "threads.create {stage} stale decisions changed chats"
        );
        for (id, scope) in [(&approve_id, &approve_scope), (&deny_id, &deny_scope)] {
            let status = host.status(id);
            assert_eq!(status["status"], "pending", "{stage}: {status}");
            assert!(status["decided_at"].is_null(), "{stage}: {status}");
            assert!(status["grant_id"].is_null(), "{stage}: {status}");
            assert!(status["grant_status"].is_null(), "{stage}: {status}");
            assert_eq!(status["scope"], scope.as_str(), "{stage}: {status}");
        }
    }

    std::fs::remove_file(&approve_dir).expect("remove stale approve file");
    assert_eq!(make_dir(&approve_dir), approve_dir);
    let approved = host.approve(&approve_id, &approve_scope);
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["status"], "active");
    let pending_settled = host.pending();
    let grants_settled = host.grants();
    let audit_settled = host.audit();
    let threads_settled = thread_view(&host);

    std::fs::remove_dir(&approve_dir).expect("remove restored approve directory");
    let (code, json) = owner_result(
        &host.profile,
        &[
            "permissions",
            "approve",
            &approve_id,
            "--scope",
            &approve_scope,
        ],
    );
    assert_error_result(
        code,
        &json,
        5,
        "conflict",
        -32003,
        "threads.create settled decision after directory disappears again",
    );
    assert_eq!(host.pending(), pending_settled);
    assert_eq!(host.grants(), grants_settled);
    assert_eq!(host.audit(), audit_settled);
    assert_eq!(thread_view(&host), threads_settled);
}

#[test]
fn workspace_set_settled_decision_conflicts_after_destination_removal() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let target = host.create_thread(
        "opencode",
        &make_dir(&layout.other.join("settled-move-target")),
    );
    let destination = make_dir(&layout.root.join("settled-move-destination"));
    let scope = workspace_scope(&destination);
    let token = terminal_grant(&host, "settled-mover", "threads.list");
    let (code, json) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "workspace.set",
            "--target",
            &target.to_string(),
            "--scope",
            &scope,
            "--reason",
            "settled move control",
        ],
    );
    assert_eq!(code, Some(0), "settled move request failed: {json}");
    let request_id = json["request"]["id"]
        .as_str()
        .expect("settled move request id")
        .to_owned();

    std::fs::remove_dir(&destination).expect("remove destination");
    std::fs::write(&destination, b"regular file").expect("replace destination with file");
    assert_eq!(host.status(&request_id)["status"], "pending");
    std::fs::remove_file(&destination).expect("remove destination file");
    assert_eq!(make_dir(&destination), destination);

    let approved = host.approve(&request_id, &scope);
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["capability"], "workspace.set");
    assert_eq!(approved["grant"]["target"], target.to_string());
    assert_eq!(approved["grant"]["scope"], scope);
    assert_eq!(approved["grant"]["status"], "active");
    let pending_settled = host.pending();
    let grants_settled = host.grants();
    let audit_settled = host.audit();
    let threads_settled = thread_view(&host);

    std::fs::remove_dir(&destination).expect("remove settled destination");
    for action in ["approve", "deny"] {
        let (code, json) = owner_result(
            &host.profile,
            &["permissions", action, &request_id, "--scope", &scope],
        );
        assert_error_result(
            code,
            &json,
            5,
            "conflict",
            -32003,
            &format!("workspace.set settled {action} after destination disappears"),
        );
        assert_eq!(host.pending(), pending_settled);
        assert_eq!(host.grants(), grants_settled);
        assert_eq!(host.audit(), audit_settled);
        assert_eq!(thread_view(&host), threads_settled);
        let status = host.status(&request_id);
        assert_eq!(status["status"], "approved");
        assert_eq!(status["scope"], scope.as_str());
    }
}

#[test]
fn threads_create_settled_decision_conflicts_after_destination_removal() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let destination = make_dir(&layout.root.join("settled-create-destination"));
    let scope = workspace_scope(&destination);
    let token = terminal_grant(&host, "settled-creator", "threads.create");
    let (code, json) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "threads.create",
            "--target",
            "profile",
            "--scope",
            &scope,
            "--reason",
            "settled create control",
        ],
    );
    assert_eq!(code, Some(0), "settled create request failed: {json}");
    let request_id = json["request"]["id"]
        .as_str()
        .expect("settled create request id")
        .to_owned();

    std::fs::remove_dir(&destination).expect("remove destination");
    std::fs::write(&destination, b"regular file").expect("replace destination with file");
    assert_eq!(host.status(&request_id)["status"], "pending");
    std::fs::remove_file(&destination).expect("remove destination file");
    assert_eq!(make_dir(&destination), destination);

    let approved = host.approve(&request_id, &scope);
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["grant"]["capability"], "threads.create");
    assert_eq!(approved["grant"]["target"], "profile");
    assert_eq!(approved["grant"]["scope"], scope);
    assert_eq!(approved["grant"]["status"], "active");
    let pending_settled = host.pending();
    let grants_settled = host.grants();
    let audit_settled = host.audit();
    let threads_settled = thread_view(&host);

    std::fs::remove_dir(&destination).expect("remove settled destination");
    for action in ["approve", "deny"] {
        let (code, json) = owner_result(
            &host.profile,
            &["permissions", action, &request_id, "--scope", &scope],
        );
        assert_error_result(
            code,
            &json,
            5,
            "conflict",
            -32003,
            &format!("threads.create settled {action} after destination disappears"),
        );
        assert_eq!(host.pending(), pending_settled);
        assert_eq!(host.grants(), grants_settled);
        assert_eq!(host.audit(), audit_settled);
        assert_eq!(thread_view(&host), threads_settled);
        let status = host.status(&request_id);
        assert_eq!(status["status"], "approved");
        assert_eq!(status["scope"], scope.as_str());
    }
}

// ---------------------------------------------------------------------------
// Connector preflight for independent threads.create
// ---------------------------------------------------------------------------

#[test]
fn threads_create_unbound_rejects_invalid_and_unavailable_connector_before_approval() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let destination = make_dir(&layout.root.join("connector-unbound-x"));
    let scope = workspace_scope(&destination);
    let token = terminal_grant(&host, "connector-unbound", "threads.create");
    let create_with = |agent: &str| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "threads.create",
                &format!(
                    "{{\"agent\":\"{agent}\",\"workspace\":\"{}\"}}",
                    destination.display()
                ),
            ],
        )
    };

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let view_before = thread_view(&host);
    let mut failures = Vec::new();
    for (label, agent, exit, machine, rpc) in [
        (
            "malformed connector",
            "not-a-connector",
            2,
            "invalid_argument",
            -32602_i64,
        ),
        (
            "unavailable connector",
            "custom:0000000000000001",
            5,
            "invalid_state",
            -32005_i64,
        ),
    ] {
        let (code, json) = create_with(agent);
        let matched = code == Some(exit)
            && json["error"]["code"].as_str() == Some(machine)
            && find_number(&json, rpc);
        if !matched {
            failures.push(format!(
                "{label}: expected exit {exit} {machine} RPC {rpc}, got exit {code:?} {json}"
            ));
        }
        if host.pending() != pending_before {
            failures.push(format!(
                "{label}: pending records changed: {:?}",
                host.pending()
            ));
        }
        if host.grants() != grants_before {
            failures.push(format!("{label}: grants changed: {:?}", host.grants()));
        }
        if host.audit() != audit_before {
            failures.push(format!("{label}: audit changed: {:?}", host.audit()));
        }
        if thread_view(&host) != view_before {
            failures.push(format!("{label}: chat list or selection changed"));
        }
    }
    assert!(
        failures.is_empty(),
        "unbound threads.create must reject invalid connectors before approval: {}",
        failures.join("; ")
    );

    let (code, json) = create_with("opencode");
    let id = assert_pending_result(code, &json, "enabled connector pending control");
    let request = pending_request(&host, &id);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], "profile");
    assert_eq!(request["scope"], scope);
    assert!(request["owning_thread"].is_null());
    assert_eq!(host.pending().len(), 1);
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending control changed no chat"
    );
}

#[test]
fn threads_create_chat_bound_rejects_invalid_and_unavailable_connector_before_approval() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "connector-bound", &layout.repo);
    let destination = make_dir(&layout.root.join("connector-bound-x"));
    let scope = workspace_scope(&destination);
    let create_with = |connector: &str| {
        agent.call(&format!(
            "call threads.create '{{\"agent\":\"{connector}\",\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let view_before = thread_view(&host);
    let mut failures = Vec::new();
    for (label, connector, exit, machine, rpc) in [
        (
            "malformed connector",
            "not-a-connector",
            2,
            "invalid_argument",
            -32602_i64,
        ),
        (
            "unavailable connector",
            "custom:0000000000000001",
            5,
            "invalid_state",
            -32005_i64,
        ),
    ] {
        let call = create_with(connector);
        let matched = call.code == Some(exit)
            && call.json["error"]["code"].as_str() == Some(machine)
            && find_number(&call.json, rpc);
        if !matched {
            failures.push(format!(
                "{label}: expected exit {exit} {machine} RPC {rpc}, got exit {:?} {}",
                call.code, call.json
            ));
        }
        if host.pending() != pending_before {
            failures.push(format!(
                "{label}: pending records changed: {:?}",
                host.pending()
            ));
        }
        if host.grants() != grants_before {
            failures.push(format!("{label}: grants changed: {:?}", host.grants()));
        }
        if host.audit() != audit_before {
            failures.push(format!("{label}: audit changed: {:?}", host.audit()));
        }
        if thread_view(&host) != view_before {
            failures.push(format!("{label}: chat list or selection changed"));
        }
    }
    assert!(
        failures.is_empty(),
        "chat-bound threads.create must reject invalid connectors before approval: {}",
        failures.join("; ")
    );

    let control = create_with("opencode");
    let id = assert_pending_call(&control, "enabled connector pending control");
    let request = pending_request(&host, &id);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], caller_chat.to_string());
    assert_eq!(request["scope"], scope);
    assert_eq!(request["owning_thread"].as_u64(), Some(caller_chat));
    assert_eq!(host.pending().len(), 1);
    assert_eq!(
        thread_view(&host),
        view_before,
        "pending control changed no chat"
    );
}

#[test]
fn threads_create_unbound_approved_retry_with_unavailable_connector_keeps_grant_active() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let destination = make_dir(&layout.root.join("connector-retry-unbound-x"));
    let scope = workspace_scope(&destination);
    let token = terminal_grant(&host, "connector-retry-unbound", "threads.create");
    let create_with = |connector: &str| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "threads.create",
                &format!(
                    "{{\"agent\":\"{connector}\",\"workspace\":\"{}\"}}",
                    destination.display()
                ),
            ],
        )
    };

    let (code, json) = create_with("opencode");
    let id = assert_pending_result(code, &json, "unbound pending before retry control");
    let approved = host.approve(&id, &scope);
    let grant_id = approved["grant"]["id"]
        .as_str()
        .expect("unbound retry grant id")
        .to_owned();
    assert_eq!(approved["grant"]["status"], "active");
    assert_eq!(approved["grant"]["target"], "profile");
    assert_eq!(approved["grant"]["scope"], scope);

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let view_before = thread_view(&host);
    let (code, json) = create_with("custom:0000000000000001");
    assert_error_result(
        code,
        &json,
        5,
        "invalid_state",
        -32005,
        "approved unbound retry with unavailable connector",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "failed retry changed pending state"
    );
    assert_eq!(host.grants(), grants_before, "failed retry changed grants");
    assert_eq!(host.audit(), audit_before, "failed retry added audit");
    assert_eq!(
        thread_view(&host),
        view_before,
        "failed retry changed chats"
    );
    let grants = host.grants();
    let grant = grant_by_id(&grants, &grant_id);
    assert_eq!(
        grant["status"], "active",
        "destination grant must stay active"
    );
    assert_eq!(host.status(&id)["grant_status"], "active");

    let (code, json) = create_with("opencode");
    assert_eq!(
        code,
        Some(0),
        "enabled retry after unavailable connector: {json}"
    );
    assert_eq!(
        PathBuf::from(json["thread"]["workspace"].as_str().expect("workspace")),
        destination
    );
    let created_id = json["thread"]["id"].as_u64().expect("created thread id");
    let after = thread_view(&host);
    assert_eq!(after["selection"].as_u64(), Some(created_id));
    assert_eq!(
        after["threads"].as_array().map(Vec::len),
        view_before["threads"].as_array().map(|rows| rows.len() + 1)
    );
}

#[test]
fn threads_create_chat_bound_approved_retry_with_unavailable_connector_keeps_grant_active() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (agent, caller_chat) =
        Agent::start(&host, "opencode", "connector-retry-bound", &layout.repo);
    let destination = make_dir(&layout.root.join("connector-retry-bound-x"));
    let scope = workspace_scope(&destination);
    let create_with = |connector: &str| {
        agent.call(&format!(
            "call threads.create '{{\"agent\":\"{connector}\",\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    let pending = create_with("opencode");
    let id = assert_pending_call(&pending, "chat-bound pending before retry control");
    let approved = host.approve(&id, &scope);
    let grant_id = approved["grant"]["id"]
        .as_str()
        .expect("chat-bound retry grant id")
        .to_owned();
    assert_eq!(approved["grant"]["status"], "active");
    assert_eq!(approved["grant"]["target"], caller_chat.to_string());
    assert_eq!(approved["grant"]["scope"], scope);

    let pending_before = host.pending();
    let grants_before = host.grants();
    let audit_before = host.audit();
    let view_before = thread_view(&host);
    let failed = create_with("custom:0000000000000001");
    assert_error_result(
        failed.code,
        &failed.json,
        5,
        "invalid_state",
        -32005,
        "approved chat-bound retry with unavailable connector",
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "failed retry changed pending state"
    );
    assert_eq!(host.grants(), grants_before, "failed retry changed grants");
    assert_eq!(host.audit(), audit_before, "failed retry added audit");
    assert_eq!(
        thread_view(&host),
        view_before,
        "failed retry changed chats"
    );
    let grants = host.grants();
    let grant = grant_by_id(&grants, &grant_id);
    assert_eq!(
        grant["status"], "active",
        "destination grant must stay active"
    );
    assert_eq!(host.status(&id)["grant_status"], "active");

    let created = create_with("opencode");
    assert_eq!(
        created.code,
        Some(0),
        "enabled retry after unavailable connector: {}",
        created.json
    );
    assert_eq!(
        PathBuf::from(
            created.json["thread"]["workspace"]
                .as_str()
                .expect("workspace")
        ),
        destination
    );
    let created_id = created.json["thread"]["id"]
        .as_u64()
        .expect("created thread id");
    let after = thread_view(&host);
    assert_eq!(after["selection"].as_u64(), Some(created_id));
    assert_eq!(
        after["threads"].as_array().map(Vec::len),
        view_before["threads"].as_array().map(|rows| rows.len() + 1)
    );
}

// ---------------------------------------------------------------------------
// Public symlink alias retry and retarget behavior
// ---------------------------------------------------------------------------

#[test]
fn workspace_set_unbound_alias_retry_stores_canonical_and_retarget_pends() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let x = make_dir(&layout.root.join("alias-move-unbound-x"));
    let y = make_dir(&layout.root.join("alias-move-unbound-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let alias = layout.root.join("alias-move-unbound-link");
    std::os::unix::fs::symlink(&x, &alias).expect("create unbound move alias");
    let thread = host.create_thread(
        "opencode",
        &make_dir(&layout.other.join("alias-move-unbound-thread")),
    );
    let token = terminal_grant(&host, "alias-unbound-mover", "threads.list");
    let move_to = |destination: &Path| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "workspace.set",
                &format!(
                    "{{\"thread\":{thread},\"workspace\":\"{}\"}}",
                    destination.display()
                ),
            ],
        )
    };

    let view_before = thread_view(&host);
    let (code, json) = move_to(&alias);
    let id_x = assert_pending_result(code, &json, "unbound alias move to X");
    let request = pending_request(&host, &id_x);
    assert_eq!(request["capability"], "workspace.set");
    assert_eq!(request["target"], thread.to_string());
    assert_eq!(request["scope"], scope_x, "alias binding uses canonical X");
    assert_eq!(thread_view(&host), view_before);

    host.approve(&id_x, &scope_x);
    let (code, json) = move_to(&alias);
    assert_eq!(
        code,
        Some(0),
        "retry alias while it still resolves to X: {json}"
    );
    assert_eq!(
        PathBuf::from(
            host.thread(thread)["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x,
        "effect stores canonical X, not the alias path"
    );

    std::fs::remove_file(&alias).expect("remove alias to X");
    std::os::unix::fs::symlink(&y, &alias).expect("retarget alias to Y");
    let view_before_retarget = thread_view(&host);
    let (code, json) = move_to(&alias);
    let id_y = assert_pending_result(code, &json, "retargeted unbound alias move to Y");
    assert_ne!(id_y, id_x, "retargeted alias needs a new binding");
    let request = pending_request(&host, &id_y);
    assert_eq!(request["target"], thread.to_string());
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        view_before_retarget,
        "retargeted alias attempt changed no chat"
    );
    assert_eq!(
        PathBuf::from(
            host.thread(thread)["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x
    );

    let (code, json) = move_to(&x);
    assert_eq!(
        code,
        Some(0),
        "the X binding still authorizes canonical X: {json}"
    );
    assert_eq!(
        PathBuf::from(
            host.thread(thread)["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x
    );
}

#[test]
fn workspace_set_chat_bound_alias_retry_stores_canonical_and_retarget_pends() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "alias-move-bound", &layout.repo);
    let x = make_dir(&layout.root.join("alias-move-bound-x"));
    let y = make_dir(&layout.root.join("alias-move-bound-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let alias = layout.root.join("alias-move-bound-link");
    std::os::unix::fs::symlink(&x, &alias).expect("create bound move alias");
    let thread = host.create_thread(
        "opencode",
        &make_dir(&layout.other.join("alias-move-bound-thread")),
    );
    let move_to = |destination: &Path| {
        agent.call(&format!(
            "call workspace.set '{{\"thread\":{thread},\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    let view_before = thread_view(&host);
    let first = move_to(&alias);
    let id_x = assert_pending_call(&first, "chat-bound alias move to X");
    let request = pending_request(&host, &id_x);
    assert_eq!(request["capability"], "workspace.set");
    assert_eq!(request["target"], thread.to_string());
    assert_eq!(request["scope"], scope_x, "alias binding uses canonical X");
    assert_eq!(request["owning_thread"].as_u64(), Some(caller_chat));
    assert_eq!(thread_view(&host), view_before);

    host.approve(&id_x, &scope_x);
    let retried = move_to(&alias);
    assert_eq!(
        retried.code,
        Some(0),
        "chat-bound alias retry while it still resolves to X: {}",
        retried.json
    );
    assert_eq!(
        PathBuf::from(
            host.thread(thread)["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x,
        "effect stores canonical X, not the alias path"
    );

    std::fs::remove_file(&alias).expect("remove alias to X");
    std::os::unix::fs::symlink(&y, &alias).expect("retarget alias to Y");
    let view_before_retarget = thread_view(&host);
    let retargeted = move_to(&alias);
    let id_y = assert_pending_call(&retargeted, "retargeted chat-bound alias move to Y");
    assert_ne!(id_y, id_x, "retargeted alias needs a new binding");
    let request = pending_request(&host, &id_y);
    assert_eq!(request["target"], thread.to_string());
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        view_before_retarget,
        "retargeted alias attempt changed no chat"
    );
    assert_eq!(
        PathBuf::from(
            host.thread(thread)["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x
    );

    let direct_x = move_to(&x);
    assert_eq!(
        direct_x.code,
        Some(0),
        "the X binding still authorizes canonical X: {}",
        direct_x.json
    );
}

#[test]
fn threads_create_unbound_alias_retry_stores_canonical_and_retarget_pends() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let x = make_dir(&layout.root.join("alias-create-unbound-x"));
    let y = make_dir(&layout.root.join("alias-create-unbound-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let alias = layout.root.join("alias-create-unbound-link");
    std::os::unix::fs::symlink(&x, &alias).expect("create unbound create alias");
    host.create_thread(
        "opencode",
        &make_dir(&layout.other.join("alias-create-unbound-seed")),
    );
    let token = terminal_grant(&host, "alias-unbound-creator", "threads.create");
    let create_at = |destination: &Path| {
        grant_result(
            &host.profile,
            &token,
            &[
                "call",
                "threads.create",
                &format!(
                    "{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}",
                    destination.display()
                ),
            ],
        )
    };

    let view_before = thread_view(&host);
    let (code, json) = create_at(&alias);
    let id_x = assert_pending_result(code, &json, "unbound alias create to X");
    let request = pending_request(&host, &id_x);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], "profile");
    assert_eq!(request["scope"], scope_x, "alias binding uses canonical X");
    assert_eq!(thread_view(&host), view_before);

    let approved = host.approve(&id_x, &scope_x);
    let grant_id = approved["grant"]["id"]
        .as_str()
        .expect("unbound alias create grant id")
        .to_owned();
    let (code, json) = create_at(&alias);
    assert_eq!(
        code,
        Some(0),
        "retry alias while it still resolves to X: {json}"
    );
    let created_id = json["thread"]["id"].as_u64().expect("created thread id");
    assert_eq!(
        PathBuf::from(json["thread"]["workspace"].as_str().expect("workspace")),
        x,
        "effect stores canonical X, not the alias path"
    );
    let after_x = thread_view(&host);
    assert_eq!(after_x["selection"].as_u64(), Some(created_id));
    assert_eq!(
        after_x["threads"].as_array().map(Vec::len),
        view_before["threads"].as_array().map(|rows| rows.len() + 1)
    );

    std::fs::remove_file(&alias).expect("remove alias to X");
    std::os::unix::fs::symlink(&y, &alias).expect("retarget alias to Y");
    let view_before_retarget = thread_view(&host);
    let (code, json) = create_at(&alias);
    let id_y = assert_pending_result(code, &json, "retargeted unbound alias create to Y");
    assert_ne!(id_y, id_x, "retargeted alias needs a new binding");
    let request = pending_request(&host, &id_y);
    assert_eq!(request["target"], "profile");
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        view_before_retarget,
        "retargeted alias attempt changed no chat"
    );
    let grants = host.grants();
    assert_eq!(grant_by_id(&grants, &grant_id)["status"], "active");

    let (code, json) = create_at(&x);
    assert_eq!(
        code,
        Some(0),
        "the X binding still authorizes canonical X: {json}"
    );
    assert_eq!(
        PathBuf::from(json["thread"]["workspace"].as_str().expect("workspace")),
        x
    );
}

#[test]
fn threads_create_chat_bound_alias_retry_stores_canonical_and_retarget_pends() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.create",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "alias-create-bound", &layout.repo);
    let x = make_dir(&layout.root.join("alias-create-bound-x"));
    let y = make_dir(&layout.root.join("alias-create-bound-y"));
    let scope_x = workspace_scope(&x);
    let scope_y = workspace_scope(&y);
    let alias = layout.root.join("alias-create-bound-link");
    std::os::unix::fs::symlink(&x, &alias).expect("create bound create alias");
    let create_at = |destination: &Path| {
        agent.call(&format!(
            "call threads.create '{{\"agent\":\"opencode\",\"workspace\":\"{}\"}}'",
            destination.display()
        ))
    };

    let view_before = thread_view(&host);
    let first = create_at(&alias);
    let id_x = assert_pending_call(&first, "chat-bound alias create to X");
    let request = pending_request(&host, &id_x);
    assert_eq!(request["capability"], "threads.create");
    assert_eq!(request["target"], caller_chat.to_string());
    assert_eq!(request["scope"], scope_x, "alias binding uses canonical X");
    assert_eq!(request["owning_thread"].as_u64(), Some(caller_chat));
    assert_eq!(thread_view(&host), view_before);

    let approved = host.approve(&id_x, &scope_x);
    let grant_id = approved["grant"]["id"]
        .as_str()
        .expect("chat-bound alias create grant id")
        .to_owned();
    let created = create_at(&alias);
    assert_eq!(
        created.code,
        Some(0),
        "chat-bound alias retry while it still resolves to X: {}",
        created.json
    );
    let created_id = created.json["thread"]["id"]
        .as_u64()
        .expect("created thread id");
    assert_eq!(
        PathBuf::from(
            created.json["thread"]["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x,
        "effect stores canonical X, not the alias path"
    );
    let after_x = thread_view(&host);
    assert_eq!(after_x["selection"].as_u64(), Some(created_id));
    assert_eq!(
        after_x["threads"].as_array().map(Vec::len),
        view_before["threads"].as_array().map(|rows| rows.len() + 1)
    );

    std::fs::remove_file(&alias).expect("remove alias to X");
    std::os::unix::fs::symlink(&y, &alias).expect("retarget alias to Y");
    let view_before_retarget = thread_view(&host);
    let retargeted = create_at(&alias);
    let id_y = assert_pending_call(&retargeted, "retargeted chat-bound alias create to Y");
    assert_ne!(id_y, id_x, "retargeted alias needs a new binding");
    let request = pending_request(&host, &id_y);
    assert_eq!(request["target"], caller_chat.to_string());
    assert_eq!(request["scope"], scope_y);
    assert_eq!(
        thread_view(&host),
        view_before_retarget,
        "retargeted alias attempt changed no chat"
    );
    let grants = host.grants();
    assert_eq!(grant_by_id(&grants, &grant_id)["status"], "active");

    let direct_x = create_at(&x);
    assert_eq!(
        direct_x.code,
        Some(0),
        "the X binding still authorizes canonical X: {}",
        direct_x.json
    );
    assert_eq!(
        PathBuf::from(
            direct_x.json["thread"]["workspace"]
                .as_str()
                .expect("workspace")
        ),
        x
    );
}

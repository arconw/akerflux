//! Independent specification tests for Wave 6.3: live-session grant lifetime,
//! durable decision history and settled precedence (#19 and #17).
//!
//! Every scenario uses an isolated profile under
//! `.tmp/akerflux-acp/17-19-grant-lifetime`, synthetic credentials passed only
//! through child environments, the public CLI/API and the existing ACP fixture.
//!
//! Run:
//!   cargo test --test grant_lifetime_spec -- --test-threads=1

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
// Host, CLI and fixture helpers
// ---------------------------------------------------------------------------

fn scratch_root() -> PathBuf {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/17-19-grant-lifetime");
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
    }
    error
}

fn json_error_code(json: &Value) -> &str {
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
        json_error_code(json),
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
    assert_eq!(json_error_code(json), machine, "{context}: {json}");
    assert!(
        find_number(json, rpc),
        "{context}: expected RPC {rpc}: {json}"
    );
}

fn assert_no_secrets(json: &Value, secrets: &[&str], context: &str) {
    let text = json.to_string();
    for secret in secrets {
        assert!(
            !text.contains(secret),
            "{context}: response disclosed {secret}: {json}"
        );
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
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
            .env("AKERFLUX_NO_SHELL_ENV", "1")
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

    fn read(&self, thread: u64) -> Value {
        owner_json(&self.profile, &["threads", "read", &thread.to_string()])
    }

    fn thread(&self, thread: u64) -> Value {
        self.read(thread)["thread"].clone()
    }

    fn resolve(&self, thread: u64) -> Value {
        owner_json(&self.profile, &["threads", "resolve", &thread.to_string()])["thread"].clone()
    }

    fn summary(&self, thread: u64) -> Value {
        self.threads_list()["threads"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .find(|row| row["id"].as_u64() == Some(thread))
            .unwrap_or_else(|| panic!("thread {thread} missing from owner list"))
    }

    fn session_id(&self, thread: u64) -> Value {
        self.resolve(thread)["session_id"].clone()
    }

    fn threads_list(&self) -> Value {
        owner_json(&self.profile, &["threads", "list"])
    }

    fn rename(&self, thread: u64, title: &str) {
        owner_json(
            &self.profile,
            &["threads", "rename", &thread.to_string(), title],
        );
    }

    fn pending(&self) -> Vec<Value> {
        owner_json(&self.profile, &["permissions", "pending"])["requests"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn approvals_grants(&self) -> Vec<Value> {
        owner_json(&self.profile, &["grant", "list", "--approvals"])["grants"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn terminal_grants(&self) -> Vec<Value> {
        owner_json(&self.profile, &["grant", "list"])["grants"]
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

    fn grant_issue(&self, caller: &str, allows: &[&str]) -> Value {
        let mut args = vec!["grant", "issue", "--caller", caller];
        for allow in allows {
            args.push("--allow");
            args.push(allow);
        }
        owner_json(&self.profile, &args)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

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
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nLOOP=$!\n'{fixture}' --mode {mode} \"$@\"\ncode=$?\nkill \"$LOOP\" 2>/dev/null\nwait \"$LOOP\" 2>/dev/null\nexit \"$code\"\n",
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

struct Tree {
    repo: PathBuf,
    child: PathBuf,
    other: PathBuf,
}

fn tree(dir: &Path) -> Tree {
    let root = dir.join("tree");
    let repo = root.join("repo");
    let child = repo.join("child");
    let other = root.join("other");
    for path in [&repo, &child, &other] {
        std::fs::create_dir_all(path).expect("create tree");
    }
    Tree { repo, child, other }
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

fn wait_marker(marker: &Path, needle: &str) {
    wait_until("fixture marker", TIMEOUT, || {
        let text = std::fs::read_to_string(marker).ok()?;
        text.contains(needle).then_some(())
    });
}

fn marker_count(marker: &Path, needle: &str) -> usize {
    std::fs::read_to_string(marker)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

fn wait_marker_count(marker: &Path, needle: &str, wanted: usize) {
    wait_until("fixture marker count", TIMEOUT, || {
        (marker_count(marker, needle) >= wanted).then_some(())
    });
}

fn wait_running(host: &Host, thread: u64, marker: &Path, needle: &str) {
    wait_until("running fixture turn", TIMEOUT, || {
        (host.thread(thread)["status"] == "running").then_some(())
    });
    wait_marker(marker, needle);
}

fn install_fixture(
    host: &Host,
    agent_id: &str,
    directory: &Path,
    name: &str,
    mode: &str,
    extra: &str,
) {
    std::fs::create_dir_all(directory).expect("fixture directory");
    let script = directory.join(format!("{name}.sh"));
    let body = format!(
        "#!/bin/sh\nexec '{fixture}' --mode {mode} {extra} \"$@\"\n",
        fixture = FIXTURE,
    );
    std::fs::write(&script, body).expect("write fixture script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("fixture script mode");
    host.configure(agent_id, &script);
}

fn install_config_fixture(
    host: &Host,
    agent_id: &str,
    directory: &Path,
    name: &str,
    marker: &Path,
) {
    install_fixture(
        host,
        agent_id,
        directory,
        name,
        "config",
        &format!(
            "--marker-file {}",
            shell_quote(&marker.display().to_string())
        ),
    );
}

fn pending_request(host: &Host, id: &str) -> Value {
    host.pending()
        .into_iter()
        .find(|request| request["id"] == id)
        .unwrap_or_else(|| panic!("request {id} is not pending: {:?}", host.pending()))
}

fn grant_by_id<'a>(grants: &'a [Value], id: &str) -> &'a Value {
    grants
        .iter()
        .find(|grant| grant["id"] == id)
        .unwrap_or_else(|| panic!("grant {id} missing: {grants:?}"))
}

fn option_current(state: &Value, id: &str) -> Option<Value> {
    state["options"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == id)
        .map(|option| option["control"]["current"].clone())
}

fn wait_session_options(host: &Host, thread: u64) -> Value {
    wait_until("live session options", TIMEOUT, || {
        let state = owner_json(&host.profile, &["session", "options", &thread.to_string()]);
        option_current(&state, "mode").is_some().then_some(state)
    })
}

fn start_config_session(host: &Host, thread: u64, text: &str) -> Value {
    host.send(thread, text);
    wait_until("configured fixture session", TIMEOUT, || {
        let resolved = host.resolve(thread);
        let thread_view = host.thread(thread);
        (resolved["status"] == "idle"
            && resolved["session_id"] == "fixture-session"
            && thread_view["completed_turns"]
                .as_array()
                .is_some_and(|turns| !turns.is_empty()))
        .then_some(thread_view)
    });
    wait_session_options(host, thread)
}

fn complete_owner_turn_on_segment(host: &Host, thread: u64, text: &str, segment: u64) -> Value {
    let previous_turns = host.thread(thread)["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    host.send(thread, text);
    wait_until(
        "completed owner turn on replacement segment",
        TIMEOUT,
        || {
            let view = host.thread(thread);
            let turns = view["completed_turns"].as_array()?;
            (view["status"] == "idle"
                && turns.len() > previous_turns
                && turns.last().is_some_and(|turn| {
                    turn["segment"].as_u64() == Some(segment) && turn["outcome"] == "completed"
                }))
            .then_some(view)
        },
    )
}

fn explicit_request(agent: &Agent, capability: &str, target: u64, reason: &str) -> String {
    let requested = agent.call(&format!(
        "permissions request --capability {capability} --target {target} --scope thread --reason '{reason}'"
    ));
    assert_eq!(
        requested.code,
        Some(0),
        "explicit {capability} request failed: {}",
        requested.json
    );
    requested.json["request"]["id"]
        .as_str()
        .expect("request id")
        .to_owned()
}

fn assert_pending_binding(
    host: &Host,
    id: &str,
    capability: &str,
    target: u64,
    requester: &str,
    owning_thread: Option<u64>,
    context: &str,
) -> Value {
    let request = pending_request(host, id);
    assert_eq!(request["capability"], capability, "{context}: {request}");
    assert_eq!(
        request["target"],
        target.to_string(),
        "{context}: {request}"
    );
    assert_eq!(request["scope"], "thread", "{context}: {request}");
    assert_eq!(request["requester"], requester, "{context}: {request}");
    assert_eq!(
        request["owning_thread"].as_u64(),
        owning_thread,
        "{context}: {request}"
    );
    assert_eq!(request["status"], "pending", "{context}: {request}");
    request
}

fn queue_entries(queue: &Value) -> Vec<(u64, String)> {
    queue
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            (
                entry["id"].as_u64().expect("queue entry id"),
                entry["text"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 6.3a-c: live-session approval lifecycle
// ---------------------------------------------------------------------------

#[test]
fn session_configure_grant_invalidates_on_connector_switch_and_requires_fresh_approval() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let target_marker = dir_path.join("codex-config.marker");
    let replacement_marker = dir_path.join("claude-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "codex-config", &target_marker);
    install_config_fixture(
        &host,
        "claude-code",
        &dir_path,
        "claude-config",
        &replacement_marker,
    );
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.other);
    let initial = start_config_session(&host, target, "owner starts configured session");
    let original_segment = host.thread(target)["active_segment"]
        .as_u64()
        .expect("original active segment");
    assert_eq!(option_current(&initial, "mode"), Some(json!("ask")));
    let owner_code = owner_json(
        &host.profile,
        &["session", "configure", &target.to_string(), "mode", "code"],
    );
    assert_eq!(option_current(&owner_code, "mode"), Some(json!("code")));
    wait_marker_count(&target_marker, "config-settled:", 1);
    let owner_ask = owner_json(
        &host.profile,
        &["session", "configure", &target.to_string(), "mode", "ask"],
    );
    assert_eq!(option_current(&owner_ask, "mode"), Some(json!("ask")));
    wait_marker_count(&target_marker, "config-settled:", 2);

    let configure_id = explicit_request(
        &agent,
        "session.configure",
        target,
        "out-of-scope live option change",
    );
    assert_pending_binding(
        &host,
        &configure_id,
        "session.configure",
        target,
        "opencode",
        Some(caller_chat),
        "live session configure request",
    );
    let configure_approval = host.approve(&configure_id, "thread");
    let configure_grant_id = configure_approval["grant"]["id"]
        .as_str()
        .expect("configure grant id")
        .to_owned();
    assert_eq!(
        configure_approval["grant"]["status"], "active",
        "{configure_approval}"
    );

    let read_id = explicit_request(&agent, "threads.read", target, "control thread read");
    let read_approval = host.approve(&read_id, "thread");
    let read_grant_id = read_approval["grant"]["id"]
        .as_str()
        .expect("read grant id")
        .to_owned();
    assert_eq!(read_approval["grant"]["status"], "active");
    assert_eq!(
        agent.read(target).code,
        Some(0),
        "the control read grant must work before the replacement"
    );

    let configured = agent.call(&format!("session configure {target} mode code"));
    assert_eq!(
        configured.code,
        Some(0),
        "approved session.configure must reach the adapter: {}",
        configured.json
    );
    assert_eq!(
        option_current(&configured.json, "mode"),
        Some(json!("code"))
    );
    wait_marker_count(&target_marker, "config-settled:", 3);

    let switched = owner_json(
        &host.profile,
        &[
            "threads",
            "switch",
            &target.to_string(),
            "claude-code",
            "--no-carry",
        ],
    );
    assert_eq!(switched["cli_change_pending"], true, "{switched}");
    wait_until("replacement connector commit", TIMEOUT, || {
        let thread = host.summary(target);
        (thread["agent"] == "claude-code"
            && thread["cli_change_pending"] == false
            && thread["session_id"] == "fixture-session")
            .then_some(())
    });
    let replacement_segment = host.summary(target)["active_segment"]
        .as_u64()
        .expect("replacement active segment");
    assert_ne!(
        replacement_segment, original_segment,
        "connector switch must activate a new segment"
    );
    let replacement_options = wait_session_options(&host, target);
    assert_eq!(
        option_current(&replacement_options, "mode"),
        Some(json!("ask"))
    );
    wait_marker(&replacement_marker, "session/new");

    let grants = host.approvals_grants();
    let old_grant = grant_by_id(&grants, &configure_grant_id);
    assert_eq!(
        old_grant["status"], "invalidated",
        "replacement must invalidate the old live-session grant: {old_grant}"
    );
    assert!(
        !old_grant["ended_at"].is_null(),
        "invalidated grant must record ended_at: {old_grant}"
    );
    let old_request = host.status(&configure_id);
    assert_eq!(old_request["grant_status"], "invalidated", "{old_request}");
    let audit = host.audit();
    let invalidations: Vec<&Value> = audit
        .iter()
        .filter(|event| {
            event["event"] == "invalidated"
                && event["request_id"] == configure_id.as_str()
                && event["grant_id"] == configure_grant_id.as_str()
        })
        .collect();
    assert_eq!(
        invalidations.len(),
        1,
        "expected one invalidation audit event for the old grant: {audit:?}"
    );

    let grants_after_switch = host.approvals_grants();
    let read_grant = grant_by_id(&grants_after_switch, &read_grant_id);
    assert_eq!(
        read_grant["status"], "active",
        "thread-lifetime read control must remain active: {read_grant}"
    );

    let before_retry_options =
        owner_json(&host.profile, &["session", "options", &target.to_string()]);
    assert_eq!(
        option_current(&before_retry_options, "mode"),
        Some(json!("ask"))
    );
    let before_retry_marker = marker_count(&replacement_marker, "config-settled:");
    let retry = agent.call(&format!("session configure {target} mode code"));
    let fresh_id = assert_pending_result(
        retry.code,
        &retry.json,
        "invalidated live-session grant retry",
    );
    assert_ne!(
        fresh_id, configure_id,
        "replacement must need a new request"
    );
    assert_no_secrets(
        &retry.json,
        &["\"options\"", "choices", "claude-sonnet", "gpt-5", "mode"],
        "blocked live-session configure",
    );
    assert_eq!(
        host.session_id(target),
        "fixture-session",
        "blocked retry must not reopen or replace the session"
    );
    let after_retry_options =
        owner_json(&host.profile, &["session", "options", &target.to_string()]);
    assert_eq!(
        after_retry_options, before_retry_options,
        "blocked retry changed the owner-observed config surface"
    );
    assert_eq!(
        marker_count(&replacement_marker, "config-settled:"),
        before_retry_marker,
        "blocked retry reached the adapter config command"
    );
    assert_pending_binding(
        &host,
        &fresh_id,
        "session.configure",
        target,
        "opencode",
        Some(caller_chat),
        "fresh live configure request",
    );
    let repeated = agent.call(&format!("session configure {target} mode code"));
    assert_eq!(
        assert_pending_result(repeated.code, &repeated.json, "repeated live retry"),
        fresh_id,
        "a second retry must reuse the fresh request"
    );
    assert_eq!(
        agent.read(target).code,
        Some(0),
        "the original thread read grant must still work after invalidation"
    );

    let fresh_approval = host.approve(&fresh_id, "thread");
    assert_eq!(fresh_approval["grant"]["status"], "active");
    let fresh_grant_id = fresh_approval["grant"]["id"]
        .as_str()
        .expect("fresh grant id")
        .to_owned();
    let retried = agent.call(&format!("session configure {target} mode code"));
    assert_eq!(
        retried.code,
        Some(0),
        "approved fresh live-session grant must proceed: {}",
        retried.json
    );
    assert_eq!(option_current(&retried.json, "mode"), Some(json!("code")));
    wait_marker_count(
        &replacement_marker,
        "config-settled:",
        before_retry_marker + 1,
    );
    let final_options = owner_json(&host.profile, &["session", "options", &target.to_string()]);
    assert_eq!(option_current(&final_options, "mode"), Some(json!("code")));

    let replacement_turn = complete_owner_turn_on_segment(
        &host,
        target,
        "owner turn on replacement segment before restart",
        replacement_segment,
    );
    assert_eq!(
        replacement_turn["active_segment"].as_u64(),
        Some(replacement_segment),
        "completed owner turn must stay on the replacement segment: {replacement_turn}"
    );
    let replacement_summary = host.summary(target);
    assert_eq!(
        replacement_summary["active_segment"].as_u64(),
        Some(replacement_segment),
        "{replacement_summary}"
    );
    assert_eq!(replacement_summary["agent"], "claude-code");
    assert_eq!(replacement_summary["session_id"], "fixture-session");

    host.restart();
    let persisted_grants = host.approvals_grants();
    let persisted_old = grant_by_id(&persisted_grants, &configure_grant_id);
    assert_eq!(persisted_old["status"], "invalidated");
    assert_eq!(persisted_old["ended_at"], old_grant["ended_at"]);
    assert_eq!(host.status(&configure_id)["grant_status"], "invalidated");
    let persisted_new = grant_by_id(&persisted_grants, &fresh_grant_id);
    assert_eq!(persisted_new["status"], "active");
    let persisted_audit = host.audit();
    let persisted_invalidations = persisted_audit
        .iter()
        .filter(|event| {
            event["event"] == "invalidated"
                && event["request_id"] == configure_id.as_str()
                && event["grant_id"] == configure_grant_id.as_str()
        })
        .count();
    assert_eq!(
        persisted_invalidations, 1,
        "invalidation history must persist across restart"
    );
}

#[test]
fn stable_live_session_binding_survives_restart_and_reconnect() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("stable-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "stable-config", &marker);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.other);
    start_config_session(&host, target, "stable session before restart");
    let initial_turns = host.thread(target)["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    assert!(initial_turns > 0);
    let options_id = explicit_request(&agent, "session.options", target, "stable options");
    let options_approval = host.approve(&options_id, "thread");
    let options_grant_id = options_approval["grant"]["id"]
        .as_str()
        .expect("options grant id")
        .to_owned();
    let reconnect_id = explicit_request(&agent, "sessions.reconnect", target, "stable reconnect");
    let reconnect_approval = host.approve(&reconnect_id, "thread");
    let reconnect_grant_id = reconnect_approval["grant"]["id"]
        .as_str()
        .expect("reconnect grant id")
        .to_owned();
    let live_options = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        live_options.code,
        Some(0),
        "exact options grant must work live: {}",
        live_options.json
    );
    assert!(option_current(&live_options.json, "mode").is_some());
    let live_reconnect = agent.call(&format!(
        "call sessions.reconnect '{{\"thread\":{target}}}'"
    ));
    assert_eq!(
        live_reconnect.code,
        Some(0),
        "exact reconnect grant must work live: {}",
        live_reconnect.json
    );
    assert_eq!(live_reconnect.json["status"], "already_connected");

    host.restart();
    let agent = Agent::install(&host, "opencode", "caller-reloaded", "cancel");
    host.send(caller_chat, "cancel the owning chat turn");
    agent.wait_ready();
    let grants_after_restart = host.approvals_grants();
    assert_eq!(
        grant_by_id(&grants_after_restart, &options_grant_id)["status"],
        "active"
    );
    assert_eq!(
        grant_by_id(&grants_after_restart, &reconnect_grant_id)["status"],
        "active"
    );
    assert!(
        !host
            .audit()
            .iter()
            .any(|event| event["event"] == "invalidated"),
        "restart of the same bound session must not invalidate its grants"
    );

    let options_after = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        options_after.code,
        Some(0),
        "saved session options grant must survive restart: {}",
        options_after.json
    );
    let resumed = agent.call(&format!(
        "call sessions.reconnect '{{\"thread\":{target}}}'"
    ));
    assert_eq!(
        resumed.code,
        Some(0),
        "saved session reconnect grant must survive restart: {}",
        resumed.json
    );
    assert_eq!(resumed.json["status"], "reconnecting");
    wait_marker(&marker, "session/resume");
    wait_until("reopened thread idle", TIMEOUT, || {
        (host.resolve(target)["state"] == "idle").then_some(())
    });
    assert_eq!(host.session_id(target), "fixture-session");

    host.send(target, "stable session after reopen");
    wait_until("reopened turn complete", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.len() > initial_turns))
        .then_some(())
    });
    let refreshed_options = wait_session_options(&host, target);
    assert_eq!(
        option_current(&refreshed_options, "mode"),
        Some(json!("ask"))
    );
    let options_still_valid =
        agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        options_still_valid.code,
        Some(0),
        "same session reopened with the same connector keeps its approval: {}",
        options_still_valid.json
    );
    assert_eq!(
        option_current(&options_still_valid.json, "mode"),
        Some(json!("ask"))
    );
    let reconnect_still_valid = agent.call(&format!(
        "call sessions.reconnect '{{\"thread\":{target}}}'"
    ));
    assert_eq!(
        reconnect_still_valid.code,
        Some(0),
        "live reopened session keeps its reconnect approval: {}",
        reconnect_still_valid.json
    );
    assert_eq!(reconnect_still_valid.json["status"], "already_connected");
    assert!(host.pending().is_empty());
    let final_grants = host.approvals_grants();
    assert_eq!(
        grant_by_id(&final_grants, &options_grant_id)["status"],
        "active"
    );
    assert_eq!(
        grant_by_id(&final_grants, &reconnect_grant_id)["status"],
        "active"
    );
}

#[test]
fn session_options_and_reconnect_grants_invalidate_on_connector_replacement() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let original_marker = dir_path.join("original-config.marker");
    let replacement_marker = dir_path.join("replacement-config.marker");
    install_config_fixture(
        &host,
        "codex",
        &dir_path,
        "original-config",
        &original_marker,
    );
    install_config_fixture(
        &host,
        "claude-code",
        &dir_path,
        "replacement-config",
        &replacement_marker,
    );
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.other);
    start_config_session(&host, target, "replacement baseline session");
    let initial_thread = host.thread(target);
    let original_segment = initial_thread["active_segment"]
        .as_u64()
        .expect("original active segment");
    let initial_turns = initial_thread["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);

    let options_id = explicit_request(&agent, "session.options", target, "replace options");
    let options_approval = host.approve(&options_id, "thread");
    let options_grant_id = options_approval["grant"]["id"]
        .as_str()
        .expect("options grant id")
        .to_owned();
    let reconnect_id = explicit_request(&agent, "sessions.reconnect", target, "replace reconnect");
    let reconnect_approval = host.approve(&reconnect_id, "thread");
    let reconnect_grant_id = reconnect_approval["grant"]["id"]
        .as_str()
        .expect("reconnect grant id")
        .to_owned();
    let live_options = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(live_options.code, Some(0), "{}", live_options.json);
    assert!(option_current(&live_options.json, "mode").is_some());
    let live_reconnect = agent.call(&format!(
        "call sessions.reconnect '{{\"thread\":{target}}}'"
    ));
    assert_eq!(live_reconnect.code, Some(0), "{}", live_reconnect.json);
    assert_eq!(live_reconnect.json["status"], "already_connected");

    owner_json(
        &host.profile,
        &[
            "threads",
            "switch",
            &target.to_string(),
            "claude-code",
            "--no-carry",
        ],
    );
    wait_until("replacement connector commit", TIMEOUT, || {
        let thread = host.summary(target);
        (thread["agent"] == "claude-code"
            && thread["cli_change_pending"] == false
            && thread["session_id"] == "fixture-session")
            .then_some(())
    });
    let replacement_segment = host.summary(target)["active_segment"]
        .as_u64()
        .expect("replacement active segment");
    assert_ne!(
        replacement_segment, original_segment,
        "connector switch must activate a new segment"
    );
    wait_session_options(&host, target);
    wait_marker(&replacement_marker, "session/new");

    let grants = host.approvals_grants();
    for (request_id, grant_id) in [
        (&options_id, &options_grant_id),
        (&reconnect_id, &reconnect_grant_id),
    ] {
        let grant = grant_by_id(&grants, grant_id);
        assert_eq!(
            grant["status"], "invalidated",
            "replacement must invalidate {grant_id}: {grant}"
        );
        assert!(!grant["ended_at"].is_null(), "{grant}");
        assert_eq!(host.status(request_id)["grant_status"], "invalidated");
    }
    let audit = host.audit();
    for (request_id, grant_id) in [
        (&options_id, &options_grant_id),
        (&reconnect_id, &reconnect_grant_id),
    ] {
        let count = audit
            .iter()
            .filter(|event| {
                event["event"] == "invalidated"
                    && event["request_id"] == request_id.as_str()
                    && event["grant_id"] == grant_id.as_str()
            })
            .count();
        assert_eq!(
            count, 1,
            "one invalidation event per replaced grant: {audit:?}"
        );
    }

    let replacement_turn = complete_owner_turn_on_segment(
        &host,
        target,
        "owner turn on replacement segment before restart",
        replacement_segment,
    );
    assert_eq!(
        replacement_turn["active_segment"].as_u64(),
        Some(replacement_segment),
        "completed owner turn must stay on the replacement segment: {replacement_turn}"
    );
    let replacement_summary = host.summary(target);
    assert_eq!(
        replacement_summary["active_segment"].as_u64(),
        Some(replacement_segment),
        "{replacement_summary}"
    );
    assert_eq!(replacement_summary["agent"], "claude-code");
    assert_eq!(replacement_summary["session_id"], "fixture-session");
    let replacement_turns = replacement_turn["completed_turns"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    assert!(
        replacement_turns > initial_turns,
        "replacement segment must gain a completed owner turn: {replacement_turn}"
    );

    host.restart();
    let agent = Agent::install(&host, "opencode", "caller-reloaded", "cancel");
    host.send(caller_chat, "cancel the owning chat turn");
    agent.wait_ready();

    let stale_options = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    let fresh_options_id = assert_pending_result(
        stale_options.code,
        &stale_options.json,
        "stale options retry",
    );
    assert_ne!(fresh_options_id, options_id);
    assert_no_secrets(
        &stale_options.json,
        &["\"options\"", "choices", "mode"],
        "stale options retry",
    );
    let stale_reconnect = agent.call(&format!(
        "call sessions.reconnect '{{\"thread\":{target}}}'"
    ));
    let fresh_reconnect_id = assert_pending_result(
        stale_reconnect.code,
        &stale_reconnect.json,
        "stale reconnect retry",
    );
    assert_ne!(fresh_reconnect_id, reconnect_id);
    assert_eq!(
        host.session_id(target),
        "fixture-session",
        "stale reconnect must not reopen a replacement ahead of approval"
    );
    assert_eq!(host.pending().len(), 2, "{:?}", host.pending());

    let fresh_options_approval = host.approve(&fresh_options_id, "thread");
    let fresh_options_grant = fresh_options_approval["grant"]["id"]
        .as_str()
        .expect("fresh options grant")
        .to_owned();
    let options_retry = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        options_retry.code,
        Some(0),
        "fresh options approval must allow the replacement binding: {}",
        options_retry.json
    );
    assert!(
        options_retry.json["options"].is_array(),
        "{}",
        options_retry.json
    );

    let fresh_reconnect_approval = host.approve(&fresh_reconnect_id, "thread");
    let fresh_reconnect_grant = fresh_reconnect_approval["grant"]["id"]
        .as_str()
        .expect("fresh reconnect grant")
        .to_owned();
    let reconnect_retry = agent.call(&format!(
        "call sessions.reconnect '{{\"thread\":{target}}}'"
    ));
    assert_eq!(
        reconnect_retry.code,
        Some(0),
        "fresh reconnect approval must allow the replacement binding: {}",
        reconnect_retry.json
    );
    assert_eq!(reconnect_retry.json["status"], "reconnecting");
    wait_marker(&replacement_marker, "session/resume");
    wait_until("replacement thread idle", TIMEOUT, || {
        (host.resolve(target)["state"] == "idle").then_some(())
    });
    assert_eq!(host.session_id(target), "fixture-session");

    host.send(target, "replacement session remains usable");
    wait_until("replacement turn complete", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.len() > replacement_turns))
        .then_some(())
    });
    let repopulated = wait_session_options(&host, target);
    assert_eq!(option_current(&repopulated, "mode"), Some(json!("ask")));
    let options_after_use = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        options_after_use.code,
        Some(0),
        "approved session.options grant remains usable on the reopened replacement: {}",
        options_after_use.json
    );
    assert_eq!(
        option_current(&options_after_use.json, "mode"),
        Some(json!("ask"))
    );
    let final_grants = host.approvals_grants();
    assert_eq!(
        grant_by_id(&final_grants, &fresh_options_grant)["status"],
        "active"
    );
    assert_eq!(
        grant_by_id(&final_grants, &fresh_reconnect_grant)["status"],
        "active"
    );
    assert_eq!(
        grant_by_id(&final_grants, &options_grant_id)["status"],
        "invalidated"
    );
    assert_eq!(
        grant_by_id(&final_grants, &reconnect_grant_id)["status"],
        "invalidated"
    );
}

#[test]
fn failed_connector_switch_preserves_live_session_binding_and_grant() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("preserved-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "preserved-config", &marker);
    install_fixture(
        &host,
        "claude-code",
        &dir_path,
        "failing-config",
        "new-fail",
        "",
    );
    let (agent, _caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.other);
    start_config_session(&host, target, "preserve failed switch session");
    let configure_id = explicit_request(
        &agent,
        "session.configure",
        target,
        "preserved live configure",
    );
    let approval = host.approve(&configure_id, "thread");
    let grant_id = approval["grant"]["id"]
        .as_str()
        .expect("configure grant id")
        .to_owned();
    let changed = agent.call(&format!("session configure {target} mode code"));
    assert_eq!(changed.code, Some(0), "{}", changed.json);
    wait_marker_count(&marker, "config-settled:", 1);
    let marker_before = marker_count(&marker, "config-settled:");

    let switched = owner_json(
        &host.profile,
        &[
            "threads",
            "switch",
            &target.to_string(),
            "claude-code",
            "--no-carry",
        ],
    );
    assert_eq!(switched["cli_change_pending"], true, "{switched}");
    wait_until("failed connector switch settles", TIMEOUT, || {
        let thread = host.summary(target);
        (thread["cli_change_pending"] == false
            && thread["cli_change_error"]
                .as_str()
                .is_some_and(|error| !error.is_empty()))
        .then_some(())
    });
    let after_failure = host.summary(target);
    assert_eq!(after_failure["agent"], "codex");
    assert_eq!(after_failure["session_id"], "fixture-session");
    let grants = host.approvals_grants();
    let grant = grant_by_id(&grants, &grant_id);
    assert_eq!(
        grant["status"], "active",
        "failed switch must preserve the original active grant: {grant}"
    );
    assert!(grant["ended_at"].is_null(), "{grant}");
    assert_eq!(host.status(&configure_id)["grant_status"], "active");
    assert!(
        !host
            .audit()
            .iter()
            .any(|event| event["event"] == "invalidated"),
        "failed switch must not write an invalidation event"
    );
    assert!(host.pending().is_empty());
    let retry = agent.call(&format!("session configure {target} mode ask"));
    assert_eq!(
        retry.code,
        Some(0),
        "the preserved binding grant must keep working: {}",
        retry.json
    );
    assert_eq!(option_current(&retry.json, "mode"), Some(json!("ask")));
    wait_marker_count(&marker, "config-settled:", marker_before + 1);
    assert_eq!(
        grant_by_id(&host.approvals_grants(), &grant_id)["status"],
        "active"
    );
}

#[test]
fn unbound_broad_allow_does_not_authorize_session_options() {
    run_unbound_broad_allow_case(UnboundLiveRoute::Options);
}

#[test]
fn unbound_broad_allow_does_not_authorize_session_configure() {
    run_unbound_broad_allow_case(UnboundLiveRoute::Configure);
}

#[test]
fn unbound_broad_allow_does_not_authorize_sessions_reconnect() {
    run_unbound_broad_allow_case(UnboundLiveRoute::Reconnect);
}

#[derive(Clone, Copy)]
enum UnboundLiveRoute {
    Options,
    Configure,
    Reconnect,
}

impl UnboundLiveRoute {
    fn capability(self) -> &'static str {
        match self {
            Self::Options => "session.options",
            Self::Configure => "session.configure",
            Self::Reconnect => "sessions.reconnect",
        }
    }

    fn args(self, target: u64) -> Vec<String> {
        let thread = target.to_string();
        match self {
            Self::Options => vec!["session".into(), "options".into(), thread],
            Self::Configure => vec![
                "session".into(),
                "configure".into(),
                thread,
                "mode".into(),
                "code".into(),
            ],
            Self::Reconnect => vec!["sessions".into(), "reconnect".into(), thread],
        }
    }
}

fn run_unbound_broad_allow_case(route: UnboundLiveRoute) {
    let context = format!("unbound broad allow {}", route.capability());
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "session.options",
        "session.configure",
        "sessions.reconnect",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("broad-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "broad-config", &marker);
    let target = host.create_thread("codex", &layout.other);
    start_config_session(&host, target, "broad allow target session");
    let issued = host.grant_issue(
        "broad-live",
        &["session.options", "session.configure", "sessions.reconnect"],
    );
    let token = issued["token"].as_str().expect("terminal token").to_owned();
    let terminal_id = issued["grant"]["id"]
        .as_str()
        .expect("terminal grant id")
        .to_owned();
    let requester = format!("terminal:{terminal_id}");
    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let terminal_before = host.terminal_grants();
    let audit_before = host.audit();
    let thread_before = host.thread(target);
    let options_before = owner_json(&host.profile, &["session", "options", &target.to_string()]);
    let marker_before = marker_count(&marker, "config-settled:");

    let args = route.args(target);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, json) = grant_result(&host.profile, &token, &arg_refs);
    let request_id = assert_pending_result(code, &json, &context);
    assert_no_secrets(
        &json,
        &["\"options\"", "choices", "claude-sonnet", "gpt-5", "mode"],
        &context,
    );
    assert_eq!(host.pending().len(), pending_before.len() + 1);
    assert_pending_binding(
        &host,
        &request_id,
        route.capability(),
        target,
        &requester,
        None,
        &context,
    );
    let audit_after = host.audit();
    assert_eq!(audit_after.len(), audit_before.len() + 1);
    assert_eq!(audit_after.last().unwrap()["event"], "requested");
    assert_eq!(
        audit_after.last().unwrap()["request_id"],
        request_id.as_str()
    );
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.terminal_grants(), terminal_before);
    assert_eq!(host.thread(target), thread_before);
    assert_eq!(
        owner_json(&host.profile, &["session", "options", &target.to_string()]),
        options_before,
        "{context}: blocked broad allow changed config"
    );
    assert_eq!(
        marker_count(&marker, "config-settled:"),
        marker_before,
        "{context}: blocked broad allow reached the adapter"
    );

    let (repeat_code, repeat_json) = grant_result(&host.profile, &token, &arg_refs);
    assert_eq!(
        assert_pending_result(repeat_code, &repeat_json, &format!("{context} repeat")),
        request_id
    );
    assert_eq!(host.pending().len(), pending_before.len() + 1);
    assert_eq!(host.audit(), audit_after);

    let approval = host.approve(&request_id, "thread");
    assert_eq!(approval["grant"]["status"], "active");
    assert_eq!(approval["grant"]["capability"], route.capability());
    let (retry_code, retry_json) = grant_result(&host.profile, &token, &arg_refs);
    assert_eq!(
        retry_code,
        Some(0),
        "{context}: exact approval must authorize the route: {retry_json}"
    );
    match route {
        UnboundLiveRoute::Options => {
            assert!(retry_json["options"].is_array(), "{retry_json}");
        }
        UnboundLiveRoute::Configure => {
            assert_eq!(option_current(&retry_json, "mode"), Some(json!("code")));
            wait_marker_count(&marker, "config-settled:", marker_before + 1);
            let owner_options =
                owner_json(&host.profile, &["session", "options", &target.to_string()]);
            assert_eq!(option_current(&owner_options, "mode"), Some(json!("code")));
        }
        UnboundLiveRoute::Reconnect => {
            assert_eq!(retry_json["status"], "already_connected");
        }
    }
}

#[test]
fn pending_live_session_approval_requires_a_bound_session_and_denial_settles() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("pending-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "pending-config", &marker);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let unbound_target = host.create_thread("codex", &layout.other.join("unbound"));
    let missing = 9_999_999_u64;
    let missing_options = explicit_request(
        &agent,
        "session.options",
        missing,
        "missing live session options",
    );
    let unbound_options = explicit_request(
        &agent,
        "session.options",
        unbound_target,
        "unbound live session options",
    );
    let missing_reconnect = explicit_request(
        &agent,
        "sessions.reconnect",
        missing,
        "missing live session reconnect",
    );
    let unbound_configure = explicit_request(
        &agent,
        "session.configure",
        unbound_target,
        "unbound live session configure",
    );
    let denied_request = explicit_request(
        &agent,
        "session.options",
        missing,
        "deny missing live session options",
    );

    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let audit_before = host.audit();
    let approvals_path = host.profile.join("approvals.json");
    let approvals_before = std::fs::read(&approvals_path).expect("seeded approvals bytes");
    for id in [
        &missing_options,
        &unbound_options,
        &missing_reconnect,
        &unbound_configure,
    ] {
        let (code, json) = owner_result(
            &host.profile,
            &["permissions", "approve", id, "--scope", "thread"],
        );
        assert_error_result(
            code,
            &json,
            5,
            "invalid_state",
            -32005,
            &format!("approve unbound live-session request {id}"),
        );
        let unchanged = host.status(id);
        assert_eq!(unchanged["status"], "pending", "{unchanged}");
        assert!(unchanged["grant_id"].is_null(), "{unchanged}");
        assert!(unchanged["grant_status"].is_null(), "{unchanged}");
        assert!(unchanged["decided_at"].is_null(), "{unchanged}");
        assert_eq!(host.pending(), pending_before);
        assert_eq!(host.approvals_grants(), grants_before);
        assert_eq!(host.audit(), audit_before);
        assert_eq!(
            std::fs::read(&approvals_path).expect("approvals bytes after failed approval"),
            approvals_before,
            "failed approval must not change approval storage"
        );
    }

    let denied = host.deny(&denied_request, "thread");
    assert_eq!(denied["request"]["status"], "denied", "{denied}");
    assert!(denied["request"]["decided_at"].is_number(), "{denied}");
    assert!(
        !host
            .pending()
            .iter()
            .any(|request| request["id"] == denied_request.as_str())
    );
    assert_eq!(host.approvals_grants(), grants_before);
    let audit_after_denial = host.audit();
    assert_eq!(audit_after_denial.len(), audit_before.len() + 1);
    assert_eq!(audit_after_denial.last().unwrap()["event"], "denied");
    assert_eq!(
        audit_after_denial.last().unwrap()["request_id"],
        denied_request.as_str()
    );
    let (conflict_code, conflict_json) = owner_result(
        &host.profile,
        &[
            "permissions",
            "approve",
            &denied_request,
            "--scope",
            "thread",
        ],
    );
    assert_error_result(
        conflict_code,
        &conflict_json,
        5,
        "conflict",
        -32003,
        "settled denial must conflict",
    );

    host.send(unbound_target, "bind the previously unbound session");
    wait_until("bound pending target session", TIMEOUT, || {
        let thread = host.summary(unbound_target);
        (thread["status"] == "idle" && thread["session_id"] == "fixture-session").then_some(())
    });
    wait_session_options(&host, unbound_target);
    let approved_options = host.approve(&unbound_options, "thread");
    assert_eq!(
        approved_options["request"]["status"], "approved",
        "{approved_options}"
    );
    assert_eq!(approved_options["grant"]["status"], "active");
    let options = agent.call(&format!(
        "call session.options '{{\"thread\":{unbound_target}}}'"
    ));
    assert_eq!(
        options.code,
        Some(0),
        "the owner can approve the same pending request once its session is bound: {}",
        options.json
    );
    assert!(option_current(&options.json, "mode").is_some());
    assert_eq!(
        pending_request(&host, &unbound_configure)["owning_thread"].as_u64(),
        Some(caller_chat)
    );
}

#[test]
fn hidden_and_missing_live_session_targets_return_equivalent_pending_errors() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("parity-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "parity-config", &marker);
    let (agent, _caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let hidden = host.create_thread("codex", &layout.other);
    host.rename(hidden, "HIDDEN_LIVE_SESSION_TITLE_XYZ");
    start_config_session(&host, hidden, "hidden live session");
    let missing = 9_999_999_u64;
    let cases = [
        (
            "session.options",
            format!("{{\"thread\":{hidden}}}"),
            format!("{{\"thread\":{missing}}}"),
        ),
        (
            "sessions.reconnect",
            format!("{{\"thread\":{hidden}}}"),
            format!("{{\"thread\":{missing}}}"),
        ),
        (
            "session.configure",
            format!("{{\"thread\":{hidden},\"option\":\"mode\",\"value\":\"code\"}}"),
            format!("{{\"thread\":{missing},\"option\":\"mode\",\"value\":\"code\"}}"),
        ),
    ];
    for (operation, hidden_params, missing_params) in cases {
        let hidden_call = agent.call(&format!("call {operation} '{hidden_params}'"));
        let missing_call = agent.call(&format!("call {operation} '{missing_params}'"));
        let hidden_id = assert_pending_result(
            hidden_call.code,
            &hidden_call.json,
            &format!("hidden {operation}"),
        );
        let missing_id = assert_pending_result(
            missing_call.code,
            &missing_call.json,
            &format!("missing {operation}"),
        );
        assert_ne!(hidden_id, missing_id);
        assert!(
            hidden_call.json["error"].get("grant_id").is_none(),
            "{operation}: hidden pending error must not carry grant_id: {}",
            hidden_call.json
        );
        assert!(
            missing_call.json["error"].get("grant_id").is_none(),
            "{operation}: missing pending error must not carry grant_id: {}",
            missing_call.json
        );
        assert_eq!(
            normalize_error(&hidden_call.json),
            normalize_error(&missing_call.json),
            "{operation}: hidden and missing pending responses must match apart from request IDs"
        );
        assert_no_secrets(
            &hidden_call.json,
            &["HIDDEN_LIVE_SESSION_TITLE_XYZ", "\"options\"", "mode"],
            &format!("hidden {operation}"),
        );
        assert_no_secrets(
            &missing_call.json,
            &["HIDDEN_LIVE_SESSION_TITLE_XYZ", "\"options\"", "mode"],
            &format!("missing {operation}"),
        );
    }
}

// ---------------------------------------------------------------------------
// 6.3 common decision order and #17 standing recovery
// ---------------------------------------------------------------------------

#[test]
fn standing_session_options_policy_recovers_after_revoked_exact_grant() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("standing-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "standing-config", &marker);
    let (agent, _caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.child);
    start_config_session(&host, target, "in-scope standing session");
    let request_id = explicit_request(&agent, "session.options", target, "standing exact options");
    let approval = host.approve(&request_id, "thread");
    let grant_id = approval["grant"]["id"]
        .as_str()
        .expect("options grant id")
        .to_owned();
    let allowed = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(allowed.code, Some(0), "{}", allowed.json);
    assert!(option_current(&allowed.json, "mode").is_some());
    owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    let revoked_status = host.status(&request_id);
    assert_eq!(revoked_status["grant_status"], "revoked");

    let blocked = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_error_result(
        blocked.code,
        &blocked.json,
        4,
        "grant_revoked",
        -32013,
        "revoked uncovered session.options",
    );
    assert_eq!(blocked.json["error"]["request_id"], request_id.as_str());
    assert_eq!(blocked.json["error"]["grant_id"], grant_id.as_str());
    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let terminal_before = host.terminal_grants();
    let audit_before = host.audit();
    let thread_before = host.thread(target);

    host.set_policy(&[
        "session.options",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
        "session.options",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let recovered = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        recovered.code,
        Some(0),
        "standing policy must independently authorize the live-session route: {}",
        recovered.json
    );
    assert!(
        option_current(&recovered.json, "mode").is_some(),
        "{}",
        recovered.json
    );
    assert!(recovered.json.get("error").is_none());
    assert_eq!(host.pending(), pending_before);
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.terminal_grants(), terminal_before);
    assert_eq!(host.audit(), audit_before);
    assert_eq!(host.thread(target), thread_before);
    let after = host.status(&request_id);
    assert_eq!(after["grant_status"], "revoked");
    assert_eq!(
        grant_by_id(&host.approvals_grants(), &grant_id)["status"],
        "revoked"
    );
}

#[test]
fn unbound_broad_read_allow_keeps_revoked_exact_read_error() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.read",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("broad-read-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "broad-read-config", &marker);
    let target = host.create_thread("codex", &layout.other);
    host.send(target, "BROAD_REVOKED_READ_SENTINEL");
    wait_until("target transcript", TIMEOUT, || {
        let thread = host.thread(target);
        (thread["status"] == "idle"
            && thread["messages"]
                .to_string()
                .contains("BROAD_REVOKED_READ_SENTINEL"))
        .then_some(())
    });
    let issued = host.grant_issue(
        "broad-reader",
        &[
            "threads.read",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let token = issued["token"].as_str().expect("terminal token").to_owned();
    let terminal_id = issued["grant"]["id"]
        .as_str()
        .expect("terminal grant id")
        .to_owned();
    let (request_code, requested) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "threads.read",
            "--target",
            &target.to_string(),
            "--scope",
            "thread",
            "--reason",
            "broad read exact request",
        ],
    );
    assert_eq!(request_code, Some(0), "{requested}");
    let request_id = requested["request"]["id"]
        .as_str()
        .expect("request id")
        .to_owned();
    assert_pending_binding(
        &host,
        &request_id,
        "threads.read",
        target,
        &format!("terminal:{terminal_id}"),
        None,
        "broad read exact request",
    );
    let approval = host.approve(&request_id, "thread");
    let grant_id = approval["grant"]["id"]
        .as_str()
        .expect("read grant id")
        .to_owned();
    let (read_code, read_json) = grant_result(
        &host.profile,
        &token,
        &["threads", "read", &target.to_string()],
    );
    assert_eq!(read_code, Some(0), "{read_json}");
    assert_eq!(read_json["thread"]["id"].as_u64(), Some(target));
    owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let terminal_before = host.terminal_grants();
    let audit_before = host.audit();
    let thread_before = host.thread(target);

    let (code, json) = grant_result(
        &host.profile,
        &token,
        &["threads", "read", &target.to_string()],
    );
    assert_error_result(
        code,
        &json,
        4,
        "grant_revoked",
        -32013,
        "broad unbound read after exact revocation",
    );
    assert_eq!(json["error"]["request_id"], request_id.as_str());
    assert_eq!(json["error"]["grant_id"], grant_id.as_str());
    assert_no_secrets(
        &json,
        &["BROAD_REVOKED_READ_SENTINEL"],
        "broad unbound revoked read",
    );
    assert_eq!(host.pending(), pending_before);
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.terminal_grants(), terminal_before);
    assert_eq!(host.audit(), audit_before);
    assert_eq!(host.thread(target), thread_before);
}

// ---------------------------------------------------------------------------
// 6.3e persisted record integrity
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CorruptRead {
    ContradictoryActiveRow,
    MissingGrantRow,
    MismatchedBacklink,
    MismatchedFields,
}

impl CorruptRead {
    fn label(self) -> &'static str {
        match self {
            Self::ContradictoryActiveRow => {
                "contradictory active row with absent request grant status"
            }
            Self::MissingGrantRow => "approved active request without grant row",
            Self::MismatchedBacklink => "mismatched grant back-link",
            Self::MismatchedFields => "mismatched grant binding fields",
        }
    }
}

fn lifecycle_events(request: &Value, grant_id: Option<&str>) -> Vec<Value> {
    let created = request["created_at"].as_u64().unwrap_or(1_700_000_000);
    let decided = request["decided_at"].as_u64().unwrap_or(created + 1);
    let status = request["status"].as_str().unwrap_or("pending");
    let mut events = vec![json!({
        "event": "requested",
        "timestamp": created,
        "actor": format!("agent:{}", request["requester"].as_str().unwrap_or("")),
        "request_id": request["id"],
        "requester": request["requester"],
        "capability": request["capability"],
        "target": request["target"],
        "scope": request["scope"],
        "grant_id": null
    })];
    if status == "approved" {
        events.push(json!({
            "event": "approved",
            "timestamp": decided,
            "actor": "user:owner",
            "request_id": request["id"],
            "requester": request["requester"],
            "capability": request["capability"],
            "target": request["target"],
            "scope": request["scope"],
            "grant_id": grant_id
        }));
    } else if status == "denied" {
        events.push(json!({
            "event": "denied",
            "timestamp": decided,
            "actor": "user:owner",
            "request_id": request["id"],
            "requester": request["requester"],
            "capability": request["capability"],
            "target": request["target"],
            "scope": request["scope"],
            "grant_id": null
        }));
    }
    events
}

fn request_record(
    id: &str,
    owning_thread: u64,
    requester: &str,
    capability: &str,
    target: u64,
    status: &str,
    created_at: u64,
    grant_id: Option<&str>,
    grant_status: Option<&str>,
) -> Value {
    json!({
        "id": id,
        "owning_thread": owning_thread,
        "requester": requester,
        "capability": capability,
        "target": target.to_string(),
        "scope": "thread",
        "reason": format!("historical {capability} record"),
        "status": status,
        "created_at": created_at,
        "decided_at": if status == "pending" { Value::Null } else { json!(created_at + 1) },
        "grant_id": grant_id,
        "grant_status": grant_status
    })
}

fn grant_record(
    id: &str,
    request_id: &str,
    requester: &str,
    capability: &str,
    target: u64,
    status: &str,
    issued_at: u64,
) -> Value {
    json!({
        "id": id,
        "request_id": request_id,
        "requester": requester,
        "capability": capability,
        "target": target.to_string(),
        "scope": "thread",
        "status": status,
        "issued_at": issued_at,
        "ended_at": Value::Null
    })
}

#[test]
fn contradictory_active_read_row_with_absent_grant_status_confers_no_authority() {
    run_inconsistent_read_case(CorruptRead::ContradictoryActiveRow);
}

#[test]
fn approved_active_read_request_without_grant_row_confers_no_authority() {
    run_inconsistent_read_case(CorruptRead::MissingGrantRow);
}

#[test]
fn mismatched_read_grant_backlink_confers_no_authority() {
    run_inconsistent_read_case(CorruptRead::MismatchedBacklink);
}

#[test]
fn mismatched_read_grant_fields_confers_no_authority() {
    run_inconsistent_read_case(CorruptRead::MismatchedFields);
}

fn run_inconsistent_read_case(case: CorruptRead) {
    let context = format!("inconsistent store: {}", case.label());
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let release = dir_path.join("integrity.release");
    let marker = dir_path.join("integrity.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "integrity-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let (_agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.other);
    let control = host.create_thread("codex", &layout.other.join("control"));
    host.stop();

    let requester = "opencode";
    let base = 1_700_000_000_u64;
    let control_request_id = "approval-valid-control-read";
    let control_grant_id = "approval-grant-valid-control-read";
    let control_request = request_record(
        control_request_id,
        caller_chat,
        requester,
        "threads.read",
        control,
        "approved",
        base,
        Some(control_grant_id),
        Some("active"),
    );
    let control_grant = grant_record(
        control_grant_id,
        control_request_id,
        requester,
        "threads.read",
        control,
        "active",
        base + 1,
    );

    let action_request_id = "approval-valid-queue-action";
    let action_grant_id = "approval-grant-valid-queue-action";
    let action_request = request_record(
        action_request_id,
        caller_chat,
        requester,
        "queue.list",
        target,
        "approved",
        base + 2,
        Some(action_grant_id),
        Some("active"),
    );
    let action_grant = grant_record(
        action_grant_id,
        action_request_id,
        requester,
        "queue.list",
        target,
        "active",
        base + 3,
    );

    let corrupt_request_id = "approval-corrupt-read";
    let corrupt_grant_id = "approval-grant-corrupt-read";
    let mut requests = vec![control_request.clone(), action_request.clone()];
    let mut grants = vec![control_grant.clone(), action_grant.clone()];
    let mut events = lifecycle_events(&control_request, Some(control_grant_id));
    events.extend(lifecycle_events(&action_request, Some(action_grant_id)));

    let corrupt_request = match case {
        CorruptRead::ContradictoryActiveRow => {
            let request = request_record(
                corrupt_request_id,
                caller_chat,
                requester,
                "threads.read",
                target,
                "approved",
                base + 4,
                Some(corrupt_grant_id),
                None,
            );
            let grant = grant_record(
                corrupt_grant_id,
                corrupt_request_id,
                requester,
                "threads.read",
                target,
                "active",
                base + 5,
            );
            requests.push(request.clone());
            grants.push(grant);
            request
        }
        CorruptRead::MissingGrantRow => {
            let request = request_record(
                corrupt_request_id,
                caller_chat,
                requester,
                "threads.read",
                target,
                "approved",
                base + 4,
                Some("approval-grant-absent"),
                Some("active"),
            );
            requests.push(request.clone());
            request
        }
        CorruptRead::MismatchedBacklink => {
            let other_id = "approval-other-denied-action";
            let other_request = request_record(
                other_id,
                caller_chat,
                requester,
                "queue.list",
                control,
                "denied",
                base + 4,
                None,
                None,
            );
            let request = request_record(
                corrupt_request_id,
                caller_chat,
                requester,
                "threads.read",
                target,
                "approved",
                base + 6,
                Some(corrupt_grant_id),
                Some("active"),
            );
            let grant = grant_record(
                corrupt_grant_id,
                other_id,
                requester,
                "threads.read",
                target,
                "active",
                base + 7,
            );
            requests.push(other_request.clone());
            requests.push(request.clone());
            grants.push(grant);
            events.extend(lifecycle_events(&other_request, None));
            request
        }
        CorruptRead::MismatchedFields => {
            let request = request_record(
                corrupt_request_id,
                caller_chat,
                requester,
                "threads.read",
                target,
                "approved",
                base + 4,
                Some(corrupt_grant_id),
                Some("active"),
            );
            let grant = grant_record(
                corrupt_grant_id,
                corrupt_request_id,
                requester,
                "threads.read",
                control,
                "active",
                base + 5,
            );
            requests.push(request.clone());
            grants.push(grant);
            request
        }
    };
    events.extend(lifecycle_events(&corrupt_request, Some(corrupt_grant_id)));

    let seeded_events = events;
    std::fs::write(
        host.profile.join("approvals.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "requests": requests,
            "grants": grants,
            "events": seeded_events.clone(),
            "session_bindings": {}
        }))
        .expect("serialize integrity approvals"),
    )
    .expect("write integrity approvals");
    host.spawn();
    host.wait_ready();
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "integrity-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let agent = Agent::install(&host, "opencode", "caller-reloaded", "cancel");
    host.send(caller_chat, "cancel the owning chat turn");
    agent.wait_ready();

    assert_eq!(
        host.status(corrupt_request_id)["capability"],
        "threads.read",
        "{context}: corrupted request must stay readable"
    );
    assert_eq!(
        host.status(control_request_id)["status"],
        "approved",
        "{context}"
    );
    assert_eq!(
        host.audit(),
        seeded_events,
        "{context}: seeded audit must load unchanged"
    );
    assert!(host.pending().is_empty(), "{context}");

    host.send(target, "hold integrity protected turn");
    wait_running(
        &host,
        target,
        &marker,
        "prompt:hold integrity protected turn",
    );
    let sentinel = "SECRET_INTEGRITY_QUEUE_XYZ";
    let queued = host.send(target, sentinel);
    assert_eq!(queued["status"], "queued", "{context}: {queued}");
    let entry = queued["queue_entry"].as_u64().expect("queue entry id");
    let thread_before = host.thread(target);
    assert_eq!(
        queue_entries(&thread_before["queue"]),
        vec![(entry, sentinel.to_owned())],
        "{context}"
    );

    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let terminal_before = host.terminal_grants();
    let audit_before = host.audit();
    let approvals_path = host.profile.join("approvals.json");
    let approvals_before = std::fs::read(&approvals_path).expect("approvals before calls");

    let direct = agent.read(target);
    assert_eq!(
        direct.code,
        Some(4),
        "{context}: direct read: expected exit 4, got {}",
        direct.json
    );
    assert_eq!(
        json_error_code(&direct.json),
        "permission_denied",
        "{context}: direct read: {}",
        direct.json
    );
    assert_no_secrets(
        &direct.json,
        &[sentinel],
        &format!("{context}: direct read"),
    );
    let protected = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_eq!(
        protected.code,
        Some(4),
        "{context}: protected queue read: expected exit 4, got {}",
        protected.json
    );
    assert_eq!(
        json_error_code(&protected.json),
        "permission_denied",
        "{context}: protected queue read: {}",
        protected.json
    );
    assert_no_secrets(
        &protected.json,
        &[sentinel],
        &format!("{context}: protected queue read"),
    );

    let control_read = agent.read(control);
    assert_eq!(
        control_read.code,
        Some(0),
        "{context}: valid control grant must stay usable: {}",
        control_read.json
    );
    assert_eq!(control_read.json["thread"]["id"].as_u64(), Some(control));
    assert_eq!(
        host.pending(),
        pending_before,
        "{context}: failed reads changed pending requests"
    );
    assert_eq!(
        host.approvals_grants(),
        grants_before,
        "{context}: failed reads changed approval grants"
    );
    assert_eq!(
        host.terminal_grants(),
        terminal_before,
        "{context}: failed reads changed terminal grants"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "{context}: failed reads changed the approval audit"
    );
    assert_eq!(
        host.thread(target),
        thread_before,
        "{context}: failed reads changed the target chat"
    );
    assert_eq!(
        std::fs::read(&approvals_path).expect("approvals after calls"),
        approvals_before,
        "{context}: implicit invocation must leave approval storage unchanged"
    );
    let _ = std::fs::write(&release, b"release");
}

#[test]
fn legacy_live_session_grant_without_private_binding_invalidates_on_first_use() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let mut host = Host::start(dir);
    host.set_policy(&[
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("legacy-live-config.marker");
    install_config_fixture(&host, "codex", &dir_path, "legacy-live-config", &marker);
    let (_agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.other);
    start_config_session(&host, target, "legacy live session seed");
    host.stop();

    let request_id = "approval-legacy-live-session";
    let grant_id = "approval-grant-legacy-live-session";
    let base = 1_700_000_000_u64;
    let request = request_record(
        request_id,
        caller_chat,
        "opencode",
        "session.options",
        target,
        "approved",
        base,
        Some(grant_id),
        Some("active"),
    );
    let grant = grant_record(
        grant_id,
        request_id,
        "opencode",
        "session.options",
        target,
        "active",
        base + 1,
    );
    let seeded_events = lifecycle_events(&request, Some(grant_id));
    std::fs::write(
        host.profile.join("approvals.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "requests": [request],
            "grants": [grant],
            "events": seeded_events.clone(),
            "session_bindings": {}
        }))
        .expect("serialize legacy live-session approvals"),
    )
    .expect("write legacy live-session approvals");
    host.spawn();
    host.wait_ready();
    let agent = Agent::install(&host, "opencode", "caller-reloaded", "cancel");
    host.send(caller_chat, "cancel the owning chat turn");
    agent.wait_ready();

    let historical_status = host.status(request_id);
    assert_eq!(
        historical_status["status"], "approved",
        "historical request must stay readable: {historical_status}"
    );
    assert!(
        matches!(
            historical_status["grant_status"].as_str(),
            Some("active" | "invalidated")
        ),
        "historical request must stay active or be eagerly invalidated: {historical_status}"
    );
    let historical_grant = grant_by_id(&host.approvals_grants(), grant_id).clone();
    assert!(
        matches!(
            historical_grant["status"].as_str(),
            Some("active" | "invalidated")
        ),
        "historical grant must stay active or be eagerly invalidated: {historical_grant}"
    );
    let audit_before_retry = host.audit();
    assert!(
        audit_before_retry.starts_with(&seeded_events),
        "legacy startup must preserve the saved audit prefix: {audit_before_retry:?}"
    );

    let first = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    let fresh_id = assert_pending_result(
        first.code,
        &first.json,
        "legacy live-session grant without private binding",
    );
    assert_ne!(
        fresh_id, request_id,
        "legacy approval must not be silently bound to the live session"
    );
    assert_no_secrets(
        &first.json,
        &["\"options\"", "choices", "mode"],
        "legacy live-session first use",
    );
    let old_request = host.status(request_id);
    assert_eq!(old_request["status"], "approved", "{old_request}");
    assert_eq!(old_request["grant_status"], "invalidated", "{old_request}");
    let old_grant = grant_by_id(&host.approvals_grants(), grant_id).clone();
    assert_eq!(old_grant["status"], "invalidated", "{old_grant}");
    assert!(!old_grant["ended_at"].is_null(), "{old_grant}");
    let audit = host.audit();
    let invalidations = audit
        .iter()
        .filter(|event| {
            event["event"] == "invalidated"
                && event["request_id"] == request_id
                && event["grant_id"] == grant_id
        })
        .count();
    assert_eq!(
        invalidations, 1,
        "legacy active grant must end through one invalidation event: {audit:?}"
    );
    assert_pending_binding(
        &host,
        &fresh_id,
        "session.options",
        target,
        "opencode",
        Some(caller_chat),
        "legacy live-session fresh request",
    );
    let approved = host.approve(&fresh_id, "thread");
    assert_eq!(approved["grant"]["status"], "active");
    let retry = agent.call(&format!("call session.options '{{\"thread\":{target}}}'"));
    assert_eq!(
        retry.code,
        Some(0),
        "fresh approved live-session request must work: {}",
        retry.json
    );
    assert!(retry.json["options"].is_array(), "{}", retry.json);
    let final_audit = host.audit();
    assert_eq!(
        final_audit
            .iter()
            .filter(|event| {
                event["event"] == "invalidated"
                    && event["request_id"] == request_id
                    && event["grant_id"] == grant_id
            })
            .count(),
        1,
        "legacy grant must be invalidated exactly once"
    );
}

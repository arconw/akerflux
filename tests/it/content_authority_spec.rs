//! Independent integration tests for issue #17 Wave 6.2: independent content
//! authorization on queue, diff, fork and move routes.
//!
//! Oracle: `.agents/waves/wave-6/6.2/spec.md` and `tester-brief.md`, plus the
//! public CLI/API. Every scenario uses an isolated profile under
//! `.tmp/akerflux-acp/17-content-authority`, synthetic credentials and the
//! existing ACP fixture.
//!
//! Run:
//!   cargo test --test content_authority_spec -- --test-threads=1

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
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/17-content-authority");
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

fn assert_pending_call(call: &AgentCall, context: &str) -> String {
    assert_pending_result(call.code, &call.json, context)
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

fn assert_permission_denied_result(code: Option<i32>, json: &Value, context: &str) {
    assert_eq!(code, Some(4), "{context}: expected exit 4, got {json}");
    assert_eq!(
        json_error_code(json),
        "permission_denied",
        "{context}: {json}"
    );
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn make_dir(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).expect("create directory");
    std::fs::canonicalize(path).expect("canonical directory")
}

fn seed_git_workspace(path: &Path, sentinel: &str) {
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
    std::fs::write(path.join("tracked.txt"), format!("one\n{sentinel}\n")).expect("modified file");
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

    fn grant_issue(&self, caller: &str, allows: &[&str]) -> Value {
        let mut args = vec!["grant", "issue", "--caller", caller];
        for allow in allows {
            args.push("--allow");
            args.push(allow);
        }
        owner_json(&self.profile, &args)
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

    fn threads_list(&self) -> Value {
        owner_json(&self.profile, &["threads", "list"])
    }

    fn rename(&self, thread: u64, title: &str) {
        owner_json(
            &self.profile,
            &["threads", "rename", &thread.to_string(), title],
        );
    }

    fn diff_get(&self, thread: u64) -> Value {
        owner_json(
            &self.profile,
            &["call", "diff.get", &format!("{{\"thread\":{thread}}}")],
        )
    }

    fn refresh_diff(&self, thread: u64) -> Value {
        owner_json(
            &self.profile,
            &["call", "diff.refresh", &format!("{{\"thread\":{thread}}}")],
        );
        wait_until("owner diff snapshot", TIMEOUT, || {
            let value = self.diff_get(thread);
            (value["diff"]["loading"] == false
                && value["diff"]["files"]
                    .as_array()
                    .is_some_and(|files| !files.is_empty()))
            .then_some(value["diff"].clone())
        })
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

fn pending_request(host: &Host, id: &str) -> Value {
    host.pending()
        .into_iter()
        .find(|request| request["id"] == id)
        .unwrap_or_else(|| panic!("request {id} is not pending: {:?}", host.pending()))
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

fn assert_no_secrets(json: &Value, secrets: &[&str], context: &str) {
    let text = json.to_string();
    for secret in secrets {
        assert!(
            !text.contains(secret),
            "{context}: response disclosed {secret}: {json}"
        );
    }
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
            })
        })
        .collect();
    json!({
        "threads": threads,
        "selection": listing["selection"],
    })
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

fn wait_marker(marker: &Path, needle: &str) {
    wait_until("prompt marker", TIMEOUT, || {
        let text = std::fs::read_to_string(marker).ok()?;
        text.contains(needle).then_some(())
    });
}

fn wait_running(host: &Host, thread: u64, marker: &Path, needle: &str) {
    wait_until("running fixture turn", TIMEOUT, || {
        (host.thread(thread)["status"] == "running").then_some(())
    });
    wait_marker(marker, needle);
}

fn wait_completed_turn(host: &Host, thread: u64) {
    wait_until("completed fixture turn", TIMEOUT, || {
        let thread = host.thread(thread);
        (thread["status"] == "idle"
            && thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| !turns.is_empty()))
        .then_some(())
    });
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

fn install_cancel_proxy(
    host: &Host,
    agent_id: &str,
    directory: &Path,
    marker: &Path,
    release: &Path,
) -> PathBuf {
    let proxy_dir = directory.join("cancel-proxy");
    std::fs::create_dir_all(&proxy_dir).expect("proxy directory");
    let cancels = proxy_dir.join("cancels");
    let proxy = directory.join("cancel-proxy.sh");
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
    host.configure(agent_id, &proxy);
    cancels
}

fn count_cancellations(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == "cancel")
        .count()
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
        Self::install_with_probe(host, agent_id, name, mode, None)
    }

    fn install_with_probe(
        host: &Host,
        agent_id: &str,
        name: &str,
        mode: &str,
        probe: Option<&Path>,
    ) -> Self {
        let dir = host.profile.join(format!("agent-{name}"));
        std::fs::create_dir_all(&dir).expect("agent dir");
        let script = dir.join("agent.sh");
        let probe_line = probe.map_or_else(String::new, |path| {
            format!(
                "printf 'caller=%s grant=%s\\n' \"${{AKERFLUX_CALLER:-}}\" \"${{AKERFLUX_GRANT:+present}}\" > {}\n",
                shell_quote(&path.display().to_string())
            )
        });
        let body = format!(
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nLOOP=$!\n{probe_line}'{fixture}' --mode {mode} \"$@\"\ncode=$?\nkill \"$LOOP\" 2>/dev/null\nwait \"$LOOP\" 2>/dev/null\nexit \"$code\"\n",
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
    root: PathBuf,
    repo: PathBuf,
    child: PathBuf,
    deep: PathBuf,
    other: PathBuf,
}

fn tree(dir: &Path) -> Tree {
    let root = dir.join("tree");
    let repo = root.join("repo");
    let child = repo.join("child");
    let deep = repo.join("sub").join("deep");
    let other = root.join("other");
    for path in [&repo, &child, &deep, &other] {
        std::fs::create_dir_all(path).expect("create tree");
    }
    Tree {
        root,
        repo,
        child,
        deep,
        other,
    }
}

// ---------------------------------------------------------------------------
// 6.2a-c: unbound capability-wide allows need exact action then read
// ---------------------------------------------------------------------------

#[test]
fn unbound_capability_allows_request_exact_action_then_exact_read() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    let capabilities = [
        "queue.list",
        "queue.edit",
        "queue.remove",
        "queue.send_now",
        "diff.get",
        "diff.refresh",
        "threads.fork",
        "threads.read",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ];
    host.set_policy(&capabilities);
    let grant = host.grant_issue("unbound-content", &capabilities);
    let token = grant["token"].as_str().expect("grant token").to_owned();
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    let requester = format!("terminal:{grant_id}");

    let release = dir_path.join("target.release");
    let marker = dir_path.join("target.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );

    // A completed turn for the fork target.
    let fork_workspace = make_dir(&layout.root.join("fork-workspace"));
    let fork_target = host.create_thread("codex", &fork_workspace);
    std::fs::write(&release, b"seed release").expect("seed release");
    host.send(fork_target, "prefix seed prompt for unbound fork");
    wait_completed_turn(&host, fork_target);
    let fork_anchor = host.read(fork_target)["anchors"][0]["id"]
        .as_u64()
        .expect("fork anchor");

    // A cached dirty diff for the diff target.
    let diff_workspace = layout.root.join("diff-workspace");
    seed_git_workspace(&diff_workspace, "SECRET_DIFF_LINE_UNBOUND_XYZ");
    let diff_target = host.create_thread("codex", &diff_workspace);
    host.refresh_diff(diff_target);
    let owner_diff = host.diff_get(diff_target);
    assert!(
        owner_diff["diff"]
            .to_string()
            .contains("SECRET_DIFF_LINE_UNBOUND_XYZ"),
        "owner diff fixture must contain protected data: {owner_diff}"
    );

    // A held active turn with two queued prompts for the queue target.
    std::fs::remove_file(&release).expect("hold target prompts");
    let queue_workspace = make_dir(&layout.root.join("queue-workspace"));
    let queue_target = host.create_thread("codex", &queue_workspace);
    host.send(queue_target, "hold active unbound queue turn");
    wait_running(
        &host,
        queue_target,
        &marker,
        "prompt:hold active unbound queue turn",
    );
    let queue_one = host.send(queue_target, "SECRET_UNBOUND_QUEUE_ALPHA_XYZ");
    assert_eq!(queue_one["status"], "queued", "{queue_one}");
    let queue_two = host.send(queue_target, "SECRET_UNBOUND_QUEUE_BETA_XYZ");
    assert_eq!(queue_two["status"], "queued", "{queue_two}");
    let queue_snapshot = host.thread(queue_target);

    // queue.list: seed and approve the exact action before the first read so
    // the missing transcript gate is reached even under a broad action allow.
    let params = format!("{{\"thread\":{queue_target}}}");
    let (code, requested) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "queue.list",
            "--target",
            &queue_target.to_string(),
            "--scope",
            "thread",
            "--reason",
            "unbound queue list exact action",
        ],
    );
    assert_eq!(
        code,
        Some(0),
        "explicit unbound queue.list action request failed: {requested}"
    );
    let action_id = requested["request"]["id"]
        .as_str()
        .expect("queue.list action request id")
        .to_owned();
    assert_pending_binding(
        &host,
        &action_id,
        "queue.list",
        queue_target,
        &requester,
        None,
        "unbound queue.list action",
    );
    assert_no_secrets(
        &requested,
        &[
            "SECRET_UNBOUND_QUEUE_ALPHA_XYZ",
            "SECRET_UNBOUND_QUEUE_BETA_XYZ",
        ],
        "explicit unbound queue.list action request",
    );
    assert_eq!(host.pending().len(), 1);
    assert_eq!(host.thread(queue_target)["queue"], queue_snapshot["queue"]);
    host.approve(&action_id, "thread");

    let (code, json) = grant_result(&host.profile, &token, &["call", "queue.list", &params]);
    let read_id = assert_pending_result(code, &json, "unbound queue.list read");
    assert_ne!(read_id, action_id);
    assert_pending_binding(
        &host,
        &read_id,
        "threads.read",
        queue_target,
        &requester,
        None,
        "unbound queue.list read",
    );
    assert_no_secrets(
        &json,
        &[
            "SECRET_UNBOUND_QUEUE_ALPHA_XYZ",
            "SECRET_UNBOUND_QUEUE_BETA_XYZ",
        ],
        "blocked unbound queue.list after action approval",
    );
    let (code, repeated) = grant_result(&host.profile, &token, &["call", "queue.list", &params]);
    assert_eq!(
        assert_pending_result(code, &repeated, "repeated unbound queue.list read"),
        read_id,
        "the pending read request is reused"
    );
    assert_eq!(host.pending().len(), 1);
    assert_eq!(host.thread(queue_target)["queue"], queue_snapshot["queue"]);

    host.approve(&read_id, "thread");
    let (code, listed) = grant_result(&host.profile, &token, &["call", "queue.list", &params]);
    assert_eq!(
        code,
        Some(0),
        "approved unbound queue.list failed: {listed}"
    );
    assert_eq!(
        queue_entries(&listed["queue"]),
        vec![
            (
                queue_one["queue_entry"].as_u64().expect("queue entry"),
                "SECRET_UNBOUND_QUEUE_ALPHA_XYZ".to_owned()
            ),
            (
                queue_two["queue_entry"].as_u64().expect("queue entry"),
                "SECRET_UNBOUND_QUEUE_BETA_XYZ".to_owned()
            ),
        ]
    );

    // diff.get: distinct target, fresh action and read gates.
    let diff_params = format!("{{\"thread\":{diff_target}}}");
    let (code, json) = grant_result(&host.profile, &token, &["call", "diff.get", &diff_params]);
    let diff_action = assert_pending_result(code, &json, "unbound diff.get action");
    assert_pending_binding(
        &host,
        &diff_action,
        "diff.get",
        diff_target,
        &requester,
        None,
        "unbound diff.get action",
    );
    assert_no_secrets(
        &json,
        &["SECRET_DIFF_LINE_UNBOUND_XYZ"],
        "blocked unbound diff.get",
    );
    host.approve(&diff_action, "thread");
    let (code, json) = grant_result(&host.profile, &token, &["call", "diff.get", &diff_params]);
    let diff_read = assert_pending_result(code, &json, "unbound diff.get read");
    assert_pending_binding(
        &host,
        &diff_read,
        "threads.read",
        diff_target,
        &requester,
        None,
        "unbound diff.get read",
    );
    assert_no_secrets(
        &json,
        &["SECRET_DIFF_LINE_UNBOUND_XYZ"],
        "blocked unbound diff.get after action approval",
    );
    host.approve(&diff_read, "thread");
    let (code, snapshot) = grant_result(&host.profile, &token, &["call", "diff.get", &diff_params]);
    assert_eq!(
        code,
        Some(0),
        "approved unbound diff.get failed: {snapshot}"
    );
    assert!(
        snapshot["diff"]
            .to_string()
            .contains("SECRET_DIFF_LINE_UNBOUND_XYZ"),
        "approved diff.get returns the protected snapshot: {snapshot}"
    );

    // diff.refresh is a separate action gate even when the exact read grant
    // for the same target and requester already exists.
    let (code, json) = grant_result(
        &host.profile,
        &token,
        &["call", "diff.refresh", &diff_params],
    );
    let refresh_action = assert_pending_result(code, &json, "unbound diff.refresh action");
    assert_pending_binding(
        &host,
        &refresh_action,
        "diff.refresh",
        diff_target,
        &requester,
        None,
        "unbound diff.refresh action",
    );
    assert_no_secrets(
        &json,
        &["SECRET_DIFF_LINE_UNBOUND_XYZ"],
        "blocked unbound diff.refresh action",
    );
    host.approve(&refresh_action, "thread");
    let (code, refreshed) = grant_result(
        &host.profile,
        &token,
        &["call", "diff.refresh", &diff_params],
    );
    assert_eq!(
        code,
        Some(0),
        "approved unbound diff.refresh with exact read grant failed: {refreshed}"
    );
    assert!(refreshed["loading"].is_boolean(), "{refreshed}");

    // threads.fork: blocked before both approvals leaves selection and count.
    let fork_params =
        format!("{{\"thread\":{fork_target},\"anchor\":{fork_anchor},\"title\":\"UNBOUND_FORK\"}}");
    let before_fork = thread_view(&host);
    let (code, json) = grant_result(
        &host.profile,
        &token,
        &["call", "threads.fork", &fork_params],
    );
    let fork_action = assert_pending_result(code, &json, "unbound threads.fork action");
    assert_pending_binding(
        &host,
        &fork_action,
        "threads.fork",
        fork_target,
        &requester,
        None,
        "unbound threads.fork action",
    );
    assert_eq!(
        thread_view(&host),
        before_fork,
        "pending fork created or selected a chat"
    );
    host.approve(&fork_action, "thread");
    let (code, json) = grant_result(
        &host.profile,
        &token,
        &["call", "threads.fork", &fork_params],
    );
    let fork_read = assert_pending_result(code, &json, "unbound threads.fork read");
    assert_pending_binding(
        &host,
        &fork_read,
        "threads.read",
        fork_target,
        &requester,
        None,
        "unbound threads.fork read",
    );
    assert_eq!(
        thread_view(&host),
        before_fork,
        "fork waiting on read approval changed chats"
    );
    host.approve(&fork_read, "thread");
    let (code, forked) = grant_result(
        &host.profile,
        &token,
        &["call", "threads.fork", &fork_params],
    );
    assert_eq!(code, Some(0), "approved unbound fork failed: {forked}");
    let forked_id = forked["thread"]["id"].as_u64().expect("forked id");
    assert_ne!(forked_id, fork_target);
    assert_eq!(forked["thread"]["title"], "UNBOUND_FORK");
    let after_fork = thread_view(&host);
    assert_eq!(
        after_fork["threads"].as_array().map(Vec::len),
        before_fork["threads"]
            .as_array()
            .map(|threads| threads.len() + 1)
    );
    assert_eq!(after_fork["selection"].as_u64(), Some(forked_id));

    let _ = std::fs::write(&release, b"release");
}

#[test]
fn unbound_send_now_requires_exact_read_after_seeded_action() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    let capabilities = [
        "queue.send_now",
        "threads.read",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ];
    host.set_policy(&capabilities);
    let grant = host.grant_issue("unbound-send-now", &capabilities);
    let token = grant["token"].as_str().expect("grant token").to_owned();
    let grant_id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
    let requester = format!("terminal:{grant_id}");
    let release = dir_path.join("send-now.release");
    let marker = dir_path.join("send-now.marker");
    let cancels = install_cancel_proxy(&host, "codex", &dir_path, &marker, &release);
    let workspace = make_dir(&layout.root.join("send-now-workspace"));
    let target = host.create_thread("codex", &workspace);
    host.send(target, "hold active unbound send now turn");
    wait_running(
        &host,
        target,
        &marker,
        "prompt:hold active unbound send now turn",
    );
    let one = host.send(target, "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ");
    let two = host.send(target, "SECRET_UNBOUND_SEND_NOW_BETA_XYZ");
    assert_eq!(one["status"], "queued", "{one}");
    assert_eq!(two["status"], "queued", "{two}");
    let entry_one = one["queue_entry"].as_u64().expect("queue entry one");
    let entry_two = two["queue_entry"].as_u64().expect("queue entry two");
    let before = host.thread(target);
    assert_eq!(
        queue_entries(&before["queue"]),
        vec![
            (entry_one, "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ".to_owned()),
            (entry_two, "SECRET_UNBOUND_SEND_NOW_BETA_XYZ".to_owned()),
        ]
    );
    assert_eq!(
        count_cancellations(&cancels),
        0,
        "no cancellation before unbound Send now"
    );

    // Seed and approve the exact action before the first attempt so the
    // transcript gate is exercised independently of broad action policy.
    let (code, requested) = grant_result(
        &host.profile,
        &token,
        &[
            "permissions",
            "request",
            "--capability",
            "queue.send_now",
            "--target",
            &target.to_string(),
            "--scope",
            "thread",
            "--reason",
            "unbound Send now exact action",
        ],
    );
    assert_eq!(
        code,
        Some(0),
        "explicit unbound queue.send_now action request failed: {requested}"
    );
    let action_id = requested["request"]["id"]
        .as_str()
        .expect("send_now action request id")
        .to_owned();
    assert_pending_binding(
        &host,
        &action_id,
        "queue.send_now",
        target,
        &requester,
        None,
        "unbound queue.send_now action",
    );
    assert_no_secrets(
        &requested,
        &[
            "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ",
            "SECRET_UNBOUND_SEND_NOW_BETA_XYZ",
        ],
        "explicit unbound queue.send_now action request",
    );
    assert_eq!(host.pending().len(), 1);
    assert_eq!(host.thread(target)["queue"], before["queue"]);
    assert_eq!(host.thread(target)["active_turn"], before["active_turn"]);
    assert_eq!(
        host.thread(target)["pending_send_now"],
        before["pending_send_now"]
    );
    assert_eq!(count_cancellations(&cancels), 0);
    host.approve(&action_id, "thread");
    assert_eq!(host.pending().len(), 0);

    let params = format!("{{\"thread\":{target},\"entry\":{entry_one}}}");
    let (code, json) = grant_result(&host.profile, &token, &["call", "queue.send_now", &params]);
    let read_id = assert_pending_result(code, &json, "unbound queue.send_now read");
    assert_ne!(read_id, action_id);
    assert_pending_binding(
        &host,
        &read_id,
        "threads.read",
        target,
        &requester,
        None,
        "unbound queue.send_now read",
    );
    assert_no_secrets(
        &json,
        &[
            "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ",
            "SECRET_UNBOUND_SEND_NOW_BETA_XYZ",
        ],
        "blocked unbound queue.send_now",
    );
    assert_eq!(host.pending().len(), 1);
    let current = host.thread(target);
    assert_eq!(
        current["queue"], before["queue"],
        "blocked Send now changed queue"
    );
    assert_eq!(
        current["active_turn"], before["active_turn"],
        "blocked Send now changed active turn"
    );
    assert_eq!(
        current["pending_send_now"], before["pending_send_now"],
        "blocked Send now changed handoff"
    );
    assert_eq!(
        current["status"], before["status"],
        "blocked Send now changed status"
    );
    assert_eq!(
        current["completed_turns"], before["completed_turns"],
        "blocked Send now changed completed turns"
    );
    assert_eq!(
        count_cancellations(&cancels),
        0,
        "blocked Send now sent a cancellation"
    );
    let (code, repeated) =
        grant_result(&host.profile, &token, &["call", "queue.send_now", &params]);
    assert_eq!(
        assert_pending_result(code, &repeated, "repeated unbound queue.send_now read"),
        read_id,
        "the pending read request is reused for Send now"
    );
    assert_eq!(host.pending().len(), 1);

    host.approve(&read_id, "thread");
    let (code, sent_now) =
        grant_result(&host.profile, &token, &["call", "queue.send_now", &params]);
    assert_eq!(
        code,
        Some(0),
        "approved unbound queue.send_now failed: {sent_now}"
    );
    assert_eq!(sent_now["status"], "accepted", "{sent_now}");
    assert_eq!(
        queue_entries(&sent_now["queue"]),
        vec![
            (entry_one, "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ".to_owned()),
            (entry_two, "SECRET_UNBOUND_SEND_NOW_BETA_XYZ".to_owned()),
        ]
    );
    let cancelling = host.thread(target);
    assert_eq!(cancelling["status"], "cancelling");
    assert_eq!(cancelling["pending_send_now"].as_u64(), Some(entry_one));
    assert_eq!(cancelling["active_turn"]["id"], before["active_turn"]["id"]);
    assert_eq!(cancelling["active_turn"]["cancel_requested"], true);
    wait_until(
        "unbound Send now cancellation reaches adapter",
        TIMEOUT,
        || (count_cancellations(&cancels) == 1).then_some(()),
    );

    std::fs::write(&release, b"release active turn").expect("release active turn");
    let after = wait_until(
        "selected and following unbound prompts dispatched in FIFO order",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let cancelled = thread["completed_turns"].as_array().is_some_and(|turns| {
                turns
                    .first()
                    .is_some_and(|turn| turn["outcome"] == "cancelled")
            });
            let alpha = user_prompt_count(&thread, "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ");
            let beta = user_prompt_count(&thread, "SECRET_UNBOUND_SEND_NOW_BETA_XYZ");
            let queue_empty = thread["queue"].as_array().is_none_or(Vec::is_empty);
            let completed = thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.len() == 3);
            (cancelled
                && alpha == 1
                && beta == 1
                && queue_empty
                && completed
                && thread["status"] == "idle")
                .then_some(thread)
        },
    );
    assert_eq!(
        user_prompt_count(&after, "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ"),
        1,
        "the selected unbound prompt runs once: {after}"
    );
    assert_eq!(
        user_prompt_count(&after, "SECRET_UNBOUND_SEND_NOW_BETA_XYZ"),
        1,
        "the unselected unbound prompt runs once after FIFO: {after}"
    );
    let prompt_order: Vec<&str> = after["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["kind"] == "user")
                .filter_map(|message| message["text"].as_str())
                .filter(|text| {
                    matches!(
                        *text,
                        "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ" | "SECRET_UNBOUND_SEND_NOW_BETA_XYZ"
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        prompt_order,
        vec![
            "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ",
            "SECRET_UNBOUND_SEND_NOW_BETA_XYZ",
        ],
        "the selected unbound prompt runs before the following FIFO prompt: {after}"
    );
    let outcomes: Vec<String> = after["completed_turns"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|turn| turn["outcome"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        outcomes,
        vec!["cancelled", "completed", "completed"],
        "one cancellation then both queued prompts complete: {after}"
    );
    let marker_text = std::fs::read_to_string(&marker).unwrap_or_default();
    let dispatched: Vec<&str> = marker_text
        .lines()
        .filter_map(|line| line.strip_prefix("prompt:"))
        .filter(|prompt| prompt.starts_with("SECRET_UNBOUND_SEND_NOW_"))
        .collect();
    assert_eq!(
        dispatched,
        vec![
            "SECRET_UNBOUND_SEND_NOW_ALPHA_XYZ",
            "SECRET_UNBOUND_SEND_NOW_BETA_XYZ",
        ],
        "the adapter receives both prompts once in FIFO order: {marker_text}"
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "only the authorized unbound Send now cancelled the turn"
    );
}

// ---------------------------------------------------------------------------
// 6.2b: chat-bound action/read separation and in/out-of-scope read rules
// ---------------------------------------------------------------------------

#[test]
fn chat_bound_action_then_exact_read_and_out_of_scope_broad_read_allow() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "queue.list",
        "queue.edit",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let release = dir_path.join("codex.release");
    let marker = dir_path.join("codex.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);

    let in_scope = host.create_thread("codex", &layout.child);
    let out_scope = host.create_thread("codex", &layout.other);
    let standing = host.create_thread("codex", &layout.deep);
    host.send(in_scope, "hold in scope protected turn");
    host.send(out_scope, "hold out scope protected turn");
    wait_running(
        &host,
        in_scope,
        &marker,
        "prompt:hold in scope protected turn",
    );
    wait_running(
        &host,
        out_scope,
        &marker,
        "prompt:hold out scope protected turn",
    );
    let in_entry = host.send(in_scope, "SECRET_IN_SCOPE_QUEUE_XYZ")["queue_entry"]
        .as_u64()
        .expect("in-scope queue entry");
    let out_entry = host.send(out_scope, "SECRET_OUT_SCOPE_QUEUE_XYZ")["queue_entry"]
        .as_u64()
        .expect("out-of-scope queue entry");
    let _ = out_entry;

    // In-scope caller without standing read authority: exact action, then exact read.
    let listed = agent.call(&format!("call queue.list '{{\"thread\":{in_scope}}}'"));
    let action_id = assert_pending_call(&listed, "in-scope queue.list action");
    assert_pending_binding(
        &host,
        &action_id,
        "queue.list",
        in_scope,
        "opencode",
        Some(caller_chat),
        "in-scope queue.list action",
    );
    assert_no_secrets(
        &listed.json,
        &["SECRET_IN_SCOPE_QUEUE_XYZ"],
        "blocked in-scope list",
    );
    assert_eq!(host.pending().len(), 1);
    let repeated = agent.call(&format!("call queue.list '{{\"thread\":{in_scope}}}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated in-scope action"),
        action_id
    );
    host.approve(&action_id, "thread");

    let blocked = agent.call(&format!("call queue.list '{{\"thread\":{in_scope}}}'"));
    let read_id = assert_pending_call(&blocked, "in-scope queue.list read");
    assert_ne!(read_id, action_id);
    assert_pending_binding(
        &host,
        &read_id,
        "threads.read",
        in_scope,
        "opencode",
        Some(caller_chat),
        "in-scope queue.list read",
    );
    assert_no_secrets(
        &blocked.json,
        &["SECRET_IN_SCOPE_QUEUE_XYZ"],
        "blocked in-scope list after action approval",
    );
    let repeated = agent.call(&format!("call queue.list '{{\"thread\":{in_scope}}}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated in-scope read"),
        read_id,
        "read request is reused"
    );
    assert_eq!(host.pending().len(), 1);
    host.approve(&read_id, "thread");

    let allowed = agent.call(&format!("call queue.list '{{\"thread\":{in_scope}}}'"));
    assert_eq!(
        allowed.code,
        Some(0),
        "approved in-scope list failed: {}",
        allowed.json
    );
    assert_eq!(
        queue_entries(&allowed.json["queue"]),
        vec![(in_entry, "SECRET_IN_SCOPE_QUEUE_XYZ".to_owned())]
    );

    // A same-target read grant does not satisfy another action capability.
    let before_edit = host.thread(in_scope)["queue"].clone();
    let edit_blocked = agent.call(&format!(
        "call queue.edit '{{\"thread\":{in_scope},\"entry\":{in_entry},\"text\":\"READ_DOES_NOT_AUTHORIZE_EDIT\"}}'"
    ));
    let edit_action = assert_pending_call(&edit_blocked, "read alone leaves queue.edit pending");
    assert_pending_binding(
        &host,
        &edit_action,
        "queue.edit",
        in_scope,
        "opencode",
        Some(caller_chat),
        "queue.edit action after read approval",
    );
    assert_no_secrets(
        &edit_blocked.json,
        &["SECRET_IN_SCOPE_QUEUE_XYZ", "READ_DOES_NOT_AUTHORIZE_EDIT"],
        "blocked queue.edit",
    );
    assert_eq!(
        host.thread(in_scope)["queue"],
        before_edit,
        "blocked edit changed no queue"
    );

    // A broad read allow still needs an exact read approval out of scope.
    host.set_policy(&[
        "queue.list",
        "queue.edit",
        "queue.remove",
        "queue.send_now",
        "diff.get",
        "diff.refresh",
        "threads.fork",
        "workspace.set",
        "threads.read",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);

    // In-scope standing authorization can satisfy the read gate after action.
    let standing_action = agent.call(&format!("call queue.list '{{\"thread\":{standing}}}'"));
    let standing_action_id = assert_pending_call(&standing_action, "standing target action");
    assert_pending_binding(
        &host,
        &standing_action_id,
        "queue.list",
        standing,
        "opencode",
        Some(caller_chat),
        "standing target action",
    );
    host.approve(&standing_action_id, "thread");
    let standing_allowed = agent.call(&format!("call queue.list '{{\"thread\":{standing}}}'"));
    assert_eq!(
        standing_allowed.code,
        Some(0),
        "in-scope standing read authorization satisfies the read gate: {}",
        standing_allowed.json
    );
    assert_eq!(queue_entries(&standing_allowed.json["queue"]), Vec::new());

    let out_blocked = agent.call(&format!("call queue.list '{{\"thread\":{out_scope}}}'"));
    let out_action = assert_pending_call(&out_blocked, "out-of-scope queue.list action");
    assert_pending_binding(
        &host,
        &out_action,
        "queue.list",
        out_scope,
        "opencode",
        Some(caller_chat),
        "out-of-scope queue.list action",
    );
    assert_no_secrets(
        &out_blocked.json,
        &["SECRET_OUT_SCOPE_QUEUE_XYZ"],
        "blocked out-of-scope action",
    );
    host.approve(&out_action, "thread");

    let out_read_blocked = agent.call(&format!("call queue.list '{{\"thread\":{out_scope}}}'"));
    let out_read = assert_pending_call(&out_read_blocked, "out-of-scope exact read");
    assert_pending_binding(
        &host,
        &out_read,
        "threads.read",
        out_scope,
        "opencode",
        Some(caller_chat),
        "out-of-scope exact read",
    );
    assert_no_secrets(
        &out_read_blocked.json,
        &["SECRET_OUT_SCOPE_QUEUE_XYZ"],
        "out-of-scope broad read allow must not disclose content",
    );
    let repeated = agent.call(&format!("call queue.list '{{\"thread\":{out_scope}}}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated out-of-scope read"),
        out_read
    );
    host.approve(&out_read, "thread");
    let out_allowed = agent.call(&format!("call queue.list '{{\"thread\":{out_scope}}}'"));
    assert_eq!(
        out_allowed.code,
        Some(0),
        "approved out-of-scope read: {}",
        out_allowed.json
    );
    assert_eq!(
        queue_entries(&out_allowed.json["queue"]),
        vec![(out_entry, "SECRET_OUT_SCOPE_QUEUE_XYZ".to_owned())]
    );

    let _ = std::fs::write(&release, b"release");
}

// ---------------------------------------------------------------------------
// 6.2c/e: queue mutations and Send now do not change state before both gates
// ---------------------------------------------------------------------------

#[test]
fn queue_mutations_and_send_now_keep_state_until_both_gates_pass() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "queue.list",
        "queue.edit",
        "queue.remove",
        "queue.send_now",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let marker = dir_path.join("queue.marker");
    let release = dir_path.join("queue.release");
    let cancels = install_cancel_proxy(&host, "codex", &dir_path, &marker, &release);
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.child);
    host.send(target, "hold queue authorization turn");
    wait_running(
        &host,
        target,
        &marker,
        "prompt:hold queue authorization turn",
    );
    let first = host.send(target, "SECRET_QUEUE_ONE_XYZ");
    let second = host.send(target, "SECRET_QUEUE_TWO_XYZ");
    assert_eq!(first["status"], "queued", "{first}");
    assert_eq!(second["status"], "queued", "{second}");
    let entry_one = first["queue_entry"].as_u64().expect("queue one");
    let entry_two = second["queue_entry"].as_u64().expect("queue two");

    let before_thread = host.thread(target);
    let before_queue = before_thread["queue"].clone();
    let before_active = before_thread["active_turn"].clone();
    let before_pending = before_thread["pending_send_now"].clone();
    let before_completed = before_thread["completed_turns"].clone();
    let before_status = before_thread["status"].clone();
    assert_eq!(
        queue_entries(&before_queue),
        vec![
            (entry_one, "SECRET_QUEUE_ONE_XYZ".to_owned()),
            (entry_two, "SECRET_QUEUE_TWO_XYZ".to_owned()),
        ]
    );
    assert_eq!(count_cancellations(&cancels), 0);

    let operations = [
        (
            "queue.list",
            format!("{{\"thread\":{target}}}"),
            json!({"thread": target}),
        ),
        (
            "queue.edit",
            format!(
                "{{\"thread\":{target},\"entry\":{entry_one},\"text\":\"EDITED_QUEUE_ONE_XYZ\"}}"
            ),
            json!({"thread": target, "entry": entry_one, "text": "EDITED_QUEUE_ONE_XYZ"}),
        ),
        (
            "queue.remove",
            format!("{{\"thread\":{target},\"entry\":{entry_two}}}"),
            json!({"thread": target, "entry": entry_two}),
        ),
        (
            "queue.send_now",
            format!("{{\"thread\":{target},\"entry\":{entry_one}}}"),
            json!({"thread": target, "entry": entry_one}),
        ),
    ];
    let mut action_ids = Vec::new();
    for (capability, params, _) in &operations {
        let blocked = agent.call(&format!("call {capability} '{params}'"));
        let id = assert_pending_call(&blocked, &format!("blocked {capability}"));
        let request = assert_pending_binding(
            &host,
            &id,
            capability,
            target,
            "opencode",
            Some(caller_chat),
            &format!("{capability} action"),
        );
        assert_eq!(request["scope"], "thread");
        assert_no_secrets(
            &blocked.json,
            &[
                "SECRET_QUEUE_ONE_XYZ",
                "SECRET_QUEUE_TWO_XYZ",
                "EDITED_QUEUE_ONE_XYZ",
            ],
            &format!("blocked {capability}"),
        );
        let current = host.thread(target);
        assert_eq!(current["queue"], before_queue, "{capability} changed queue");
        assert_eq!(
            current["active_turn"], before_active,
            "{capability} changed active turn"
        );
        assert_eq!(
            current["pending_send_now"], before_pending,
            "{capability} changed Send now handoff"
        );
        assert_eq!(
            current["status"], before_status,
            "{capability} changed status"
        );
        assert_eq!(
            count_cancellations(&cancels),
            0,
            "{capability} sent a cancellation before approval"
        );
        action_ids.push(id);
    }
    assert_eq!(host.pending().len(), 4, "four action requests are pending");

    for id in &action_ids {
        host.approve(id, "thread");
    }
    assert_eq!(host.pending().len(), 0);

    // After action approval alone, each route still requires threads.read and
    // reuses the same pending read request for this target.
    let read_blocked = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    let read_id = assert_pending_call(&read_blocked, "queue.list read after action approvals");
    assert_pending_binding(
        &host,
        &read_id,
        "threads.read",
        target,
        "opencode",
        Some(caller_chat),
        "queue.list read",
    );
    assert_no_secrets(
        &read_blocked.json,
        &["SECRET_QUEUE_ONE_XYZ", "SECRET_QUEUE_TWO_XYZ"],
        "blocked queue.list after action approvals",
    );
    let send_now_blocked = agent.call(&format!(
        "call queue.send_now '{{\"thread\":{target},\"entry\":{entry_one}}}'"
    ));
    assert_eq!(
        assert_pending_call(&send_now_blocked, "send_now read after action approval"),
        read_id,
        "the pending read request is reused across routes"
    );
    assert_no_secrets(
        &send_now_blocked.json,
        &["SECRET_QUEUE_ONE_XYZ", "SECRET_QUEUE_TWO_XYZ"],
        "blocked queue.send_now after action approvals",
    );
    let edit_blocked = agent.call(&format!(
        "call queue.edit '{{\"thread\":{target},\"entry\":{entry_one},\"text\":\"BLOCKED_ACTION_ONLY_EDIT_XYZ\"}}'"
    ));
    assert_eq!(
        assert_pending_call(&edit_blocked, "edit read after action approval"),
        read_id,
        "queue.edit reuses the pending read request"
    );
    assert_no_secrets(
        &edit_blocked.json,
        &[
            "SECRET_QUEUE_ONE_XYZ",
            "SECRET_QUEUE_TWO_XYZ",
            "BLOCKED_ACTION_ONLY_EDIT_XYZ",
        ],
        "blocked queue.edit after action approvals",
    );
    let remove_blocked = agent.call(&format!(
        "call queue.remove '{{\"thread\":{target},\"entry\":{entry_two}}}'"
    ));
    assert_eq!(
        assert_pending_call(&remove_blocked, "remove read after action approval"),
        read_id,
        "queue.remove reuses the pending read request"
    );
    assert_no_secrets(
        &remove_blocked.json,
        &["SECRET_QUEUE_ONE_XYZ", "SECRET_QUEUE_TWO_XYZ"],
        "blocked queue.remove after action approvals",
    );
    assert_eq!(
        host.pending().len(),
        1,
        "one shared read request remains pending"
    );
    let current = host.thread(target);
    assert_eq!(current["queue"], before_queue);
    assert_eq!(current["active_turn"], before_active);
    assert_eq!(current["pending_send_now"], before_pending);
    assert_eq!(current["status"], before_status);
    assert_eq!(current["completed_turns"], before_completed);
    assert_eq!(
        count_cancellations(&cancels),
        0,
        "action approval alone sent no cancel"
    );
    host.approve(&read_id, "thread");

    // With both approvals, list, edit and remove return protected response text.
    let listed = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_eq!(listed.code, Some(0), "authorized list: {}", listed.json);
    assert_eq!(
        queue_entries(&listed.json["queue"]),
        vec![
            (entry_one, "SECRET_QUEUE_ONE_XYZ".to_owned()),
            (entry_two, "SECRET_QUEUE_TWO_XYZ".to_owned()),
        ]
    );

    let edited = agent.call(&format!(
        "call queue.edit '{{\"thread\":{target},\"entry\":{entry_one},\"text\":\"EDITED_QUEUE_ONE_XYZ\"}}'"
    ));
    assert_eq!(edited.code, Some(0), "authorized edit: {}", edited.json);
    assert_eq!(
        queue_entries(&edited.json["queue"]),
        vec![
            (entry_one, "EDITED_QUEUE_ONE_XYZ".to_owned()),
            (entry_two, "SECRET_QUEUE_TWO_XYZ".to_owned()),
        ]
    );
    assert_eq!(host.thread(target)["queue"], edited.json["queue"]);

    let removed = agent.call(&format!(
        "call queue.remove '{{\"thread\":{target},\"entry\":{entry_two}}}'"
    ));
    assert_eq!(removed.code, Some(0), "authorized remove: {}", removed.json);
    assert_eq!(removed.json["removed"], true);
    assert_eq!(
        queue_entries(&removed.json["queue"]),
        vec![(entry_one, "EDITED_QUEUE_ONE_XYZ".to_owned())]
    );
    assert_eq!(host.thread(target)["queue"], removed.json["queue"]);

    let sent_now = agent.call(&format!(
        "call queue.send_now '{{\"thread\":{target},\"entry\":{entry_one}}}'"
    ));
    assert_eq!(
        sent_now.code,
        Some(0),
        "authorized send now: {}",
        sent_now.json
    );
    assert_eq!(sent_now.json["status"], "accepted");
    assert_eq!(
        queue_entries(&sent_now.json["queue"]),
        vec![(entry_one, "EDITED_QUEUE_ONE_XYZ".to_owned())]
    );
    let cancelling = host.thread(target);
    assert_eq!(cancelling["status"], "cancelling");
    assert_eq!(cancelling["pending_send_now"].as_u64(), Some(entry_one));
    assert_eq!(cancelling["active_turn"]["id"], before_active["id"]);
    assert_eq!(cancelling["active_turn"]["cancel_requested"], true);
    wait_until("Send now cancellation reaches adapter", TIMEOUT, || {
        (count_cancellations(&cancels) == 1).then_some(())
    });

    std::fs::write(&release, b"release active turn").expect("release active turn");
    wait_until(
        "selected prompt dispatched after cancellation",
        TIMEOUT,
        || {
            let thread = host.thread(target);
            let cancelled = thread["completed_turns"].as_array().is_some_and(|turns| {
                turns
                    .first()
                    .is_some_and(|turn| turn["outcome"] == "cancelled")
            });
            (cancelled && user_prompt_count(&thread, "EDITED_QUEUE_ONE_XYZ") == 1).then_some(())
        },
    );
    let after = host.thread(target);
    assert_eq!(
        user_prompt_count(&after, "EDITED_QUEUE_ONE_XYZ"),
        1,
        "the selected prompt runs once: {after}"
    );
    assert_eq!(
        user_prompt_count(&after, "SECRET_QUEUE_TWO_XYZ"),
        0,
        "the removed prompt never runs: {after}"
    );
    assert_eq!(
        count_cancellations(&cancels),
        1,
        "only the authorized Send now cancelled the turn"
    );
}

// ---------------------------------------------------------------------------
// 6.2a-d: diff.get, diff.refresh and fork gates and prefix selection
// ---------------------------------------------------------------------------

#[test]
fn diff_refresh_and_fork_require_both_gates_and_keep_state_until_authorized() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "diff.get",
        "diff.refresh",
        "threads.fork",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let release = dir_path.join("diff.release");
    let marker = dir_path.join("diff.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    seed_git_workspace(&layout.child, "SECRET_DIFF_LINE_XYZ");
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);
    let target = host.create_thread("codex", &layout.child);
    std::fs::write(&release, b"seed release").expect("seed release");
    host.send(target, "prefix first protected prompt");
    wait_completed_turn(&host, target);
    host.send(target, "prefix second protected prompt");
    wait_until("second completed turn", TIMEOUT, || {
        (host.thread(target)["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.len() >= 2))
        .then_some(())
    });
    let owner_read = host.read(target);
    let anchor = owner_read["anchors"]
        .as_array()
        .and_then(|anchors| {
            anchors.iter().find(|anchor| {
                anchor["label"]
                    .as_str()
                    .is_some_and(|label| label.contains("prefix first protected prompt"))
            })
        })
        .and_then(|anchor| anchor["id"].as_u64())
        .or_else(|| {
            owner_read["anchors"]
                .as_array()
                .and_then(|anchors| anchors.first())
                .and_then(|anchor| anchor["id"].as_u64())
        })
        .expect("first completed turn anchor");
    let before_diff = host.refresh_diff(target);
    assert!(
        before_diff.to_string().contains("SECRET_DIFF_LINE_XYZ"),
        "dirty workspace fixture: {before_diff}"
    );
    let before_view = thread_view(&host);
    let target_workspace = host.thread(target)["workspace"].clone();

    // Blocked diff.get: action first, no snapshot.
    let diff_params = format!("{{\"thread\":{target}}}");
    let blocked_diff = agent.call(&format!("call diff.get '{diff_params}'"));
    let diff_action = assert_pending_call(&blocked_diff, "diff.get action");
    assert_pending_binding(
        &host,
        &diff_action,
        "diff.get",
        target,
        "opencode",
        Some(caller_chat),
        "diff.get action",
    );
    assert_no_secrets(
        &blocked_diff.json,
        &["SECRET_DIFF_LINE_XYZ"],
        "blocked diff.get",
    );
    let repeated = agent.call(&format!("call diff.get '{diff_params}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated diff.get action"),
        diff_action
    );
    assert_eq!(host.diff_get(target)["diff"], before_diff);

    // Blocked diff.refresh: independent action request, no refresh or snapshot.
    let blocked_refresh = agent.call(&format!("call diff.refresh '{diff_params}'"));
    let refresh_action = assert_pending_call(&blocked_refresh, "diff.refresh action");
    assert_ne!(refresh_action, diff_action);
    assert_pending_binding(
        &host,
        &refresh_action,
        "diff.refresh",
        target,
        "opencode",
        Some(caller_chat),
        "diff.refresh action",
    );
    assert_no_secrets(
        &blocked_refresh.json,
        &["SECRET_DIFF_LINE_XYZ"],
        "blocked diff.refresh",
    );
    let repeated = agent.call(&format!("call diff.refresh '{diff_params}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated diff.refresh action"),
        refresh_action
    );
    assert_eq!(host.diff_get(target)["diff"], before_diff);

    // Blocked fork: own action request and no thread/selection change.
    let fork_params =
        format!("{{\"thread\":{target},\"anchor\":{anchor},\"title\":\"BLOCKED_FORK\"}}");
    let blocked_fork = agent.call(&format!("call threads.fork '{fork_params}'"));
    let fork_action = assert_pending_call(&blocked_fork, "threads.fork action");
    assert_pending_binding(
        &host,
        &fork_action,
        "threads.fork",
        target,
        "opencode",
        Some(caller_chat),
        "threads.fork action",
    );
    assert_eq!(
        thread_view(&host),
        before_view,
        "blocked fork changed chats"
    );
    assert_eq!(
        host.thread(target)["messages"],
        owner_read["thread"]["messages"]
    );
    let repeated = agent.call(&format!("call threads.fork '{fork_params}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated fork action"),
        fork_action
    );
    assert_eq!(thread_view(&host), before_view);
    assert_eq!(host.pending().len(), 3, "three action requests are pending");

    for id in [&diff_action, &refresh_action, &fork_action] {
        host.approve(id, "thread");
    }
    assert_eq!(host.pending().len(), 0);

    // Action approval alone never satisfies the read gate. One exact read
    // request is shared for this target and requester across the three routes.
    let read_blocked = agent.call(&format!("call diff.get '{diff_params}'"));
    let read_id = assert_pending_call(&read_blocked, "diff.get read");
    assert_pending_binding(
        &host,
        &read_id,
        "threads.read",
        target,
        "opencode",
        Some(caller_chat),
        "diff.get read",
    );
    assert_no_secrets(
        &read_blocked.json,
        &["SECRET_DIFF_LINE_XYZ"],
        "blocked diff.get after action approval",
    );

    let refresh_read_blocked = agent.call(&format!("call diff.refresh '{diff_params}'"));
    assert_eq!(
        assert_pending_call(&refresh_read_blocked, "diff.refresh read"),
        read_id,
        "diff.refresh requires threads.read"
    );
    assert_no_secrets(
        &refresh_read_blocked.json,
        &["SECRET_DIFF_LINE_XYZ"],
        "blocked diff.refresh after action approval",
    );
    assert_eq!(
        host.diff_get(target)["diff"],
        before_diff,
        "blocked refresh must not schedule or apply a refresh job"
    );

    let fork_read_blocked = agent.call(&format!("call threads.fork '{fork_params}'"));
    assert_eq!(
        assert_pending_call(&fork_read_blocked, "fork read"),
        read_id,
        "fork requires threads.read"
    );
    assert_eq!(
        thread_view(&host),
        before_view,
        "fork waiting on read changed chats"
    );
    host.approve(&read_id, "thread");

    let diff = agent.call(&format!("call diff.get '{diff_params}'"));
    assert_eq!(diff.code, Some(0), "authorized diff.get: {}", diff.json);
    assert!(
        diff.json["diff"]
            .to_string()
            .contains("SECRET_DIFF_LINE_XYZ"),
        "authorized diff returns protected data: {}",
        diff.json
    );
    let refreshed = agent.call(&format!("call diff.refresh '{diff_params}'"));
    assert_eq!(
        refreshed.code,
        Some(0),
        "authorized diff.refresh: {}",
        refreshed.json
    );
    assert!(refreshed.json["loading"].is_boolean(), "{}", refreshed.json);
    wait_until("authorized diff refresh settles", TIMEOUT, || {
        let value = agent.call(&format!("call diff.get '{diff_params}'"));
        (value.code == Some(0) && value.json["diff"]["loading"] == false).then_some(())
    });
    assert!(
        host.diff_get(target)["diff"]
            .to_string()
            .contains("SECRET_DIFF_LINE_XYZ")
    );

    let forked = agent.call(&format!("call threads.fork '{fork_params}'"));
    assert_eq!(forked.code, Some(0), "authorized fork: {}", forked.json);
    let forked_id = forked.json["thread"]["id"].as_u64().expect("forked id");
    assert_ne!(forked_id, target);
    assert_eq!(forked.json["thread"]["title"], "BLOCKED_FORK");
    assert_eq!(forked.json["thread"]["workspace"], target_workspace);
    let after_view = thread_view(&host);
    assert_eq!(
        after_view["threads"].as_array().map(Vec::len),
        before_view["threads"]
            .as_array()
            .map(|threads| threads.len() + 1),
        "fork creates exactly one chat"
    );
    assert_eq!(after_view["selection"].as_u64(), Some(forked_id));
    let forked_read = host.read(forked_id);
    let forked_messages = forked_read["thread"]["messages"].to_string();
    assert!(
        forked_messages.contains("prefix first protected prompt"),
        "fork carries the chosen prefix: {forked_read}"
    );
    assert!(
        !forked_messages.contains("prefix second protected prompt"),
        "fork does not include a later turn: {forked_read}"
    );
    assert_eq!(
        forked_read["thread"]["branch"]["parent"].as_u64(),
        Some(target)
    );
    let source_messages = host.thread(target)["messages"].to_string();
    assert!(source_messages.contains("prefix second protected prompt"));
}

// ---------------------------------------------------------------------------
// 6.2d/e: move response contract, scope controls, privacy and metadata
// ---------------------------------------------------------------------------

#[test]
fn workspace_set_returns_diff_null_for_non_owners() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.list",
        "threads.resolve",
        "threads.send",
        "queue.list",
        "queue.edit",
        "queue.remove",
        "queue.send_now",
        "workspace.set",
        "diff.get",
        "threads.fork",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let release = dir_path.join("scope.release");
    let marker = dir_path.join("scope.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);

    // Empty target with a cached dirty diff, moved to its same directory.
    let move_workspace = layout.repo.join("move-target");
    seed_git_workspace(&move_workspace, "MOVE_DIFF_SECRET_XYZ");
    let canonical_move = make_dir(&move_workspace);
    let move_target = host.create_thread("codex", &canonical_move);
    assert!(
        host.thread(move_target)["messages"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let before_move_diff = host.refresh_diff(move_target);
    assert!(
        before_move_diff
            .to_string()
            .contains("MOVE_DIFF_SECRET_XYZ")
    );
    let scope = format!("workspace:{}", canonical_move.display());

    let set_params = format!(
        "{{\"thread\":{move_target},\"workspace\":\"{}\"}}",
        canonical_move.display()
    );
    let before_set = agent.call(&format!("call workspace.set '{set_params}'"));
    let set_action = assert_pending_call(&before_set, "workspace.set action");
    let request = pending_request(&host, &set_action);
    assert_eq!(request["capability"], "workspace.set", "{request}");
    assert_eq!(request["target"], move_target.to_string(), "{request}");
    assert_eq!(request["scope"], scope, "{request}");
    assert_eq!(request["requester"], "opencode", "{request}");
    assert_eq!(
        request["owning_thread"].as_u64(),
        Some(caller_chat),
        "{request}"
    );
    assert_eq!(request["status"], "pending", "{request}");
    assert_no_secrets(
        &before_set.json,
        &["MOVE_DIFF_SECRET_XYZ"],
        "blocked workspace.set",
    );
    let repeated = agent.call(&format!("call workspace.set '{set_params}'"));
    assert_eq!(
        assert_pending_call(&repeated, "repeated workspace.set action"),
        set_action
    );
    assert_eq!(host.pending().len(), 1);
    assert_eq!(host.diff_get(move_target)["diff"], before_move_diff);

    host.approve(&set_action, &scope);
    let moved = agent.call(&format!("call workspace.set '{set_params}'"));
    assert_eq!(
        moved.code,
        Some(0),
        "approved same-directory move: {}",
        moved.json
    );
    assert_eq!(moved.json["thread"]["id"].as_u64(), Some(move_target));
    assert_eq!(
        PathBuf::from(
            moved.json["thread"]["workspace"]
                .as_str()
                .expect("workspace")
        ),
        canonical_move
    );
    assert_eq!(
        moved.json.get("diff"),
        Some(&Value::Null),
        "non-owner workspace.set returns a present diff: null: {}",
        moved.json
    );
    assert_no_secrets(
        &moved.json,
        &["MOVE_DIFF_SECRET_XYZ"],
        "agent workspace.set response",
    );
    assert_eq!(
        host.diff_get(move_target)["diff"],
        before_move_diff,
        "owner snapshot stays available after same-directory move"
    );
    let owner_move = owner_json(
        &host.profile,
        &[
            "call",
            "workspace.set",
            &format!(
                "{{\"thread\":{move_target},\"workspace\":\"{}\"}}",
                canonical_move.display()
            ),
        ],
    );
    assert!(
        owner_move["diff"].is_object()
            && owner_move["diff"]
                .to_string()
                .contains("MOVE_DIFF_SECRET_XYZ"),
        "owner workspace.set retains its diff snapshot: {owner_move}"
    );

    // Unbound standing workspace.set authority is retained: the move succeeds
    // without a new action request and still returns a present diff: null.
    let unbound_workspace = layout.root.join("move-unbound");
    seed_git_workspace(&unbound_workspace, "UNBOUND_MOVE_DIFF_SECRET_XYZ");
    let canonical_unbound = make_dir(&unbound_workspace);
    let unbound_target = host.create_thread("codex", &canonical_unbound);
    let unbound_diff = host.refresh_diff(unbound_target);
    assert!(
        unbound_diff
            .to_string()
            .contains("UNBOUND_MOVE_DIFF_SECRET_XYZ")
    );
    let grant = host.grant_issue("unbound-mover-62", &["workspace.set", "threads.read"]);
    let token = grant["token"].as_str().expect("grant token").to_owned();
    let unbound_params = format!(
        "{{\"thread\":{unbound_target},\"workspace\":\"{}\"}}",
        canonical_unbound.display()
    );
    let pending_before_unbound_move = host.pending().len();
    let (code, moved) = grant_result(
        &host.profile,
        &token,
        &["call", "workspace.set", &unbound_params],
    );
    assert_eq!(
        code,
        Some(0),
        "standing unbound same-directory move failed: {moved}"
    );
    assert_eq!(
        host.pending().len(),
        pending_before_unbound_move,
        "standing workspace.set authority creates no action request"
    );
    assert_eq!(moved["thread"]["id"].as_u64(), Some(unbound_target));
    assert_eq!(
        PathBuf::from(moved["thread"]["workspace"].as_str().expect("workspace")),
        canonical_unbound
    );
    assert_eq!(
        moved.get("diff"),
        Some(&Value::Null),
        "unbound workspace.set returns a present diff: null: {moved}"
    );
    assert_no_secrets(
        &moved,
        &["UNBOUND_MOVE_DIFF_SECRET_XYZ"],
        "unbound workspace.set response",
    );
    assert_eq!(
        host.diff_get(unbound_target)["diff"],
        unbound_diff,
        "owner still sees the unbound target diff"
    );
}

// ---------------------------------------------------------------------------
// 6.2b-d/e: exact read scope, metadata boundary and hidden/missing privacy
// ---------------------------------------------------------------------------

#[test]
fn exact_scope_controls_metadata_and_privacy() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "threads.list",
        "threads.resolve",
        "threads.send",
        "queue.list",
        "queue.edit",
        "queue.remove",
        "queue.send_now",
        "workspace.set",
        "diff.get",
        "threads.fork",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let release = dir_path.join("scope.release");
    let marker = dir_path.join("scope.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let (agent, caller_chat) = Agent::start(&host, "opencode", "caller", &layout.repo);

    // Read approval for target A does not authorize target B, and metadata
    // lookup does not authorize protected content.
    let target_a_dir = make_dir(&layout.repo.join("scope-a"));
    let target_b_dir = make_dir(&layout.repo.join("scope-b"));
    let target_c_dir = make_dir(&layout.repo.join("scope-c"));
    let target_a = host.create_thread("codex", &target_a_dir);
    let target_b = host.create_thread("codex", &target_b_dir);
    let target_c = host.create_thread("codex", &target_c_dir);
    host.rename(target_c, "VISIBLE_SCOPE_TITLE_XYZ");

    let a_list = agent.call(&format!("call queue.list '{{\"thread\":{target_a}}}'"));
    let a_action = assert_pending_call(&a_list, "target A queue.list action");
    host.approve(&a_action, "thread");
    let a_read_blocked = agent.call(&format!("call queue.list '{{\"thread\":{target_a}}}'"));
    let a_read = assert_pending_call(&a_read_blocked, "target A read");
    host.approve(&a_read, "thread");
    let a_ok = agent.call(&format!("call queue.list '{{\"thread\":{target_a}}}'"));
    assert_eq!(a_ok.code, Some(0), "target A authorized: {}", a_ok.json);

    let b_blocked = agent.call(&format!("call queue.list '{{\"thread\":{target_b}}}'"));
    let b_action = assert_pending_call(&b_blocked, "target B still needs action");
    assert_pending_binding(
        &host,
        &b_action,
        "queue.list",
        target_b,
        "opencode",
        Some(caller_chat),
        "target B action",
    );
    assert_ne!(b_action, a_action);
    assert_eq!(
        host.pending().len(),
        1,
        "target A grants did not cover target B action"
    );
    host.approve(&b_action, "thread");
    let b_read_blocked = agent.call(&format!("call queue.list '{{\"thread\":{target_b}}}'"));
    let b_read = assert_pending_call(&b_read_blocked, "target B still needs read");
    assert_pending_binding(
        &host,
        &b_read,
        "threads.read",
        target_b,
        "opencode",
        Some(caller_chat),
        "target B read",
    );
    assert_ne!(
        b_read, a_read,
        "target A read grant does not cover target B"
    );
    host.approve(&b_read, "thread");

    let resolved = agent.call(&format!("threads resolve {target_c}"));
    assert_eq!(
        resolved.code,
        Some(0),
        "visible metadata resolve: {}",
        resolved.json
    );
    assert_eq!(resolved.json["thread"]["id"].as_u64(), Some(target_c));
    assert_eq!(resolved.json["thread"]["title"], "VISIBLE_SCOPE_TITLE_XYZ");
    for content_field in ["messages", "queue", "diff", "anchors"] {
        assert!(
            resolved.json["thread"].get(content_field).is_none(),
            "metadata lookup omits {content_field}: {}",
            resolved.json
        );
    }
    let c_blocked = agent.call(&format!("call queue.list '{{\"thread\":{target_c}}}'"));
    let c_action = assert_pending_call(&c_blocked, "metadata does not authorize queue content");
    assert_pending_binding(
        &host,
        &c_action,
        "queue.list",
        target_c,
        "opencode",
        Some(caller_chat),
        "target C queue.list action",
    );

    // threads.send with newly supplied text keeps its current authority: the
    // in-scope profile allow succeeds without an added content approval.
    let pending_before_send = host.pending().len();
    let sent = agent.call(&format!(
        "call threads.send '{{\"thread\":{target_c},\"text\":\"THREADS_SEND_NEW_TEXT_XYZ\"}}'"
    ));
    assert_eq!(
        sent.code,
        Some(0),
        "in-scope threads.send failed: {}",
        sent.json
    );
    assert_eq!(sent.json["thread"]["id"].as_u64(), Some(target_c));
    assert_eq!(
        host.pending().len(),
        pending_before_send,
        "threads.send added no content approval request"
    );

    // Hidden existing and missing targets look identical before authorization.
    let hidden = host.create_thread("codex", &layout.other);
    host.rename(hidden, "HIDDEN_CONTENT_TITLE_XYZ");
    let _ = std::fs::remove_file(&release);
    host.send(hidden, "hold hidden content turn");
    wait_running(&host, hidden, &marker, "prompt:hold hidden content turn");
    let hidden_entry = host.send(hidden, "SECRET_HIDDEN_QUEUE_XYZ")["queue_entry"]
        .as_u64()
        .expect("hidden queue entry");
    assert!(hidden_entry > 0);
    let missing = 9_999_999_u64;
    let pending_before_privacy = host.pending().len();
    let hidden_call = agent.call(&format!("call queue.list '{{\"thread\":{hidden}}}'"));
    let missing_call = agent.call(&format!("call queue.list '{{\"thread\":{missing}}}'"));
    let hidden_action = assert_pending_call(&hidden_call, "hidden existing action");
    let missing_action = assert_pending_call(&missing_call, "missing target action");
    assert_ne!(hidden_action, missing_action);
    assert_eq!(
        normalize_error(&hidden_call.json),
        normalize_error(&missing_call.json),
        "hidden and missing targets are indistinguishable before authorization"
    );
    assert_no_secrets(
        &hidden_call.json,
        &["HIDDEN_CONTENT_TITLE_XYZ", "SECRET_HIDDEN_QUEUE_XYZ"],
        "hidden target pending response",
    );
    assert_no_secrets(
        &missing_call.json,
        &["HIDDEN_CONTENT_TITLE_XYZ", "SECRET_HIDDEN_QUEUE_XYZ"],
        "missing target pending response",
    );
    assert_pending_binding(
        &host,
        &hidden_action,
        "queue.list",
        hidden,
        "opencode",
        Some(caller_chat),
        "hidden target action",
    );
    assert_pending_binding(
        &host,
        &missing_action,
        "queue.list",
        missing,
        "opencode",
        Some(caller_chat),
        "missing target action",
    );
    assert_eq!(host.pending().len(), pending_before_privacy + 2);

    // Entry and anchor existence are not inspected before authorization.
    let visible_dir = make_dir(&layout.repo.join("visible-entries"));
    let visible_target = host.create_thread("codex", &visible_dir);
    let before_visible = host.thread(visible_target);
    let before_view = thread_view(&host);
    let pending_before_inspection = host.pending().len();
    for (capability, params) in [
        (
            "queue.edit",
            format!("{{\"thread\":{visible_target},\"entry\":999999999,\"text\":\"x\"}}"),
        ),
        (
            "queue.remove",
            format!("{{\"thread\":{visible_target},\"entry\":999999999}}"),
        ),
        (
            "queue.send_now",
            format!("{{\"thread\":{visible_target},\"entry\":999999999}}"),
        ),
        (
            "threads.fork",
            format!(
                "{{\"thread\":{visible_target},\"anchor\":999999999,\"title\":\"SHOULD_NOT_EXIST\"}}"
            ),
        ),
    ] {
        let blocked = agent.call(&format!("call {capability} '{params}'"));
        let id = assert_pending_call(&blocked, &format!("{capability} before entry inspection"));
        assert_pending_binding(
            &host,
            &id,
            capability,
            visible_target,
            "opencode",
            Some(caller_chat),
            &format!("{capability} action"),
        );
        assert_no_secrets(
            &blocked.json,
            &[
                "SHOULD_NOT_EXIST",
                "queue entry does not exist",
                "not_found",
            ],
            &format!("blocked {capability}"),
        );
    }
    assert_eq!(host.pending().len(), pending_before_inspection + 4);
    assert_eq!(host.thread(visible_target), before_visible);
    assert_eq!(
        thread_view(&host),
        before_view,
        "blocked fork changed selection or chats"
    );

    let _ = std::fs::write(&release, b"release");
}

// ---------------------------------------------------------------------------
// 6.2b: direct and dependent read parity for manual, revoked and legacy reads
// ---------------------------------------------------------------------------

#[test]
fn injected_manual_read_grant_without_profile_allow_requires_same_exact_read_for_direct_and_action()
{
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "queue.list",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    crate::support::only_in_folders(&host.profile, host._dir.path(), &[
        "queue.list",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let policy = owner_json(&host.profile, &["terminal", "policy"]);
    assert!(
        !policy["allow"]
            .as_array()
            .is_some_and(|allow| allow.iter().any(|value| value == "threads.read")),
        "the test profile policy must omit threads.read: {policy}"
    );
    let release = dir_path.join("manual-parity.release");
    let marker = dir_path.join("manual-parity.marker");
    let launch_probe = dir_path.join("manual-parity.launch");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let agent = Agent::install_with_probe(
        &host,
        "opencode",
        "fixture-reader",
        "cancel",
        Some(&launch_probe),
    );
    let injected = owner_json(
        &host.profile,
        &[
            "grant",
            "issue",
            "--caller",
            "fixture-reader",
            "--agent",
            "opencode",
            "--allow",
            "threads.read",
            "--inject",
        ],
    );
    assert_eq!(injected["grant"]["inject"], true, "{injected}");
    assert_eq!(injected["grant"]["caller"], "fixture-reader");
    assert_eq!(injected["grant"]["agent"], "opencode");
    let caller_chat = host.create_thread("opencode", &layout.repo);
    host.send(caller_chat, "cancel the owning chat turn");
    agent.wait_ready();
    let probe = std::fs::read_to_string(&launch_probe).expect("launch probe");
    assert!(
        probe.contains("caller=agent grant=present"),
        "the fixture launch must carry the injected chat grant: {probe:?}"
    );

    let target = host.create_thread("codex", &layout.child);
    host.send(target, "hold injected manual grant parity turn");
    wait_running(
        &host,
        target,
        &marker,
        "prompt:hold injected manual grant parity turn",
    );
    let sentinel = "SECRET_MANUAL_GRANT_QUEUE_PARITY_XYZ";
    let queued = host.send(target, sentinel);
    assert_eq!(queued["status"], "queued", "{queued}");
    let entry = queued["queue_entry"].as_u64().expect("queue entry");
    let before = host.thread(target);
    assert_eq!(
        queue_entries(&before["queue"]),
        vec![(entry, sentinel.to_owned())]
    );

    let requested = agent.call(&format!(
        "permissions request --capability queue.list --target {target} --scope thread --reason 'manual grant queue action'"
    ));
    assert_eq!(
        requested.code,
        Some(0),
        "explicit queue action request failed: {}",
        requested.json
    );
    let action_id = requested.json["request"]["id"]
        .as_str()
        .expect("queue action request id")
        .to_owned();
    assert_pending_binding(
        &host,
        &action_id,
        "queue.list",
        target,
        "opencode",
        Some(caller_chat),
        "injected manual grant queue action",
    );
    host.approve(&action_id, "thread");
    assert_eq!(host.pending().len(), 0);
    assert_no_secrets(&requested.json, &[sentinel], "manual grant action request");

    let direct = agent.read(target);
    let read_id = assert_pending_result(direct.code, &direct.json, "manual grant direct read");
    assert_ne!(read_id, action_id);
    assert_pending_binding(
        &host,
        &read_id,
        "threads.read",
        target,
        "opencode",
        Some(caller_chat),
        "injected manual grant direct read",
    );
    assert_no_secrets(
        &direct.json,
        &[sentinel],
        "blocked manual grant direct read",
    );
    let repeated = agent.read(target);
    assert_eq!(
        assert_pending_call(&repeated, "repeated manual grant direct read"),
        read_id
    );
    assert_eq!(host.pending().len(), 1);

    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let audit_before = host.audit();
    let action_blocked = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_eq!(
        assert_pending_call(&action_blocked, "manual grant queue action read"),
        read_id,
        "direct read and queue action request the same exact read binding"
    );
    assert_no_secrets(
        &action_blocked.json,
        &[sentinel],
        "blocked manual grant queue action",
    );
    assert_eq!(host.pending(), pending_before);
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.audit(), audit_before);
    let blocked_thread = host.thread(target);
    assert_eq!(blocked_thread["queue"], before["queue"]);
    assert_eq!(blocked_thread["active_turn"], before["active_turn"]);
    assert_eq!(blocked_thread["messages"], before["messages"]);

    host.approve(&read_id, "thread");
    assert_eq!(host.pending().len(), 0);
    let read_allowed = agent.read(target);
    assert_eq!(
        read_allowed.code,
        Some(0),
        "approved manual grant direct read failed: {}",
        read_allowed.json
    );
    assert_eq!(read_allowed.json["thread"]["id"].as_u64(), Some(target));
    assert_eq!(
        queue_entries(&read_allowed.json["thread"]["queue"]),
        vec![(entry, sentinel.to_owned())]
    );
    let action_allowed = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_eq!(
        action_allowed.code,
        Some(0),
        "approved manual grant queue action failed: {}",
        action_allowed.json
    );
    assert_eq!(
        queue_entries(&action_allowed.json["queue"]),
        vec![(entry, sentinel.to_owned())]
    );
    assert_eq!(host.thread(target)["queue"], before["queue"]);
    let _ = std::fs::write(&release, b"release");
}

#[test]
fn revoked_exact_read_precedence_blocks_direct_read_and_queue_action_with_same_binding() {
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let host = Host::start(dir);
    host.set_policy(&[
        "queue.list",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let release = dir_path.join("revoked-parity.release");
    let marker = dir_path.join("revoked-parity.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let (agent, caller_chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("codex", &layout.child);
    host.send(target, "hold revoked precedence parity turn");
    wait_running(
        &host,
        target,
        &marker,
        "prompt:hold revoked precedence parity turn",
    );
    let sentinel = "SECRET_REVOKED_PRECEDENCE_QUEUE_XYZ";
    let queued = host.send(target, sentinel);
    assert_eq!(queued["status"], "queued", "{queued}");
    let entry = queued["queue_entry"].as_u64().expect("queue entry");

    let requested = agent.call(&format!(
        "permissions request --capability queue.list --target {target} --scope thread --reason 'revoked parity queue action'"
    ));
    assert_eq!(
        requested.code,
        Some(0),
        "explicit queue action request failed: {}",
        requested.json
    );
    let action_id = requested.json["request"]["id"]
        .as_str()
        .expect("queue action request id")
        .to_owned();
    assert_pending_binding(
        &host,
        &action_id,
        "queue.list",
        target,
        "opencode",
        Some(caller_chat),
        "revoked precedence queue action",
    );
    host.approve(&action_id, "thread");

    let read_request = agent.call(&format!(
        "permissions request --capability threads.read --target {target} --scope thread --reason 'revoked parity read'"
    ));
    assert_eq!(
        read_request.code,
        Some(0),
        "explicit read request failed: {}",
        read_request.json
    );
    let read_id = read_request.json["request"]["id"]
        .as_str()
        .expect("read request id")
        .to_owned();
    let approved = host.approve(&read_id, "thread");
    let grant_id = approved["grant"]["id"]
        .as_str()
        .expect("read grant id")
        .to_owned();
    assert_eq!(approved["grant"]["status"], "active");
    assert_eq!(
        agent.read(target).code,
        Some(0),
        "the active exact read grant allows direct read"
    );
    let allowed_action = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_eq!(
        allowed_action.code,
        Some(0),
        "the active exact read grant allows the approved queue action: {}",
        allowed_action.json
    );
    assert_eq!(
        queue_entries(&allowed_action.json["queue"]),
        vec![(entry, sentinel.to_owned())]
    );

    let revoked = owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    assert_eq!(revoked["grant"]["status"], "revoked");
    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let terminal_before = host.terminal_grants();
    let audit_before = host.audit();
    let thread_before = host.thread(target);

    let direct = agent.read(target);
    assert_error_result(
        direct.code,
        &direct.json,
        4,
        "grant_revoked",
        -32013,
        "revoked direct read",
    );
    assert_eq!(
        direct.json["error"]["request_id"].as_str(),
        Some(read_id.as_str()),
        "revoked direct read names the exact read request: {}",
        direct.json
    );
    assert_eq!(
        direct.json["error"]["grant_id"].as_str(),
        Some(grant_id.as_str()),
        "revoked direct read names the revoked grant: {}",
        direct.json
    );
    assert_no_secrets(&direct.json, &[sentinel], "revoked direct read");
    assert_eq!(host.pending(), pending_before);
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.terminal_grants(), terminal_before);
    assert_eq!(host.audit(), audit_before);
    assert_eq!(host.thread(target), thread_before);

    let action = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_error_result(
        action.code,
        &action.json,
        4,
        "grant_revoked",
        -32013,
        "revoked queue action",
    );
    assert_eq!(
        action.json["error"]["request_id"].as_str(),
        Some(read_id.as_str()),
        "revoked queue action names the same read request: {}",
        action.json
    );
    assert_eq!(
        action.json["error"]["grant_id"].as_str(),
        Some(grant_id.as_str()),
        "revoked queue action names the same revoked grant: {}",
        action.json
    );
    assert_no_secrets(&action.json, &[sentinel], "revoked queue action");
    assert_eq!(host.pending(), pending_before);
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.terminal_grants(), terminal_before);
    assert_eq!(host.audit(), audit_before);
    assert_eq!(host.thread(target), thread_before);

    // Later explicit standing read authority permits both routes while the
    // revoked record, its IDs and the audit history stay unchanged.
    host.set_policy(&[
        "queue.list",
        "threads.read",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ]);
    let policy = owner_json(&host.profile, &["terminal", "policy"]);
    assert!(
        policy["allow"]
            .as_array()
            .is_some_and(|allow| allow.iter().any(|value| value == "threads.read")),
        "standing read policy was not applied: {policy}"
    );
    let standing_read = agent.read(target);
    assert_eq!(
        standing_read.code,
        Some(0),
        "standing read authority must recover the direct route: {}",
        standing_read.json
    );
    assert_eq!(standing_read.json["thread"]["id"].as_u64(), Some(target));
    assert_eq!(
        queue_entries(&standing_read.json["thread"]["queue"]),
        vec![(entry, sentinel.to_owned())]
    );
    let standing_action = agent.call(&format!("call queue.list '{{\"thread\":{target}}}'"));
    assert_eq!(
        standing_action.code,
        Some(0),
        "standing read authority must recover the dependent route: {}",
        standing_action.json
    );
    assert_eq!(
        queue_entries(&standing_action.json["queue"]),
        vec![(entry, sentinel.to_owned())]
    );
    assert_eq!(host.pending(), pending_before);
    assert_eq!(host.approvals_grants(), grants_before);
    assert_eq!(host.terminal_grants(), terminal_before);
    assert_eq!(host.audit(), audit_before);
    assert_eq!(host.thread(target), thread_before);
    let revoked_after = host.status(&read_id);
    assert_eq!(revoked_after["status"], "approved");
    assert_eq!(revoked_after["grant_status"], "revoked");
    assert_eq!(revoked_after["grant_id"].as_str(), Some(grant_id.as_str()));
    let _ = std::fs::write(&release, b"release");
}

#[derive(Clone, Copy)]
enum LegacyCaller {
    Bound,
    Unbound,
}

impl LegacyCaller {
    fn label(self) -> &'static str {
        match self {
            Self::Bound => "bound",
            Self::Unbound => "unbound",
        }
    }
}

#[derive(Clone, Copy)]
enum LegacyRoute {
    DirectRead,
    QueueAction,
}

impl LegacyRoute {
    fn label(self) -> &'static str {
        match self {
            Self::DirectRead => "direct",
            Self::QueueAction => "action",
        }
    }
}

fn run_legacy_approved_none_case(
    caller_kind: LegacyCaller,
    standing_allowed: bool,
    route: LegacyRoute,
) {
    let context = format!(
        "legacy approved grant_status none {} standing_read={} route={}",
        caller_kind.label(),
        standing_allowed,
        route.label()
    );
    let dir = scratch();
    let layout = tree(dir.path());
    let dir_path = dir.path().to_path_buf();
    let mut host = Host::start(dir);
    let mut policy = vec![
        "queue.list",
        "permissions.request",
        "permissions.requests",
        "permissions.status",
    ];
    if standing_allowed {
        policy.push("threads.read");
    }
    host.set_policy(&policy);
    let release = dir_path.join("legacy-parity.release");
    let marker = dir_path.join("legacy-parity.marker");
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let target_workspace = make_dir(&layout.child.join("legacy-target"));
    let target = host.create_thread("codex", &target_workspace);
    let (caller_chat, token, requester) = match caller_kind {
        LegacyCaller::Bound => {
            let _agent = Agent::install(&host, "opencode", "legacy-caller", "cancel");
            let chat = host.create_thread("opencode", &layout.repo);
            (Some(chat), None, "opencode".to_owned())
        }
        LegacyCaller::Unbound => {
            let mut allows = vec![
                "queue.list",
                "permissions.request",
                "permissions.requests",
                "permissions.status",
            ];
            if standing_allowed {
                allows.push("threads.read");
            }
            let grant = host.grant_issue("legacy-unbound", &allows);
            let token = grant["token"].as_str().expect("grant token").to_owned();
            let id = grant["grant"]["id"].as_str().expect("grant id").to_owned();
            (None, Some(token), format!("terminal:{id}"))
        }
    };

    let request_id = "approval-legacy-parity-read";
    let created_at = 1_700_000_000_u64;
    let request = json!({
        "id": request_id,
        "owning_thread": caller_chat,
        "requester": requester,
        "capability": "threads.read",
        "target": target.to_string(),
        "scope": "thread",
        "reason": "legacy approved read without grant state",
        "status": "approved",
        "created_at": created_at,
        "decided_at": created_at + 1,
        "grant_id": null,
        "grant_status": null
    });
    let events = json!([
        {
            "event": "requested",
            "timestamp": created_at,
            "actor": format!("agent:{requester}"),
            "request_id": request_id,
            "requester": requester,
            "capability": "threads.read",
            "target": target.to_string(),
            "scope": "thread",
            "grant_id": null
        },
        {
            "event": "approved",
            "timestamp": created_at + 1,
            "actor": "user:owner",
            "request_id": request_id,
            "requester": requester,
            "capability": "threads.read",
            "target": target.to_string(),
            "scope": "thread",
            "grant_id": null
        }
    ]);
    host.stop();
    std::fs::write(
        host.profile.join("approvals.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "requests": [request],
            "grants": [],
            "events": events,
            "session_bindings": {}
        }))
        .expect("serialize legacy parity approvals"),
    )
    .expect("write legacy parity approvals");
    host.spawn();
    host.wait_ready();
    install_fixture(
        &host,
        "codex",
        &dir_path,
        "codex-target",
        "prompt-marker",
        &format!(
            "--marker-file {} --prompt-release-file {}",
            shell_quote(&marker.display().to_string()),
            shell_quote(&release.display().to_string())
        ),
    );
    let agent = match caller_kind {
        LegacyCaller::Bound => {
            let agent = Agent::install(&host, "opencode", "legacy-caller", "cancel");
            host.send(
                caller_chat.expect("saved bound caller chat"),
                "cancel the owning chat turn",
            );
            agent.wait_ready();
            Some(agent)
        }
        LegacyCaller::Unbound => None,
    };
    host.send(target, "hold legacy approved parity turn");
    wait_running(
        &host,
        target,
        &marker,
        "prompt:hold legacy approved parity turn",
    );
    let sentinel = "SECRET_LEGACY_APPROVED_QUEUE_XYZ";
    let queued = host.send(target, sentinel);
    assert_eq!(queued["status"], "queued", "{context}: {queued}");
    let entry = queued["queue_entry"].as_u64().expect("queue entry");
    let before = host.thread(target);
    assert_eq!(
        queue_entries(&before["queue"]),
        vec![(entry, sentinel.to_owned())],
        "{context}"
    );

    let historical = host.status(request_id);
    assert_eq!(historical["status"], "approved", "{context}: {historical}");
    assert_eq!(historical["capability"], "threads.read", "{context}");
    assert_eq!(historical["target"], target.to_string(), "{context}");
    assert_eq!(historical["scope"], "thread", "{context}");
    assert!(historical["grant_id"].is_null(), "{context}: {historical}");
    assert!(
        historical["grant_status"].is_null(),
        "{context}: {historical}"
    );
    assert_eq!(
        historical["owning_thread"].as_u64(),
        caller_chat,
        "{context}: {historical}"
    );
    let seeded_audit = host.audit();
    assert!(
        seeded_audit.iter().any(|event| {
            event["request_id"] == request_id
                && event["event"] == "approved"
                && event["grant_id"].is_null()
        }),
        "{context}: seeded historical audit missing: {seeded_audit:?}"
    );

    let action_id = match route {
        LegacyRoute::DirectRead => None,
        LegacyRoute::QueueAction => {
            let request_args = format!(
                "permissions request --capability queue.list --target {target} --scope thread --reason 'legacy queue action'"
            );
            let (code, requested) = match caller_kind {
                LegacyCaller::Bound => {
                    let call = agent.as_ref().expect("bound caller").call(&request_args);
                    (call.code, call.json)
                }
                LegacyCaller::Unbound => grant_result(
                    &host.profile,
                    token.as_deref().expect("unbound token"),
                    &[
                        "permissions",
                        "request",
                        "--capability",
                        "queue.list",
                        "--target",
                        &target.to_string(),
                        "--scope",
                        "thread",
                        "--reason",
                        "legacy queue action",
                    ],
                ),
            };
            assert_eq!(
                code,
                Some(0),
                "{context}: explicit queue action request failed: {requested}"
            );
            let action_id = requested["request"]["id"]
                .as_str()
                .expect("queue action request id")
                .to_owned();
            assert_pending_binding(
                &host,
                &action_id,
                "queue.list",
                target,
                &requester,
                caller_chat,
                &format!("{context} queue action"),
            );
            let approved = host.approve(&action_id, "thread");
            assert_eq!(
                approved["grant"]["status"], "active",
                "{context}: approved queue action grant: {approved}"
            );
            assert_eq!(host.pending().len(), 0, "{context}: action approved");
            Some(action_id)
        }
    };
    assert_ne!(
        action_id.as_deref(),
        Some(request_id),
        "{context}: action binding is distinct from the legacy read"
    );

    let pending_before = host.pending();
    let grants_before = host.approvals_grants();
    let terminal_before = host.terminal_grants();
    let audit_before = host.audit();
    let thread_before = host.thread(target);
    let call = match route {
        LegacyRoute::DirectRead => match caller_kind {
            LegacyCaller::Bound => agent.as_ref().expect("bound caller").read(target),
            LegacyCaller::Unbound => {
                let (code, json) = grant_result(
                    &host.profile,
                    token.as_deref().expect("unbound token"),
                    &["threads", "read", &target.to_string()],
                );
                AgentCall {
                    code,
                    json,
                    stderr: String::new(),
                }
            }
        },
        LegacyRoute::QueueAction => {
            let params = format!("{{\"thread\":{target}}}");
            match caller_kind {
                LegacyCaller::Bound => agent
                    .as_ref()
                    .expect("bound caller")
                    .call(&format!("call queue.list '{params}'")),
                LegacyCaller::Unbound => {
                    let (code, json) = grant_result(
                        &host.profile,
                        token.as_deref().expect("unbound token"),
                        &["call", "queue.list", &params],
                    );
                    AgentCall {
                        code,
                        json,
                        stderr: String::new(),
                    }
                }
            }
        }
    };
    assert_permission_denied_result(call.code, &call.json, &context);
    assert_no_secrets(
        &call.json,
        &[sentinel],
        &format!("{context}: rejected response"),
    );
    assert_eq!(
        host.thread(target),
        thread_before,
        "{context}: rejected call mutated the chat"
    );
    assert_eq!(
        host.pending(),
        pending_before,
        "{context}: rejected call changed pending requests"
    );
    assert_eq!(
        host.approvals_grants(),
        grants_before,
        "{context}: rejected call changed approval grants"
    );
    assert_eq!(
        host.terminal_grants(),
        terminal_before,
        "{context}: rejected call changed terminal grants"
    );
    assert_eq!(
        host.audit(),
        audit_before,
        "{context}: rejected call changed the audit log"
    );
    let after = host.status(request_id);
    assert_eq!(after["status"], "approved", "{context}: {after}");
    assert!(after["grant_id"].is_null(), "{context}: {after}");
    assert!(after["grant_status"].is_null(), "{context}: {after}");
    let _ = std::fs::write(&release, b"release");
}

#[test]
fn legacy_approved_none_bound_standing_allowed_direct_read() {
    run_legacy_approved_none_case(LegacyCaller::Bound, true, LegacyRoute::DirectRead);
}

#[test]
fn legacy_approved_none_bound_standing_allowed_queue_action() {
    run_legacy_approved_none_case(LegacyCaller::Bound, true, LegacyRoute::QueueAction);
}

#[test]
fn legacy_approved_none_bound_standing_omitted_direct_read() {
    run_legacy_approved_none_case(LegacyCaller::Bound, false, LegacyRoute::DirectRead);
}

#[test]
fn legacy_approved_none_bound_standing_omitted_queue_action() {
    run_legacy_approved_none_case(LegacyCaller::Bound, false, LegacyRoute::QueueAction);
}

#[test]
fn legacy_approved_none_unbound_standing_allowed_direct_read() {
    run_legacy_approved_none_case(LegacyCaller::Unbound, true, LegacyRoute::DirectRead);
}

#[test]
fn legacy_approved_none_unbound_standing_allowed_queue_action() {
    run_legacy_approved_none_case(LegacyCaller::Unbound, true, LegacyRoute::QueueAction);
}

#[test]
fn legacy_approved_none_unbound_standing_omitted_direct_read() {
    run_legacy_approved_none_case(LegacyCaller::Unbound, false, LegacyRoute::DirectRead);
}

#[test]
fn legacy_approved_none_unbound_standing_omitted_queue_action() {
    run_legacy_approved_none_case(LegacyCaller::Unbound, false, LegacyRoute::QueueAction);
}

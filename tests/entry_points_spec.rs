//! Independent spec tests for issue #19 entry points: CLI, MCP and owner gates.
//!
//! Oracle: issue #19, `docs/tasks/21-permission-approvals.md`, and the public
//! CLI/API/MCP surface. Agent calls run through a launcher the host starts as
//! the chat's ACP agent, so they carry the owning chat's injected identity. The
//! launcher can also host `akerflux mcp serve`, which the test drives over a
//! FIFO with newline-framed JSON-RPC.
//!
//! Run:
//!   cargo test --test entry_points_spec -- --test-threads=1
//! Single scenario:
//!   cargo test --test entry_points_spec <test_name> -- --test-threads=1

#![allow(clippy::too_many_lines)]

use std::io::Write;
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
// Host and CLI helpers
// ---------------------------------------------------------------------------

fn scratch_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/19-entry-points");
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
            "#!/bin/sh\nDIR='{dir}'\nBIN='{bin}'\nmkdir -p \"$DIR/q\" \"$DIR/r\"\n(\n  while :; do\n    for f in \"$DIR\"/q/*; do\n      [ -f \"$f\" ] || continue\n      n=$(basename \"$f\")\n      mv \"$f\" \"$DIR/r/$n.cmd\" 2>/dev/null || continue\n      cmd=$(cat \"$DIR/r/$n.cmd\")\n      if [ \"$cmd\" = \"CHECK-MISSING-CHAT-GRANT\" ]; then\n        env -u AKERFLUX_GRANT -u AKERFLUX_CALLER \"$BIN\" --json threads list > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"\n        echo $? > \"$DIR/r/$n.code\"\n        continue\n      fi\n      if [ \"$cmd\" = \"MCP\" ] || [ \"$cmd\" = \"MCP-NOCALLER\" ]; then\n        rm -f \"$DIR/mcp.in\"\n        mkfifo \"$DIR/mcp.in\"\n        if [ \"$cmd\" = \"MCP-NOCALLER\" ]; then\n          ( env -u AKERFLUX_CALLER \"$BIN\" mcp serve < \"$DIR/mcp.in\" > \"$DIR/mcp.out\" 2> \"$DIR/mcp.err\" ) &\n        else\n          ( \"$BIN\" mcp serve < \"$DIR/mcp.in\" > \"$DIR/mcp.out\" 2> \"$DIR/mcp.err\" ) &\n        fi\n        echo 0 > \"$DIR/r/$n.code\"\n        continue\n      fi\n      ( sh -c \"$BIN --json $(cat \"$DIR/r/$n.cmd\")\" > \"$DIR/r/$n.out\" 2> \"$DIR/r/$n.err\"; echo $? > \"$DIR/r/$n.code\" ) &\n    done\n    sleep 0.02\n  done\n) &\nexec '{fixture}' --mode {mode} \"$@\"\n",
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

    fn finish_code(&self, id: &str) -> i32 {
        wait_until("agent command code", TIMEOUT, || {
            std::fs::read_to_string(self.dir.join("r").join(format!("{id}.code")))
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
        })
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

struct McpSession {
    writer: std::fs::File,
    out: PathBuf,
    next_id: u64,
}

impl McpSession {
    fn start(agent: &Agent, no_caller: bool) -> Self {
        let command = if no_caller { "MCP-NOCALLER" } else { "MCP" };
        let id = agent.start_call(command);
        let code = agent.finish_code(&id);
        assert_eq!(code, 0, "the MCP bridge command failed");
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(agent.dir.join("mcp.in"))
            .expect("open MCP input fifo");
        let mut session = Self {
            writer,
            out: agent.dir.join("mcp.out"),
            next_id: 1,
        };
        let init = session.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "entry-points-spec", "version": "1"}
            }),
        );
        assert!(init.get("error").is_none(), "MCP initialize failed: {init}");
        session.notify("notifications/initialized");
        session
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.writer, "{message}").expect("write MCP request");
        self.writer.flush().expect("flush MCP request");
        self.wait(id)
    }

    fn notify(&mut self, method: &str) {
        let message = json!({"jsonrpc": "2.0", "method": method});
        writeln!(self.writer, "{message}").expect("write MCP notification");
        self.writer.flush().expect("flush MCP notification");
    }

    fn wait(&self, id: u64) -> Value {
        wait_until("MCP response", TIMEOUT, || {
            let text = std::fs::read_to_string(&self.out).unwrap_or_default();
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|value| value["id"].as_u64() == Some(id))
        })
    }

    fn tools(&mut self) -> Vec<String> {
        let response = self.request("tools/list", json!({}));
        response["result"]["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

/// The tool error may arrive as a JSON-RPC error, an `isError` tool result with
/// JSON text, or a plain result. Normalise to the ApiError object when present.
fn mcp_payload(response: &Value) -> Value {
    if let Some(error) = response.get("error") {
        return error.clone();
    }
    if let Some(result) = response.get("result") {
        if result["isError"].as_bool() == Some(true) {
            if let Some(text) = result["content"]
                .as_array()
                .and_then(|content| content.first())
                .and_then(|content| content["text"].as_str())
            {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    return parsed.get("error").cloned().unwrap_or(parsed);
                }
                return json!({"message": text});
            }
        }
        return result.clone();
    }
    response.clone()
}

fn mcp_success(response: &Value) -> bool {
    response.get("error").is_none() && response["result"]["isError"].as_bool() != Some(true)
}

fn find_approval_id(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if text.starts_with("approval-") => Some(text.clone()),
        Value::Array(items) => items.iter().find_map(find_approval_id),
        Value::Object(fields) => fields.values().find_map(find_approval_id),
        _ => None,
    }
}

fn mcp_request_id(response: &Value) -> Option<String> {
    let payload = mcp_payload(response);
    payload
        .get("request_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            payload
                .get("data")
                .and_then(|data| data["request_id"].as_str())
                .map(str::to_owned)
        })
        .or_else(|| find_approval_id(&payload))
}

fn write_mcp_policy(host: &Host, allow: &[&str]) {
    let policy = json!({
        "version": 1,
        "enabled": true,
        "allow": allow,
        "plugin_tools": false,
        "resources": true
    });
    std::fs::write(
        host.profile.join("mcp.json"),
        serde_json::to_string_pretty(&policy).expect("serialize mcp policy"),
    )
    .expect("write mcp policy");
}

#[test]
fn cli_and_mcp_share_one_request() {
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
    write_mcp_policy(&host, &["threads"]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let cli = agent.read(target);
    let cli_id = assert_pending(&cli, "blocked CLI read");
    let mut mcp = McpSession::start(&agent, false);
    let response = mcp.call_tool("threads.read", json!({"thread": target}));
    let text = response.to_string();
    assert!(
        text.contains("-32011") || text.contains("permission_request_pending"),
        "the MCP read pends: {response}"
    );
    let mcp_id = mcp_request_id(&response)
        .unwrap_or_else(|| panic!("MCP pending response has no request id: {response}"));
    assert_eq!(
        mcp_id, cli_id,
        "the same blocked attempt through CLI and MCP shares one request"
    );
    assert_eq!(host.pending().len(), 1, "no duplicate request");
}

#[test]
fn independent_local_agent_uses_agent_actions_without_an_owner_token() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    let (agent, chat) = Agent::start(&host, "opencode", "scoped", &layout.repo);
    let outside = host.create_thread("opencode", &layout.other);
    let outside_id = outside.to_string();
    let output = cli_raw(&host.profile, false, &["threads", "read", &outside_id]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(parse_json(&output.stdout)["thread"]["id"], outside);

    let rejected = cli_raw(&host.profile, false, &["permissions", "pending"]);
    assert_eq!(rejected.status.code(), Some(4));
    assert!(host.pending().is_empty());

    let missing = agent.call("CHECK-MISSING-CHAT-GRANT");
    assert_eq!(missing.code, Some(4));
    assert_eq!(missing.json["error"]["code"], "permission_denied");
    assert!(missing.json.get("threads").is_none());

    let request_id = assert_pending(&agent.read(outside), "chat caller stays scoped");
    host.approve(&request_id, "thread");
    assert_eq!(agent.read(outside).json["thread"]["id"], outside);
    assert!(agent.read(chat).code.is_some_and(|code| code == 0));
    assert!(host.pending().is_empty(), "approved or in-scope calls do not ask again");
}

#[test]
fn mcp_keeps_identity_and_cannot_act_as_owner() {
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
    write_mcp_policy(&host, &["threads"]);
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let cli_id = assert_pending(&agent.read(target), "blocked CLI read");
    let mut mcp = McpSession::start(&agent, false);
    let response = mcp.call_tool("threads.read", json!({"thread": target}));
    let mcp_id = mcp_request_id(&response)
        .unwrap_or_else(|| panic!("MCP response has no request id: {response}"));
    assert_eq!(mcp_id, cli_id, "MCP keeps the same authenticated identity");
    let pending = host.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["owning_thread"].as_u64(), Some(chat));
    assert!(
        pending[0]["requester"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "the request names the MCP/CLI requester: {pending:?}"
    );

    let tools = mcp.tools();
    assert!(
        !tools.iter().any(|tool| {
            tool.contains("approve")
                || tool.contains("deny")
                || tool == "grant.issue"
                || tool == "grant.revoke"
        }),
        "MCP never exposes approval or owner-only tools: {tools:?}"
    );
    let approve = mcp.call_tool(
        "permissions.approve",
        json!({"request": cli_id, "scope": "thread"}),
    );
    assert!(
        !mcp_success(&approve),
        "an MCP call cannot approve a request: {approve}"
    );
}

#[test]
fn grant_lets_every_route_proceed() {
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
    write_mcp_policy(&host, &["threads"]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let request = assert_pending(&agent.read(target), "blocked read");
    let scope = pending_scope(&host, &request);
    host.approve(&request, &scope);

    assert_allowed(&agent.read(target), target, "CLI read after approval");
    let mut mcp = McpSession::start(&agent, false);
    let response = mcp.call_tool("threads.read", json!({"thread": target}));
    assert!(
        mcp_success(&response),
        "the matching grant lets the MCP route proceed: {response}"
    );
    assert!(
        response.to_string().contains(&target.to_string()),
        "the MCP route returns the target content: {response}"
    );
}

#[test]
fn mcp_binds_without_caller_marker() {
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
    write_mcp_policy(&host, &["threads"]);
    let (agent, chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let cli_id = assert_pending(&agent.read(target), "the CLI request");
    // AKERFLUX_GRANT is set; AKERFLUX_CALLER is unset for this bridge.
    let mut mcp = McpSession::start(&agent, true);
    let response = mcp.call_tool("threads.read", json!({"thread": target}));
    let mcp_id = mcp_request_id(&response)
        .unwrap_or_else(|| panic!("MCP response has no request id: {response}"));
    assert_eq!(
        mcp_id, cli_id,
        "the grant identity binds the MCP call to the chat and shares the request"
    );
    assert_eq!(host.pending().len(), 1);
    let pending = host.pending();
    assert_eq!(pending[0]["owning_thread"].as_u64(), Some(chat));

    // It never behaves as owner.
    let tools = mcp.tools();
    assert!(
        !tools.iter().any(|tool| {
            tool.contains("approve") || tool.contains("deny") || tool == "grant.issue"
        }),
        "owner tools stay hidden without the caller marker: {tools:?}"
    );
    let approve = mcp.call_tool(
        "permissions.approve",
        json!({"request": cli_id, "scope": "thread"}),
    );
    assert!(
        !mcp_success(&approve),
        "the MCP call never behaves as owner: {approve}"
    );
}

#[test]
fn mcp_policy_omission_reaches_the_host() {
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
    // The MCP policy omits threads.read: discovery hides it, but the operation
    // still reaches the host and goes through the approval flow.
    write_mcp_policy(&host, &["catalog.list"]);
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);
    let target = host.create_thread("opencode", &layout.other);

    let mut mcp = McpSession::start(&agent, false);
    let response = mcp.call_tool("threads.read", json!({"thread": target}));
    let text = response.to_string();
    assert!(
        text.contains("-32011") || text.contains("permission_request_pending"),
        "an omitted operation reaches the host and pends: {response}"
    );
    let mcp_id = mcp_request_id(&response)
        .unwrap_or_else(|| panic!("MCP pending response has no request id: {response}"));
    let cli_id = assert_pending(&agent.read(target), "the CLI request");
    assert_eq!(
        mcp_id, cli_id,
        "the omitted MCP operation shares the CLI request"
    );
    assert_eq!(host.pending().len(), 1);

    // A matching grant lets the omitted operation proceed.
    let scope = pending_scope(&host, &cli_id);
    host.approve(&cli_id, &scope);
    let retry = mcp.call_tool("threads.read", json!({"thread": target}));
    assert!(
        mcp_success(&retry),
        "a matching grant lets the omitted operation proceed: {retry}"
    );
}

#[test]
fn owner_only_operations_are_requestable_but_not_executable() {
    let dir = scratch();
    let layout = tree(dir.path());
    let host = Host::start(dir);
    allow_capabilities(
        &host,
        &[
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let (agent, _chat) = Agent::start(&host, "opencode", "reader", &layout.repo);

    let attempt = agent.call("grant issue --caller probe --allow threads.read");
    let request = assert_pending(&attempt, "an owner-only operation is requestable");
    let scope = pending_scope(&host, &request);
    host.approve(&request, &scope);

    let retry = agent.call("grant issue --caller probe --allow threads.read");
    assert_eq!(
        retry.code,
        Some(4),
        "approval never transfers owner identity: {}",
        retry.json
    );
    assert_eq!(error_code(&retry), "permission_denied");

    let owner = owner_json(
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
    assert!(
        owner["grant"]["id"].is_string(),
        "the owner executes the operation separately: {owner}"
    );
}

#[test]
fn policy_presets_and_default_denies_are_visible() {
    let dir = scratch();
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
    write_mcp_policy(&host, &["threads"]);

    let policy = owner_json(&host.profile, &["terminal", "policy"]);
    let action = policy["groups"].as_array().and_then(|groups| {
        groups.iter().find_map(|group| {
            group["actions"].as_array().and_then(|actions| {
                actions
                    .iter()
                    .find(|action| action["id"] == "threads.delete")
            })
        })
    });
    let action =
        action.unwrap_or_else(|| panic!("threads.delete is visible in the policy: {policy}"));
    assert_eq!(
        action["checked"], false,
        "a default-deny entry is visible and unchecked: {action}"
    );
    let allowed = policy["allow"]
        .as_array()
        .map(|allow| allow.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        allowed.contains(&"threads.read"),
        "the allow list is visible: {policy}"
    );

    let mcp = owner_json(&host.profile, &["mcp", "policy"]);
    assert!(
        mcp["path"].as_str().is_some_and(|path| !path.is_empty()),
        "the MCP policy reports its path: {mcp}"
    );
    let effective = mcp.to_string();
    assert!(
        effective.contains("threads.read") && effective.contains("threads.list"),
        "the MCP policy prints expanded operation ids: {mcp}"
    );
    assert!(
        effective.contains("not_exposed"),
        "omitted operations are labelled not_exposed: {mcp}"
    );
}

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

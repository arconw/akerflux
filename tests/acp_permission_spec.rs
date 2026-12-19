//! Focused native ACP permission lifecycle tests against the deterministic
//! mock ACP fixture and the public owner CLI.
//!
//! Run:
//!   cargo test --test acp_permission_spec -- --test-threads=1

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(20);

fn scratch_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/acp-permission");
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

    fn configure_fixture(&self, mode: &str) {
        owner_json(
            &self.profile,
            &[
                "agents",
                "config",
                "opencode",
                "--command",
                FIXTURE,
                "--args",
                &format!("--mode {mode}"),
            ],
        );
    }

    fn create_thread(&self, name: &str) -> u64 {
        let workspace = self._dir.path().join(name);
        std::fs::create_dir_all(&workspace).expect("workspace");
        owner_json(
            &self.profile,
            &[
                "threads",
                "create",
                "opencode",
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

    fn pending_native(&self) -> Vec<Value> {
        self.pending()
            .into_iter()
            .filter(|request| request["capability"] == "acp.permission")
            .collect()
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

    fn adapter_prompts(&self, thread: u64) -> Vec<Value> {
        owner_json(&self.profile, &["permissions", "list", &thread.to_string()])["permissions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn transcript_text(&self, thread: u64) -> String {
        owner_json(&self.profile, &["threads", "read", &thread.to_string()])["thread"]["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|message| message["text"].as_str().map(ToOwned::to_owned))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn thread_state(&self, thread: u64) -> String {
        owner_json(&self.profile, &["threads", "read", &thread.to_string()])["state"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_native_pending(host: &Host) -> Value {
    wait_until("native ACP permission pending", || {
        host.pending_native().into_iter().next()
    })
}

fn wait_outcome(host: &Host, thread: u64, outcome: &str, expected_count: usize) {
    wait_until("adapter permission outcome", || {
        let text = host.transcript_text(thread);
        (text.contains(outcome)
            && text.matches("permission:").count() >= expected_count
            && host.thread_state(thread) == "idle")
            .then_some(())
    });
    assert_eq!(
        host.transcript_text(thread).matches("permission:").count(),
        expected_count,
        "the adapter receives exactly one outcome per request"
    );
}

#[test]
fn owner_approve_resolves_one_adapter_request_and_lifecycle() {
    let host = Host::start(scratch());
    host.configure_fixture("permission");
    let thread = host.create_thread("approve");
    host.send(thread, "request permission");
    let pending = wait_native_pending(&host);
    let request_id = pending["id"].as_str().expect("request id").to_owned();
    assert_eq!(pending["owning_thread"].as_u64(), Some(thread));
    assert_eq!(pending["target"], thread.to_string());
    assert_eq!(pending["scope"], "thread");
    assert_eq!(pending["requester"], "opencode");
    assert_eq!(pending["reason"], "Write fixture file");
    assert_eq!(pending["status"], "pending");

    let prompts = host.adapter_prompts(thread);
    assert_eq!(prompts.len(), 1, "one adapter prompt: {prompts:?}");
    assert_eq!(prompts[0]["request_id"], request_id);
    assert_eq!(prompts[0]["title"], "Write fixture file");
    assert_eq!(
        prompts[0]["options"],
        serde_json::json!(["Allow once", "Reject"])
    );

    let approved = owner_json(
        &host.profile,
        &["permissions", "approve", &request_id, "--scope", "thread"],
    );
    assert_eq!(approved["request"]["status"], "approved");
    assert_eq!(approved["request"]["id"], request_id);
    let grant = &approved["grant"];
    assert_eq!(grant["request_id"], request_id);
    assert_eq!(grant["capability"], "acp.permission");
    assert_eq!(grant["target"], thread.to_string());
    assert_eq!(grant["scope"], "thread");
    assert_eq!(grant["status"], "active");
    let grant_id = grant["id"].as_str().expect("grant id").to_owned();

    wait_outcome(&host, thread, "permission:selected:allow-once", 1);
    assert_eq!(host.thread_state(thread), "idle");
    assert!(host.adapter_prompts(thread).is_empty());

    let audit = host.audit();
    let kinds: Vec<&str> = audit
        .iter()
        .filter(|event| event["request_id"] == request_id)
        .filter_map(|event| event["event"].as_str())
        .collect();
    assert_eq!(kinds, ["requested", "approved"]);
    let approved_event = audit
        .iter()
        .find(|event| event["event"] == "approved")
        .expect("approved audit event");
    assert_eq!(approved_event["actor"], "user:owner");
    assert_eq!(approved_event["grant_id"], grant_id);

    let grants = host.grants();
    assert!(
        grants
            .iter()
            .any(|row| row["id"] == grant_id && row["capability"] == "acp.permission"),
        "scoped grant is listed: {grants:?}"
    );

    for args in [
        vec!["permissions", "approve", &request_id, "--scope", "thread"],
        vec!["permissions", "deny", &request_id, "--scope", "thread"],
    ] {
        let output = cli_raw(&host.profile, true, &args);
        assert_eq!(output.status.code(), Some(5), "duplicate decision exits 5");
        let json = parse_json(&output.stdout);
        assert_eq!(json["error"]["code"], "conflict");
    }
    assert_eq!(
        host.transcript_text(thread).matches("permission:").count(),
        1,
        "duplicates do not reach the adapter"
    );
    assert_eq!(
        host.audit()
            .iter()
            .filter(|event| event["request_id"] == request_id)
            .count(),
        2
    );

    let revoked = owner_json(&host.profile, &["grant", "revoke", &grant_id]);
    assert_eq!(revoked["grant"]["status"], "revoked");
    let audit = host.audit();
    let revoked_event = audit.last().expect("revoked audit event");
    assert_eq!(revoked_event["event"], "revoked");
    assert_eq!(revoked_event["request_id"], request_id);
    assert_eq!(revoked_event["grant_id"], grant_id);

    // A new native request needs a fresh owner decision; the first grant is
    // not standing authority for another adapter prompt.
    host.send(thread, "request permission again");
    let next = wait_native_pending(&host);
    assert_ne!(next["id"], request_id);
    assert_eq!(
        host.transcript_text(thread).matches("permission:").count(),
        1
    );
    owner_json(
        &host.profile,
        &[
            "permissions",
            "deny",
            next["id"].as_str().unwrap(),
            "--scope",
            "thread",
        ],
    );
    wait_outcome(&host, thread, "permission:selected:reject-once", 2);
}

#[test]
fn owner_deny_uses_the_offered_reject_choice() {
    let host = Host::start(scratch());
    host.configure_fixture("permission");
    let thread = host.create_thread("deny");
    host.send(thread, "request permission");
    let pending = wait_native_pending(&host);
    let request_id = pending["id"].as_str().expect("request id").to_owned();

    let denied = owner_json(
        &host.profile,
        &["permissions", "deny", &request_id, "--scope", "thread"],
    );
    assert_eq!(denied["request"]["status"], "denied");
    assert_eq!(denied["request"]["id"], request_id);
    assert!(denied.get("grant").is_none());
    assert!(host.grants().is_empty(), "denial creates no grant");

    wait_outcome(&host, thread, "permission:selected:reject-once", 1);
    assert_eq!(host.thread_state(thread), "idle");
    let audit = host.audit();
    let kinds: Vec<&str> = audit
        .iter()
        .filter(|event| event["request_id"] == request_id)
        .filter_map(|event| event["event"].as_str())
        .collect();
    assert_eq!(kinds, ["requested", "denied"]);
    let denied_event = audit
        .iter()
        .find(|event| event["event"] == "denied")
        .expect("denied audit event");
    assert_eq!(denied_event["actor"], "user:owner");
    assert!(denied_event["grant_id"].is_null());

    let output = cli_raw(
        &host.profile,
        true,
        &["permissions", "deny", &request_id, "--scope", "thread"],
    );
    assert_eq!(output.status.code(), Some(5));
    assert_eq!(parse_json(&output.stdout)["error"]["code"], "conflict");
    assert_eq!(
        host.transcript_text(thread).matches("permission:").count(),
        1
    );
    assert_eq!(host.audit().len(), 2);
}

#[test]
fn desktop_choice_path_shares_the_record_and_audit() {
    let host = Host::start(scratch());
    host.configure_fixture("permission");
    let thread = host.create_thread("desktop");
    host.send(thread, "request permission");
    let pending = wait_native_pending(&host);
    let request_id = pending["id"].as_str().expect("request id").to_owned();
    let prompts = host.adapter_prompts(thread);
    let permission_id = prompts[0]["id"].as_u64().expect("adapter prompt id");

    let resolved = owner_json(
        &host.profile,
        &[
            "permissions",
            "resolve",
            &thread.to_string(),
            &permission_id.to_string(),
            "--choice",
            "1",
        ],
    );
    assert_eq!(resolved["resolved"], true);
    wait_outcome(&host, thread, "permission:selected:reject-once", 1);

    let record = owner_json(&host.profile, &["permissions", "status", &request_id]);
    assert_eq!(record["request"]["status"], "denied");
    let audit = host.audit();
    let denied = audit
        .iter()
        .find(|event| event["event"] == "denied" && event["request_id"] == request_id)
        .expect("desktop denial audited");
    assert_eq!(denied["actor"], "user:owner");
    assert!(host.grants().is_empty());
    assert!(host.adapter_prompts(thread).is_empty());

    let duplicate = cli_raw(
        &host.profile,
        true,
        &[
            "permissions",
            "resolve",
            &thread.to_string(),
            &permission_id.to_string(),
            "--choice",
            "1",
        ],
    );
    assert_eq!(
        duplicate.status.code(),
        Some(5),
        "duplicate resolve exits 5"
    );
    assert_eq!(parse_json(&duplicate.stdout)["error"]["code"], "conflict");
    assert_eq!(
        host.transcript_text(thread).matches("permission:").count(),
        1
    );
    assert_eq!(host.audit().len(), 2);
}

#[test]
fn stale_record_after_disconnect_and_restart_cannot_execute() {
    let mut host = Host::start(scratch());
    host.configure_fixture("permission-exit");
    let thread = host.create_thread("stale");
    host.send(thread, "request then exit");
    let pending = wait_native_pending(&host);
    let request_id = pending["id"].as_str().expect("request id").to_owned();
    wait_until("adapter disconnect", || {
        (host.thread_state(thread) == "disconnected").then_some(())
    });
    assert!(host.adapter_prompts(thread).is_empty());

    let audit_before = host.audit();
    let output = cli_raw(
        &host.profile,
        true,
        &["permissions", "approve", &request_id, "--scope", "thread"],
    );
    assert_eq!(
        output.status.code(),
        Some(5),
        "a stale approval is refused: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let error = parse_json(&output.stdout);
    assert_eq!(error["error"]["code"], "invalid_state");
    assert_eq!(host.audit(), audit_before, "no decision was recorded");
    assert_eq!(
        owner_json(&host.profile, &["permissions", "status", &request_id])["request"]["status"],
        "pending",
        "the stale record stays auditable and inert"
    );
    assert!(host.grants().is_empty());

    host.restart();
    assert_eq!(
        host.audit(),
        audit_before,
        "audit survives restart unchanged"
    );
    let output = cli_raw(
        &host.profile,
        true,
        &["permissions", "approve", &request_id, "--scope", "thread"],
    );
    assert_eq!(output.status.code(), Some(5));
    assert_eq!(parse_json(&output.stdout)["error"]["code"], "invalid_state");
    assert_eq!(host.audit(), audit_before);
    assert!(host.grants().is_empty());
    assert!(host.adapter_prompts(thread).is_empty());
}

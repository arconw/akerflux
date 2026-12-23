//! End-to-end local API and CLI checks against disposable hosts.
//!
//! Every profile and workspace lives under `.tmp/akerflux-acp/09-local-api-cli`.
//! The tests use the deterministic ACP fixture through the saved agent launch
//! settings, so no Claude Code adapter is started.

use akerflux::api::{ApiServer, HostStartError, Profile};
use akerflux::app::Controller;
use akerflux::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use akerflux::ui::{AgentConfig, AppBridge, AppWindow};
use serde_json::Value;
use slint::{ModelRc, VecModel};
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch() -> tempfile::TempDir {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/09-local-api-cli/tests");
    std::fs::create_dir_all(&root).expect("create API test root");
    tempfile::Builder::new()
        .prefix("api-")
        .tempdir_in(root)
        .expect("temporary API profile")
}

fn workspace(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).expect("workspace directory");
    path
}

struct Host {
    child: Child,
    profile: PathBuf,
}

impl Host {
    fn start(profile: &Path) -> Self {
        let child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(profile)
            .args(["host", "start"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start headless host");
        let mut host = Self {
            child,
            profile: profile.to_path_buf(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let output = cli_raw(&host.profile, None, &["version"]);
            if output.status.success() {
                return host;
            }
            if let Some(status) = host.child.try_wait().expect("host status") {
                panic!("host exited early with {status}");
            }
            assert!(Instant::now() < deadline, "timed out waiting for host");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = cli_raw(&self.profile, None, &["host", "stop"]);
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
    }
}

struct Watch {
    child: Child,
    reader: BufReader<ChildStdout>,
}

impl Watch {
    fn start(profile: &Path, args: &[&str]) -> Self {
        Self::start_with_grant(profile, None, args)
    }

    fn start_with_grant(profile: &Path, grant: Option<&str>, args: &[&str]) -> Self {
        let mut command = Command::new(BIN);
        command.arg("--json").arg("--profile").arg(profile);
        if let Some(grant) = grant {
            command.arg("--grant").arg(grant);
        } else {
            command.arg("--owner");
        }
        let mut child = command
            .arg("events")
            .arg("watch")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start event watch");
        let reader = BufReader::new(child.stdout.take().expect("watch stdout"));
        Self { child, reader }
    }

    fn next(&mut self) -> Value {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).expect("read event line");
        assert!(read > 0, "event watch closed unexpectedly");
        serde_json::from_str(&line).expect("valid event JSON")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn cli_raw(profile: &Path, grant: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    command.arg("--json").arg("--profile").arg(profile);
    if let Some(grant) = grant {
        command.arg("--grant").arg(grant);
    } else {
        command.arg("--owner");
    }
    command.args(args).output().expect("run akerflux CLI")
}

fn cli_raw_bare(profile: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(profile)
        .args(args)
        .output()
        .expect("run akerflux CLI without credentials")
}

fn cli_json(profile: &Path, grant: Option<&str>, args: &[&str]) -> Value {
    let output = cli_raw(profile, grant, args);
    assert!(
        output.status.success(),
        "CLI {:?} failed with {:?}: {}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("machine JSON output")
}

fn cli_failure(profile: &Path, grant: Option<&str>, args: &[&str]) -> (i32, Value, String) {
    let output = cli_raw(profile, grant, args);
    assert!(
        !output.status.success(),
        "CLI {:?} unexpectedly succeeded",
        args
    );
    let stdout: Value = serde_json::from_slice(&output.stdout).expect("machine error JSON");
    (
        output.status.code().unwrap_or(-1),
        stdout,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn wait_for(profile: &Path, mut condition: impl FnMut(&Value) -> bool, args: &[&str]) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        // These lifecycle tests exercise the parent after an owner has
        // approved its explicit in-scope subagent creation request.
        approve_pending_subagent_creates(profile);
        let value = cli_json(profile, None, args);
        if condition(&value) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {:?}: {value}",
            args
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn approve_pending_subagent_creates(profile: &Path) {
    let output = cli_raw(profile, None, &["permissions", "pending"]);
    if !output.status.success() {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) else {
        return;
    };
    let Some(requests) = value["requests"].as_array() else {
        return;
    };
    for request in requests {
        if request["capability"] != "subagents.create" || request["status"] != "pending" {
            continue;
        }
        let (Some(id), Some(scope)) = (request["id"].as_str(), request["scope"].as_str()) else {
            continue;
        };
        let output = cli_raw(
            profile,
            None,
            &["permissions", "approve", "--scope", scope, id],
        );
        assert!(
            output.status.success(),
            "test owner could not approve subagent creation {id}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn thread_id(value: &Value) -> u64 {
    value
        .pointer("/thread/id")
        .and_then(Value::as_u64)
        .expect("thread id")
}

fn issue_token(profile: &Path, caller: &str, allow: &[&str]) -> (String, String) {
    let mut args = vec!["grant", "issue", "--caller", caller];
    for allow in allow {
        args.push("--allow");
        args.push(allow);
    }
    let value = cli_json(profile, None, &args);
    (
        value["token"].as_str().expect("grant token").to_owned(),
        value["grant"]["id"].as_str().expect("grant id").to_owned(),
    )
}

fn save_agent_state(profile: &Path, mode: &str) {
    save_agent_state_with_args(profile, mode, "");
}

fn save_agent_state_with_args(profile: &Path, mode: &str, extra: &str) {
    let mut state = PersistedState::empty(UiSettings::default());
    state.agents = AgentSettings {
        agents: vec![AgentSetting {
            id: "opencode".into(),
            enabled: true,
            command: FIXTURE.into(),
            args: format!("--mode {mode}{extra}"),
            env: String::new(),
            ..Default::default()
        }],
        ..Default::default()
    };
    Store::new(profile.join("state.json"))
        .save(&state)
        .expect("seed agent setting");
}

fn save_subagent_state(profile: &Path, parent_mode: &str, child_mode: &str, parent_extra: &str) {
    let mut state = PersistedState::empty(UiSettings::default());
    for (id, mode, extra) in [
        ("opencode", parent_mode, parent_extra),
        ("codex", child_mode, ""),
    ] {
        state.agents.agents.push(AgentSetting {
            id: id.into(),
            enabled: true,
            command: FIXTURE.into(),
            args: format!("--mode {mode}{extra}"),
            env: String::new(),
            ..Default::default()
        });
    }
    Store::new(profile.join("state.json"))
        .save(&state)
        .expect("seed subagent settings");
}

fn subagent_ids(listed: &Value, parent: u64) -> Vec<u64> {
    listed["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|thread| thread["subagent"]["parent"] == parent)
        .filter_map(|thread| thread["id"].as_u64())
        .collect()
}

#[test]
fn host_cli_catalog_preferences_grants_events_and_profile_ownership() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let first_workspace = workspace(scratch.path(), "first");
    let second_workspace = workspace(scratch.path(), "second");
    let host = Host::start(&profile);

    let version = cli_json(&profile, None, &["version"]);
    assert_eq!(version["api_version"], 1);
    assert_eq!(version["caller"]["kind"], "owner");
    assert_eq!(version["capabilities"]["events"], true);

    let catalog = cli_json(&profile, None, &["catalog"]);
    let operations = catalog["operations"].as_array().expect("operations");
    assert!(
        operations
            .iter()
            .any(|operation| { operation["id"] == "threads.send" && operation["async"] == true })
    );
    assert!(
        operations
            .iter()
            .any(|operation| { operation["id"] == "sessions.reconnect" })
    );
    assert!(
        operations
            .iter()
            .any(|operation| { operation["id"] == "agents.check" && operation["async"] == true })
    );
    for (id, phrase) in [
        ("threads.resolve", "approval before existence is checked"),
        ("threads.read", "approval before existence is checked"),
        ("sessions.resolve", "approval before existence is checked"),
        ("permissions.pending", "credentials not bound to a chat"),
    ] {
        let operation = operations
            .iter()
            .find(|operation| operation["id"] == id)
            .unwrap_or_else(|| panic!("catalog includes {id}"));
        assert!(
            operation["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains(phrase)),
            "catalog summary for {id} should describe the unbound approval path: {operation}"
        );
    }
    for decision in [
        "permissions.approve",
        "permissions.deny",
        "permissions.resolve",
    ] {
        let operation = operations
            .iter()
            .find(|operation| operation["id"] == decision)
            .unwrap_or_else(|| panic!("catalog includes {decision}"));
        assert_eq!(operation["requestable"], false);
        assert!(
            operation.get("default_deny").is_none(),
            "the catalog does not mislabel owner-only state as default deny"
        );
    }
    assert!(
        catalog["groups"]
            .as_array()
            .is_some_and(|groups| groups.iter().any(|group| group == "threads"))
    );

    let created = cli_json(
        &profile,
        None,
        &[
            "threads",
            "create",
            "opencode",
            first_workspace.to_str().expect("workspace"),
        ],
    );
    let thread = thread_id(&created);
    let renamed = cli_json(
        &profile,
        None,
        &["threads", "rename", &thread.to_string(), "Renamed"],
    );
    assert_eq!(renamed["thread"]["title"], "Renamed");
    let unchanged = cli_json(
        &profile,
        None,
        &["threads", "rename", &thread.to_string(), "Renamed"],
    );
    assert_eq!(unchanged["thread"]["title"], "Renamed");
    assert_eq!(
        cli_json(&profile, None, &["threads", "select", &thread.to_string()])["selection"],
        thread
    );

    let read = cli_json(&profile, None, &["threads", "read", &thread.to_string()]);
    assert_eq!(
        read["thread"]["workspace"],
        first_workspace.to_str().unwrap()
    );
    assert_eq!(read["queue"], serde_json::json!([]));

    let set_workspace = cli_json(
        &profile,
        None,
        &[
            "workspace",
            "set",
            &thread.to_string(),
            second_workspace.to_str().expect("workspace"),
        ],
    );
    assert_eq!(
        set_workspace["thread"]["workspace"],
        second_workspace.to_str().unwrap()
    );
    let refresh = cli_json(
        &profile,
        None,
        &["workspace", "diff", &thread.to_string(), "--refresh"],
    );
    assert_eq!(refresh["loading"], true);
    wait_for(
        &profile,
        |value| value["diff"]["loading"] == false,
        &["workspace", "diff", &thread.to_string()],
    );

    let relative = cli_failure(
        &profile,
        None,
        &["threads", "create", "opencode", "relative/path"],
    );
    assert_eq!(relative.0, 2);

    cli_json(&profile, None, &["preferences", "set", "theme", "ember"]);
    let preferences = cli_json(&profile, None, &["preferences", "get"]);
    assert_eq!(preferences["preferences"]["theme"], "ember");

    let zero_expiry = cli_failure(
        &profile,
        None,
        &[
            "grant",
            "issue",
            "--caller",
            "zero-expiry",
            "--allow",
            "threads.list",
            "--expires",
            "0",
        ],
    );
    assert_eq!(zero_expiry.0, 2);
    assert_eq!(zero_expiry.1["error"]["code"], "invalid_argument");
    let grants = cli_json(&profile, None, &["grant", "list"]);
    assert!(
        grants["grants"]
            .as_array()
            .is_some_and(|items| items.iter().all(|grant| grant["caller"] != "zero-expiry"))
    );

    let misspelled_expiry = cli_failure(
        &profile,
        None,
        &[
            "call",
            "grant.issue",
            r#"{"caller":"misspelled","allow":["threads.list"],"expires":3600}"#,
        ],
    );
    assert_eq!(misspelled_expiry.0, 2);
    assert_eq!(misspelled_expiry.1["error"]["code"], "invalid_argument");
    let grants = cli_json(&profile, None, &["grant", "list"]);
    assert!(
        grants["grants"]
            .as_array()
            .is_some_and(|items| items.iter().all(|grant| grant["caller"] != "misspelled"))
    );

    let (token_a, grant_a) = issue_token(&profile, "agent-a", &["threads.list", "threads.read"]);
    let listed = cli_json(&profile, Some(&token_a), &["threads", "list"]);
    assert_eq!(
        listed["threads"],
        serde_json::json!([]),
        "a terminal grant without a chat binding has no workspace authority"
    );

    let denied = cli_failure(&profile, Some(&token_a), &["agents", "list"]);
    assert_eq!(denied.0, 4);
    assert_eq!(denied.1["error"]["code"], "permission_request_pending");
    assert!(denied.1["error"]["request_id"].is_string());
    assert!(denied.2.to_lowercase().contains("approval is pending"));

    let generic = cli_failure(
        &profile,
        Some(&token_a),
        &[
            "call",
            "preferences.set",
            r#"{"preferences":{"theme":"daylight"}}"#,
        ],
    );
    assert_eq!(generic.0, 4);
    assert_eq!(generic.1["error"]["code"], "permission_request_pending");
    let still_ember = cli_json(&profile, None, &["preferences", "get"]);
    assert_eq!(still_ember["preferences"]["theme"], "ember");

    let (token_b, _) = issue_token(&profile, "agent-b", &["agents.list"]);
    let isolated = cli_failure(&profile, Some(&token_b), &["threads", "list"]);
    assert_eq!(isolated.0, 4);
    assert_eq!(isolated.1["error"]["code"], "permission_request_pending");

    let mut replay = Watch::start(&profile, &["--scope", "threads", "--last-seq", "0"]);
    let replay_result = replay.next();
    assert_eq!(replay_result["resync"], false);
    assert!(
        replay_result["replay"]
            .as_array()
            .is_some_and(|events| !events.is_empty())
    );
    drop(replay);

    let current = cli_json(
        &profile,
        None,
        &["call", "events.subscribe", r#"{"scopes":["threads"]}"#],
    );
    let current_seq = current["seq"].as_u64().expect("current event sequence");
    let mut watch = Watch::start(
        &profile,
        &["--scope", "threads", "--last-seq", &current_seq.to_string()],
    );
    let subscribed = watch.next();
    assert_eq!(subscribed["subscribed"], true);
    cli_json(
        &profile,
        None,
        &["threads", "rename", &thread.to_string(), "Event title"],
    );
    let event = watch.next();
    assert_eq!(event["kind"], "changed");
    assert!(event["scopes"].as_array().is_some_and(|scopes| {
        scopes
            .iter()
            .any(|scope| scope == &format!("thread:{thread}"))
    }));
    drop(watch);

    let (event_token, event_grant) = issue_token(
        &profile,
        "agent-events",
        &["threads.list", "events.subscribe"],
    );
    let mut agent_watch = Watch::start_with_grant(
        &profile,
        Some(&event_token),
        &["--scope", "threads", "--last-seq", &current_seq.to_string()],
    );
    assert_eq!(agent_watch.next()["subscribed"], true);
    cli_json(&profile, None, &["grant", "revoke", &event_grant]);
    let revoked_event = agent_watch.next();
    assert_eq!(revoked_event["kind"], "grant_revoked");
    assert!(
        revoked_event["seq"].as_u64().is_some(),
        "grant_revoked must carry a host sequence number: {revoked_event}"
    );
    drop(agent_watch);
    let revoked_subscribe = cli_failure(
        &profile,
        Some(&event_token),
        &["events", "watch", "--scope", "threads"],
    );
    assert_eq!(revoked_subscribe.0, 4);
    assert_eq!(revoked_subscribe.1["error"]["code"], "permission_denied");

    let (limited_token, _) = issue_token(&profile, "agent-limited", &["threads.list"]);
    let denied_subscribe = cli_failure(
        &profile,
        Some(&limited_token),
        &["events", "watch", "--scope", "threads"],
    );
    assert_eq!(denied_subscribe.0, 4);
    assert_eq!(
        denied_subscribe.1["error"]["code"],
        "permission_request_pending"
    );

    let mut resync_watch = Watch::start(
        &profile,
        &[
            "--scope",
            "threads",
            "--last-seq",
            "0",
            "--instance",
            "stale",
        ],
    );
    let resync = resync_watch.next();
    assert_eq!(resync["resync"], true);
    assert!(
        resync["state"]["threads"]
            .as_array()
            .is_some_and(|threads| threads
                .iter()
                .any(|item| item["id"] == serde_json::json!(thread)))
    );
    drop(resync_watch);

    cli_json(&profile, None, &["grant", "revoke", &grant_a]);
    let revoked = cli_failure(&profile, Some(&token_a), &["threads", "list"]);
    assert_eq!(revoked.0, 4);
    assert_eq!(revoked.1["error"]["code"], "permission_denied");

    let competing = Command::new(BIN)
        .arg("--profile")
        .arg(&profile)
        .args(["host", "start"])
        .output()
        .expect("run competing host");
    assert_eq!(competing.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&competing.stderr).contains("already running"));

    drop(host);
    assert!(!profile.join("host.sock").exists());
    assert!(!profile.join("host.lock").exists());
    assert!(!profile.join("owner.token").exists());

    let missing = cli_failure(&profile.join("missing"), None, &["threads", "list"]);
    assert_eq!(missing.0, 3);
    assert_eq!(missing.1["error"]["code"], "host_unavailable");

    let state = Store::new(profile.join("state.json"))
        .load()
        .expect("persisted state");
    assert_eq!(state.ui.theme, "ember");
    assert!(
        state
            .threads
            .iter()
            .any(|thread| thread.title == "Event title")
    );

    std::fs::write(
        profile.join("host.lock"),
        r#"{"pid":999999,"instance":"stale","endpoint":"unix:stale","started_at":0}"#,
    )
    .expect("stale lock");
    std::fs::write(profile.join("host.sock"), b"stale").expect("stale socket");
    let restarted = Host::start(&profile);
    assert!(restarted.profile.join("host.sock").exists());
}

#[test]
fn unbound_sessions_list_returns_empty_without_starting_listing() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let _host = Host::start(&profile);
    cli_json(
        &profile,
        None,
        &["terminal", "set", "sessions.list", "sessions.state"],
    );
    let (token, _grant_id) = issue_token(
        &profile,
        "unbound-session-reader",
        &["sessions.list", "sessions.state"],
    );

    let listed = cli_json(&profile, Some(&token), &["sessions", "list", "opencode"]);
    assert_eq!(listed["started"], false);
    assert!(listed["listing_id"].is_null());
    assert_eq!(listed["sessions"].as_array().map(Vec::len), Some(0));
    assert_eq!(listed["loading"], false);

    let state = cli_json(&profile, Some(&token), &["sessions", "state"]);
    assert!(state["listing_id"].is_null());
    assert_eq!(state["sessions"].as_array().map(Vec::len), Some(0));
    assert_eq!(state["loading"], false);
}

#[test]
fn unbound_terminal_targeted_requests_wait_for_owner_without_revealing_existence() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let target_workspace = workspace(scratch.path(), "target-workspace");
    let _host = Host::start(&profile);
    let target = thread_id(&cli_json(
        &profile,
        None,
        &[
            "threads",
            "create",
            "opencode",
            target_workspace.to_str().expect("workspace"),
        ],
    ));
    cli_json(
        &profile,
        None,
        &[
            "threads",
            "rename",
            &target.to_string(),
            "VISIBLE_AFTER_APPROVAL",
        ],
    );
    cli_json(
        &profile,
        None,
        &["terminal", "set", "threads.resolve", "threads.read"],
    );
    let (token, grant_id) = issue_token(
        &profile,
        "unbound-reader",
        &["threads.resolve", "threads.read"],
    );

    let existing = cli_failure(
        &profile,
        Some(&token),
        &["threads", "resolve", &target.to_string()],
    );
    let missing = cli_failure(&profile, Some(&token), &["threads", "resolve", "9999999"]);
    let existing_read = cli_failure(
        &profile,
        Some(&token),
        &["threads", "read", &target.to_string()],
    );
    let missing_read = cli_failure(&profile, Some(&token), &["threads", "read", "9999999"]);
    for (status, error, _) in [&existing, &missing, &existing_read, &missing_read] {
        assert_eq!(*status, 4);
        assert_eq!(error["error"]["code"], "permission_request_pending");
    }
    assert_eq!(
        existing.1["error"]["message"],
        missing.1["error"]["message"]
    );
    assert_eq!(
        existing_read.1["error"]["message"],
        missing_read.1["error"]["message"]
    );
    assert!(!existing.1.to_string().contains("VISIBLE_AFTER_APPROVAL"));
    assert!(!missing.1.to_string().contains("VISIBLE_AFTER_APPROVAL"));
    assert!(
        !existing_read
            .1
            .to_string()
            .contains("VISIBLE_AFTER_APPROVAL")
    );
    assert!(
        !missing_read
            .1
            .to_string()
            .contains("VISIBLE_AFTER_APPROVAL")
    );
    let existing_request = existing.1["error"]["request_id"]
        .as_str()
        .expect("existing request ID");
    let missing_request = missing.1["error"]["request_id"]
        .as_str()
        .expect("missing request ID");
    assert_ne!(existing_request, missing_request);
    let existing_read_request = existing_read.1["error"]["request_id"]
        .as_str()
        .expect("existing read request ID");
    let missing_read_request = missing_read.1["error"]["request_id"]
        .as_str()
        .expect("missing read request ID");
    assert_ne!(existing_read_request, missing_read_request);

    let pending = cli_json(&profile, None, &["permissions", "pending"]);
    let requests = pending["requests"].as_array().expect("pending requests");
    let request_for = |id: &str| {
        requests
            .iter()
            .find(|request| request["id"] == id)
            .unwrap_or_else(|| panic!("owner pending list omitted request {id}: {pending}"))
    };
    for (id, capability, target_id) in [
        (existing_request, "threads.resolve", target.to_string()),
        (missing_request, "threads.resolve", "9999999".into()),
        (existing_read_request, "threads.read", target.to_string()),
        (missing_read_request, "threads.read", "9999999".into()),
    ] {
        let request = request_for(id);
        assert!(request["owning_thread"].is_null(), "{request}");
        assert_eq!(request["requester"], format!("terminal:{grant_id}"));
        assert_eq!(request["capability"], capability);
        assert_eq!(request["target"], target_id);
        assert_eq!(request["scope"], "thread");
    }

    cli_json(
        &profile,
        None,
        &[
            "permissions",
            "approve",
            existing_request,
            "--scope",
            "thread",
        ],
    );
    let resolved = cli_json(
        &profile,
        Some(&token),
        &["threads", "resolve", &target.to_string()],
    );
    assert_eq!(resolved["thread"]["title"], "VISIBLE_AFTER_APPROVAL");
    assert!(resolved["thread"].get("messages").is_none());

    cli_json(
        &profile,
        None,
        &[
            "permissions",
            "approve",
            existing_read_request,
            "--scope",
            "thread",
        ],
    );
    let read = cli_json(
        &profile,
        Some(&token),
        &["threads", "read", &target.to_string()],
    );
    assert_eq!(read["thread"]["title"], "VISIBLE_AFTER_APPROVAL");
    assert!(read["thread"]["messages"].is_array());

    cli_json(
        &profile,
        None,
        &["permissions", "deny", missing_request, "--scope", "thread"],
    );
    let denied_retry = cli_failure(&profile, Some(&token), &["threads", "resolve", "9999999"]);
    assert_eq!(denied_retry.1["error"]["code"], "permission_request_denied");

    cli_json(
        &profile,
        None,
        &[
            "permissions",
            "deny",
            missing_read_request,
            "--scope",
            "thread",
        ],
    );
    let denied_read_retry = cli_failure(&profile, Some(&token), &["threads", "read", "9999999"]);
    assert_eq!(
        denied_read_retry.1["error"]["code"],
        "permission_request_denied"
    );
}

#[test]
fn cli_requires_explicit_owner_and_agent_context_cannot_escalate() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let _host = Host::start(&profile);

    let no_credentials = cli_raw_bare(&profile, &["version"]);
    assert!(no_credentials.status.success());
    let local: Value = serde_json::from_slice(&no_credentials.stdout).expect("version JSON");
    assert_eq!(local["caller"]["kind"], "local");

    let (token, _) = issue_token(&profile, "agent-env", &["threads.list", "system.version"]);
    let agent_version = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(&profile)
        .arg("version")
        .env("AKERFLUX_GRANT", &token)
        .env("AKERFLUX_CALLER", "agent")
        .output()
        .expect("run agent CLI");
    assert!(
        agent_version.status.success(),
        "an inherited grant should authenticate: {}",
        String::from_utf8_lossy(&agent_version.stderr)
    );
    let agent_version: Value =
        serde_json::from_slice(&agent_version.stdout).expect("agent version JSON");
    assert_eq!(agent_version["caller"]["kind"], "agent");

    let owner_from_agent = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(&profile)
        .arg("--owner")
        .arg("version")
        .env("AKERFLUX_GRANT", &token)
        .env("AKERFLUX_CALLER", "agent")
        .output()
        .expect("run agent CLI with owner flag");
    assert_eq!(owner_from_agent.status.code(), Some(4));
    let owner_error: Value =
        serde_json::from_slice(&owner_from_agent.stdout).expect("owner denial JSON");
    assert_eq!(owner_error["error"]["code"], "permission_denied");
    assert!(
        String::from_utf8_lossy(&owner_from_agent.stderr)
            .to_lowercase()
            .contains("permission denied")
    );

    let owner_without_grant = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(&profile)
        .arg("--owner")
        .arg("version")
        .env_remove("AKERFLUX_GRANT")
        .env("AKERFLUX_CALLER", "agent")
        .output()
        .expect("run agent CLI without grant");
    assert_eq!(owner_without_grant.status.code(), Some(4));

    let owner_only = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(&profile)
        .args(["grant", "list"])
        .env("AKERFLUX_GRANT", &token)
        .env("AKERFLUX_CALLER", "agent")
        .output()
        .expect("run owner-only CLI as agent");
    assert_eq!(owner_only.status.code(), Some(4));
    let owner_only: Value =
        serde_json::from_slice(&owner_only.stdout).expect("owner-only approval JSON");
    assert_eq!(owner_only["error"]["code"], "permission_request_pending");
    assert!(owner_only["error"]["request_id"].is_string());

    let pending_before_resolve =
        cli_json(&profile, None, &["permissions", "pending"])["requests"].clone();
    let (resolve_code, resolve_error, _) = cli_failure(
        &profile,
        Some(&token),
        &["permissions", "resolve", "1", "1", "--choice", "0"],
    );
    assert_eq!(resolve_code, 4);
    assert_eq!(resolve_error["error"]["code"], "permission_denied");
    assert!(
        resolve_error["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("cannot be requested"))
    );
    assert_eq!(
        cli_json(&profile, None, &["permissions", "pending"])["requests"],
        pending_before_resolve,
        "an agent cannot request permission to resolve permissions"
    );

    let agent_host_start = Command::new(BIN)
        .arg("--profile")
        .arg(&profile)
        .args(["host", "start"])
        .env("AKERFLUX_CALLER", "agent")
        .env_remove("AKERFLUX_GRANT")
        .output()
        .expect("run agent host start");
    assert_eq!(agent_host_start.status.code(), Some(4));
    assert!(
        String::from_utf8_lossy(&agent_host_start.stderr)
            .to_lowercase()
            .contains("permission denied")
    );
}

#[test]
fn acp_launch_marks_agent_identity_and_injects_a_grant() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    let marker = scratch.path().join("launch.marker");
    save_agent_state_with_args(
        &profile,
        "launch-auth",
        &format!(" --marker-file {}", marker.display()),
    );
    let _host = Host::start(&profile);

    let created = cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    );
    let thread = thread_id(&created);
    let thread_arg = thread.to_string();
    let grant = cli_json(
        &profile,
        None,
        &[
            "grant",
            "issue",
            "--caller",
            "agent-launch",
            "--agent",
            "opencode",
            "--allow",
            "threads.list",
            "--inject",
        ],
    );
    assert!(
        grant["token"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
    );
    assert_eq!(grant["grant"]["inject"], true);

    cli_json(&profile, None, &["threads", "send", &thread_arg, "/status"]);
    wait_for(
        &profile,
        |value| {
            value.pointer("/thread/completed_turns/0/outcome")
                == Some(&Value::String("completed".into()))
        },
        &["threads", "read", &thread_arg],
    );
    let log = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(
        !log.contains("prompt-hint:"),
        "a slash command must reach the agent without the subagent hint: {log}"
    );
    cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "inspect the launch context"],
    );
    let read = wait_for(
        &profile,
        |value| {
            value.pointer("/thread/completed_turns/1/outcome")
                == Some(&Value::String("completed".into()))
        },
        &["threads", "read", &thread_arg],
    );
    let transcript = read["thread"]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|message| message["kind"] == "agent")
        .filter_map(|message| message["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("launch-auth:caller=agent:grant=true:endpoint=true:profile=true"),
        "the ACP launch must carry the agent marker and injected grant: {transcript}"
    );
    let log = std::fs::read_to_string(&marker).expect("launch marker");
    assert!(
        log.contains(
            "Use them when the user asks; for large tasks, suggest them to the user first."
        ),
        "the first regular prompt must carry the subagent hint: {log}"
    );
}

#[test]
fn subagent_is_bound_to_its_own_chat_without_inheriting_the_parent_credential() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    let mut state = PersistedState::empty(UiSettings::default());
    for (id, mode) in [("opencode", "subagent-parent"), ("codex", "subagent-child")] {
        state.agents.agents.push(AgentSetting {
            id: id.into(),
            enabled: true,
            command: FIXTURE.into(),
            args: format!("--mode {mode}"),
            ..Default::default()
        });
    }
    Store::new(profile.join("state.json")).save(&state).unwrap();
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent.to_string(), "Ask a reviewer"],
    );
    let listed = wait_for(
        &profile,
        |value| {
            value["threads"]
                .as_array()
                .is_some_and(|threads| threads.len() == 2)
        },
        &["threads", "list"],
    );
    let child = listed["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["subagent"]["parent"] == parent)
        .unwrap();
    assert_eq!(child["agent"], "codex");
    let child_id = child["id"].as_u64().unwrap().to_string();
    let read = wait_for(
        &profile,
        |value| value["thread"]["completed_turns"][0]["outcome"] == "completed",
        &["threads", "read", &child_id],
    );
    let expected_identity = format!("api-caller=parent:chat={child_id}");
    assert!(read["thread"]["messages"].as_array().unwrap().iter().any(|message| {
        message["text"].as_str().is_some_and(|text| {
            text.contains("launch-auth:caller=agent:grant=true:endpoint=true:profile=true:model=claude-sonnet:effort=max")
                && text.contains(&expected_identity)
        })
    }));
    assert!(
        read["config"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| {
                option["category"] == "thought_level" && option["control"]["current"] == "max"
            })
    );
    cli_json(&profile, None, &["threads", "stop", &parent.to_string()]);
    let read = cli_json(&profile, None, &["threads", "read", &child_id]);
    assert_eq!(read["state"], "idle");
}

#[test]
fn finished_child_turn_wakes_an_idle_parent_with_a_host_notice() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    let marker = scratch.path().join("parent.marker");
    save_subagent_state(
        &profile,
        "subagent-parent",
        "subagent-child",
        &format!(" --marker-file {}", marker.display()),
    );
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    let parent_arg = parent.to_string();
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent_arg, "Plan work"],
    );

    let read = wait_for(
        &profile,
        |value| {
            value
                .pointer("/thread/messages")
                .and_then(Value::as_array)
                .is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["host"].as_bool() == Some(true)
                            && message["kind"] == "user"
                            && message["text"].as_str().is_some_and(|text| {
                                text.contains("[Akerflux] Subagent update:")
                                    && text.contains("turn completed")
                                    && text.contains("  > launch-auth:caller=agent")
                                    && text.contains(
                                        "Read more with `\"$AKERFLUX_CLI\" --json subagents read THREAD_ID --list`",
                                    )
                            })
                    })
                })
        },
        &["threads", "read", &parent_arg],
    );
    let notice = read["thread"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["host"].as_bool() == Some(true))
        .unwrap();
    assert_eq!(notice["kind"], "user");
    assert_eq!(notice["host"], true);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let log = std::fs::read_to_string(&marker).unwrap_or_default();
        if log.contains("prompt:[Akerflux] Subagent update:") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the full notification prompt must reach the agent: {log}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn child_notifications_coalesce_while_the_parent_is_busy() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_subagent_state(&profile, "subagent-parent-pair", "subagent-child", "");
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    let parent_arg = parent.to_string();
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent_arg, "Plan two reviews"],
    );
    let listed = wait_for(
        &profile,
        |value| subagent_ids(value, parent).len() == 2,
        &["threads", "list"],
    );
    let children = subagent_ids(&listed, parent);
    let queue = wait_for(
        &profile,
        |value| {
            value["queue"].as_array().is_some_and(|queue| {
                queue.len() == 1
                    && queue[0]["host"].as_bool() == Some(true)
                    && children.iter().all(|child| {
                        queue[0]["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(&format!("#{child}")))
                    })
                    && queue[0]["text"]
                        .as_str()
                        .is_some_and(|text| text.matches("turn completed").count() == 2)
            })
        },
        &["queue", "list", &parent_arg],
    );
    assert_eq!(queue["queue"][0]["host"], true);
    assert_eq!(queue["queue"].as_array().map(Vec::len), Some(1));

    cli_json(&profile, None, &["threads", "stop", &parent_arg]);
    std::thread::sleep(Duration::from_millis(100));
    let after = cli_json(&profile, None, &["queue", "list", &parent_arg]);
    assert_eq!(
        after["queue"].as_array().map(Vec::len),
        Some(1),
        "stopping the parent must not add another wake-up"
    );
}

#[test]
fn stopping_the_parent_keeps_children_running_and_pauses_dispatch() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_subagent_state(&profile, "subagent-parent-pair", "config-running", "");
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    let parent_arg = parent.to_string();
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent_arg, "Plan two reviews"],
    );
    let listed = wait_for(
        &profile,
        |value| {
            let children = subagent_ids(value, parent);
            children.len() == 2
                && children.iter().all(|child| {
                    value["threads"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|thread| thread["id"] == *child && thread["state"] == "running")
                })
        },
        &["threads", "list"],
    );
    let children = subagent_ids(&listed, parent);
    cli_json(&profile, None, &["threads", "stop", &parent_arg]);
    let read = wait_for(
        &profile,
        |value| {
            value["thread"]["status"] == "idle"
                && value["thread"]["queue"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
        },
        &["threads", "read", &parent_arg],
    );
    let threads = cli_json(&profile, None, &["threads", "list"]);
    for child in &children {
        assert!(
            threads["threads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|thread| { thread["id"] == *child && thread["state"] == "running" }),
            "parent Stop must leave child {child} running: {threads}"
        );
    }
    assert!(
        !read["thread"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["host"].as_bool() == Some(true)),
        "a parent stop must not queue child notifications"
    );
    assert!(read["thread"]["queue"].as_array().unwrap().is_empty());
}

#[test]
fn subagents_wait_blocks_until_a_child_finishes() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_subagent_state(&profile, "subagent-parent", "slow-turn", "");
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent.to_string(), "Plan work"],
    );
    let listed = wait_for(
        &profile,
        |value| subagent_ids(value, parent).len() == 1,
        &["threads", "list"],
    );
    let child = subagent_ids(&listed, parent)[0].to_string();
    wait_for(
        &profile,
        |value| value["state"] == "running",
        &["threads", "read", &child],
    );
    let output = cli_raw(
        &profile,
        None,
        &["subagents", "wait", &child, "--timeout", "10"],
    );
    assert!(
        output.status.success(),
        "subagents wait failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let waited: Value = serde_json::from_slice(&output.stdout).expect("wait JSON");
    assert_eq!(waited["timed_out"], false);
    assert_eq!(
        waited["threads"][0]["id"].as_u64().unwrap().to_string(),
        child
    );
    assert!(
        !matches!(
            waited["threads"][0]["state"].as_str(),
            Some("running" | "cancelling")
        ),
        "the child must be settled before wait returns: {waited}"
    );
}

#[test]
fn subagents_wait_times_out_with_current_states() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_subagent_state(&profile, "subagent-parent", "config-running", "");
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent.to_string(), "Plan work"],
    );
    let listed = wait_for(
        &profile,
        |value| subagent_ids(value, parent).len() == 1,
        &["threads", "list"],
    );
    let child = subagent_ids(&listed, parent)[0].to_string();
    wait_for(
        &profile,
        |value| value["state"] == "running",
        &["threads", "read", &child],
    );
    let output = cli_raw(
        &profile,
        None,
        &["subagents", "wait", &child, "--timeout", "1"],
    );
    assert_eq!(output.status.code(), Some(124));
    let waited: Value = serde_json::from_slice(&output.stdout).expect("wait JSON");
    assert_eq!(waited["timed_out"], true);
    assert_eq!(
        waited["threads"][0]["id"].as_u64().unwrap().to_string(),
        child
    );
    assert_eq!(waited["threads"][0]["state"], "running");
}

#[test]
fn subagent_stop_keeps_the_child_and_sends_the_parent_no_update() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_subagent_state(
        &profile,
        "subagent-parent-stop-immediate",
        "config-running",
        "",
    );
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    let parent_arg = parent.to_string();
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent_arg, "Plan work"],
    );
    let listed = wait_for(
        &profile,
        |value| subagent_ids(value, parent).len() == 1,
        &["threads", "list"],
    );
    let child = subagent_ids(&listed, parent)[0].to_string();
    let read = wait_for(
        &profile,
        |value| {
            value["state"] == "running"
                && value["thread"]["messages"]
                    .as_array()
                    .is_some_and(|messages| {
                        messages
                            .iter()
                            .any(|message| message["text"] == "Stopped by agent")
                            && messages.iter().any(|message| {
                                message["text"] == "Continue immediately after cancellation"
                            })
                    })
        },
        &["threads", "read", &child],
    );
    assert!(read["thread"]["subagent"].get("stopped_by").is_none());
    assert_eq!(read["thread"]["completed_turns"][0]["outcome"], "cancelled");
    let waited = cli_raw(
        &profile,
        None,
        &["subagents", "wait", &child, "--timeout", "1"],
    );
    assert_eq!(waited.status.code(), Some(124));
    let waited: Value = serde_json::from_slice(&waited.stdout).expect("wait JSON");
    assert_eq!(waited["threads"][0]["state"], "running");

    let parent_read = wait_for(
        &profile,
        |value| {
            value["thread"]["messages"]
                .as_array()
                .is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["text"]
                            .as_str()
                            .is_some_and(|text| text == format!("stopped:{child}:cancelling"))
                    })
                })
        },
        &["threads", "read", &parent_arg],
    );
    assert!(
        parent_read["thread"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message["host"].as_bool() != Some(true)),
        "a parent stop must not notify the parent"
    );

    cli_json(
        &profile,
        None,
        &["threads", "send", &parent_arg, "Continue"],
    );
    wait_for(
        &profile,
        |value| value["state"] == "running",
        &["threads", "read", &child],
    );
    let resumed = wait_for(
        &profile,
        |value| {
            value["thread"]["messages"]
                .as_array()
                .is_some_and(|messages| {
                    messages
                        .iter()
                        .any(|message| message["text"].as_str() == Some("resumed:true"))
                })
        },
        &["threads", "read", &parent_arg],
    );
    assert!(
        resumed["thread"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message["host"].as_bool() != Some(true))
    );
    let child_read = cli_json(&profile, None, &["threads", "read", &child]);
    assert!(child_read["thread"]["subagent"].get("stopped_by").is_none());
}

#[test]
fn subagents_stop_all_cli_reports_each_direct_child() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_subagent_state(&profile, "subagent-parent-stop-all", "config-running", "");
    let _host = Host::start(&profile);
    let parent = thread_id(&cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    ));
    let parent_arg = parent.to_string();
    cli_json(
        &profile,
        None,
        &["threads", "send", &parent_arg, "Stop both reviews"],
    );

    let report = wait_for(
        &profile,
        |value| {
            value["thread"]["messages"]
                .as_array()
                .is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["text"]
                            .as_str()
                            .is_some_and(|text| text.starts_with("stopped-all:"))
                    })
                })
        },
        &["threads", "read", &parent_arg],
    );
    let result_text = report["thread"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|message| {
            message["text"]
                .as_str()
                .and_then(|text| text.strip_prefix("stopped-all:"))
        })
        .expect("fixture stop result");
    let response: Value = serde_json::from_str(result_text).expect("bulk-stop JSON");
    let results = response["first"]["results"]
        .as_array()
        .expect("per-child results");
    assert_eq!(response["first"]["stopped"], 3);
    assert_eq!(results.len(), 3, "--all reports running direct children");
    assert_eq!(response["repeated"]["stopped"], 0);
    assert!(
        response["repeated"]["results"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let titles = results
        .iter()
        .map(|result| result["title"].as_str().unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(titles, ["Review A", "Review B", "Review C"].into());
    assert!(results.iter().all(|result| {
        result["thread"].as_u64().is_some()
            && result["status_before"] == "running"
            && result["status_after"] == "cancelling"
    }));
    assert!(
        !results
            .iter()
            .any(|result| result["thread"] == response["idle_child"])
    );
    for result in results {
        let child = result["thread"].as_u64().unwrap().to_string();
        let stopped = wait_for(
            &profile,
            |value| value["state"] == "idle",
            &["threads", "read", &child],
        );
        assert_eq!(stopped["thread"]["subagent"]["stopped_by"], "agent");
        assert_eq!(
            stopped["thread"]["queue"][0]["text"],
            format!("queued follow-up for {}", result["title"].as_str().unwrap()),
            "repeated bulk stops preserve each child's queued prompt"
        );
    }
    let idle_id = response["idle_child"].as_u64().unwrap().to_string();
    let idle = cli_json(&profile, None, &["threads", "read", &idle_id]);
    assert_eq!(idle["state"], "idle");
    assert!(idle["thread"]["subagent"].get("stopped_by").is_none());
    assert!(
        report["thread"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message["host"].as_bool() != Some(true))
    );
}

#[test]
fn host_cli_drives_fixture_turns_options_and_queue() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    save_agent_state(&profile, "config-running");
    let _host = Host::start(&profile);

    let mut check_events = Watch::start(&profile, &["--scope", "agents"]);
    assert_eq!(check_events.next()["subscribed"], true);
    let check = cli_json(
        &profile,
        None,
        &["agents", "check", "opencode", "--timeout-ms", "5000"],
    );
    assert_eq!(check["available"], true);
    assert_eq!(check["protocol_version"], 1);
    assert_eq!(check["agent_info"]["name"], "fixture-agent");
    let check_event = check_events.next();
    assert_eq!(check_event["kind"], "agents.check");
    assert_eq!(check_event["agent"], "opencode");
    assert_eq!(check_event["available"], true);
    drop(check_events);

    let created = cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    );
    let thread = thread_id(&created);
    let thread_arg = thread.to_string();
    let sent = cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "hold one"],
    );
    assert_eq!(sent["status"], "started");
    wait_for(
        &profile,
        |value| value.pointer("/thread/segments/0/session_id").is_some(),
        &["threads", "read", &thread_arg],
    );

    let options = cli_json(&profile, None, &["session", "options", &thread_arg]);
    assert!(
        options["options"]
            .as_array()
            .is_some_and(|options| options.iter().any(|option| option["id"] == "model"))
    );
    cli_json(
        &profile,
        None,
        &["session", "configure", &thread_arg, "thought_level", "high"],
    );
    wait_for(
        &profile,
        |value| {
            value["options"].as_array().is_some_and(|options| {
                options.iter().any(|option| {
                    option["id"] == "thought_level" && option["control"]["current"] == "high"
                })
            })
        },
        &["session", "options", &thread_arg],
    );

    let second = cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "queued second"],
    );
    assert_eq!(second["status"], "queued");
    let second_entry = second["queue_entry"].as_u64().expect("queue entry");
    let third = cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "remove me"],
    );
    assert_eq!(third["status"], "queued");
    let third_entry = third["queue_entry"].as_u64().expect("queue entry");

    let queue = cli_json(&profile, None, &["queue", "list", &thread_arg]);
    assert_eq!(queue["queue"].as_array().map(Vec::len), Some(2));
    cli_json(
        &profile,
        None,
        &[
            "queue",
            "edit",
            &thread_arg,
            &second_entry.to_string(),
            "edited second",
        ],
    );
    cli_json(
        &profile,
        None,
        &["queue", "remove", &thread_arg, &third_entry.to_string()],
    );
    let queue = cli_json(&profile, None, &["queue", "list", &thread_arg]);
    assert_eq!(
        queue["queue"][0]["text"], "edited second",
        "queue edit keeps order and text"
    );
    assert_eq!(queue["queue"].as_array().map(Vec::len), Some(1));

    cli_json(
        &profile,
        None,
        &["queue", "send-now", &thread_arg, &second_entry.to_string()],
    );
    wait_for(
        &profile,
        |value| {
            value.pointer("/thread/completed_turns/0/outcome")
                == Some(&Value::String("cancelled".into()))
                && value["state"] == "running"
        },
        &["threads", "read", &thread_arg],
    );
    cli_json(&profile, None, &["threads", "stop", &thread_arg]);
    let finished = wait_for(
        &profile,
        |value| {
            value["state"] == "idle" && value.pointer("/thread/completed_turns/1/outcome").is_some()
        },
        &["threads", "read", &thread_arg],
    );
    assert_eq!(
        finished.pointer("/thread/completed_turns/1/outcome"),
        Some(&Value::String("cancelled".into()))
    );
}

#[test]
fn host_cli_lists_imports_and_reconnects_adapter_sessions() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = workspace(scratch.path(), "workspace");
    let marker = scratch.path().join("reconnect.marker");
    save_agent_state_with_args(
        &profile,
        "list-load-resume-exit-after-turn",
        &format!(" --marker-file {}", marker.display()),
    );
    let _host = Host::start(&profile);

    let created = cli_json(
        &profile,
        None,
        &["threads", "create", "opencode", workspace.to_str().unwrap()],
    );
    let thread = thread_id(&created);
    let thread_arg = thread.to_string();
    cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "hello session"],
    );
    wait_for(
        &profile,
        |value| {
            value["state"] == "idle"
                && value.pointer("/thread/completed_turns/0/outcome")
                    == Some(&Value::String("completed".into()))
        },
        &["threads", "read", &thread_arg],
    );

    let listing = cli_json(&profile, None, &["sessions", "list", "opencode"]);
    assert_eq!(listing["started"], true);
    let listed = wait_for(
        &profile,
        |value| {
            value["loading"] == false
                && value["sessions"]
                    .as_array()
                    .is_some_and(|sessions| sessions.len() == 2)
        },
        &["sessions", "state"],
    );
    assert_eq!(listed["next_cursor"], "page-2");
    assert_eq!(listed["sessions"][0]["session_id"], "list-a");

    let listing_id = listed["listing_id"]
        .as_str()
        .expect("the listing state exposes its import ID");
    let imported = cli_json(
        &profile,
        None,
        &["sessions", "import", "1", "--listing-id", listing_id],
    );
    let imported_thread = thread_id(&imported);
    assert_ne!(imported_thread, thread);
    let imported_read = cli_json(
        &profile,
        None,
        &["threads", "read", &imported_thread.to_string()],
    );
    assert_eq!(
        imported_read["thread"]["workspace"],
        listed["sessions"][1]["workspace"]
    );

    let live = cli_json(&profile, None, &["sessions", "reconnect", &thread_arg]);
    assert_eq!(
        live["status"], "already_connected",
        "a live worker must be reported as a no-op"
    );
    cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "hello again"],
    );
    wait_for(
        &profile,
        |value| {
            value["state"] == "disconnected"
                && value.pointer("/thread/completed_turns/1/outcome")
                    == Some(&Value::String("completed".into()))
        },
        &["threads", "read", &thread_arg],
    );

    let reconnect = cli_json(&profile, None, &["sessions", "reconnect", &thread_arg]);
    assert_eq!(
        reconnect["status"], "reconnecting",
        "a disconnected worker must reopen its bound session"
    );
    wait_for(
        &profile,
        |value| value["state"] == "idle",
        &["threads", "read", &thread_arg],
    );
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let marked = std::fs::read_to_string(&marker).unwrap_or_default();
        if marked.contains("session/resume") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reconnect did not reopen the bound session: {marked}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    cli_json(
        &profile,
        None,
        &["threads", "send", &thread_arg, "hello after reconnect"],
    );
    wait_for(
        &profile,
        |value| {
            value.pointer("/thread/completed_turns/2/outcome")
                == Some(&Value::String("completed".into()))
        },
        &["threads", "read", &thread_arg],
    );
}

#[test]
fn desktop_host_stop_releases_the_endpoint_and_profile() {
    i_slint_backend_testing::init_no_event_loop();
    let scratch = scratch();
    let profile_dir = scratch.path().join("profile");
    let profile = Profile::new(&profile_dir);
    let server = ApiServer::start(&profile).expect("start the desktop host");
    let ui = AppWindow::new().expect("headless Slint window");
    let configs = Rc::new(VecModel::from(Vec::<AgentConfig>::new()));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    let controller = Rc::new(RefCell::new(Controller::production(Some(Store::new(
        profile.store_path(),
    )))));
    let bridge = AppBridge::attach_with_api(&ui, controller, configs, Some(server));

    let stop_profile = profile_dir.clone();
    let stopper = std::thread::spawn(move || {
        crate::support::owner_call(&stop_profile, "host.stop", serde_json::json!({}))
    });
    let deadline = Instant::now() + TIMEOUT;
    loop {
        bridge.pump(&ui);
        if bridge.stop_requested() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the desktop host did not acknowledge host.stop"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let (code, reply) = stopper.join().expect("host stop thread");
    assert_eq!(code, Some(0), "host stop failed: {reply}");
    assert!(
        !profile_dir.join("host.sock").exists(),
        "host.stop must stop accepting new callers"
    );
    assert!(
        profile_dir.join("host.lock").exists(),
        "the desktop must keep the profile lock until the final save"
    );
    assert!(
        profile_dir.join("owner.token").exists(),
        "the desktop must keep its owner token until shutdown completes"
    );
    drop(bridge);
    assert!(!profile_dir.join("host.lock").exists());
    assert!(!profile_dir.join("owner.token").exists());
}

#[test]
fn concurrent_host_starts_have_exactly_one_owner() {
    let scratch = scratch();
    let profile_dir = scratch.path().join("profile");
    let profile = Profile::new(&profile_dir);
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let profile = profile.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            ApiServer::start(&profile)
        }));
    }
    let mut owners = Vec::new();
    let mut failures = Vec::new();
    for handle in handles {
        match handle.join().expect("host starter") {
            Ok(server) => owners.push(server),
            Err(error) => failures.push(error),
        }
    }
    assert_eq!(owners.len(), 1, "exactly one starter must own the profile");
    assert_eq!(failures.len(), 1);
    assert!(
        matches!(failures[0], HostStartError::AlreadyRunning { .. }),
        "the competing starter must observe the owner lock"
    );
    drop(owners);
    assert!(!profile_dir.join("host.sock").exists());
    assert!(!profile_dir.join("host.lock").exists());
    assert!(!profile_dir.join("owner.token").exists());
}

#[test]
fn host_start_failure_cleans_endpoint_and_lock() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    std::fs::create_dir_all(&profile).expect("profile directory");
    std::fs::write(profile.join("grants.json"), b"not json").expect("invalid grants");
    let failed = Command::new(BIN)
        .arg("--profile")
        .arg(&profile)
        .args(["host", "start"])
        .output()
        .expect("run host with invalid grants");
    assert_eq!(failed.status.code(), Some(3));
    assert!(!profile.join("host.lock").exists());
    assert!(!profile.join("host.sock").exists());
    assert!(!profile.join("owner.token").exists());

    std::fs::write(profile.join("grants.json"), br#"{"version":1,"grants":[]}"#)
        .expect("valid grants");
    let _host = Host::start(&profile);
    assert!(profile.join("host.lock").exists());
}

#[test]
fn workspace_scripts_cli_lists_scopes_and_uses_the_desktop_terminal() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let folder = workspace(scratch.path(), "commands");
    let folder = folder.to_str().unwrap();
    let _host = Host::start(&profile);
    let command = "printf 'first\\n'\nprintf 'second\\n'";
    cli_json(
        &profile,
        None,
        &[
            "scripts",
            "add",
            "--name",
            "global-check",
            "--command",
            "true",
        ],
    );
    cli_json(
        &profile,
        None,
        &[
            "scripts",
            "add",
            "--name",
            "folder-check",
            "--scope",
            "folder",
            "--folder",
            folder,
            "--description",
            "Verify the workspace",
            "--command",
            command,
        ],
    );
    let listed = cli_json(&profile, None, &["scripts", "list", "--folder", folder]);
    let scripts = listed["scripts"].as_array().unwrap();
    assert_eq!(scripts.len(), 2);
    assert!(scripts.iter().all(|entry| entry.get("command").is_none()));
    let edited = cli_json(
        &profile,
        None,
        &[
            "scripts",
            "edit",
            "folder-check",
            "--folder",
            folder,
            "--description",
            "Updated",
        ],
    );
    assert_eq!(edited["script"]["command"], command);
    let (_, error, _) = cli_failure(
        &profile,
        None,
        &["scripts", "run", "folder-check", "--folder", folder],
    );
    assert_eq!(error["error"]["code"], "invalid_state", "{error}");
    let removed = cli_json(
        &profile,
        None,
        &["scripts", "remove", "folder-check", "--folder", folder],
    );
    assert_eq!(removed["removed"], true);
    let listed = cli_json(&profile, None, &["scripts", "list", "--folder", folder]);
    assert_eq!(listed["scripts"].as_array().unwrap().len(), 1);
}

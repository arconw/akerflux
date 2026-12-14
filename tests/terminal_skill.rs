//! Per-command terminal policy, Settings tri-state behavior and the portable
//! agent skill. Every profile and workspace lives under
//! `.tmp/akerflux-acp/12-agent-terminal-skill/tests`.

use akerflux::api::{ApiServer, Client, Profile, read_owner_token};
use akerflux::app::Controller;
use akerflux::ui::{AgentConfig, AppBridge, AppWindow, TerminalGroupRow};
use serde_json::Value;
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");

fn scratch() -> tempfile::TempDir {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/12-agent-terminal-skill");
    fs::create_dir_all(&root).expect("create terminal skill test root");
    tempfile::Builder::new()
        .prefix("t-")
        .tempdir_in(root)
        .expect("temporary terminal skill profile")
}

fn workspace(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(&path).expect("workspace directory");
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
        let mut child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(profile)
            .arg("--owner")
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

fn cli_json(profile: &Path, grant: Option<&str>, args: &[&str]) -> Value {
    let output = cli_raw(profile, grant, args);
    assert!(
        output.status.success(),
        "CLI {args:?} failed with {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("machine JSON output")
}

fn cli_failure(profile: &Path, grant: Option<&str>, args: &[&str]) -> (i32, Value, String) {
    let output = cli_raw(profile, grant, args);
    assert!(
        !output.status.success(),
        "CLI {args:?} unexpectedly succeeded"
    );
    let stdout: Value = serde_json::from_slice(&output.stdout).expect("machine error JSON");
    (
        output.status.code().unwrap_or(-1),
        stdout,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn thread_id(value: &Value) -> u64 {
    value
        .pointer("/thread/id")
        .and_then(Value::as_u64)
        .expect("thread id")
}

fn issue_token(profile: &Path, caller: &str, allow: &[&str]) -> String {
    let mut args = vec!["grant", "issue", "--caller", caller];
    for allow in allow {
        args.push("--allow");
        args.push(allow);
    }
    cli_json(profile, None, &args)["token"]
        .as_str()
        .expect("grant token")
        .to_owned()
}

fn policy_group<'a>(policy: &'a Value, group: &str) -> &'a Value {
    policy["groups"]
        .as_array()
        .expect("policy groups")
        .iter()
        .find(|candidate| candidate["id"] == group)
        .unwrap_or_else(|| panic!("missing policy group {group}"))
}

#[test]
fn host_cli_terminal_policy_controls_live_agents_and_persists() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let first_workspace = workspace(scratch.path(), "workspace");
    let host = Host::start(&profile);
    let version = cli_json(&profile, None, &["version"]);
    assert_eq!(version["capabilities"]["terminal_policy_ui"], true);
    let catalog = cli_json(&profile, None, &["catalog"]);
    assert!(
        catalog["operations"]
            .as_array()
            .is_some_and(|operations| operations.iter().any(|operation| {
                operation["id"] == "terminal.set" && operation["owner_only"] == true
            }))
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
    let token = issue_token(&profile, "skill-agent", &["*"]);

    // The unrestricted legacy policy still lets the scoped grant work.
    let listed = cli_json(&profile, Some(&token), &["threads", "list"]);
    assert!(
        listed["threads"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    cli_json(
        &profile,
        Some(&token),
        &["queue", "list", &thread.to_string()],
    );
    assert!(
        cli_json(&profile, Some(&token), &["agents", "list"])["agents"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    assert!(cli_json(&profile, Some(&token), &["plugins", "list"])["plugins"].is_array());
    cli_json(
        &profile,
        Some(&token),
        &["preferences", "set", "theme", "ember"],
    );
    assert_eq!(
        cli_json(&profile, None, &["preferences", "get"])["preferences"]["theme"],
        "ember"
    );

    let policy = cli_json(&profile, None, &["terminal", "set", "threads.list"]);
    for group in [
        "threads",
        "queue",
        "workspace",
        "preferences",
        "agents",
        "plugins",
    ] {
        assert!(
            policy_group(&policy, group)["total"].as_u64().unwrap_or(0) > 0,
            "{group} must be represented in the terminal policy"
        );
    }
    let threads = policy_group(&policy, "threads");
    assert_eq!(threads["checked"], false);
    assert_eq!(threads["mixed"], true);
    assert_eq!(threads["allowed"], 1);
    assert!(
        policy["allow"]
            .as_array()
            .is_some_and(|allow| allow.iter().any(|id| id == "threads.list"))
    );

    // The same already-authenticated grant now loses every other group action.
    let read_only = cli_json(&profile, Some(&token), &["threads", "list"]);
    assert!(
        read_only["threads"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    let denied = cli_failure(
        &profile,
        Some(&token),
        &["threads", "rename", &thread.to_string(), "must not apply"],
    );
    assert_eq!(denied.0, 4);
    assert_eq!(denied.1["error"]["code"], "permission_request_pending");
    assert!(denied.2.to_lowercase().contains("approval is pending"));
    let generic = cli_failure(
        &profile,
        Some(&token),
        &[
            "call",
            "threads.rename",
            &format!(r#"{{"thread":{thread},"title":"generic must not apply"}}"#),
        ],
    );
    assert_eq!(generic.0, 4);
    assert_eq!(generic.1["error"]["code"], "permission_request_pending");
    let unchanged = cli_json(&profile, None, &["threads", "read", &thread.to_string()]);
    assert_ne!(unchanged["thread"]["title"], "must not apply");
    assert_ne!(unchanged["thread"]["title"], "generic must not apply");

    // Group toggles are all-or-none and expand to explicit action IDs.
    let enabled = cli_json(&profile, None, &["terminal", "set", "threads", "queue"]);
    for group in ["threads", "queue"] {
        let state = policy_group(&enabled, group);
        assert_eq!(state["checked"], true, "{group} must be fully enabled");
        assert_eq!(state["mixed"], false, "{group} must not be mixed");
        assert_eq!(state["allowed"], state["total"]);
    }
    let app_settings = policy_group(&enabled, "preferences");
    assert_eq!(app_settings["allowed"], 0);

    // An empty replacement is an explicit deny-all policy.
    let empty = cli_json(&profile, None, &["terminal", "set"]);
    for group in empty["groups"].as_array().expect("groups") {
        assert_eq!(group["allowed"], 0, "{} must be denied", group["id"]);
        assert_eq!(group["checked"], false);
    }
    let deny_all = cli_failure(&profile, Some(&token), &["threads", "list"]);
    assert_eq!(deny_all.0, 4);
    assert_eq!(deny_all.1["error"]["code"], "permission_request_pending");
    assert!(deny_all.2.to_lowercase().contains("approval is pending"));

    // Policy and grant administration are requestable but remain owner-only.
    let agent_policy = cli_failure(&profile, Some(&token), &["terminal", "policy"]);
    assert_eq!(agent_policy.0, 4);
    assert_eq!(
        agent_policy.1["error"]["code"],
        "permission_request_pending"
    );
    let agent_set = cli_failure(&profile, Some(&token), &["terminal", "set", "--all"]);
    assert_eq!(agent_set.0, 4);
    assert_eq!(agent_set.1["error"]["code"], "permission_request_pending");

    // Restore one action for the persistence check.
    let mixed = cli_json(&profile, None, &["terminal", "set", "threads.list"]);
    drop(host);

    let restarted = Host::start(&profile);
    let persisted = cli_json(&profile, None, &["terminal", "policy"]);
    assert_eq!(persisted, mixed);
    let still_limited = cli_json(&profile, Some(&token), &["threads", "list"]);
    assert!(
        still_limited["threads"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    let still_denied = cli_failure(
        &profile,
        Some(&token),
        &["threads", "rename", &thread.to_string(), "no"],
    );
    assert_eq!(still_denied.0, 4);
    drop(restarted);
}

#[test]
fn terminal_policy_changes_publish_to_the_terminal_scope() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let _host = Host::start(&profile);
    let mut watch = Watch::start(&profile, &["--scope", "terminal"]);
    assert_eq!(watch.next()["subscribed"], true);

    let policy = cli_json(&profile, None, &["terminal", "set", "threads.list"]);
    assert_eq!(policy_group(&policy, "permissions")["label"], "Approvals");
    let event = watch.next();
    assert_eq!(event["kind"], "changed");
    assert_eq!(event["policy"], "terminal");
    assert!(
        event["scopes"]
            .as_array()
            .is_some_and(|scopes| scopes.iter().any(|scope| scope == "terminal")),
        "terminal policy changes must publish the terminal scope: {event}"
    );
}

fn group(model: &ModelRc<TerminalGroupRow>, id: &str) -> TerminalGroupRow {
    model
        .iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("missing terminal group {id}"))
}

#[test]
fn settings_terminal_permissions_are_collapsed_tri_state_and_persisted() {
    i_slint_backend_testing::init_no_event_loop();
    let scratch = scratch();
    let profile = Profile::new(scratch.path().join("profile"));
    let server = ApiServer::start(&profile).expect("start local host");
    let controller = Controller::production(None);
    let ui = AppWindow::new().expect("headless Slint window");
    let configs = Rc::new(VecModel::from(vec![AgentConfig {
        id: "opencode".into(),
        name: "OpenCode".into(),
        enabled: true,
        ..Default::default()
    }]));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    let _bridge = AppBridge::attach_with_api(
        &ui,
        Rc::new(RefCell::new(controller)),
        configs,
        Some(server),
    );

    let initial = ui.get_terminal_groups();
    assert!(
        initial.row_count() >= 8,
        "catalog groups must populate the section"
    );
    assert!(
        initial.iter().all(|group| group.checked && !group.mixed),
        "the unrestricted default shows all groups enabled"
    );
    assert!(
        initial
            .iter()
            .any(|group| group.id == "threads" && group.actions.row_count() > 1)
    );

    ui.invoke_terminal_group_expanded("threads".into(), true);
    assert!(group(&ui.get_terminal_groups(), "threads").expanded);

    ui.invoke_terminal_group_toggled("threads".into(), false);
    let threads = group(&ui.get_terminal_groups(), "threads");
    assert!(!threads.checked);
    assert!(!threads.mixed);
    assert_eq!(threads.allowed, 0);
    assert!(
        threads.expanded,
        "policy edits keep the expanded group open"
    );
    let preferences = group(&ui.get_terminal_groups(), "preferences");
    assert!(preferences.checked, "unrelated groups are preserved");

    let stored: Value =
        serde_json::from_slice(&fs::read(profile.grants_path()).expect("persisted grants policy"))
            .expect("policy JSON");
    let allow = stored["policy"]["allow"].as_array().expect("policy allow");
    assert!(
        allow
            .iter()
            .all(|id| !id.as_str().unwrap_or("").starts_with("threads.")),
        "group off expands to explicit removals: {allow:?}"
    );
    assert!(allow.iter().any(|id| id == "preferences.get"));

    ui.invoke_terminal_action_toggled("threads.list".into(), true);
    let mixed = group(&ui.get_terminal_groups(), "threads");
    assert!(!mixed.checked);
    assert!(mixed.mixed);
    assert_eq!(mixed.allowed, 1);
    assert!(mixed.expanded);
    let action = mixed
        .actions
        .iter()
        .find(|action| action.id == "threads.list")
        .expect("threads.list action");
    assert!(action.checked);

    ui.invoke_terminal_group_toggled("threads".into(), true);
    let restored = group(&ui.get_terminal_groups(), "threads");
    assert!(restored.checked);
    assert!(!restored.mixed);
    assert_eq!(restored.allowed, restored.total);
    assert!(restored.expanded);
    ui.invoke_terminal_group_expanded("threads".into(), false);
    assert!(!group(&ui.get_terminal_groups(), "threads").expanded);
    let stored: Value =
        serde_json::from_slice(&fs::read(profile.grants_path()).expect("persisted grants policy"))
            .expect("policy JSON");
    let allow = stored["policy"]["allow"].as_array().expect("policy allow");
    assert!(
        allow.iter().any(|id| id == "threads.rename"),
        "group on restores every explicit action: {allow:?}"
    );

    let (ready_tx, ready_rx) = mpsc::channel();
    let (event_tx, event_rx) = mpsc::channel();
    let client_profile = profile.clone();
    let client_thread = std::thread::spawn(move || {
        let mut client = Client::connect(&client_profile).expect("connect owner client");
        let token = read_owner_token(&client_profile).expect("owner token");
        client.authenticate(&token).expect("authenticate");
        client
            .subscribe(&["terminal".to_owned()], None, None)
            .expect("subscribe terminal scope");
        ready_tx.send(()).expect("signal subscription");
        let _ = event_tx.send(client.next_event());
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        _bridge.pump(&ui);
        if ready_rx.try_recv().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "timed out subscribing to events");
        std::thread::sleep(Duration::from_millis(10));
    }

    ui.invoke_terminal_action_toggled("preferences.get".into(), false);
    let event = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("terminal event")
        .expect("terminal event payload");
    assert_eq!(event["kind"], "changed");
    assert_eq!(event["policy"], "terminal");
    assert!(
        event["scopes"]
            .as_array()
            .is_some_and(|scopes| scopes.iter().any(|scope| scope == "terminal")),
        "Settings policy edits must publish the terminal scope: {event}"
    );
    client_thread.join().expect("event client thread");
}

#[test]
fn skill_install_writes_the_portable_project_skill() {
    let scratch = scratch();
    let project = workspace(scratch.path(), "skill-project");
    let target = project.join(".agents/skills/akerflux/SKILL.md");

    let output = Command::new(BIN)
        .arg("--json")
        .args(["skill", "install"])
        .arg(&project)
        .output()
        .expect("install skill");
    assert!(
        output.status.success(),
        "skill install failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let installed: Value = serde_json::from_slice(&output.stdout).expect("install JSON");
    assert_eq!(installed["installed"], true);
    assert_eq!(
        installed["path"].as_str().expect("installed path"),
        target.to_str().expect("target path")
    );

    let content = fs::read_to_string(&target).expect("installed SKILL.md");
    assert!(content.starts_with("---\nname: akerflux\n"));
    assert!(content.contains("description: Operate a running Akerflux"));
    assert!(content.contains("akerflux --json catalog"));
    assert!(content.contains("permission_denied"));
    assert!(content.contains(".agents/skills"));
    assert!(content.contains("`--profile <dir>` or `AKERFLUX_PROFILE`"));
    assert!(!content.contains("resolves the host from `AKERFLUX_ENDPOINT`"));

    let duplicate = Command::new(BIN)
        .args(["skill", "install"])
        .arg(&project)
        .output()
        .expect("repeat skill install");
    assert_eq!(duplicate.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&duplicate.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&duplicate.stderr)
    );

    fs::write(&target, b"outdated").expect("replace installed skill");
    let forced = Command::new(BIN)
        .arg("--json")
        .args(["skill", "install", "--force"])
        .arg(&project)
        .output()
        .expect("force skill install");
    assert!(forced.status.success());
    assert_eq!(
        fs::read_to_string(&target).expect("refreshed SKILL.md"),
        content
    );

    let shown = Command::new(BIN)
        .arg("--json")
        .args(["skill", "show"])
        .output()
        .expect("show skill");
    assert!(shown.status.success());
    let shown: Value = serde_json::from_slice(&shown.stdout).expect("show JSON");
    assert_eq!(shown["content"].as_str().expect("skill content"), content);
}

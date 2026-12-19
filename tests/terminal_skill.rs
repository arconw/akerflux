//! Terminal policy, shared permission presets and the portable
//! agent skill. Every profile and workspace lives under
//! `.tmp`.

use akerflux::api::{ApiServer, Profile};
use akerflux::app::Controller;
use akerflux::ui::{AgentConfig, AppBridge, AppWindow, ChatPermissionsModel, NativePicker};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");

fn fixture_command() -> Command {
    let mut command = Command::new(BIN);
    command
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE");
    command
}

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    fs::create_dir_all(&root).expect("create terminal skill test root");
    tempfile::Builder::new()
        .prefix("terminal-")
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
        let child = fixture_command()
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
        let mut child = fixture_command()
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
    let mut command = fixture_command();
    command.arg("--json").arg("--profile").arg(profile);
    if let Some(grant) = grant {
        command.env("AKERFLUX_GRANT", grant);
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
    assert_eq!(version["capabilities"]["terminal_policy_ui"], false);
    assert_eq!(version["capabilities"]["chat_permission_presets"], true);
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
    let owner_listed = cli_json(&profile, None, &["threads", "list"]);
    assert!(
        owner_listed["threads"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"].as_u64() == Some(thread))),
        "the owner sees the created chat: {owner_listed}"
    );
    let token = issue_token(&profile, "skill-agent", &["*"]);

    // An unbound credential lists successfully with an empty authorized set.
    let listed = cli_json(&profile, Some(&token), &["threads", "list"]);
    assert_eq!(
        listed["threads"].as_array().map(Vec::len),
        Some(0),
        "the wildcard unbound listing is empty: {listed}"
    );
    assert!(
        listed["selection"].is_null(),
        "the unbound listing has no selection: {listed}"
    );

    // Wave 6.2 requires exact queue.list approval before any queue output.
    let queue_pending = cli_failure(
        &profile,
        Some(&token),
        &["queue", "list", &thread.to_string()],
    );
    assert_eq!(queue_pending.0, 4);
    assert_eq!(
        queue_pending.1["error"]["code"],
        "permission_request_pending"
    );
    assert!(
        queue_pending
            .2
            .to_lowercase()
            .contains("approval is pending")
    );
    assert!(
        queue_pending.1.get("queue").is_none(),
        "a pending queue call must not return a queue payload: {}",
        queue_pending.1
    );
    let request_id = queue_pending.1["error"]["request_id"]
        .as_str()
        .expect("queue.list request id");
    let pending = cli_json(&profile, None, &["permissions", "pending"]);
    let request = pending["requests"]
        .as_array()
        .expect("pending requests")
        .iter()
        .find(|request| request["id"] == request_id)
        .unwrap_or_else(|| panic!("queue.list request is pending: {pending}"));
    assert_eq!(request["capability"], "queue.list");
    assert_eq!(request["target"], thread.to_string());
    assert_eq!(request["scope"], "thread");
    assert_eq!(request["status"], "pending");
    assert!(request["owning_thread"].is_null());
    assert!(
        request["requester"]
            .as_str()
            .is_some_and(|requester| requester.starts_with("terminal:")),
        "queue.list is requested by the terminal credential: {request}"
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

    // The same already-authenticated grant loses every other group action and
    // still gets a successful empty list with standing threads.list.
    let read_only = cli_json(&profile, Some(&token), &["threads", "list"]);
    assert_eq!(
        read_only["threads"].as_array().map(Vec::len),
        Some(0),
        "the explicitly allowed unbound listing is empty: {read_only}"
    );
    assert!(
        read_only["selection"].is_null(),
        "the explicitly allowed listing has no selection: {read_only}"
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
    assert_eq!(
        still_limited["threads"].as_array().map(Vec::len),
        Some(0),
        "the persisted unbound listing is empty: {still_limited}"
    );
    assert!(
        still_limited["selection"].is_null(),
        "the persisted listing has no selection: {still_limited}"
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

#[test]
fn shared_permission_presets_apply_to_one_chat_and_round_trip_as_a_file() {
    i_slint_backend_testing::init_no_event_loop();
    let scratch = scratch();
    let profile = Profile::new(scratch.path().join("profile"));
    let server = ApiServer::start(&profile).expect("start local host");
    let mut controller = Controller::load(None, std::sync::Arc::new(|_| {
        Err(akerflux::agents::LaunchError::MissingCommand)
    }));
    let first = controller.create_thread(akerflux::agents::AgentId::OpenCode, scratch.path());
    let second = controller.create_thread(akerflux::agents::AgentId::OpenCode, scratch.path());
    controller.select(first);
    let ui = AppWindow::new().expect("headless Slint window");
    let configs = Rc::new(VecModel::from(vec![AgentConfig {
        id: "opencode".into(),
        name: "OpenCode".into(),
        enabled: true,
        ..Default::default()
    }]));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    let bridge = AppBridge::attach_with_api(
        &ui,
        Rc::new(RefCell::new(controller)),
        configs,
        Some(server),
    );
    let model = ui.global::<ChatPermissionsModel>();
    assert!(model.get_available());
    model.invoke_open_dialog();
    assert_eq!(model.get_chat_id(), first.to_string());
    let new = model.get_preset_options().row_count() as i32 - 1;
    model.invoke_select_preset(new);
    assert!(model.get_editing_preset());
    assert!(model.get_groups().iter().all(|group| group.expanded));
    model.set_preset_name("Scoped review".into());
    model.invoke_set_rule("threads.list".into(), 2);
    model.invoke_set_rule("diff.get".into(), 1);
    model.invoke_set_rule("subagents.create".into(), 2);
    model.invoke_preset_action("save".into());
    assert!(model.get_error().is_empty(), "{}", model.get_error());
    assert!(!model.get_editing_preset());

    let rules = |action: &str| {
        model.get_groups().iter().flat_map(|group| group.actions.iter().collect::<Vec<_>>())
            .find(|row| row.id == action).expect("permission rule").rule
    };
    assert_eq!(rules("diff.get"), 0);
    model.invoke_preset_action("apply".into());
    assert_eq!(rules("threads.list"), 2);
    assert_eq!(rules("diff.get"), 1);
    assert_eq!(rules("subagents.create"), 2);

    let exported = scratch.path().join("exported.json");
    let path = exported.display().to_string();
    ui.global::<NativePicker>().on_export_permission_presets({
        let path = path.clone();
        move |_| path.clone().into()
    });
    model.invoke_preset_action("export".into());
    assert!(exported.is_file());
    let library = profile.configuration_dir().join("permission-presets.json");
    assert_eq!(fs::read(&exported).unwrap(), fs::read(&library).unwrap());

    bridge.controller.borrow_mut().select(second);
    bridge.refresh(&ui);
    model.invoke_open_dialog();
    assert_eq!(model.get_chat_id(), second.to_string());
    assert_eq!(rules("diff.get"), 0);
    let index = model.get_preset_options().iter().position(|name| name == "Scoped review").unwrap() as i32;
    model.invoke_select_preset(index);
    model.invoke_preset_action("edit".into());
    model.invoke_set_rule("diff.get".into(), 2);
    model.invoke_preset_action("save".into());
    assert_eq!(rules("diff.get"), 0);
    model.invoke_preset_action("confirm-delete".into());
    model.invoke_preset_action("delete".into());
    ui.global::<NativePicker>().on_import_permission_presets(move |_| path.clone().into());
    model.invoke_preset_action("import".into());
    assert!(model.get_message().contains("Imported 1"));
    assert!(model.get_error().is_empty(), "{}", model.get_error());

    bridge.controller.borrow_mut().select(first);
    bridge.refresh(&ui);
    model.invoke_open_dialog();
    assert_eq!(rules("diff.get"), 1, "library edits do not change applied rules");
    let stored: Value = serde_json::from_slice(&fs::read(profile.grants_path()).unwrap()).unwrap();
    assert_eq!(stored["policy"]["chat_asks"][first.get().to_string()][0], "diff.get");
}

#[test]
fn skill_install_writes_the_portable_project_skill() {
    let scratch = scratch();
    let project = workspace(scratch.path(), "skill-project");
    let target = project.join(".agents/skills/akerflux/SKILL.md");

    let output = fixture_command()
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

    let duplicate = fixture_command()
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
    let forced = fixture_command()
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

    let shown = fixture_command()
        .arg("--json")
        .args(["skill", "show"])
        .output()
        .expect("show skill");
    assert!(shown.status.success());
    let shown: Value = serde_json::from_slice(&shown.stdout).expect("show JSON");
    assert_eq!(shown["content"].as_str().expect("skill content"), content);
}

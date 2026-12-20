//! MCP registration, chat authority and bridge policy using disposable profiles.

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use akerflux::ui::{AgentConfig, AppBridge, AppWindow, McpConnectionsModel, ProjectSettingsModel};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Map, Value, json};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ACP_FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    fs::create_dir_all(&root).expect("create MCP integration test root");
    tempfile::Builder::new()
        .prefix("mcp-integration-")
        .tempdir_in(root)
        .expect("temporary MCP profile")
}

fn window(controller: Controller) -> (AppWindow, AppBridge) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless Slint window");
    let configs = Rc::new(VecModel::from(vec![AgentConfig {
        id: "opencode".into(),
        name: "OpenCode".into(),
        enabled: true,
        ..Default::default()
    }]));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    ui.set_agents(ModelRc::new(VecModel::from(vec!["OpenCode".into()])));
    let bridge = AppBridge::attach(&ui, Rc::new(RefCell::new(controller)), configs);
    (ui, bridge)
}

fn pump_until(bridge: &AppBridge, ui: &AppWindow, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        bridge.pump(ui);
        if condition() {
            bridge.refresh(ui);
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the MCP settings UI");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_file(path: &Path) -> String {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Ok(value) = fs::read_to_string(path)
            && !value.trim().is_empty()
        {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {path:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn profile_mcp_connections_reach_only_assigned_chats() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("mcp.log");
    let launch: LaunchProvider = {
        let marker = marker.clone();
        Arc::new(move |_| {
            Ok(Launch::new(ACP_FIXTURE).args([
                "--mode".to_owned(),
                "list-load-resume".to_owned(),
                "--marker-file".to_owned(),
                marker.display().to_string(),
            ]))
        })
    };
    let profile = akerflux::api::Profile::new(root.join("profile"));
    let mut controller = Controller::load(Some(profile.store()), launch);
    let one = controller.create_thread(AgentId::OpenCode, root);
    let two = controller.create_thread(AgentId::OpenCode, root);
    controller.select(one);
    let (ui, bridge) = window(controller);
    let model = ui.global::<McpConnectionsModel>();
    model.invoke_edit("".into());
    model.set_name("Project index".into());
    model.set_short_description("Search the index".into());
    model.set_config(r#"{"command":"cat"}"#.into());
    model.invoke_save();
    assert!(model.get_error().is_empty(), "{}", model.get_error());
    let id = model.get_rows().row_data(0).unwrap().id;
    pump_until(&bridge, &ui, || {
        ui.get_chat_activity().is_empty()
            && fs::read_to_string(&marker).is_ok_and(|log| log.contains("session/new mcp:"))
    });
    assert!(!fs::read_to_string(&marker).unwrap().contains(id.as_str()));
    let project = ui.global::<ProjectSettingsModel>();
    project.invoke_open_scope("agent".into());
    project.invoke_toggle(id.clone(), true);
    assert!(project.get_error().is_empty(), "{}", project.get_error());
    pump_until(&bridge, &ui, || {
        fs::read_to_string(&marker).is_ok_and(|log| log.contains(id.as_str()))
    });
    let state = profile.store().load().unwrap();
    let enabled = |thread_id| {
        let thread = state.threads.iter().find(|thread| thread.id == thread_id).unwrap();
        serde_json::to_value(thread).unwrap()["scoped_settings"]["mcp_enabled"][id.as_str()].as_bool()
    };
    assert_eq!(enabled(one), Some(true));
    assert_eq!(enabled(two), None);
    bridge.controller.borrow_mut().shutdown();
}

#[test]
fn acp_new_sessions_receive_the_scoped_mcp_server() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("acp-mcp.log");
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let launch: LaunchProvider = {
        let marker = marker.clone();
        Arc::new(move |_agent| {
            Ok(Launch::new(ACP_FIXTURE).args([
                "--mode".to_owned(),
                "basic".to_owned(),
                "--marker-file".to_owned(),
                marker.display().to_string(),
            ]))
        })
    };
    let mut controller = Controller::load(None, launch);
    controller.set_mcp_servers(vec![akerflux::acp::McpServer::Stdio(
        akerflux::acp::McpServerStdio::new("akerflux", BIN)
            .args(vec!["mcp".into(), "serve".into()]),
    )]);
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    assert!(controller.send_checked(thread, "hello".to_owned()).is_ok());
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let log = fs::read_to_string(&marker).unwrap_or_default();
        if log.lines().any(|line| line.starts_with("session/new mcp:")) {
            assert!(
                log.contains("\"akerflux\""),
                "the scoped MCP server is registered: {log}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session/new: {log}"
        );
        controller.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    controller.shutdown();
}

#[test]
fn mcp_serve_keeps_stdout_clean_when_startup_fails() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    fs::create_dir_all(&profile).expect("profile");
    let output = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(&profile)
        .args(["mcp", "serve"])
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .output()
        .expect("run mcp serve without a host");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stdout.is_empty(),
        "stdout belongs to the MCP transport: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Akerflux host is not reachable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_uses_an_inherited_chat_grant_when_caller_marker_is_unset() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let owner_workspace = root.join("owner-workspace");
    let outside_workspace = root.join("outside-workspace");
    fs::create_dir_all(&profile).expect("profile");
    fs::create_dir_all(&owner_workspace).expect("owner workspace");
    fs::create_dir_all(&outside_workspace).expect("outside workspace");

    let token_path = root.join("chat-grant");
    let wrapper = root.join("agent-wrapper.sh");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\numask 077\nprintf '%s' \"$AKERFLUX_GRANT\" > '{}'\nunset AKERFLUX_CALLER\nexec '{}' --mode cancel \"$@\"\n",
            token_path.display(),
            ACP_FIXTURE
        ),
    )
    .expect("agent wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).expect("wrapper mode");

    let mut state = PersistedState::empty(UiSettings::default());
    state.agents = AgentSettings {
        agents: vec![AgentSetting {
            id: "opencode".into(),
            enabled: true,
            command: wrapper.display().to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    Store::new(profile.join("state.json"))
        .save(&state)
        .expect("agent state");

    let host = HostProcess::start(&profile);
    let parent = cli_json(
        &profile,
        &[
            "threads",
            "create",
            "opencode",
            owner_workspace.to_str().expect("owner workspace path"),
        ],
    )["thread"]["id"]
        .as_u64()
        .expect("parent chat ID");
    cli_json(
        &profile,
        &["threads", "send", &parent.to_string(), "start the agent"],
    );
    let chat_grant = wait_for_file(&token_path);
    assert!(!chat_grant.is_empty(), "the chat credential was injected");

    let target = cli_json(
        &profile,
        &[
            "threads",
            "create",
            "opencode",
            outside_workspace.to_str().expect("outside workspace path"),
        ],
    )["thread"]["id"]
        .as_u64()
        .expect("outside chat ID");
    fs::write(
        profile.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "enabled": true,
            "allow": ["catalog.list"],
            "resources": true
        }))
        .expect("MCP exposure policy"),
    )
    .expect("write MCP exposure policy");

    let transport =
        TokioChildProcess::new(tokio::process::Command::new(BIN).configure(|command| {
            command
                .args(["mcp", "serve", "--profile"])
                .arg(&profile)
                .env("AKERFLUX_GRANT", &chat_grant)
                .env_remove("AKERFLUX_CALLER");
        }))
        .expect("spawn grant-authenticated MCP server");
    let client = ().serve(transport).await.expect("MCP initialize");
    let mut arguments = Map::new();
    arguments.insert("thread".into(), json!(target));
    let response = client
        .call_tool(CallToolRequestParams::new("threads.read").with_arguments(arguments))
        .await
        .expect("unlisted operation reaches the host");
    let error = response
        .structured_content
        .as_ref()
        .expect("structured host error");
    assert_eq!(error["code"], "permission_request_pending");
    let request_id = error["request_id"].as_str().expect("pending request ID");

    let requests = cli_json(&profile, &["permissions", "pending"])["requests"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let request = requests
        .iter()
        .find(|request| request["id"] == request_id)
        .unwrap_or_else(|| panic!("the host recorded the MCP request: {requests:?}"));
    assert_eq!(request["owning_thread"].as_u64(), Some(parent));
    assert_eq!(request["requester"], "opencode");
    client.cancel().await.expect("MCP shutdown");
    drop(host);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_thread_resources_follow_the_operation_policy() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let host = HostProcess::start(&profile);
    cli_json(
        &profile,
        &[
            "threads",
            "create",
            "opencode",
            workspace.to_str().expect("workspace"),
        ],
    );
    fs::write(
        profile.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "enabled": true,
            "allow": ["threads.list"],
            "resources": true
        }))
        .expect("MCP policy"),
    )
    .expect("write MCP policy");
    let transport =
        TokioChildProcess::new(tokio::process::Command::new(BIN).configure(|command| {
            command
                .args(["--owner", "mcp", "serve", "--profile"])
                .arg(&profile);
        }))
        .expect("spawn MCP server");
    let client = ().serve(transport).await.expect("MCP initialize");
    let resources = client.list_all_resources().await.expect("resources/list");
    let uris = resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect::<Vec<_>>();
    assert!(uris.contains(&"akerflux://threads"), "{uris:?}");
    assert!(!uris.contains(&"akerflux://catalog"), "{uris:?}");
    assert!(
        !uris.iter().any(|uri| uri.starts_with("akerflux://thread/")),
        "thread detail resources require threads.read: {uris:?}"
    );
    client.cancel().await.expect("MCP shutdown");
    drop(host);
}

#[test]
fn mcp_policy_cli_migrates_retired_extension_settings() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    fs::create_dir_all(&profile).expect("profile");
    fs::write(
        profile.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "enabled": true,
            "allow": ["threads.*", "plugins.*", "plugins.list"],
            "plugin_tools": true,
            "resources": true
        }))
        .expect("MCP exposure policy"),
    )
    .expect("write MCP policy");
    let output = Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(&profile)
        .args(["mcp", "policy"])
        .output()
        .expect("run mcp policy");
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).expect("policy JSON");
    assert_eq!(value["policy"]["version"], 1);
    let allow = value["policy"]["allow"]
        .as_array()
        .expect("resolved MCP allow list");
    assert!(allow.iter().all(|entry| !entry.as_str().unwrap_or("").starts_with("plugins.")));
    assert!(allow.iter().any(|entry| entry == "threads.read"));
    assert!(!allow.iter().any(|entry| entry == "threads.*"));
    assert!(value["not_exposed"].is_array());
}

#[test]
fn default_mcp_policy_exposes_only_configured_operations() {
    let policy = akerflux::mcp::McpConfig::default();
    assert!(policy.allows("threads.list"));
    assert!(!policy.allows("threads.send"));
    assert!(!policy.allows("grant.issue"));
}

struct HostProcess {
    child: Child,
    profile: PathBuf,
}

impl HostProcess {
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
            let output = cli_raw(&host.profile, &["version"]);
            if output.status.success() {
                return host;
            }
            if let Some(status) = host.child.try_wait().expect("host status") {
                panic!(
                    "host exited early with {status}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            assert!(Instant::now() < deadline, "timed out waiting for host");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = cli_raw(&self.profile, &["host", "stop"]);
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

fn cli_raw(profile: &Path, args: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(profile)
        .arg("--owner")
        .args(args)
        .output()
        .expect("run akerflux CLI")
}

fn cli_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, args);
    assert!(
        output.status.success(),
        "CLI {:?} failed with {:?}: {}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("machine JSON output")
}


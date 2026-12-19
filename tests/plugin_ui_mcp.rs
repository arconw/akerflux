//! Plugin manager UI, contributed surfaces, ACP MCP registration and standard
//! MCP interop, all using disposable fixtures under
//! `.tmp/akerflux-acp/11-plugin-ui-mcp/tests`. No Claude Code process starts.

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use akerflux::ui::{AgentConfig, AppBridge, AppWindow, McpConnectionsModel};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ReadResourceRequestParams};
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

const FIXTURE: &str = env!("CARGO_BIN_EXE_plugin-fixture");
const ACP_FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    fs::create_dir_all(&root).expect("create MCP integration test root");
    tempfile::Builder::new()
        .prefix("plugin-ui-")
        .tempdir_in(root)
        .expect("temporary plugin UI profile")
}

fn plugin_manifest(id: &str, version: &str, marker: &Path) -> Value {
    json!({
        "manifest_version": 1,
        "id": id,
        "name": "Plugin UI fixture",
        "version": version,
        "entry": {
            "command": FIXTURE,
            "args": ["--mode", "normal", "--marker-file", marker.display().to_string()]
        },
        "capabilities": [
            "commands.register",
            "tools.export",
            "ui.surface:*"
        ],
        "settings": [
            { "id": "greeting", "label": "Greeting", "type": "string", "default": "hello" }
        ],
        "commands": [{ "id": "hello", "title": "Hello" }],
        "tools": [{ "id": "lookup", "title": "Lookup" }],
        "ui": [
            { "id": "panel", "kind": "panel", "title": "Fixture panel" },
            { "id": "url", "kind": "url", "title": "Fixture URL", "url": "https://example.invalid/panel" }
        ]
    })
}

fn package(root: &Path, mut manifest: Value, name: &str) -> PathBuf {
    let directory = root.join(name);
    fs::create_dir_all(&directory).expect("package directory");
    manifest["manifest_version"] = json!(1);
    fs::write(
        directory.join("akerflux-plugin.json"),
        serde_json::to_vec_pretty(&manifest).expect("manifest JSON"),
    )
    .expect("write manifest");
    directory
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
        assert!(Instant::now() < deadline, "timed out waiting for plugin UI");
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
fn slint_plugin_manager_and_live_surfaces_work_without_restart() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("ui.log");
    let store = Store::new(profile.join("state.json"));
    let controller = Controller::production(Some(store));
    let (ui, bridge) = window(controller);

    let v1 = package(
        root,
        plugin_manifest("dev.akerflux.uifixture", "1.0.0", &marker),
        "v1",
    );
    ui.invoke_plugin_inspect_source(v1.display().to_string().into());
    assert!(ui.get_plugin_busy(), "inspection is shown as in flight");
    pump_until(&bridge, &ui, || {
        ui.get_plugin_notice().contains("dev.akerflux.uifixture")
    });
    assert!(
        ui.get_plugin_notice().contains("1.0.0"),
        "{}",
        ui.get_plugin_notice()
    );

    ui.invoke_plugin_install(v1.display().to_string().into());
    assert!(ui.get_plugin_busy());
    pump_until(&bridge, &ui, || ui.get_plugins().row_count() == 1);
    assert_eq!(
        ui.get_plugins().row_data(0).expect("plugin row").state,
        "disabled"
    );

    ui.invoke_plugin_enable("dev.akerflux.uifixture".into());
    pump_until(&bridge, &ui, || {
        ui.get_plugins()
            .row_data(0)
            .is_some_and(|row| row.state == "running")
    });
    assert_eq!(ui.get_plugin_views().row_count(), 2);
    assert_eq!(ui.get_plugin_commands().row_count(), 1);

    let panel = ui
        .get_plugin_views()
        .iter()
        .find(|view| view.kind == "panel")
        .expect("panel view");
    ui.invoke_plugin_open_view(panel.id.clone());
    pump_until(&bridge, &ui, || ui.get_plugin_view_open());
    assert!(
        ui.get_plugin_view_content().contains("\"panel\"")
            && ui.get_plugin_view_content().contains("hello"),
        "{}",
        ui.get_plugin_view_content()
    );
    assert!(ui.get_plugin_view_schema().contains("\"type\""));

    ui.invoke_plugin_view_send("hello view".into());
    pump_until(&bridge, &ui, || {
        ui.get_plugin_view_content().contains("hello view")
    });
    ui.invoke_plugin_view_send("push".into());
    pump_until(&bridge, &ui, || {
        ui.get_plugin_view_content().contains("\"pushed\"")
            && bridge.controller.borrow().extensions().is_some_and(|host| {
                host.events().iter().any(|event| {
                    event.event == "view.event"
                        && event.scopes.iter().any(|scope| scope == "plugins")
                })
            })
    });
    assert!(
        ui.get_plugin_view_content().contains("\"pushed\": true"),
        "the pushed view update reaches the open panel: {}",
        ui.get_plugin_view_content()
    );

    let url_view = ui
        .get_plugin_views()
        .iter()
        .find(|view| view.kind == "url")
        .expect("url view");
    let browser_marker = root.join("browser.log");
    let browser = root.join("browser.sh");
    fs::write(
        &browser,
        "#!/bin/sh\nprintf '%s\\n' \"$1\" > \"$AKERFLUX_BROWSER_MARKER\"\n",
    )
    .expect("browser script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).expect("chmod browser");
    }
    unsafe {
        std::env::set_var("AKERFLUX_BROWSER", &browser);
        std::env::set_var("AKERFLUX_BROWSER_MARKER", &browser_marker);
    }
    ui.invoke_plugin_open_view(url_view.id.clone());
    pump_until(&bridge, &ui, || ui.get_plugin_view_open());
    assert_eq!(ui.get_plugin_view_kind(), "url");
    assert_eq!(
        wait_for_file(&browser_marker).trim(),
        "https://example.invalid/panel"
    );
    let denied = bridge
        .controller
        .borrow_mut()
        .plugin_view_message(&url_view.id, json!("remote message"));
    assert!(
        denied.is_err(),
        "URL surfaces have no privileged host bridge"
    );

    ui.invoke_plugin_configure(
        "dev.akerflux.uifixture".into(),
        "{\"greeting\":\"hi\"}".into(),
    );
    pump_until(&bridge, &ui, || {
        ui.get_plugin_notice().contains("Configuration saved")
    });
    assert!(
        ui.get_plugins()
            .row_data(0)
            .expect("configured row")
            .settings
            .contains("\"hi\"")
    );

    let v2 = package(
        root,
        plugin_manifest("dev.akerflux.uifixture", "2.0.0", &marker),
        "v2",
    );
    ui.invoke_plugin_request_update(
        "dev.akerflux.uifixture".into(),
        v2.display().to_string().into(),
    );
    assert!(ui.get_plugin_confirm_open());
    ui.invoke_plugin_confirm();
    pump_until(&bridge, &ui, || {
        ui.get_plugins()
            .row_data(0)
            .is_some_and(|row| row.version == "2.0.0" && row.state == "running")
    });
    assert!(!ui.get_plugin_confirm_open());

    let mut v3_manifest = plugin_manifest("dev.akerflux.uifixture", "3.0.0", &marker);
    v3_manifest["capabilities"] = json!([
        "commands.register",
        "tools.export",
        "ui.surface:*",
        "queries.register"
    ]);
    v3_manifest["queries"] = json!([{ "id": "status", "title": "Status" }]);
    let v3 = package(root, v3_manifest, "v3");
    ui.invoke_plugin_request_update(
        "dev.akerflux.uifixture".into(),
        v3.display().to_string().into(),
    );
    ui.invoke_plugin_confirm();
    pump_until(&bridge, &ui, || ui.get_plugin_confirm_open());
    assert!(
        ui.get_plugin_confirm_detail().contains("adds capabilities"),
        "{}",
        ui.get_plugin_confirm_detail()
    );
    ui.invoke_plugin_confirm();
    pump_until(&bridge, &ui, || {
        ui.get_plugins()
            .row_data(0)
            .is_some_and(|row| row.version == "3.0.0" && !row.review)
    });

    ui.invoke_plugin_disable("dev.akerflux.uifixture".into());
    pump_until(&bridge, &ui, || {
        ui.get_plugins()
            .row_data(0)
            .is_some_and(|row| row.state == "disabled")
            && ui.get_plugin_views().row_count() == 0
    });
    assert!(
        !ui.get_plugin_view_open(),
        "a revoked view closes without restarting the desktop"
    );

    ui.invoke_plugin_request_uninstall("dev.akerflux.uifixture".into());
    assert!(ui.get_plugin_confirm_open());
    ui.invoke_plugin_confirm();
    pump_until(&bridge, &ui, || ui.get_plugins().row_count() == 0);
    assert!(
        !profile
            .join("plugins/packages/dev.akerflux.uifixture")
            .exists()
    );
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
    model.invoke_filter("index".into());
    assert_eq!(model.get_choices().row_count(), 1);
    let id = model.get_choices().row_data(0).unwrap().id;
    pump_until(&bridge, &ui, || {
        ui.get_chat_activity().is_empty()
            && fs::read_to_string(&marker).is_ok_and(|log| log.contains("session/new mcp:"))
    });
    assert!(!fs::read_to_string(&marker).unwrap().contains(id.as_str()));
    model.invoke_set_assigned(id.clone(), true);
    assert!(model.get_error().is_empty(), "{}", model.get_error());
    pump_until(&bridge, &ui, || {
        fs::read_to_string(&marker).is_ok_and(|log| log.contains(id.as_str()))
    });
    assert!(
        bridge
            .controller
            .borrow()
            .thread(one)
            .unwrap()
            .mcp_connections
            .contains(id.as_str())
    );
    assert!(
        bridge
            .controller
            .borrow()
            .thread(two)
            .unwrap()
            .mcp_connections
            .is_empty()
    );
    assert!(
        profile
            .store()
            .load()
            .unwrap()
            .threads
            .iter()
            .find(|thread| thread.id == one)
            .unwrap()
            .mcp_connections
            .contains(id.as_str())
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standard_mcp_client_sees_policy_tools_resources_and_dynamic_plugins() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("mcp-plugin.log");
    let host = HostProcess::start(&profile);

    let mut manifest = plugin_manifest("dev.akerflux.mcpfixture", "1.0.0", &marker);
    manifest["ui"] = json!([{ "id": "panel", "kind": "panel", "title": "MCP panel" }]);
    manifest["commands"] = json!([]);
    manifest["capabilities"] = json!(["tools.export", "ui.surface:panel"]);
    let source = package(root, manifest, "mcp-plugin");
    let installed = cli_json(
        &profile,
        &["plugins", "install", source.to_str().expect("source")],
    );
    assert_eq!(installed["plugin"]["state"], "disabled");
    cli_json(&profile, &["plugins", "enable", "dev.akerflux.mcpfixture"]);

    fs::write(
        profile.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "enabled": true,
            "allow": ["catalog.list", "threads.list", "threads.read", "plugins.list", "plugins.views"],
            "plugin_tools": true,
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

    let tools = client.list_all_tools().await.expect("tools/list");
    let names = tools
        .iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    assert!(
        names.contains(&"akerflux_threads_list".to_owned()),
        "{names:?}"
    );
    assert!(
        names.contains(&"plugin_dev_2eakerflux_2emcpfixture__lookup".to_owned()),
        "{names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|name| name.contains("install") || name.contains("grant")),
        "owner-only operations are not advertised: {names:?}"
    );

    let threads = client
        .call_tool(CallToolRequestParams::new("akerflux_threads_list"))
        .await
        .expect("threads/list tool");
    assert!(
        threads
            .structured_content
            .as_ref()
            .and_then(|value| value.get("threads"))
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    );

    let missing_parameter = client
        .call_tool(CallToolRequestParams::new("akerflux_threads_read"))
        .await
        .expect("parameter validation is a tool error");
    assert_eq!(missing_parameter.is_error, Some(true));
    assert_eq!(
        missing_parameter
            .structured_content
            .as_ref()
            .and_then(|value| value.get("code")),
        Some(&json!("invalid_argument"))
    );
    assert!(
        client
            .call_tool(CallToolRequestParams::new("akerflux_plugins_install"))
            .await
            .is_err(),
        "owner-only operations are not callable through MCP"
    );

    let mut arguments = Map::new();
    arguments.insert("query".into(), json!("fixture"));
    let plugin_result = client
        .call_tool(
            CallToolRequestParams::new("plugin_dev_2eakerflux_2emcpfixture__lookup")
                .with_arguments(arguments),
        )
        .await
        .expect("plugin tool result");
    assert_eq!(
        plugin_result
            .structured_content
            .as_ref()
            .and_then(|value| value.pointer("/output/input/query")),
        Some(&json!("fixture"))
    );

    let views = cli_json(&profile, &["call", "plugins.views", "{}"]);
    let view_id = views["views"][0]["view_id"]
        .as_str()
        .expect("live view ID")
        .to_owned();
    let opened = cli_json(
        &profile,
        &[
            "call",
            "plugins.view.open",
            &format!("{{\"view\":\"{view_id}\"}}"),
        ],
    );
    assert_eq!(opened["view"]["content"]["panel"], "panel");
    let sent = cli_json(
        &profile,
        &[
            "call",
            "plugins.view.message",
            &format!("{{\"view\":\"{view_id}\",\"message\":\"ipc\"}}"),
        ],
    );
    assert_eq!(sent["view"]["content"]["echo"], "ipc");

    let resources = client.list_all_resources().await.expect("resources/list");
    assert!(
        resources
            .iter()
            .any(|resource| resource.uri == "akerflux://catalog"),
        "{resources:?}"
    );
    assert!(
        resources
            .iter()
            .any(|resource| resource.uri == "akerflux://plugins"),
        "{resources:?}"
    );
    let catalog = client
        .read_resource(ReadResourceRequestParams::new("akerflux://catalog"))
        .await
        .expect("resources/read catalog");
    assert!(
        matches!(
            &catalog.contents.first(),
            Some(rmcp::model::ResourceContents::TextResourceContents { text, .. })
                if text.contains("threads.send")
        ),
        "{catalog:?}"
    );

    cli_json(&profile, &["plugins", "disable", "dev.akerflux.mcpfixture"]);
    let tools = client
        .list_all_tools()
        .await
        .expect("tools/list after disable");
    assert!(
        !tools.iter().any(|tool| tool.name.contains("mcpfixture")),
        "disabled plugins disappear from tools/list"
    );
    let rejected = client
        .call_tool(CallToolRequestParams::new(
            "plugin_dev_2eakerflux_2emcpfixture__lookup",
        ))
        .await;
    assert!(
        rejected.is_err(),
        "a tool removed by disable cannot be called"
    );
    let views = cli_json(&profile, &["call", "plugins.views", "{}"]);
    assert_eq!(views["views"], json!([]));
    let invocation = cli_failure(
        &profile,
        &[
            "call",
            "plugins.invoke",
            "{\"plugin\":\"dev.akerflux.mcpfixture\",\"kind\":\"tool\",\"contribution\":\"lookup\"}",
        ],
    );
    assert_eq!(invocation.0, 5);
    assert!(
        invocation.1["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("not running")),
        "{:?}",
        invocation.1
    );

    client.cancel().await.expect("MCP shutdown");
    drop(host);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_tool_names_are_not_retargeted_after_disable() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker_a = root.join("collision-a.log");
    let marker_b = root.join("collision-b.log");
    let host = HostProcess::start(&profile);

    let first_id = "dev.example.a-b";
    let second_id = "dev.example.a.b";
    let mut first = plugin_manifest(first_id, "1.0.0", &marker_a);
    first["capabilities"] = json!(["tools.export"]);
    first["commands"] = json!([]);
    first["ui"] = json!([]);
    let mut second = plugin_manifest(second_id, "1.0.0", &marker_b);
    second["capabilities"] = json!(["tools.export"]);
    second["commands"] = json!([]);
    second["ui"] = json!([]);
    let first_source = package(root, first, "collision-a");
    let second_source = package(root, second, "collision-b");
    cli_json(
        &profile,
        &[
            "plugins",
            "install",
            first_source.to_str().expect("first source"),
        ],
    );
    cli_json(
        &profile,
        &[
            "plugins",
            "install",
            second_source.to_str().expect("second source"),
        ],
    );
    cli_json(&profile, &["plugins", "enable", first_id]);
    cli_json(&profile, &["plugins", "enable", second_id]);

    fs::write(
        profile.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "enabled": true,
            "allow": ["plugins.list"],
            "plugin_tools": true,
            "resources": false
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

    let tools = client.list_all_tools().await.expect("tools/list");
    let names = tools
        .iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    let first_tool = names
        .iter()
        .find(|name| name.contains("a-b"))
        .expect("first plugin tool")
        .clone();
    let second_tool = names
        .iter()
        .find(|name| *name != &first_tool && name.contains("lookup"))
        .expect("second plugin tool")
        .clone();
    assert_ne!(first_tool, second_tool);

    cli_json(&profile, &["plugins", "disable", first_id]);
    let tools = client
        .list_all_tools()
        .await
        .expect("tools/list after disable");
    let names = tools
        .iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    assert!(
        !names.contains(&first_tool),
        "the disabled plugin's tool name disappears: {names:?}"
    );
    assert!(
        names.contains(&second_tool),
        "the other plugin keeps its own name: {names:?}"
    );

    let stale = client
        .call_tool(CallToolRequestParams::new(first_tool.clone()))
        .await;
    assert!(
        stale.is_err(),
        "a stale name must not be retargeted to another plugin"
    );
    let remaining = client
        .call_tool(CallToolRequestParams::new(second_tool))
        .await
        .expect("the running plugin tool still works");
    assert_eq!(
        remaining
            .structured_content
            .as_ref()
            .and_then(|value| value.pointer("/output/id")),
        Some(&json!("lookup"))
    );

    client.cancel().await.expect("MCP shutdown");
    drop(host);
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
            "plugin_tools": false,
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
            "plugin_tools": false,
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
    assert!(!uris.contains(&"akerflux://plugins"), "{uris:?}");
    assert!(
        !uris.iter().any(|uri| uri.starts_with("akerflux://thread/")),
        "thread detail resources require threads.read: {uris:?}"
    );
    client.cancel().await.expect("MCP shutdown");
    drop(host);
}

#[test]
fn mcp_policy_cli_reports_the_profile_policy() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    fs::create_dir_all(&profile).expect("profile");
    fs::write(
        profile.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "enabled": true,
            "allow": ["threads.*", "plugins.*"],
            "plugin_tools": false,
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
    assert!(allow.iter().any(|entry| entry == "plugins.list"));
    assert!(allow.iter().any(|entry| entry == "threads.read"));
    assert!(!allow.iter().any(|entry| entry == "threads.*"));
    assert!(value["not_exposed"].is_array());
}

#[test]
fn plugin_tools_are_not_visible_without_mcp_policy_opt_in() {
    let policy = akerflux::mcp::McpConfig::default();
    assert!(!policy.plugin_tools);
    assert!(policy.allows("threads.list"));
    assert!(!policy.allows("threads.send"));
    assert!(!policy.allows("grant.issue"));
    assert!(!policy.allows("plugins.install"));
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

fn cli_failure(profile: &Path, args: &[&str]) -> (i32, Value) {
    let output = cli_raw(profile, args);
    assert!(
        !output.status.success(),
        "CLI {:?} unexpectedly succeeded",
        args
    );
    (
        output.status.code().unwrap_or(-1),
        serde_json::from_slice(&output.stdout).expect("machine error JSON"),
    )
}

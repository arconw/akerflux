//! Independent spec tests for issue #18: the user-only "Stop all" action menu.
//!
//! Oracle: issue #18, the approved design
//! `design/src/pages/issues/issue-18-stop-menu.html`, and the public CLI/API.
//! The UI cases click the real Slint controls through the headless testing
//! backend and observe the controller. The CLI case drives the agent-facing
//! `subagents stop --all` through the deterministic fixture.
//!
//! Run:
//!   cargo test --test stop_all_spec -- --test-threads=1
//! Single scenarios:
//!   cargo test --test stop_all_spec stop_all_menu_and_user_action -- --test-threads=1
//!   cargo test --test stop_all_spec agent_bulk_stop_reports_each_running_child -- --test-threads=1

#![allow(clippy::too_many_lines)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use akerflux::acp::Launch;
use akerflux::agents::{AgentId, ConnectorTemplate};
use akerflux::app::{Controller, LaunchProvider};
use akerflux::domain::{StoppedBy, ThreadId};
use akerflux::ui::{AgentConfig, AppBridge, AppWindow};
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use serde_json::Value;
use slint::platform::PointerEventButton;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const UI_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// UI harness
// ---------------------------------------------------------------------------

fn ui_fixture() -> LaunchProvider {
    Arc::new(|_agent| Ok(Launch::new(FIXTURE).args(["--mode", "cancel"])))
}

fn agent_configs() -> Rc<VecModel<AgentConfig>> {
    Rc::new(VecModel::from(vec![
        AgentConfig {
            id: "opencode".into(),
            name: "OpenCode".into(),
            enabled: true,
            ..Default::default()
        },
        AgentConfig {
            id: "codex".into(),
            name: "Codex".into(),
            enabled: true,
            ..Default::default()
        },
    ]))
}

fn ui_scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/18-stop-all/ui");
    std::fs::create_dir_all(&root).expect("create UI scratch root");
    tempfile::Builder::new()
        .prefix("akerflux-ui-")
        .tempdir_in(root)
        .expect("create UI scratch")
}

fn window(controller: Controller) -> (AppWindow, AppBridge) {
    let configs = agent_configs();
    let ui = AppWindow::new().expect("headless Slint window");
    let names = configs
        .iter()
        .filter(|config| config.enabled && !config.name.is_empty())
        .map(|config| config.name)
        .collect::<Vec<_>>();
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    ui.set_agents(ModelRc::new(VecModel::from(names)));
    let bridge = AppBridge::attach(&ui, Rc::new(RefCell::new(controller)), configs);
    (ui, bridge)
}

fn pump_until(
    bridge: &AppBridge,
    ui: &AppWindow,
    what: &str,
    mut condition: impl FnMut(&Controller) -> bool,
) {
    let deadline = Instant::now() + UI_TIMEOUT;
    loop {
        bridge.pump(ui);
        if condition(&bridge.controller.borrow()) {
            bridge.refresh(ui);
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for UI state: {what}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle(ui: &AppWindow, bridge: &AppBridge) {
    for _ in 0..10 {
        bridge.pump(ui);
        std::thread::sleep(Duration::from_millis(4));
    }
    bridge.refresh(ui);
}

/// The design's action button carries `aria-label="Actions"`.
fn open_menu(ui: &AppWindow, bridge: &AppBridge) {
    if ElementHandle::find_by_accessible_label(ui, "Fork")
        .next()
        .is_some()
    {
        return;
    }
    ElementHandle::find_by_accessible_label(ui, "Actions")
        .next()
        .expect("header Actions button")
        .mock_single_click(PointerEventButton::Left);
    settle(ui, bridge);
}

fn menu_item(ui: &AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(ui, label).next()
}

fn item_enabled(ui: &AppWindow, label: &str) -> Option<bool> {
    menu_item(ui, label).and_then(|item| item.accessible_enabled())
}

fn stop_all_hint(ui: &AppWindow) -> Option<String> {
    menu_item(ui, "Stop all")
        .and_then(|item| item.accessible_description())
        .map(|value| value.to_string())
}

/// Harness limitation: the headless Slint testing backend does not route
/// pointer events into PopupWindow content, and its accessibility default
/// action on those items is ignored as well. Menu eligibility (presence and
/// enabled state) is therefore asserted on the real menu items, and the action
/// is driven through the app callback the item is bound to (`selected =>
/// root.stop-all()` / `root.stop()`). The untested link is the popup item's
/// `selected` handler itself.
fn activate_item(ui: &AppWindow, bridge: &AppBridge, label: &str) {
    open_menu(ui, bridge);
    let item = menu_item(ui, label).unwrap_or_else(|| panic!("menu item {label:?} is missing"));
    assert_eq!(
        item.accessible_enabled(),
        Some(true),
        "menu item {label:?} must be enabled before activation"
    );
    match label {
        "Stop all" => ui.invoke_stop_all(),
        "Stop" => ui.invoke_stop(),
        other => panic!("no callback mapping for {other:?}"),
    }
    settle(ui, bridge);
}

fn child_stopped_by(controller: &Controller, child: ThreadId) -> Option<StoppedBy> {
    controller
        .thread(child)
        .and_then(|thread| thread.subagent.as_ref())
        .and_then(|subagent| subagent.stopped_by)
}

fn host_queue_texts(controller: &Controller, thread: ThreadId) -> Vec<String> {
    controller
        .thread(thread)
        .map(|thread| {
            thread
                .queue
                .iter()
                .filter(|entry| entry.host)
                .map(|entry| entry.text.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn session_id(controller: &Controller, thread: ThreadId) -> Option<String> {
    controller
        .thread(thread)
        .and_then(|thread| thread.segments.last())
        .and_then(|segment| segment.session_id.clone())
}

fn transcript_text(controller: &Controller, thread: ThreadId) -> String {
    controller
        .thread(thread)
        .map(|thread| {
            thread
                .messages
                .iter()
                .map(|message| message.text.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn wait_child_idle(bridge: &AppBridge, ui: &AppWindow, child: ThreadId) {
    pump_until(bridge, ui, "child idle", |controller| {
        controller.thread_state(child) == "idle"
    });
}

fn menu_scenarios() {
    // --- Menu states: zero child, all idle, mixed; parent idle and running.
    let dir = ui_scratch();
    let mut controller = Controller::load(None, ui_fixture());
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    ui.window().set_size(slint::LogicalSize::new(1360.0, 900.0));
    pump_until(&bridge, &ui, "first frame", |_| true);

    open_menu(&ui, &bridge);
    assert!(
        menu_item(&ui, "Stop all").is_none(),
        "zero direct children: Stop all must be hidden"
    );
    assert!(
        menu_item(&ui, "Stop").is_none(),
        "idle parent: Stop must be hidden"
    );

    // A disabled Stop all must be inert even when activated directly: the menu
    // item is disabled, and the controller must not invent work with no children.
    let messages_before = bridge
        .controller
        .borrow()
        .thread(parent)
        .map_or(0, |thread| thread.messages.len());
    ui.invoke_stop_all();
    settle(&ui, &bridge);
    assert_eq!(
        bridge
            .controller
            .borrow()
            .thread(parent)
            .map_or(0, |thread| thread.messages.len()),
        messages_before,
        "Stop all with no children must not change the parent"
    );
    assert!(
        host_queue_texts(&bridge.controller.borrow(), parent).is_empty(),
        "Stop all with no children must not produce a notice"
    );

    bridge.controller.borrow_mut().send(parent, "cancel parent");
    pump_until(&bridge, &ui, "parent running", |controller| {
        controller.thread_state(parent) == "running"
    });
    open_menu(&ui, &bridge);
    assert!(
        menu_item(&ui, "Stop").is_some(),
        "running parent: Stop is visible"
    );
    assert!(
        menu_item(&ui, "Stop all").is_none(),
        "no children: Stop all stays hidden while the parent runs"
    );

    let agent = bridge
        .controller
        .borrow_mut()
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let idle_child = bridge
        .controller
        .borrow_mut()
        .create_subagent(parent, agent, "Idle child", None, None)
        .expect("idle child");
    let running_child = bridge
        .controller
        .borrow_mut()
        .create_subagent(parent, agent, "Running child", None, None)
        .expect("running child");
    assert!(
        bridge
            .controller
            .borrow_mut()
            .send_subagent(running_child, "cancel child".into())
            .unwrap()
    );
    bridge.controller.borrow_mut().select(parent);
    pump_until(&bridge, &ui, "running child", |controller| {
        controller.thread_state(running_child) == "running"
    });

    open_menu(&ui, &bridge);
    assert!(
        menu_item(&ui, "Stop all").is_some(),
        "children present: Stop all is visible"
    );
    assert_eq!(
        item_enabled(&ui, "Stop all"),
        Some(true),
        "mixed state: Stop all is enabled"
    );
    assert_eq!(
        stop_all_hint(&ui).as_deref(),
        Some("Ends 1 running direct subagent."),
        "the hint carries the running-child count"
    );

    activate_item(&ui, &bridge, "Stop all");
    wait_child_idle(&bridge, &ui, running_child);
    assert_eq!(
        child_stopped_by(&bridge.controller.borrow(), running_child),
        Some(StoppedBy::User),
        "the running child was stopped by the user"
    );
    open_menu(&ui, &bridge);
    assert!(
        menu_item(&ui, "Stop all").is_some(),
        "idle children keep Stop all visible"
    );
    assert_eq!(
        item_enabled(&ui, "Stop all"),
        Some(false),
        "all-idle children: Stop all is disabled"
    );
    assert_eq!(
        stop_all_hint(&ui).as_deref(),
        Some("No running direct subagents."),
        "the disabled hint explains why Stop all is unavailable"
    );
    assert!(
        child_stopped_by(&bridge.controller.borrow(), idle_child).is_none(),
        "the idle child is untouched"
    );

    // Activating a disabled Stop all must be inert: no stop, no notice, no
    // status change. The menu item is disabled; this also proves the controller
    // guard holds if the action is triggered anyway.
    let snapshot = |controller: &Controller| {
        (
            controller.thread_state(parent).to_owned(),
            controller.thread_state(running_child).to_owned(),
            controller.thread_state(idle_child).to_owned(),
            child_stopped_by(controller, running_child),
            child_stopped_by(controller, idle_child),
            host_queue_texts(controller, parent).len(),
            controller
                .thread(running_child)
                .map_or(0, |thread| thread.messages.len()),
            controller
                .thread(idle_child)
                .map_or(0, |thread| thread.messages.len()),
        )
    };
    let before = snapshot(&bridge.controller.borrow());
    ui.invoke_stop_all();
    settle(&ui, &bridge);
    let after = snapshot(&bridge.controller.borrow());
    assert_eq!(
        after, before,
        "a disabled Stop all must be inert: no stop, no notice, no status change"
    );
    bridge.controller.borrow_mut().shutdown();

    // --- Stop all effect with the parent running and two running children.
    let dir = ui_scratch();
    let mut controller = Controller::load(None, ui_fixture());
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let first = controller
        .create_subagent(parent, agent, "Review A", None, None)
        .expect("first child");
    let second = controller
        .create_subagent(parent, agent, "Review B", None, None)
        .expect("second child");
    let idle = controller
        .create_subagent(parent, agent, "Idle child", None, None)
        .expect("idle child");
    assert!(
        controller
            .send_subagent(first, "cancel first".into())
            .unwrap()
    );
    assert!(
        controller
            .send_subagent(second, "cancel second".into())
            .unwrap()
    );
    assert!(controller.send(parent, "cancel parent"));
    controller.select(parent);
    let (ui, bridge) = window(controller);
    pump_until(
        &bridge,
        &ui,
        "parent and two children running",
        |controller| {
            controller.thread_state(parent) == "running"
                && controller.thread_state(first) == "running"
                && controller.thread_state(second) == "running"
        },
    );
    let first_session = session_id(&bridge.controller.borrow(), first);

    open_menu(&ui, &bridge);
    assert_eq!(
        stop_all_hint(&ui).as_deref(),
        Some("Ends 2 running direct subagents."),
        "the hint carries the plural running-child count"
    );
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::stop-action")
            .next()
            .is_none(),
        "the composer square Stop is removed; the menu item is the only parent Stop"
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "Stop")
            .filter(|handle| handle.accessible_role() == Some(AccessibleRole::Button))
            .count(),
        1,
        "exactly one parent Stop control exists"
    );

    activate_item(&ui, &bridge, "Stop all");
    wait_child_idle(&bridge, &ui, first);
    wait_child_idle(&bridge, &ui, second);
    assert_eq!(
        child_stopped_by(&bridge.controller.borrow(), first),
        Some(StoppedBy::User)
    );
    assert_eq!(
        child_stopped_by(&bridge.controller.borrow(), second),
        Some(StoppedBy::User)
    );
    assert!(
        child_stopped_by(&bridge.controller.borrow(), idle).is_none(),
        "the idle child is untouched"
    );
    assert!(
        bridge
            .controller
            .borrow()
            .thread(idle)
            .is_some_and(|thread| thread.messages.is_empty()),
        "the idle child receives no prompt"
    );
    assert_eq!(
        bridge.controller.borrow().thread_state(parent),
        "running",
        "Stop all must not stop the parent turn"
    );

    // One coalescible owner update per stopped child, no duplicates.
    pump_until(&bridge, &ui, "stopped child notices", |controller| {
        let text = host_queue_texts(controller, parent).join("\n");
        text.contains("Review A") && text.contains("Review B")
    });
    let notices = host_queue_texts(&bridge.controller.borrow(), parent).join("\n");
    assert_eq!(
        notices.matches("Review A").count(),
        1,
        "exactly one notice for the first child: {notices}"
    );
    assert_eq!(
        notices.matches("Review B").count(),
        1,
        "exactly one notice for the second child: {notices}"
    );

    // A stopped child resumes in the same session on the next send.
    assert!(
        bridge
            .controller
            .borrow_mut()
            .send_subagent(first, "continue".into())
            .unwrap()
    );
    pump_until(&bridge, &ui, "resumed child turn", |controller| {
        controller.thread_state(first) == "idle"
            && controller
                .thread(first)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    assert_eq!(
        session_id(&bridge.controller.borrow(), first),
        first_session,
        "the resumed turn keeps the same session"
    );
    let transcript = transcript_text(&bridge.controller.borrow(), first);
    assert!(
        transcript.contains("cancel first") && transcript.contains("continue"),
        "the child transcript is preserved: {transcript}"
    );

    // --- The Stop item cancels only the parent turn.
    let dir = ui_scratch();
    let mut controller = Controller::load(None, ui_fixture());
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Review", None, None)
        .expect("child");
    assert!(
        controller
            .send_subagent(child, "cancel child".into())
            .unwrap()
    );
    assert!(controller.send(parent, "cancel parent"));
    controller.select(parent);
    let (ui, bridge) = window(controller);
    pump_until(&bridge, &ui, "parent and child running", |controller| {
        controller.thread_state(parent) == "running" && controller.thread_state(child) == "running"
    });

    activate_item(&ui, &bridge, "Stop");
    pump_until(&bridge, &ui, "parent idle after Stop", |controller| {
        controller.thread_state(parent) == "idle"
    });
    assert_eq!(
        bridge.controller.borrow().thread_state(child),
        "running",
        "stopping the parent must never cascade to children"
    );
    bridge.controller.borrow_mut().shutdown();
}

#[test]
fn stop_all_menu_and_user_action() {
    i_slint_backend_testing::init_no_event_loop();
    menu_scenarios();
}

// ---------------------------------------------------------------------------
// Agent-facing CLI: subagents stop --all
// ---------------------------------------------------------------------------

fn cli_raw(profile: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--json")
        .arg("--owner")
        .arg("--profile")
        .arg(profile)
        .args(args)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE")
        .output()
        .expect("run akerflux CLI")
}

fn cli_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, args);
    assert!(
        output.status.success(),
        "CLI {args:?} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "CLI {args:?} returned non-JSON: {error}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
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
        let stderr = std::fs::File::create(&log).expect("host log");
        let child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(&profile)
            .args(["host", "start"])
            .env_remove("AKERFLUX_CALLER")
            .env_remove("AKERFLUX_GRANT")
            .env_remove("AKERFLUX_ENDPOINT")
            .env_remove("AKERFLUX_PROFILE")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("start host");
        let host = Self {
            profile,
            child: Some(child),
            log,
            _dir: dir,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if cli_raw(&host.profile, &["status"]).status.success() {
                return host;
            }
            assert!(
                Instant::now() < deadline,
                "host not ready:\n{}",
                std::fs::read_to_string(&host.log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn configure(&self, agent: &str, mode: &str) {
        cli_json(
            &self.profile,
            &[
                "agents",
                "config",
                agent,
                "--command",
                FIXTURE,
                "--args",
                &format!("--mode {mode}"),
            ],
        );
    }

    fn create_thread(&self, agent: &str) -> u64 {
        let workspace = self._dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let result = cli_json(
            &self.profile,
            &[
                "threads",
                "create",
                agent,
                workspace.to_str().expect("workspace path"),
            ],
        );
        result["thread"]["id"].as_u64().expect("thread id")
    }

    fn send(&self, thread: u64, text: &str) -> Value {
        cli_json(
            &self.profile,
            &["threads", "send", &thread.to_string(), text],
        )
    }

    fn thread(&self, thread: u64) -> Value {
        cli_json(&self.profile, &["threads", "read", &thread.to_string()])["thread"].clone()
    }

    fn list(&self) -> Vec<Value> {
        cli_json(&self.profile, &["threads", "list"])["threads"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = cli_raw(&self.profile, &["host", "stop"]);
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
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
}

fn wait_until<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The issue names the per-child fields semantically: thread id, title, status
/// before, resulting status, and the number stopped. Accept the usual spellings
/// so the assertion stays about meaning rather than key names.
fn result_thread_id(result: &Value) -> Option<u64> {
    ["thread", "id", "thread_id"]
        .iter()
        .find_map(|key| result.get(*key).and_then(Value::as_u64))
}

fn result_title(result: &Value) -> Option<String> {
    result
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn result_has_status(result: &Value, wanted: &str) -> bool {
    result
        .as_object()
        .is_some_and(|fields| fields.values().any(|value| value.as_str() == Some(wanted)))
}

fn numeric_field(result: &Value, names: &[&str]) -> Option<u64> {
    names
        .iter()
        .find_map(|name| result.get(*name).and_then(Value::as_u64))
}

#[test]
fn agent_bulk_stop_reports_each_running_child() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/18-stop-all");
    std::fs::create_dir_all(&root).expect("create scratch root");
    let dir = tempfile::Builder::new()
        .prefix("cli-")
        .tempdir_in(root)
        .expect("scratch");
    let host = Host::start(dir);
    host.configure("opencode", "subagent-parent-stop-all");
    host.configure("codex", "slow-turn");
    let parent = host.create_thread("opencode");

    host.send(parent, "go");
    let update = wait_until("stop-all report", Duration::from_secs(20), || {
        host.thread(parent)["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find_map(|message| {
                    message["text"]
                        .as_str()
                        .and_then(|text| text.strip_prefix("stopped-all:"))
                        .map(str::to_owned)
                })
            })
    });
    let report: Value = serde_json::from_str(&update).expect("stop-all JSON");
    let idle_child = report["idle_child"].as_u64().expect("idle child id");
    let first = &report["first"];
    let repeated = &report["repeated"];

    let children: Vec<Value> = host
        .list()
        .into_iter()
        .filter(|thread| thread["subagent"]["parent"].as_u64() == Some(parent))
        .collect();
    let running: Vec<u64> = children
        .iter()
        .filter_map(|thread| thread["id"].as_u64())
        .filter(|id| *id != idle_child)
        .collect();
    assert_eq!(
        running.len(),
        3,
        "the fixture started three running children"
    );

    let results = first["results"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        results.len(),
        running.len(),
        "every running direct child is reported: {first}"
    );
    let reported: Vec<u64> = results.iter().filter_map(result_thread_id).collect();
    for id in &running {
        assert!(
            reported.contains(id),
            "child #{id} is missing from the stop-all report: {results:?}"
        );
    }
    assert!(
        !reported.contains(&idle_child),
        "the idle child is not stopped: {results:?}"
    );
    for result in &results {
        assert!(
            result_title(result).is_some_and(|title| !title.is_empty()),
            "each result carries the child title: {result}"
        );
        assert!(
            result_has_status(result, "running"),
            "each result carries the status before the stop: {result}"
        );
        assert!(
            result_has_status(result, "cancelling") || result_has_status(result, "idle"),
            "each result carries the resulting status: {result}"
        );
    }
    assert_eq!(
        numeric_field(first, &["stopped", "count", "stopped_count"]),
        Some(3),
        "the response reports how many children were stopped: {first}"
    );

    let repeated_results = repeated["results"].as_array().cloned().unwrap_or_default();
    assert!(
        repeated_results
            .iter()
            .filter_map(result_thread_id)
            .all(|reported| running.contains(&reported)),
        "a repeated stop reports no child outside the running set: {repeated}"
    );
    assert_eq!(
        numeric_field(repeated, &["stopped", "count", "stopped_count"]),
        Some(0),
        "a repeated stop stops nothing new: {repeated}"
    );

    for child in &running {
        wait_until(
            &format!("child #{child} settles idle"),
            Duration::from_secs(15),
            || (host.thread(*child)["status"] == "idle").then_some(()),
        );
        let thread = host.thread(*child);
        assert_eq!(
            thread["subagent"]["stopped_by"], "agent",
            "an agent bulk stop records agent attribution: {thread}"
        );
        let queue = thread["queue"].as_array().cloned().unwrap_or_default();
        assert!(
            queue.iter().any(|entry| entry["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("queued follow-up for"))),
            "the stopped child keeps its queued work: {thread}"
        );
        assert_eq!(
            thread["dispatch_paused"], true,
            "a stopped child's queue pauses until the parent sends again: {thread}"
        );
    }

    let idle_thread = host.thread(idle_child);
    assert_eq!(idle_thread["status"], "idle");
    assert!(idle_thread["subagent"]["stopped_by"].is_null());
    assert_eq!(
        idle_thread["messages"].as_array().map(Vec::len),
        Some(0),
        "the idle child receives nothing: {idle_thread}"
    );

    let parent_thread = host.thread(parent);
    assert_eq!(
        parent_thread["status"], "idle",
        "the parent turn is not stopped by the bulk stop: {parent_thread}"
    );
    assert!(
        parent_thread["completed_turns"]
            .as_array()
            .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "completed")),
        "the parent turn completes normally: {parent_thread}"
    );
    assert!(
        !parent_thread["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|message| message["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("[Akerflux] Subagent update")))),
        "the issuing parent receives no duplicate notice: {parent_thread}"
    );
}

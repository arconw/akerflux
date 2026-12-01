//! Slint callback and model coverage for the main window actions.
//!
//! The normal window is launched separately for display checks. This test uses
//! Slint's headless testing backend and the deterministic ACP fixture to drive
//! the actual `AppBridge` callbacks and models without a compositor.

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::domain::{MessageKind, ThreadId, TurnOutcome};
use akerflux::store::Store;
use akerflux::ui::{AgentConfig, AppBridge, AppWindow, ConfigOption};
use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

fn fixture() -> LaunchProvider {
    Arc::new(|_agent| Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "cancel"])))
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

fn scratch() -> tempfile::TempDir {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/08-integration/ui");
    std::fs::create_dir_all(&root).expect("create UI scratch root");
    tempfile::Builder::new()
        .prefix("akerflux-ui-")
        .tempdir_in(root)
        .expect("temporary UI directory")
}

fn window(controller: Controller) -> (AppWindow, AppBridge) {
    window_with_configs(controller, agent_configs())
}

fn window_with_configs(
    controller: Controller,
    configs: Rc<VecModel<AgentConfig>>,
) -> (AppWindow, AppBridge) {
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

fn pump_until(bridge: &AppBridge, ui: &AppWindow, mut condition: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        bridge.pump(ui);
        if condition(&bridge.controller.borrow()) {
            bridge.refresh(ui);
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for UI state");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key_event(ui: &AppWindow, text: SharedString, pressed: bool) {
    ui.window().dispatch_event(if pressed {
        WindowEvent::KeyPressed { text }
    } else {
        WindowEvent::KeyReleased { text }
    });
}

fn type_text(ui: &AppWindow, text: &str) {
    for character in text.chars() {
        let text = SharedString::from(character);
        key_event(ui, text.clone(), true);
        key_event(ui, text, false);
    }
}

fn shortcut(ui: &AppWindow, key: char, shift: bool) {
    key_event(ui, Key::Control.into(), true);
    if shift {
        key_event(ui, Key::Shift.into(), true);
    }
    type_text(ui, &key.to_string());
    if shift {
        key_event(ui, Key::Shift.into(), false);
    }
    key_event(ui, Key::Control.into(), false);
}

fn outcomes(controller: &Controller, thread: ThreadId) -> Vec<TurnOutcome> {
    controller
        .thread(thread)
        .expect("thread")
        .completed_turns
        .iter()
        .map(|turn| turn.outcome)
        .collect()
}

fn wait_for_turns(bridge: &AppBridge, ui: &AppWindow, thread: ThreadId, count: usize) {
    pump_until(bridge, ui, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == count)
    });
}

fn git(directory: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Akerflux Test")
        .env("GIT_AUTHOR_EMAIL", "akerflux@example.invalid")
        .env("GIT_COMMITTER_NAME", "Akerflux Test")
        .env("GIT_COMMITTER_EMAIL", "akerflux@example.invalid")
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

fn git_workspace(root: &Path) -> PathBuf {
    let workspace = root.join("git-workspace");
    std::fs::create_dir_all(&workspace).expect("git workspace");
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("tracked.txt"), "one\n").expect("tracked file");
    git(&workspace, &["add", "tracked.txt"]);
    git(&workspace, &["commit", "-q", "-m", "initial"]);
    std::fs::write(workspace.join("tracked.txt"), "one\ntwo\n").expect("modified file");
    std::fs::write(workspace.join("untracked.txt"), "new\n").expect("untracked file");
    workspace
}

#[test]
fn slint_callbacks_cover_persistence_queue_edit_handoff_fork_and_diff() {
    i_slint_backend_testing::init_no_event_loop();

    new_chat_picker_filters_agents_and_remembers_default();
    session_options_are_available_before_the_first_prompt();
    composer_keyboard_shortcuts();
    composer_layout();
    right_panel_fills_the_window();
    persistence_and_rename();
    queue_edit_send_now_cancel_and_stop();
    context_handoff_through_the_edit_dialog();
    historical_fork_through_the_fork_dialog();
    selected_workspace_git_diff();
}

fn new_chat_picker_filters_agents_and_remembers_default() {
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let controller = Controller::load(Some(store.clone()), fixture());
    let configs = Rc::new(VecModel::from(vec![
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
        AgentConfig {
            id: "claude-code".into(),
            name: "Claude Code".into(),
            enabled: false,
            ..Default::default()
        },
    ]));
    let (ui, bridge) = window_with_configs(controller, configs);

    ui.invoke_new_thread();
    assert!(ui.get_new_thread_open());
    assert_eq!(bridge.controller.borrow().threads().len(), 0);
    assert_eq!(
        ui.get_agents().iter().collect::<Vec<_>>(),
        ["OpenCode", "Codex"]
    );
    assert_eq!(ui.get_new_thread_agent_index(), 0);

    ui.set_new_thread_agent_index(1);
    ui.invoke_new_thread_set_default();
    assert_eq!(ui.get_new_thread_default_index(), 1);
    assert_eq!(
        bridge.controller.borrow().ui_settings().default_agent,
        Some(AgentId::Codex)
    );
    let workspace = ui.get_new_thread_workspace().to_string();
    assert!(Path::new(&workspace).is_absolute());
    ui.set_new_thread_workspace("relative/path".into());
    ui.invoke_new_thread_submit();
    assert!(ui.get_new_thread_open());
    assert!(!ui.get_new_thread_error().is_empty());
    assert_eq!(bridge.controller.borrow().threads().len(), 0);
    ui.set_new_thread_workspace(workspace.clone().into());
    ui.invoke_new_thread_submit();
    assert!(!ui.get_new_thread_open());
    assert_eq!(bridge.controller.borrow().threads().len(), 1);
    assert_eq!(
        bridge.controller.borrow().threads()[0].agent,
        AgentId::Codex
    );
    assert_eq!(
        bridge.controller.borrow().threads()[0].workspace,
        PathBuf::from(workspace)
    );
    assert!(
        !ui.get_threads()
            .row_data(0)
            .expect("created thread row")
            .workspace_editable,
        "a bound chat must not expose an editable workspace"
    );

    assert!(bridge.save().expect("save default agent"));
    assert_eq!(
        store.load().expect("reload store").ui.default_agent,
        Some(AgentId::Codex)
    );

    ui.invoke_new_thread();
    assert!(ui.get_new_thread_open());
    assert_eq!(ui.get_new_thread_agent_index(), 1);
    ui.invoke_new_thread_close();
    assert!(!ui.get_new_thread_open());
    assert_eq!(bridge.controller.borrow().threads().len(), 1);

    ui.invoke_agent_edited(1, "enabled".into(), "0".into());
    ui.invoke_new_thread();
    assert_eq!(ui.get_agents().iter().collect::<Vec<_>>(), ["OpenCode"]);
    assert_eq!(ui.get_new_thread_agent_index(), 0);
    assert_eq!(ui.get_new_thread_default_index(), -1);
    ui.invoke_new_thread_close();

    ui.invoke_agent_edited(0, "enabled".into(), "0".into());
    ui.invoke_new_thread();
    assert!(!ui.get_new_thread_open());
    assert_eq!(ui.get_agents().row_count(), 0);
    assert_eq!(bridge.controller.borrow().threads().len(), 1);
}

fn session_options_are_available_before_the_first_prompt() {
    let dir = scratch();
    let provider: LaunchProvider = Arc::new(|_agent| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "config"]))
    });
    let mut controller = Controller::load(None, provider);
    let thread = controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);

    pump_until(&bridge, &ui, |controller| {
        !controller.session_config(thread).options.is_empty()
    });
    assert!(ui.get_config_options().row_count() > 0);
    assert!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .is_some_and(|thread| thread.messages.is_empty()),
        "opening a session must not send a prompt"
    );
}

fn composer_keyboard_shortcuts() {
    let controller = Controller::load(None, fixture());
    let (ui, _bridge) = window(controller);
    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("composer input");
    input.mock_single_click(PointerEventButton::Left);

    type_text(&ui, "draft");
    assert_eq!(input.accessible_value().as_deref(), Some("draft"));
    shortcut(&ui, 'a', false);
    key_event(&ui, Key::Backspace.into(), true);
    key_event(&ui, Key::Backspace.into(), false);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some(""),
        "Ctrl+A selects the whole draft"
    );

    shortcut(&ui, 'z', false);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("draft"),
        "Ctrl+Z undoes the deletion"
    );
    shortcut(&ui, 'z', true);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some(""),
        "Ctrl+Shift+Z redoes the deletion"
    );
    type_text(&ui, "X");

    shortcut(&ui, 'a', false);
    shortcut(&ui, 'c', false);
    key_event(&ui, Key::End.into(), true);
    key_event(&ui, Key::End.into(), false);
    shortcut(&ui, 'v', false);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("XX"),
        "Ctrl+C and Ctrl+V use the clipboard"
    );

    shortcut(&ui, 'a', false);
    shortcut(&ui, 'x', false);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some(""),
        "Ctrl+X cuts the selection"
    );
    shortcut(&ui, 'z', false);
    assert_eq!(input.accessible_value().as_deref(), Some("XX"));
    shortcut(&ui, 'y', false);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some(""),
        "Ctrl+Y is an alternative redo shortcut"
    );

    shortcut(&ui, 'z', false);
    shortcut(&ui, 'A', false);
    type_text(&ui, "Y");
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("Y"),
        "shortcuts also work with uppercase key text"
    );

    key_event(&ui, Key::Shift.into(), true);
    type_text(&ui, "\n");
    key_event(&ui, Key::Shift.into(), false);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("Y\n"),
        "Shift+Enter still inserts a newline"
    );
    type_text(&ui, "\n");
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("Y\n"),
        "Enter is still reserved for submitting the draft"
    );
}

fn composer_layout() {
    let controller = Controller::load(None, fixture());
    let (ui, _bridge) = window(controller);
    ui.set_context_usage("108908 / 450000 tokens".into());
    ui.set_config_options(ModelRc::new(VecModel::from(vec![ConfigOption {
        kind: "select".into(),
        labels: ModelRc::new(VecModel::from(vec![SharedString::from("Default")])),
        values: ModelRc::new(VecModel::from(vec![SharedString::from("default")])),
        ..Default::default()
    }])));

    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("composer input");
    let usage = ElementHandle::find_by_element_id(&ui, "ChatPane::usage-label")
        .next()
        .expect("usage label");
    let send = ElementHandle::find_by_element_id(&ui, "ChatPane::send-action")
        .next()
        .expect("send action");
    let options = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-options")
        .next()
        .expect("composer options");
    let chat = ElementHandle::find_by_element_type_name(&ui, "ChatPane")
        .next()
        .expect("chat pane");

    let input_position = input.absolute_position();
    let input_size = input.size();
    let input_right = input_position.x + input_size.width;
    let input_bottom = input_position.y + input_size.height;
    let usage_position = usage.absolute_position();
    assert!(usage_position.y + usage.size().height <= input_position.y);
    let chat_position = chat.absolute_position();
    assert!(
        usage_position.x > chat_position.x + chat.size().width / 2.0,
        "token usage sits at the top right of the chat"
    );
    let send_position = send.absolute_position();
    let send_size = send.size();
    assert!(send_position.y + send_size.height >= input_position.y);
    assert!(send_position.y <= input_position.y + input_size.height);
    assert!(
        send_position.x >= input_right,
        "text must not run under Send"
    );
    assert!(
        options.absolute_position().y >= input_bottom,
        "session options stay below the editor"
    );
    let dropdown = ElementHandle::find_by_element_type_name(&ui, "Dropdown")
        .next()
        .expect("session option dropdown");
    assert!(
        dropdown.size().width > 0.0 && dropdown.size().height > 0.0,
        "session option dropdowns stay visible"
    );
    assert!(dropdown.absolute_position().y >= input_bottom);

    input.mock_single_click(PointerEventButton::Left);
    let draft: SharedString = "ф".repeat(1200).into();
    key_event(&ui, draft.clone(), true);
    key_event(&ui, draft, false);
    let viewport = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-viewport")
        .next()
        .expect("composer viewport");
    let scrollbar = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-scrollbar")
        .next()
        .expect("composer scrollbar");
    let thumb = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-scrollbar-thumb")
        .next()
        .expect("composer scrollbar thumb");
    assert!(
        input.size().height > viewport.size().height,
        "long drafts scroll inside the editor"
    );
    assert!(scrollbar.size().height > 0.0);
    assert!(thumb.size().height < viewport.size().height);
}

fn right_panel_fills_the_window() {
    let controller = Controller::load(None, fixture());
    let (ui, _bridge) = window(controller);

    for width in [1480.0, 1800.0] {
        ui.window().set_size(LogicalSize::new(width, 900.0));
        let chat = ElementHandle::find_by_element_type_name(&ui, "ChatPane")
            .next()
            .expect("chat pane");
        let diff = ElementHandle::find_by_element_type_name(&ui, "DiffPane")
            .next()
            .expect("diff pane");
        let chat_size = chat.size();
        let diff_position = diff.absolute_position();
        let diff_size = diff.size();
        assert!(
            chat_size.width > 700.0,
            "the chat stretches with the window: {width} -> {}",
            chat_size.width
        );
        assert!(
            (diff_position.x + diff_size.width - width).abs() < 2.0,
            "the right panel ends at the window edge: {width}"
        );
    }

    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.set_right_width(5000.0);
    let chat = ElementHandle::find_by_element_type_name(&ui, "ChatPane")
        .next()
        .expect("chat pane");
    let diff = ElementHandle::find_by_element_type_name(&ui, "DiffPane")
        .next()
        .expect("diff pane");
    let diff_position = diff.absolute_position();
    assert!(
        (diff_position.x + diff.size().width - 1480.0).abs() < 2.0,
        "a widened right panel still fits the window"
    );
    assert!(
        chat.size().width >= 529.0,
        "the chat keeps its minimum width"
    );
}

fn persistence_and_rename() {
    let dir = scratch();
    let workspace = dir.path().join("persist");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    controller.rename(thread, "Before rename");

    let (ui, bridge) = window(controller);
    assert_eq!(ui.get_threads().row_count(), 1);
    assert_eq!(
        ui.get_threads().row_data(0).expect("thread row").title,
        "Before rename"
    );

    ui.invoke_edit_thread(0);
    assert!(ui.get_edit_open());
    ui.set_edit_title("Persisted title".into());
    ui.set_edit_agent_index(0);
    ui.invoke_edit_submit();
    assert!(!ui.get_edit_open(), "a local rename closes the dialog");
    assert_eq!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .expect("thread")
            .title,
        "Persisted title"
    );
    assert!(bridge.save().expect("save renamed thread"));
    drop(bridge);
    drop(ui);

    let restored = Controller::load(Some(store), fixture());
    let (ui, bridge) = window(restored);
    assert_eq!(ui.get_threads().row_count(), 1);
    assert_eq!(
        ui.get_threads().row_data(0).expect("restored row").title,
        "Persisted title"
    );
    assert_eq!(ui.get_current_thread(), 0);
    assert!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .is_some_and(|thread| thread.title == "Persisted title")
    );
}

fn queue_edit_send_now_cancel_and_stop() {
    let dir = scratch();
    let workspace = dir.path().join("queue");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    let (ui, bridge) = window(controller);

    assert!(ui.invoke_send("cancel me".into()));
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(thread) == "running"
            && controller
                .thread(thread)
                .is_some_and(|thread| !thread.messages.is_empty())
    });

    assert!(ui.invoke_send("first".into()));
    assert!(ui.invoke_send("second".into()));
    bridge.refresh(&ui);
    assert_eq!(ui.get_queue().row_count(), 2);
    assert_eq!(
        ui.get_queue().row_data(0).expect("queued row").text,
        "first"
    );

    ui.invoke_queue_edit(1, "second edited".into());
    assert_eq!(
        ui.get_queue().row_data(1).expect("edited row").text,
        "second edited"
    );
    {
        let controller = bridge.controller.borrow();
        assert_eq!(
            controller.thread(thread).expect("thread").queue[1].text,
            "second edited"
        );
    }

    ui.invoke_queue_cancel(0);
    bridge.refresh(&ui);
    assert_eq!(ui.get_queue().row_count(), 1);
    ui.invoke_queue_send_now(0);
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.queue.is_empty())
    });
    assert_eq!(
        outcomes(&bridge.controller.borrow(), thread),
        [TurnOutcome::Cancelled, TurnOutcome::Completed]
    );
    let last_user = bridge
        .controller
        .borrow()
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .rev()
        .find(|message| message.kind == MessageKind::User)
        .expect("user prompt")
        .text
        .clone();
    assert_eq!(last_user, "second edited");

    assert!(ui.invoke_send("cancel me again".into()));
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(thread) == "running"
    });
    ui.invoke_stop();
    assert_eq!(
        bridge.controller.borrow().thread_state(thread),
        "cancelling"
    );
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(thread) == "idle"
    });
    assert_eq!(
        outcomes(&bridge.controller.borrow(), thread).last(),
        Some(&TurnOutcome::Cancelled)
    );
}

fn context_handoff_through_the_edit_dialog() {
    let dir = scratch();
    let workspace = dir.path().join("handoff");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let handoffs = dir.path().join("handoffs");
    let mut controller = Controller::load(None, fixture());
    controller.set_handoff_directory(&handoffs);
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    let (ui, bridge) = window(controller);

    assert!(ui.invoke_send("first turn".into()));
    wait_for_turns(&bridge, &ui, thread, 1);

    ui.invoke_edit_thread(0);
    assert!(ui.get_edit_open());
    ui.set_edit_title("Switched thread".into());
    ui.set_edit_agent_index(1);
    ui.set_edit_carry(true);
    ui.invoke_edit_submit();
    pump_until(&bridge, &ui, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert_eq!(
        bridge.controller.borrow().cli_change_error(thread),
        None,
        "the target session must prepare successfully"
    );
    assert!(
        !ui.get_edit_open(),
        "a committed CLI change closes the dialog"
    );
    {
        let controller = bridge.controller.borrow();
        let state = controller.thread(thread).expect("thread");
        assert_eq!(state.agent, AgentId::Codex);
        assert_eq!(state.segments.len(), 2);
    }

    assert!(ui.invoke_send("second turn".into()));
    wait_for_turns(&bridge, &ui, thread, 2);
    {
        let controller = bridge.controller.borrow();
        let state = controller.thread(thread).expect("thread");
        assert!(state.handoff.is_none(), "delivery must be verified");
        assert_eq!(state.title, "Switched thread");
        let user_text = state
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User)
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            user_text.contains("first turn"),
            "the prefix stays local: {user_text:?}"
        );
        assert!(
            user_text.contains("second turn"),
            "the target turn completes: {user_text:?}"
        );
    }
    assert!(
        std::fs::read_dir(&handoffs)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the private handoff file is removed"
    );
}

fn historical_fork_through_the_fork_dialog() {
    let dir = scratch();
    let workspace = dir.path().join("fork");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let handoffs = dir.path().join("handoffs");
    let mut controller = Controller::load(None, fixture());
    controller.set_handoff_directory(&handoffs);
    let parent = controller.create_thread(AgentId::OpenCode, workspace);
    let (ui, bridge) = window(controller);

    assert!(ui.invoke_send("first turn".into()));
    wait_for_turns(&bridge, &ui, parent, 1);
    assert!(ui.invoke_send("second turn".into()));
    wait_for_turns(&bridge, &ui, parent, 2);

    ui.invoke_fork();
    assert!(ui.get_fork_open());
    assert_eq!(ui.get_fork_anchors().row_count(), 2);
    ui.set_fork_title("Historical fork".into());
    ui.set_fork_agent_index(0);
    ui.set_fork_anchor_index(0);
    ui.invoke_fork_submit();
    assert!(!ui.get_fork_open());
    bridge.refresh(&ui);

    let child = bridge
        .controller
        .borrow()
        .selection()
        .expect("fork selection");
    assert_ne!(child, parent);
    assert_eq!(ui.get_threads().row_count(), 2);
    assert_eq!(ui.get_current_thread(), 0);
    {
        let controller = bridge.controller.borrow();
        let state = controller.thread(child).expect("child");
        assert_eq!(state.branch.parent, Some(parent));
        assert!(
            state
                .messages
                .iter()
                .any(|message| message.kind == MessageKind::User && message.text == "first turn")
        );
        assert!(
            !state
                .messages
                .iter()
                .any(|message| message.kind == MessageKind::User && message.text == "second turn")
        );
    }

    let child_turns = bridge
        .controller
        .borrow()
        .thread(child)
        .expect("child")
        .completed_turns
        .len();
    assert!(ui.invoke_send("child turn".into()));
    wait_for_turns(&bridge, &ui, child, child_turns + 1);
    {
        let controller = bridge.controller.borrow();
        let child_state = controller.thread(child).expect("child");
        assert!(child_state.handoff.is_none());
        assert_eq!(
            child_state.branch.anchor,
            controller.fork_anchors(parent).first().map(|a| a.id)
        );
        assert_eq!(
            controller
                .thread(parent)
                .expect("parent")
                .completed_turns
                .len(),
            2,
            "the parent keeps its turns"
        );
        assert!(
            !controller
                .thread(parent)
                .expect("parent")
                .messages
                .iter()
                .any(|message| message.kind == MessageKind::User && message.text == "child turn")
        );
    }
    assert!(
        std::fs::read_dir(&handoffs)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the fork handoff file is removed"
    );
}

fn selected_workspace_git_diff() {
    let dir = scratch();
    let workspace = git_workspace(dir.path());
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    let (ui, bridge) = window(controller);

    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && snapshot.revision > 0)
    });
    assert!(!ui.get_branch().is_empty());
    assert!(ui.get_diff_files().row_count() >= 2);
    let paths = ui
        .get_diff_files()
        .iter()
        .map(|file| file.path.to_string())
        .collect::<Vec<_>>();
    assert!(paths.iter().any(|path| path == "tracked.txt"), "{paths:?}");
    assert!(
        paths.iter().any(|path| path == "untracked.txt"),
        "{paths:?}"
    );

    let before = ui.get_diff_files().row_count();
    std::fs::write(workspace.join("third.txt"), "third\n").expect("third file");
    ui.invoke_refresh_diff();
    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && snapshot.files.len() > before)
    });
    assert!(ui.get_diff_files().row_count() > before);
    let paths = ui
        .get_diff_files()
        .iter()
        .map(|file| file.path.to_string())
        .collect::<Vec<_>>();
    assert!(paths.iter().any(|path| path == "third.txt"), "{paths:?}");
}

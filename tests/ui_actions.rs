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
use akerflux::ui::{
    AgentConfig, AppBridge, AppWindow, ChatItem, ConfigOption, DiffFile, DiffLine, GitPanelModel,
    ItemKind, MarkdownBlock, NativePicker, Settings,
};
use i_slint_backend_testing::ElementHandle;
use i_slint_core::items::StyledTextItem;
use i_slint_core::platform::Clipboard;
use i_slint_core::window::WindowInner;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, SharedString, VecModel,
};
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
    sidebar_groups_and_sorts_threads();
    persistence_and_rename();
    queue_edit_send_now_cancel_and_stop();
    context_handoff_through_the_edit_dialog();
    historical_fork_through_the_fork_dialog();
    selected_workspace_git_diff();
    file_diff_scrollbar_tracks_the_pointer();
    empty_transcript_keeps_the_placeholder_visible();
    session_import_and_resume_show_progress();
    compaction_shows_progress();
    markdown_selection_crosses_block_boundaries();
    markdown_selection_scrolls_while_pressed();
    transcript_scrolling_and_bottom_following();
    transcript_anchor_survives_history_insertions();
    large_transcript_keeps_delegates_bounded();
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
    ui.global::<NativePicker>().on_folder(|_| "".into());
    let browse = ElementHandle::find_by_element_id(&ui, "PathPicker::choose-folder")
        .next()
        .expect("workspace browse button");
    browse.mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_new_thread_workspace(), "relative/path");
    let picked = dir.path().to_str().unwrap().to_owned();
    ui.global::<NativePicker>()
        .on_folder(move |_| picked.clone().into());
    browse.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        ui.get_new_thread_workspace().as_str(),
        dir.path().to_str().unwrap()
    );
    ui.invoke_new_thread_submit();
    assert!(!ui.get_new_thread_open());
    assert_eq!(bridge.controller.borrow().threads().len(), 1);
    assert_eq!(
        bridge.controller.borrow().threads()[0].agent,
        AgentId::Codex
    );
    assert_eq!(
        bridge.controller.borrow().threads()[0].workspace,
        dir.path()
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

fn sidebar_groups_and_sorts_threads() {
    let dir = scratch();
    let store = Store::new(dir.path().join("sidebar.json"));
    let alpha = dir.path().join("alpha");
    let beta = dir.path().join("beta");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::create_dir_all(&beta).unwrap();
    let mut controller = Controller::load(None, fixture());
    let mut ids = Vec::new();
    for (name, folder, agent) in [
        ("Zebra", &alpha, AgentId::OpenCode),
        ("apple", &alpha, AgentId::Codex),
        ("Middle", &beta, AgentId::OpenCode),
        ("Legacy", &beta, AgentId::Codex),
    ] {
        let id = controller.create_thread(agent, folder);
        assert!(controller.rename(id, name));
        ids.push(id);
    }
    let mut state = controller.persisted();
    for thread in &mut state.threads {
        thread.updated_at = match thread.title.as_str() {
            "Zebra" => Some("2026-03-02T10:02:00Z"),
            "apple" => Some("2026-03-01T10:02:00Z"),
            "Middle" => Some("2026-03-02T10:01:00Z"),
            _ => None,
        }
        .map(|date| chrono::DateTime::parse_from_rfc3339(date).unwrap().to_utc());
    }
    store.save(&state).unwrap();
    let (ui, bridge) = window(Controller::load(Some(store.clone()), fixture()));
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    let groups = || {
        ui.get_thread_groups()
            .iter()
            .map(|group| {
                let titles = group
                    .rows
                    .iter()
                    .map(|index| {
                        ui.get_threads()
                            .row_data(index as usize)
                            .unwrap()
                            .title
                            .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                (group.title.to_string(), titles)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        groups(),
        [("".into(), "Zebra, Middle, apple, Legacy".into())]
    );
    ElementHandle::find_by_element_id(&ui, "Sidebar::organize-button")
        .next()
        .expect("group and sort button")
        .mock_single_click(PointerEventButton::Left);
    let choose = |label| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| panic!("missing popup option {label}"))
            .mock_single_click(PointerEventButton::Left);
        settle_transcript(&ui, &bridge);
    };
    choose("Date");
    assert_eq!(
        groups().last().unwrap(),
        &("Unknown date".into(), "Legacy".into())
    );
    assert_eq!(groups()[0].1, "Zebra, Middle");
    choose("Harness");
    assert_eq!(groups()[0], ("Codex".into(), "apple, Legacy".into()));
    choose("Folder");
    choose("Chat Name");
    assert_eq!(groups()[0], ("alpha".into(), "Zebra, apple".into()));
    ElementHandle::find_by_element_id(&ui, "Sidebar::sort-direction")
        .next()
        .expect("sort direction")
        .query_descendants()
        .match_id("Segmented::seg-ta")
        .find_all()[0]
        .mock_single_click(PointerEventButton::Left);
    settle_transcript(&ui, &bridge);
    assert_eq!(groups()[0], ("alpha".into(), "apple, Zebra".into()));
    assert_eq!(groups()[1], ("beta".into(), "Legacy, Middle".into()));

    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(500.0, 70.0),
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(500.0, 70.0),
        button: PointerEventButton::Left,
    });
    ElementHandle::find_by_element_id(&ui, "ThreadRow::ta")
        .next()
        .expect("first sorted thread")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(bridge.controller.borrow().selection(), Some(ids[1]));
    assert_eq!(ui.get_workspace().as_str(), alpha.to_str().unwrap());
    ui.set_thread_query("midd".into());
    settle_transcript(&ui, &bridge);
    assert_eq!(groups(), [("beta".into(), "Middle".into())]);
    let header = ElementHandle::find_by_element_id(&ui, "Sidebar::group-header")
        .next()
        .expect("folder header");
    let row = ElementHandle::find_by_element_id(&ui, "ThreadRow::ta")
        .next()
        .expect("chat under the folder header");
    let header_bottom = header.absolute_position().y + header.size().height;
    assert!((row.absolute_position().y - header_bottom).abs() <= 1.0);
    assert!(
        row.absolute_position().y < 160.0,
        "a single group stays near the top"
    );
    header.mock_single_click(PointerEventButton::Left);
    assert!(ui.get_thread_groups().row_data(0).unwrap().collapsed);
    assert!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::ta")
            .next()
            .is_none()
    );
    ui.set_thread_query("".into());
    settle_transcript(&ui, &bridge);
    assert_eq!(
        ui.get_thread_groups()
            .iter()
            .map(|group| group.collapsed)
            .collect::<Vec<_>>(),
        [false, true]
    );
    bridge.save().unwrap();
    let saved = store.load().unwrap().ui;
    let settings = saved.thread_list;
    assert_eq!(settings.group_by, akerflux::store::ThreadGroupBy::Folder);
    assert_eq!(settings.sort_by, akerflux::store::ThreadSortBy::ChatName);
    assert!(settings.ascending);
    assert_eq!(
        saved.collapsed_thread_groups,
        [format!("folder:{}", beta.display())].into()
    );
    drop((ui, bridge));
    let (ui, bridge) = window(Controller::load(Some(store.clone()), fixture()));
    assert!(ui.get_thread_groups().row_data(1).unwrap().collapsed);
    ElementHandle::find_by_element_id(&ui, "Sidebar::group-header")
        .nth(1)
        .expect("restored collapsed folder")
        .mock_single_click(PointerEventButton::Left);
    assert!(!ui.get_thread_groups().row_data(1).unwrap().collapsed);
    bridge.save().unwrap();
    assert!(store.load().unwrap().ui.collapsed_thread_groups.is_empty());
}

fn composer_keyboard_shortcuts() {
    let dir = scratch();
    let mut controller = Controller::load(None, fixture());
    let id = controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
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
        Some(""),
        "Enter clears a submitted draft"
    );
    assert!(
        bridge
            .controller
            .borrow()
            .thread(id)
            .unwrap()
            .messages
            .iter()
            .any(|message| { message.kind == MessageKind::User && message.text == "Y\n" })
    );
}

fn composer_layout() {
    let dir = scratch();
    let mut controller = Controller::load(None, fixture());
    controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, _bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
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
    let composer = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-box")
        .next()
        .expect("composer box");
    let send = ElementHandle::find_by_element_id(&ui, "ChatPane::send-action")
        .next()
        .expect("send action");
    let options = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-options")
        .next()
        .expect("composer options");
    let input_position = input.absolute_position();
    let input_size = input.size();
    let input_right = input_position.x + input_size.width;
    let input_bottom = input_position.y + input_size.height;
    let usage_position = usage.absolute_position();
    let composer_position = composer.absolute_position();
    let usage_gap = composer_position.y - usage_position.y - usage.size().height;
    let usage_inset =
        composer_position.x + composer.size().width - usage_position.x - usage.size().width;
    assert!(
        (0.0..=12.0).contains(&usage_gap) && (0.0..=8.0).contains(&usage_inset),
        "token usage sits just above the composer's right edge"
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
    let thumb = ElementHandle::find_by_element_id(&ui, "VerticalScrollbar::thumb")
        .find(|thumb| {
            thumb.absolute_position().x >= scrollbar.absolute_position().x
                && thumb.absolute_position().y >= scrollbar.absolute_position().y
        })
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
    ui.set_right_tab(1);

    for (enabled, pane) in [(false, "DiffPane"), (true, "GitPane")] {
        ui.global::<Settings>().set_git_manager_enabled(enabled);
        for width in [810.0, 960.0, 1480.0, 1800.0] {
            ui.window().set_size(LogicalSize::new(width, 900.0));
            let chat = ElementHandle::find_by_element_type_name(&ui, "ChatPane")
                .next()
                .expect("chat pane");
            let diff = ElementHandle::find_by_element_type_name(&ui, pane)
                .next()
                .expect("right pane");
            let chat_size = chat.size();
            let diff_position = diff.absolute_position();
            let diff_size = diff.size();
            if width >= 1480.0 {
                assert!(
                    chat_size.width > 700.0,
                    "the chat stretches with the window: {width} -> {}",
                    chat_size.width
                );
            }
            assert!(
                (diff_position.x + diff_size.width - width).abs() < 2.0,
                "the right panel ends at the window edge: {width}"
            );
        }
    }

    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.set_right_width(5000.0);
    let chat = ElementHandle::find_by_element_type_name(&ui, "ChatPane")
        .next()
        .expect("chat pane");
    let diff = ElementHandle::find_by_element_type_name(&ui, "GitPane")
        .next()
        .expect("Git pane");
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
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    let (ui, bridge) = window(controller);
    ui.set_right_tab(1);
    let panel = ui.global::<GitPanelModel>();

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
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "DiffPane")
            .next()
            .is_some()
    );
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "GitPane")
            .next()
            .is_none()
    );
    assert!(!panel.get_available());
    assert!(
        paths
            .iter()
            .any(|path| ui.invoke_diff_reference(0, 0, 0).starts_with(path))
    );
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "DiffRow")
            .next()
            .is_some()
    );
    let first_header = ElementHandle::find_by_element_id(&ui, "FileSection::header-ta")
        .next()
        .expect("expanded file");
    first_header.mock_single_click(PointerEventButton::Left);
    assert!(ui.get_diff_files().row_data(0).unwrap().collapsed);
    first_header.mock_single_click(PointerEventButton::Left);
    assert!(!ui.get_diff_files().row_data(0).unwrap().collapsed);

    ui.window().set_size(LogicalSize::new(960.0, 720.0));
    let header = first_header.absolute_position();
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(header.x + 10.0, header.y + 10.0),
    });
    for id in [
        "AppWindow::right-tabs",
        "DiffPane::refresh-button",
        "FileSection::ask-button",
    ] {
        let control = ElementHandle::find_by_element_id(&ui, id)
            .next()
            .unwrap_or_else(|| panic!("missing narrow panel control {id}"));
        let end = control.absolute_position().x + control.size().width;
        assert!(end <= 960.5, "{id} extends past the window edge: {end}");
    }
    ElementHandle::find_by_element_id(&ui, "FileSection::ask-button")
        .next()
        .expect("Ask button")
        .mock_single_click(PointerEventButton::Left);
    let draft = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("chat draft")
        .accessible_value()
        .expect("draft text");
    assert_eq!(draft.trim(), ui.invoke_diff_reference(0, 0, 0).as_str());
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));

    let toggle_git_manager = || {
        ElementHandle::find_by_element_id(&ui, "Sidebar::settings-ta")
            .next()
            .expect("Settings button")
            .mock_single_click(PointerEventButton::Left);
        ElementHandle::find_by_element_id(&ui, "GeneralPage::git-manager-check")
            .next()
            .expect("Git Manager checkbox")
            .mock_single_click(PointerEventButton::Left);
        key_event(&ui, Key::Escape.into(), true);
        key_event(&ui, Key::Escape.into(), false);
    };
    toggle_git_manager();
    pump_until(&bridge, &ui, |controller| {
        controller.ui_settings().git_manager_enabled && panel.get_available()
    });
    bridge.save().expect("save enabled Git Manager");
    assert!(store.load().unwrap().ui.git_manager_enabled);
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "DiffPane")
            .next()
            .is_none()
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

    panel.invoke_action("refresh".into(), "".into());
    pump_until(&bridge, &ui, |_| {
        panel.get_unstaged().row_count() == 3 && !panel.get_loading()
    });
    assert_eq!(panel.get_change_count(), 3);

    let ask_agent = || {
        ElementHandle::find_by_element_id(&ui, "GitPane::ask-agent-button")
            .next()
            .or_else(|| ElementHandle::find_by_element_id(&ui, "GitPane::ask-agent-icon").next())
            .expect("Ask Agent button")
            .mock_single_click(PointerEventButton::Left);
    };
    assert_eq!(panel.get_staged_count(), 0);
    ask_agent();
    pump_until(&bridge, &ui, |_| {
        !panel.get_busy() && panel.get_message() == "Hello"
    });
    assert_eq!(panel.get_staged_count(), 0);

    let stage_all = ElementHandle::find_by_element_id(&ui, "GitGroup::stage-group-button")
        .next()
        .expect("Stage all button");
    stage_all.mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |_| {
        panel.get_staged_count() == 3 && !panel.get_busy()
    });
    assert_eq!(panel.get_unstaged().row_count(), 0);

    panel.set_message("".into());
    ask_agent();
    pump_until(&bridge, &ui, |_| {
        !panel.get_busy() && panel.get_message() == "Hello"
    });
    panel.invoke_action("unstage-all".into(), "".into());
    pump_until(&bridge, &ui, |_| {
        panel.get_staged_count() == 0 && panel.get_unstaged().row_count() == 3 && !panel.get_busy()
    });
    git(&workspace, &["config", "user.name", "Git Panel Tester"]);
    git(
        &workspace,
        &["config", "user.email", "git-panel@example.test"],
    );
    git(&workspace, &["config", "commit.gpgSign", "false"]);
    panel.set_message("Record workspace changes".into());
    ElementHandle::find_by_element_id(&ui, "GitPane::commit-button")
        .next()
        .expect("Commit button")
        .mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |_| {
        panel.get_change_count() == 0 && !panel.get_busy()
    });
    assert!(panel.get_message().is_empty());
    let commits = panel.get_commits();
    assert_eq!(
        commits.row_data(0).unwrap().title,
        "Record workspace changes"
    );
    assert!(commits.row_data(0).unwrap().head);

    ElementHandle::find_by_element_type_name(&ui, "GitViewTab")
        .nth(1)
        .expect("History tab")
        .mock_single_click(PointerEventButton::Left);
    assert!(panel.get_history_mode());
    ElementHandle::find_by_element_id(&ui, "GitPane::view-commit-button")
        .next()
        .expect("View changes button")
        .mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |_| {
        panel.get_commit_files().row_count() == 3 && !panel.get_diff().path.is_empty()
    });
    assert_eq!(panel.get_diff_label(), "Commit");
    assert!(!panel.invoke_reference(0, 0).is_empty());

    panel.invoke_action("show-changes".into(), "".into());
    let throwaway = workspace.join("throwaway.txt");
    std::fs::write(&throwaway, "temporary\n").unwrap();
    panel.invoke_action("refresh".into(), "".into());
    pump_until(&bridge, &ui, |_| panel.get_unstaged().row_count() == 1);
    let key = panel.get_unstaged().row_data(0).unwrap().key;
    panel.invoke_action("discard".into(), key.clone());
    assert_eq!(panel.get_dialog_title(), "Discard changes?");
    assert!(throwaway.exists());
    panel.invoke_action("cancel".into(), "".into());
    assert!(throwaway.exists());
    panel.invoke_action("discard".into(), key);
    panel.invoke_action("confirm".into(), "".into());
    pump_until(&bridge, &ui, |_| !panel.get_busy() && !throwaway.exists());

    toggle_git_manager();
    pump_until(&bridge, &ui, |controller| {
        !controller.ui_settings().git_manager_enabled
    });
    bridge.save().expect("save disabled Git Manager");
    assert!(!store.load().unwrap().ui.git_manager_enabled);
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "GitPane")
            .next()
            .is_none()
    );
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "DiffPane")
            .next()
            .is_some()
    );
}

fn file_diff_scrollbar_tracks_the_pointer() {
    let ui = AppWindow::new().expect("headless Slint window");
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.set_right_tab(1);
    let files = Rc::new(VecModel::from(
        [67, 1, 48, 3, 16, 29, 2, 9, 3, 1]
            .into_iter()
            .enumerate()
            .map(|(index, count)| DiffFile {
                path: format!("file-{index}.txt").into(),
                body: vec!["changed"; count].join("\n").into(),
                lines: ModelRc::new(VecModel::from(vec![
                    DiffLine {
                        kind: 1,
                        text: "changed".into(),
                        ..Default::default()
                    };
                    count
                ])),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    ));
    ui.set_diff_files(ModelRc::from(files.clone()));

    let element = |id| {
        ElementHandle::find_by_element_id(&ui, id)
            .next()
            .unwrap_or_else(|| panic!("missing {id}"))
    };
    let track = element("DiffPane::file-scrollbar");
    let thumb = track
        .query_descendants()
        .match_id("VerticalScrollbar::thumb")
        .find_all()
        .into_iter()
        .next()
        .expect("File Diff thumb");
    let viewport = element("DiffPane::file-list");
    let sections = element("DiffPane::sections");
    let top = track.absolute_position();
    let height = thumb.size().height;
    let travel = track.size().height - height;
    let grab = height / 3.0;
    let view_top = viewport.absolute_position().y;
    let scroll_range = sections.size().height - viewport.size().height;
    let pointer = |fraction| LogicalPosition::new(top.x + 5.0, top.y + travel * fraction + grab);
    assert!(
        height > 24.0 && travel > 100.0,
        "track {:?}, thumb {:?}, viewport {:?}, sections {:?}",
        track.size(),
        thumb.size(),
        viewport.size(),
        sections.size(),
    );
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: pointer(0.0),
        button: PointerEventButton::Left,
    });
    for fraction in [0.85, 0.3, 0.65, 1.0] {
        let position = pointer(fraction);
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
        assert!((thumb.absolute_position().y + grab - position.y).abs() <= 1.0);
        assert!((thumb.size().height - height).abs() <= 1.0);
        assert!(
            (sections.absolute_position().y - (view_top - scroll_range * fraction)).abs() <= 1.0
        );
    }
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: pointer(1.0),
        button: PointerEventButton::Left,
    });
    let viewport_bottom = viewport.absolute_position().y + viewport.size().height;
    let sections_bottom = || sections.absolute_position().y + sections.size().height;
    assert!(
        (thumb.size().height - height).abs() <= 1.0,
        "thumb stays the same size at the bottom"
    );
    assert!(
        (sections_bottom() - viewport_bottom).abs() <= 1.0,
        "drag reaches the last file"
    );
    let last_line_bottom = ElementHandle::find_by_element_type_name(&ui, "DiffRow")
        .map(|row| row.absolute_position().y + row.size().height)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (0.0..=8.0).contains(&(viewport_bottom - last_line_bottom)),
        "last diff line at {last_line_bottom}, viewport bottom at {viewport_bottom}",
    );

    viewport.scroll(0.0, 1_000_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    assert!((sections.absolute_position().y - viewport.absolute_position().y).abs() <= 1.0);
    assert!((thumb.size().height - height).abs() <= 1.0);
    viewport.scroll(0.0, -1_000_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    assert!(
        (sections_bottom() - viewport_bottom).abs() <= 1.0,
        "wheel reaches the same bottom"
    );

    let mut first = files.row_data(0).expect("first file");
    first.collapsed = true;
    files.set_row_data(0, first);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    assert!(
        thumb.size().height > height,
        "collapsing a file changes the scroll range"
    );
    assert!((sections_bottom() - viewport_bottom).abs() <= 1.0);
}

fn transcript_viewport(ui: &AppWindow) -> ElementHandle {
    ElementHandle::find_by_element_id(ui, "ChatPane::transcript")
        .next()
        .expect("transcript viewport")
}

fn transcript_rows(ui: &AppWindow) -> Vec<ElementHandle> {
    ElementHandle::find_by_element_id(ui, "TranscriptRow::transcript-row").collect()
}

fn visible_transcript_anchor(ui: &AppWindow, viewport: &ElementHandle) -> f32 {
    let view = viewport.absolute_position();
    let view_bottom = view.y + viewport.size().height;
    transcript_rows(ui)
        .into_iter()
        .filter(|row| {
            let position = row.absolute_position();
            position.y + row.size().height > view.y && position.y < view_bottom
        })
        .map(|row| row.absolute_position().y)
        .fold(f32::INFINITY, f32::min)
}

fn transcript_bottom(ui: &AppWindow) -> f32 {
    transcript_rows(ui)
        .into_iter()
        .map(|row| {
            let position = row.absolute_position();
            position.y + row.size().height
        })
        .fold(f32::NEG_INFINITY, f32::max)
}

fn settle_transcript(ui: &AppWindow, bridge: &AppBridge) {
    bridge.pump(ui);
    for _ in 0..4 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
        bridge.pump(ui);
    }
}

fn empty_transcript_keeps_the_placeholder_visible() {
    let controller = Controller::load(None, fixture());
    let (ui, _bridge) = window(controller);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    let empty = ElementHandle::find_by_element_id(&ui, "ChatPane::empty-state")
        .next()
        .expect("empty transcript placeholder");
    assert!(
        empty.size().height > 100.0,
        "the empty state fills the message area"
    );
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::transcript")
            .next()
            .is_none(),
        "the list view is hidden while empty"
    );
    for id in [
        "ChatPane::composer",
        "ChatPane::input",
        "ChatPane::send-action",
    ] {
        assert!(
            ElementHandle::find_by_element_id(&ui, id).next().is_none(),
            "{id} is hidden without a chat"
        );
    }
}

fn session_import_and_resume_show_progress() {
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let workspace = dir.path().to_path_buf();
    let launch: LaunchProvider = Arc::new(move |_| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture"))
            .args(["--mode", "list-load-resume", "--list-cwd"])
            .arg(&workspace))
    });
    let controller = Controller::load(Some(store.clone()), launch.clone());
    let (ui, bridge) = window(controller);
    ui.invoke_import_from(0);
    pump_until(&bridge, &ui, |controller| {
        controller.import_state().status() == "ready"
    });
    assert_eq!(ui.get_import_scope(), 2);
    assert_eq!(ui.get_import_sessions().row_count(), 2);
    let scope = || {
        ElementHandle::find_by_element_id(&ui, "ImportDialog::folder-scope")
            .next()
            .expect("import scope")
            .query_descendants()
            .match_id("Segmented::seg-ta")
            .find_all()
    };
    scope()[0].mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |controller| {
        controller.import_state().status() == "empty"
    });
    assert_eq!(ui.get_import_sessions().row_count(), 0);
    scope()[1].mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_import_status(), "choose-folder");
    let picked = dir.path().to_str().unwrap().to_owned();
    ui.global::<NativePicker>()
        .on_folder(move |_| picked.clone().into());
    ElementHandle::find_by_element_id(&ui, "PathPicker::choose-folder")
        .next()
        .expect("import folder browse")
        .mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |controller| {
        controller.import_state().status() == "ready"
    });
    assert_eq!(ui.get_import_sessions().row_count(), 2);
    ui.invoke_import_select(0);
    assert!(!ui.get_import_open());
    assert_eq!(ui.get_chat_activity(), "Importing session…");
    let progress = ElementHandle::find_by_element_id(&ui, "ChatPane::chat-progress")
        .next()
        .expect("chat progress");
    let messages = ElementHandle::find_by_element_id(&ui, "ChatPane::messages")
        .next()
        .expect("messages");
    let dx = progress.absolute_position().x - messages.absolute_position().x;
    let dy = progress.absolute_position().y - messages.absolute_position().y;
    assert!((dx - (messages.size().width - progress.size().width) / 2.0).abs() < 1.0);
    assert!((dy - (messages.size().height - progress.size().height) / 2.0).abs() < 1.0);
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::empty-state")
            .next()
            .is_none()
    );
    pump_until(&bridge, &ui, |_| ui.get_chat_activity().is_empty());
    assert!(
        ui.get_items()
            .iter()
            .any(|item| item.text.contains("history answer"))
    );
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::input")
            .next()
            .is_some()
    );
    bridge.save().expect("save imported history");
    bridge.controller.borrow_mut().shutdown();
    drop((ui, bridge));

    let (ui, bridge) = window(Controller::load(Some(store.clone()), launch));
    assert_eq!(ui.get_chat_activity(), "Resuming session…");
    assert!(
        ui.get_items()
            .iter()
            .any(|item| item.text.contains("history answer"))
    );
    pump_until(&bridge, &ui, |_| ui.get_chat_activity().is_empty());
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::chat-progress")
            .next()
            .is_none()
    );
    bridge.controller.borrow_mut().shutdown();
    drop((ui, bridge));

    let failing_launch: LaunchProvider =
        Arc::new(|_| Err(akerflux::agents::LaunchError::MissingCommand));
    let (ui, bridge) = window(Controller::load(Some(store), failing_launch));
    assert_eq!(ui.get_chat_activity(), "Resuming session…");
    pump_until(&bridge, &ui, |_| ui.get_chat_activity().is_empty());
    assert!(
        ui.get_items()
            .iter()
            .any(|item| item.kind == ItemKind::Error)
    );
}

fn compaction_shows_progress() {
    let dir = scratch();
    let launch: LaunchProvider =
        Arc::new(
            |_| Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "compact"])),
        );
    let mut controller = Controller::load(None, launch);
    let id = controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    assert_eq!(ui.get_chat_activity(), "Connecting to agent…");
    pump_until(&bridge, &ui, |controller| controller.can_compact(id));
    ui.invoke_compact();
    assert_eq!(ui.get_chat_activity(), "Compacting context…");
    pump_until(&bridge, &ui, |_| ui.get_chat_activity().is_empty());
}

fn transcript_scrolling_and_bottom_following() {
    let dir = scratch();
    let workspace = dir.path().join("transcript-scroll");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    let (ui, bridge) = window(controller);

    let long_prompt = "transcript ".repeat(600);
    assert!(ui.invoke_send(long_prompt.into()));
    wait_for_turns(&bridge, &ui, thread, 1);
    settle_transcript(&ui, &bridge);

    let viewport = transcript_viewport(&ui);
    let view = viewport.absolute_position();
    let view_bottom = view.y + viewport.size().height;
    assert!(
        !transcript_rows(&ui).is_empty(),
        "visible transcript rows are instantiated"
    );
    assert!(
        (transcript_bottom(&ui) - (view_bottom - 34.0)).abs() <= 4.0,
        "a new thread opens its tail"
    );

    viewport.scroll(0.0, 900.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    settle_transcript(&ui, &bridge);
    let anchored = visible_transcript_anchor(&ui, &viewport);
    assert!(
        anchored.is_finite() && transcript_bottom(&ui) > view_bottom,
        "the transcript scrolled away from the bottom"
    );

    assert!(ui.invoke_send("anchor".into()));
    wait_for_turns(&bridge, &ui, thread, 2);
    settle_transcript(&ui, &bridge);

    let moved = visible_transcript_anchor(&ui, &viewport);
    assert!(
        (moved - anchored).abs() <= 1.0,
        "streaming must not move the viewport while following is disabled: {anchored} -> {moved}"
    );

    viewport.scroll(0.0, -20000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    settle_transcript(&ui, &bridge);
    let view_bottom = view.y + viewport.size().height;
    assert!(
        (transcript_bottom(&ui) - (view_bottom - 34.0)).abs() <= 4.0,
        "returning to the bottom re-enables following"
    );

    assert!(ui.invoke_send("follow".into()));
    wait_for_turns(&bridge, &ui, thread, 3);
    settle_transcript(&ui, &bridge);
    let view = viewport.absolute_position();
    let view_bottom = view.y + viewport.size().height;
    assert!(
        (transcript_bottom(&ui) - (view_bottom - 34.0)).abs() <= 4.0,
        "streaming follows the tail while the user is at the bottom"
    );
}

fn markdown_selection_crosses_block_boundaries() {
    let dir = scratch();
    let store = Store::new(dir.path().join("appearance.json"));
    let provider: LaunchProvider = Arc::new(|_agent| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "resume"]))
    });
    let mut controller = Controller::load(Some(store.clone()), provider);
    let thread = controller.create_thread(AgentId::OpenCode, dir.path().to_path_buf());
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 1150.0));
    // The fixture only echoes the first 80 characters of a prompt.
    let response = concat!(
        "**Вход**.\n\n",
        "## Тема\n\n",
        "> Цитата.\n\n",
        "```\n",
        "code\n",
        "```\n\n",
        "A|B|C\n-|-|-\nX|Wide column|Y\n\n",
        "Выход."
    );
    assert!(ui.invoke_send(response.into()));
    wait_for_turns(&bridge, &ui, thread, 1);
    settle_transcript(&ui, &bridge);

    for width in [960.0, 1360.0] {
        ui.window().set_size(LogicalSize::new(width, 1150.0));
        settle_transcript(&ui, &bridge);
        let cells =
            ElementHandle::find_by_element_id(&ui, "MarkdownBody::table-cell").collect::<Vec<_>>();
        assert_eq!(cells.len(), 6);
        for (head, body) in cells[..3].iter().zip(&cells[3..]) {
            assert!(
                head.size().width >= 24.0,
                "table column width {:?}",
                head.size()
            );
            assert!((head.absolute_position().x - body.absolute_position().x).abs() <= 1.0);
            assert!((head.size().width - body.size().width).abs() <= 1.0);
        }
        assert!(cells[1].size().width > cells[0].size().width);
    }

    let blocks =
        || ElementHandle::find_by_element_type_name(&ui, "MarkdownText").collect::<Vec<_>>();
    let gaps = || {
        let blocks = blocks();
        let quote = ElementHandle::find_by_element_id(&ui, "MarkdownBody::quote")
            .next()
            .expect("Markdown quote");
        let user = ElementHandle::find_by_element_type_name(&ui, "UserMessage")
            .next()
            .expect("user message");
        let between = |above: &ElementHandle, below: &ElementHandle| {
            below.absolute_position().y - above.absolute_position().y - above.size().height
        };
        [
            between(&blocks[0], &blocks[1]),
            between(&blocks[1], &quote),
            between(&user, &blocks[0]),
        ]
    };
    let previous_gaps = gaps();
    let spacing = ui.global::<Settings>().get_text_spacing_percent();
    assert!(previous_gaps[0] > previous_gaps[1] + 4.0);
    ElementHandle::find_by_element_id(&ui, "Sidebar::settings-ta")
        .next()
        .expect("Settings button")
        .mock_single_click(PointerEventButton::Left);
    ElementHandle::find_by_element_id(&ui, "SettingsDialog::nav-ta")
        .nth(1)
        .expect("Appearance navigation")
        .mock_single_click(PointerEventButton::Left);
    ElementHandle::find_by_element_id(&ui, "AppearancePage::text-spacing")
        .next()
        .expect("text spacing setting")
        .query_descendants()
        .match_inherits("IconButton")
        .find_all()[1]
        .mock_single_click(PointerEventButton::Left);
    key_event(&ui, Key::Escape.into(), true);
    key_event(&ui, Key::Escape.into(), false);
    settle_transcript(&ui, &bridge);
    for (before, after) in previous_gaps.into_iter().zip(gaps()) {
        let expected = before * (spacing + 5) as f32 / spacing as f32;
        assert!(
            after > before && (after - expected).abs() <= 1.0,
            "spacing scales from {before} to {expected}, got {after}"
        );
    }
    bridge.save().expect("save appearance settings");
    assert_eq!(store.load().unwrap().ui.text_spacing_percent, spacing + 5);

    let label = ElementHandle::find_by_element_id(&ui, "ChatPane::workspace-label")
        .next()
        .expect("bound workspace is displayed as a label");
    assert!(label.size().width > 0.0 && label.size().height > 0.0);
    label.mock_single_click(PointerEventButton::Left);
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::workspace-input")
            .next()
            .is_none(),
        "the bound workspace has no interactive text field"
    );

    let blocks = blocks();
    let first = blocks.first().expect("first Markdown block");
    let last = blocks.last().expect("last Markdown block");
    let top = first.absolute_position();
    let bottom = last.absolute_position();
    let size = last.size();
    let start = LogicalPosition::new(top.x + 1.0, top.y + 3.0);
    let end = LogicalPosition::new(bottom.x + size.width - 2.0, bottom.y + size.height - 2.0);
    assert!(
        bottom.y > top.y + 100.0,
        "the rendered reply has separate blocks"
    );

    let clipboard = WindowInner::from_pub(ui.window()).context().platform();
    let expected = concat!(
        "resume-reply:Вход.\nТема\nЦитата.\ncode\n",
        "A\tB\tC\nX\tWide column\tY\nВыход."
    );
    for (from, to) in [(end, start), (start, end)] {
        clipboard.set_clipboard_text("", Clipboard::DefaultClipboard);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: from,
            button: PointerEventButton::Left,
        });
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position: to });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: to,
            button: PointerEventButton::Left,
        });
        let focused = WindowInner::from_pub(ui.window())
            .focus_item
            .borrow()
            .upgrade()
            .expect("focused agent reply");
        let mut highlighted = 0;
        focused.visit_descendants::<()>(|item| {
            if let Some(text) = item.downcast::<StyledTextItem>()
                && text.as_pin_ref().has_selection()
            {
                highlighted += 1;
            }
            std::ops::ControlFlow::Continue(())
        });
        shortcut(&ui, 'c', false);
        assert_eq!(
            clipboard
                .clipboard_text(Clipboard::DefaultClipboard)
                .as_deref(),
            Some(expected)
        );
        assert_eq!(
            highlighted,
            blocks.len(),
            "each selected block is highlighted"
        );
    }

    let heading = blocks[1].absolute_position();
    let heading_start = LogicalPosition::new(heading.x + 1.0, heading.y + 3.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: heading_start,
        button: PointerEventButton::Left,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: end });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: end,
        button: PointerEventButton::Left,
    });
    shortcut(&ui, 'c', false);
    assert_eq!(
        clipboard
            .clipboard_text(Clipboard::DefaultClipboard)
            .as_deref(),
        expected.split_once('\n').map(|(_, suffix)| suffix)
    );

    clipboard.set_clipboard_text("", Clipboard::DefaultClipboard);
    shortcut(&ui, 'a', false);
    shortcut(&ui, 'c', false);
    assert_eq!(
        clipboard
            .clipboard_text(Clipboard::DefaultClipboard)
            .as_deref(),
        Some(expected)
    );

    assert!(ui.invoke_send("Test".into()));
    wait_for_turns(&bridge, &ui, thread, 2);
    for (width, right_visible) in [(960.0, true), (1480.0, false)] {
        ui.window().set_size(LogicalSize::new(width, 1150.0));
        ui.set_right_visible(right_visible);
        settle_transcript(&ui, &bridge);
        let column = ElementHandle::find_by_element_id(&ui, "TranscriptRow::message-column")
            .last()
            .expect("agent message column");
        let user = ElementHandle::find_by_element_type_name(&ui, "UserMessage")
            .last()
            .expect("short user message");
        let agent = ElementHandle::find_by_element_type_name(&ui, "MarkdownText")
            .last()
            .expect("short agent reply");
        let left = column.absolute_position().x;
        let right = left + column.size().width;
        assert!(column.size().width > 400.0);
        assert!((agent.absolute_position().x - left - 2.0).abs() <= 1.0);
        assert!((user.absolute_position().x + user.size().width - right).abs() <= 1.0);
        assert!(user.size().width < column.size().width / 2.0);
    }

    assert!(ui.invoke_send("Intro\n\n- One\n- Two\n\nAfter".into()));
    wait_for_turns(&bridge, &ui, thread, 3);
    settle_transcript(&ui, &bridge);
    let blocks = ElementHandle::find_by_element_type_name(&ui, "MarkdownText").collect::<Vec<_>>();
    let [intro, first, second, after] = &blocks[blocks.len() - 4..] else {
        unreachable!();
    };
    let gap = |above: &ElementHandle, below: &ElementHandle| {
        below.absolute_position().y - above.absolute_position().y - above.size().height
    };
    assert!(first.absolute_position().x > intro.absolute_position().x);
    assert!(gap(first, second) >= 2.0);
    assert!(gap(intro, first) > gap(first, second));
    assert!(gap(second, after) > gap(intro, first));
}

fn markdown_selection_scrolls_while_pressed() {
    let (ui, _bridge) = window(Controller::load(None, fixture()));
    ui.window().set_size(LogicalSize::new(1360.0, 720.0));
    let body = (1..=90)
        .map(|line| format!("Line {line:02} of the reply"))
        .collect::<Vec<_>>()
        .join("\n");
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        id: "long-reply".into(),
        kind: ItemKind::Agent,
        blocks: ModelRc::new(VecModel::from(vec![MarkdownBlock {
            kind: "paragraph".into(),
            rich_text: slint::StyledText::from_plain_text(&body),
            ..Default::default()
        }])),
        ..Default::default()
    }])));
    let viewport = transcript_viewport(&ui);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    viewport.scroll(0.0, 100000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    let text = ElementHandle::find_by_element_type_name(&ui, "MarkdownText")
        .next()
        .expect("long reply");
    let top = text.absolute_position();
    let start = LogicalPosition::new(top.x + 1.0, top.y + 6.0);
    let end = LogicalPosition::new(top.x + 80.0, top.y + 28.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: start,
        button: PointerEventButton::Left,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: end });
    for _ in 0..2 {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: end,
            delta_x: 0.0,
            delta_y: -90.0,
        });
    }
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    assert!(text.absolute_position().y < top.y - 100.0);
    shortcut(&ui, 'c', false);
    let clipboard = WindowInner::from_pub(ui.window()).context().platform();
    let selected = clipboard
        .clipboard_text(Clipboard::DefaultClipboard)
        .unwrap();
    assert!(selected.starts_with("Line 01 of the reply"), "{selected:?}");
    assert!(selected.contains("Line 06 of the reply"), "{selected:?}");
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: end,
        button: PointerEventButton::Left,
    });
}

fn transcript_anchor_survives_history_insertions() {
    let (ui, bridge) = window(Controller::load(None, fixture()));
    let row = |index: i32| ChatItem {
        id: index.to_string().into(),
        kind: ItemKind::Notice,
        text: format!(
            "Row {index} {}",
            "wrapped text ".repeat(index.unsigned_abs() as usize % 37)
        )
        .into(),
        ..Default::default()
    };
    let items = Rc::new(VecModel::from((0..180).map(row).collect::<Vec<_>>()));
    ui.set_items(ModelRc::from(items.clone()));
    settle_transcript(&ui, &bridge);
    let viewport = transcript_viewport(&ui);
    viewport.scroll(0.0, 1_000_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    viewport.scroll(0.0, -3500.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    settle_transcript(&ui, &bridge);

    let y = visible_transcript_anchor(&ui, &viewport);
    let anchor = transcript_rows(&ui)
        .into_iter()
        .find(|row| row.absolute_position().y == y)
        .expect("visible anchor");
    for (index, item) in [(0, row(-1)), (12, row(-2))] {
        items.insert(index, item);
        settle_transcript(&ui, &bridge);
        assert!(
            (anchor.absolute_position().y - y).abs() <= 1.0,
            "an insertion above the viewport keeps the same row at the same offset"
        );
    }
    ui.window().set_size(LogicalSize::new(1350.0, 900.0));
    settle_transcript(&ui, &bridge);
    assert!((anchor.absolute_position().y - y).abs() <= 1.0);
}

fn large_transcript_keeps_delegates_bounded() {
    let dir = scratch();
    let workspace = dir.path().join("transcript-large");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let provider: LaunchProvider = Arc::new(|_agent| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "bulk"]))
    });
    let mut controller = Controller::load(None, provider);
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    let (ui, bridge) = window(controller);

    assert!(ui.invoke_send("large transcript".into()));
    wait_for_turns(&bridge, &ui, thread, 1);
    settle_transcript(&ui, &bridge);
    assert_eq!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .expect("thread")
            .messages
            .len(),
        401,
        "the canonical transcript stays complete"
    );
    let viewport = transcript_viewport(&ui);
    let instantiated = transcript_rows(&ui).len();
    assert!(
        instantiated > 0 && instantiated < 120,
        "only visible and overscan delegates are instantiated: {instantiated}"
    );

    let track = ElementHandle::find_by_element_id(&ui, "ChatPane::transcript-scrollbar")
        .next()
        .expect("transcript scrollbar");
    let thumb = ElementHandle::find_by_element_id(&ui, "VerticalScrollbar::thumb")
        .next()
        .expect("transcript scrollbar thumb");
    let start = thumb.absolute_position();
    let position = |y| LogicalPosition::new(start.x + 3.0, y);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: position(start.y + 8.0),
        button: PointerEventButton::Left,
    });
    for fraction in [0.85, 0.55, 0.25, 0.7] {
        let y = track.absolute_position().y + track.size().height * fraction;
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: position(y),
        });
        settle_transcript(&ui, &bridge);
        assert!(
            (thumb.absolute_position().y + 8.0 - y).abs() <= 1.0,
            "the grabbed point follows the pointer at {fraction}"
        );
        assert!(transcript_rows(&ui).len() < 120);
    }
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: position(track.absolute_position().y),
        button: PointerEventButton::Left,
    });

    viewport.scroll(0.0, 1_000_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    settle_transcript(&ui, &bridge);
    let top = transcript_rows(&ui).len();
    assert!(top > 0 && top < 120, "top delegates stay bounded: {top}");

    viewport.scroll(0.0, -3000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    settle_transcript(&ui, &bridge);
    let middle = transcript_rows(&ui).len();
    assert!(
        middle > 0 && middle < 120,
        "middle delegates stay bounded: {middle}"
    );

    viewport.scroll(0.0, -1_000_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    settle_transcript(&ui, &bridge);
    let bottom = transcript_rows(&ui).len();
    assert!(
        bottom > 0 && bottom < 120,
        "bottom delegates stay bounded: {bottom}"
    );
    let view = viewport.absolute_position();
    assert!(
        (transcript_bottom(&ui) - (view.y + viewport.size().height - 34.0)).abs() <= 4.0,
        "the bottom stays reachable after scrolling through a large transcript"
    );
}

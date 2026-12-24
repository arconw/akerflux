//! Slint callback and model coverage for the main window actions.
//!
//! The normal window is launched separately for display checks. This test uses
//! Slint's headless testing backend and the deterministic ACP fixture to drive
//! the actual `AppBridge` callbacks and models without a compositor.

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::domain::{MessageKind, ThreadId, TurnOutcome};
use akerflux::store::{AgentSetting, PersistedState, Store, UiSettings};
use akerflux::ui::{
    AgentConfig, AppBridge, AppWindow, ChatItem, ConfigOption, DiffFile, DiffLine, GitPanelModel,
    ItemKind, MarkdownBlock, NativePicker, Settings, Thread,
};
use akerflux::voice::{VoiceProvider, VoiceProviderKind, VoiceSettings};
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

#[track_caller]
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
    if std::env::var_os("AKERFLUX_TEST_SCREENSHOT_CLIPBOARD").is_some() {
        clipboard_file_and_screenshot_attachments();
        return;
    }

    working_badge_overlays_transcript();
    tool_details_are_hidden_until_expanded();
    subagent_chat_is_nested_with_composer();
    subagent_send_confirmation_keeps_draft_on_cancel_and_sends_on_confirm();
    subagent_stop_controls_follow_the_running_child();
    stop_all_menu_stays_visible_when_children_are_idle();
    parent_stop_menu_is_disabled_while_cancelling();
    file_drop_uses_the_draft_insertion_point();
    new_chat_picker_filters_agents_and_remembers_default();
    named_connectors_in_the_chat_picker();
    session_options_are_available_before_the_first_prompt();
    composer_keyboard_shortcuts();
    composer_long_text_attachment();
    composer_layout();
    voice_input_layout_and_shortcut();
    right_panel_fills_the_window();
    sidebar_groups_and_sorts_threads();
    persistence_and_rename();
    queue_edit_send_now_cancel_and_stop();
    queue_steer_button_respects_opt_in_and_capability();
    context_handoff_through_the_edit_dialog();
    historical_fork_through_the_fork_dialog();
    empty_transcript_keeps_the_placeholder_visible();
    session_import_and_resume_show_progress();
    compaction_shows_progress();
    markdown_selection_crosses_block_boundaries();
    markdown_selection_scrolls_while_pressed();
    transcript_wheel_steps_accumulate_distance();
    transcript_scrolling_and_bottom_following();
    streaming_transcript_reserves_tail_height();
    transcript_anchor_survives_history_insertions();
    large_transcript_keeps_delegates_bounded();
}

#[test]
fn git_and_file_diff_panels() {
    i_slint_backend_testing::init_no_event_loop();
    selected_workspace_git_diff();
    file_link_reveals_a_line_in_unchanged_source();
    unavailable_media_links_report_the_reason();
    file_diff_browser_lists_and_reveals_nested_files();
    file_diff_previews_images_and_highlights_source();
    issue_12_git_rows_selection_discard_and_scroll();
    issue_12_file_diff_history_provenance();
    issue_12_not_a_repository_state();
    file_diff_scrollbar_tracks_the_pointer();
}

fn file_diff_previews_images_and_highlights_source() {
    let dir = scratch();
    let workspace = dir.path();
    let picture = workspace.join("icon.png");
    let source = workspace.join("sample.rs");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&picture).unwrap();
    std::fs::write(&source, "const NAME: &str = \"before\";\n").unwrap();
    git(workspace, &["init", "-q"]);
    git(workspace, &["add", "."]);
    git(workspace, &["commit", "-qm", "Initial"]);
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 255, 0, 255])).save(&picture).unwrap();
    std::fs::write(&source, "const NAME: &str = \"after\";\n").unwrap();
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    controller.refresh_diff(thread);
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    ui.show().unwrap();
    ui.set_right_visible(true);
    ui.set_right_tab(2);
    let panel = ui.global::<GitPanelModel>();
    pump_until(&bridge, &ui, |_| panel.get_diff_browser_rows().iter().any(|row| row.path == "icon.png"));
    let image_header = ElementHandle::find_by_accessible_label(&ui, "Toggle icon.png")
        .next().expect("changed image header");
    let _ = image_header.absolute_position();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    pump_until(&bridge, &ui, |_| panel.get_diff_browser_rows().iter().any(|row| {
        row.path == "icon.png" && row.file.has_image_before && row.file.has_image_after
    }));
    let added = || {
        let file = ui.get_diff_files().iter().find(|file| file.path == "sample.rs").unwrap();
        file.lines.iter().find(|line| line.kind == 1).unwrap()
    };
    // The colors arrive from a background thread after the lines.
    pump_until(&bridge, &ui, |_| added().tokens.row_count() > 0);
    let line = added();
    assert!(line.tokens.iter().any(|token| token.kind == 2));
    assert_eq!(line.tokens.iter().map(|token| token.text.to_string()).collect::<String>(), line.text.as_str());
}

fn file_diff_browser_lists_and_reveals_nested_files() {
    use akerflux::ui::MarkdownSelection;

    let dir = scratch();
    let workspace = dir.path();
    std::fs::create_dir_all(workspace.join("src/nested")).unwrap();
    std::fs::create_dir_all(workspace.join("src/zulu")).unwrap();
    std::fs::create_dir_all(workspace.join("docs")).unwrap();
    std::fs::write(workspace.join("src/nested/main.txt"), "before\n").unwrap();
    std::fs::write(workspace.join("src/zulu/topic.txt"), "topic\n").unwrap();
    std::fs::write(workspace.join("src/alpha.txt"), "alpha\n").unwrap();
    std::fs::write(workspace.join("src/Beta.txt"), "beta\n").unwrap();
    std::fs::write(workspace.join("docs/guide.txt"), "first\nsecond\n").unwrap();
    std::fs::write(workspace.join(".gitignore"), "private.tmp\n").unwrap();
    git(workspace, &["init", "-q"]);
    git(workspace, &["add", "."]);
    git(workspace, &["commit", "-qm", "Initial"]);
    std::fs::write(workspace.join("src/nested/main.txt"), "committed change\n").unwrap();
    git(workspace, &["commit", "-qam", "Update the source"]);
    std::fs::write(workspace.join("src/nested/main.txt"), "after\n").unwrap();
    std::fs::write(workspace.join("private.tmp"), "ignored\n").unwrap();

    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    controller.refresh_diff(thread);
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    ui.show().unwrap();
    ui.set_right_tab(2);
    let panel = ui.global::<GitPanelModel>();
    pump_until(&bridge, &ui, |_| ui.get_diff_files().row_count() == 1
        && panel.get_unstaged().iter().any(|row| row.path == "src/nested/main.txt"));
    let press = |label| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next().unwrap_or_else(|| panic!("Missing control {label}"))
            .mock_single_click(PointerEventButton::Left);
    };
    let toggle_all = || {
        ElementHandle::find_by_element_id(&ui, "DiffPane::all-files-control")
            .next().expect("All files control").mock_single_click(PointerEventButton::Left);
    };
    toggle_all();
    pump_until(&bridge, &ui, |_| panel.get_diff_browser_count() == 5);
    assert!(!panel.get_diff_browser_rows().iter().any(|row| row.path == ".gitignore"));
    press("Show hidden files");
    pump_until(&bridge, &ui, |_| panel.get_diff_browser_count() == 6);
    assert!(panel.get_diff_browser_rows().iter().all(|row| row.path != "private.tmp"));

    press("Tree");
    press("Collapse all");
    let paths_at = |level| {
        panel.get_diff_browser_rows().iter()
            .filter(|row| row.level == level)
            .map(|row| row.path.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(paths_at(0), ["docs", "src", ".gitignore"]);
    let lookup = |path| panel.get_diff_browser_rows().iter().find(|row| row.path == path);
    assert!(lookup("src").is_some_and(|row| row.changed && !row.expanded));
    assert!(lookup("docs").is_some_and(|row| !row.changed && !row.expanded));
    press("Expand all");
    assert_eq!(paths_at(1), ["docs/guide.txt", "src/nested", "src/zulu", "src/alpha.txt", "src/Beta.txt"]);
    assert!(lookup("src/nested/main.txt").is_some_and(|row| row.changed && row.expanded));
    let guide = ElementHandle::find_by_accessible_label(&ui, "Toggle docs/guide.txt").next()
        .expect("expanded file header");
    let _ = guide.absolute_position();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    pump_until(&bridge, &ui, |_| lookup("docs/guide.txt")
        .is_some_and(|row| row.source && row.file.body.contains("second")));

    press("Collapse all");
    let key = panel.get_unstaged().iter()
        .find(|row| row.path == "src/nested/main.txt").unwrap().key;
    ui.set_right_tab(1);
    panel.invoke_action("file".into(), key);
    assert_eq!(ui.get_right_tab(), 2);
    assert!(lookup("src/nested").is_some_and(|row| row.expanded));
    assert!(lookup("src/nested/main.txt").is_some_and(|row| row.expanded));
    assert!(lookup("docs").is_some_and(|row| !row.expanded));

    let link = format!("{}/docs/guide.txt:2", workspace.display());
    assert!(ui.global::<MarkdownSelection>().invoke_open_file_link(link.into()));
    pump_until(&bridge, &ui, |_| panel.get_diff_link_location() == "docs/guide.txt:2");
    assert!(lookup("docs").is_some_and(|row| row.expanded));
    assert!(lookup("docs/guide.txt").is_some_and(|row| row.source && row.expanded));
    assert_eq!(panel.get_diff_reveal_row(), 1);
    toggle_all();
    assert!(!panel.get_diff_all_files());
    assert!(lookup("docs/guide.txt").is_some_and(|row| row.expanded));
    assert_eq!(panel.get_diff_browser_count(), 2);

    toggle_all();
    let commit = panel.get_commits().iter()
        .find(|row| row.title == "Update the source").unwrap().id;
    panel.invoke_action("commit-diff".into(), commit);
    pump_until(&bridge, &ui, |_| panel.get_diff_history() && panel.get_diff_browser_count() == 6);
    press("Expand all");
    pump_until(&bridge, &ui, |_| lookup("docs/guide.txt")
        .is_some_and(|row| row.source && row.file.body.contains("second")));
    assert!(lookup("src/nested/main.txt")
        .is_some_and(|row| row.changed && row.file.body.contains("committed change")));
}

#[test]
fn chat_selection_shows_only_the_selected_transcript_while_loading() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = scratch();
    let store = Store::new(dir.path().join("chat-switch.json"));
    let provider: LaunchProvider = Arc::new(|_| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "load-slow"]))
    });
    let mut controller = Controller::load(None, provider.clone());
    let loaded = controller.create_thread(AgentId::OpenCode, dir.path());
    let pending = controller.create_thread(AgentId::OpenCode, dir.path());
    controller.rename(loaded, "Local transcript");
    controller.rename(pending, "Remote transcript");
    controller.select(loaded);
    let mut state = controller.persisted();
    let chat = state.threads.iter_mut().find(|chat| chat.id == loaded).unwrap();
    chat.push_notice(&mut state.ids, MessageKind::Notice, "Local message");
    let chat = state.threads.iter_mut().find(|chat| chat.id == pending).unwrap();
    let segment = chat.add_segment(&mut state.ids, AgentId::OpenCode);
    assert!(chat.bind_session(segment, "fixture-session"));
    let segment = chat.segment_mut(segment).unwrap();
    segment.history_known = false;
    segment.imported = true;
    store.save(&state).unwrap();

    let (ui, bridge) = window(Controller::load(Some(store), provider));
    let index = |id: ThreadId| ui.get_threads().iter().position(|row| row.id == id.to_string()).unwrap() as i32;
    assert_eq!(ui.get_items().row_count(), 1);
    ui.set_draft_text("Local draft".into());
    ui.invoke_select_thread(index(pending));
    assert_eq!(ui.get_current_thread(), index(pending));
    assert!(ui.get_transcript_loading());
    assert_eq!(ui.get_items().row_count(), 0);
    assert!(ui.get_draft_text().is_empty());
    bridge.pump(&ui);
    ui.invoke_select_thread(index(loaded));
    assert_eq!(ui.get_current_thread(), index(loaded));
    assert!(!ui.get_transcript_loading());
    assert_eq!(ui.get_items().row_data(0).unwrap().text, "Local message");
    assert_eq!(ui.get_draft_text(), "Local draft");
    assert!(bridge.controller.borrow().thread(pending).unwrap().messages.is_empty());
    ui.invoke_select_thread(index(pending));
    pump_until(&bridge, &ui, |_| ui.get_chat_activity() == "Importing session…");
    ui.invoke_select_thread(index(loaded));
    pump_until(&bridge, &ui, |controller| !controller.thread(pending).unwrap().messages.is_empty());
    assert_eq!(ui.get_current_thread(), index(loaded));
    assert_eq!(ui.get_items().row_data(0).unwrap().text, "Local message");
    ui.invoke_select_thread(index(pending));
    assert!(!ui.get_transcript_loading());
    assert!(ui.get_items().row_count() > 0);
}

fn file_link_reveals_a_line_in_unchanged_source() {
    use akerflux::ui::MarkdownSelection;

    let dir = scratch();
    let file = dir.path().join("release notes.txt");
    let body = (1..=100)
        .map(|line| format!("Line {line}\n"))
        .collect::<String>();
    std::fs::write(&file, body).unwrap();
    let mut controller = Controller::load(None, fixture());
    controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    let path = file.canonicalize().unwrap().to_string_lossy().replace(' ', "%20");
    assert!(ui.global::<MarkdownSelection>().invoke_open_file_link(format!("{path}:72").into()));
    assert_eq!(ui.get_right_tab(), 2);
    let git = ui.global::<GitPanelModel>();
    pump_until(&bridge, &ui, |_| git.get_diff_source_files().row_count() == 1);
    assert_eq!(git.get_diff_link_location(), "release notes.txt:72");
    let row = git.get_diff_reveal_row() as usize;
    let file = git.get_diff_source_files().row_data(0).unwrap();
    assert_eq!(file.lines.row_data(row).unwrap().new_no, "72");

    let hover = |position| {
        ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    };
    let header = ElementHandle::find_by_accessible_label(&ui, "Toggle release notes.txt")
        .next()
        .expect("file header");
    let header_pos = header.absolute_position();
    hover(LogicalPosition::new(header_pos.x + 8.0, header_pos.y + 16.0));
    ElementHandle::find_by_element_id(&ui, "FileSection::ask-button")
        .next()
        .expect("Ask appears over the file header")
        .mock_single_click(PointerEventButton::Left);
    assert!(ui.get_draft_text().contains("release notes.txt"));

    let body = ElementHandle::find_by_element_id(&ui, "DiffBody::row-hover")
        .next()
        .expect("source body");
    let body_pos = body.absolute_position();
    let row_height = body.size().height / file.lines.row_count() as f32;
    hover(LogicalPosition::new(
        body_pos.x + body.size().width * 0.6,
        body_pos.y + (row as f32 + 0.5) * row_height,
    ));
    ElementHandle::find_by_accessible_label(&ui, "Ask about line 72")
        .next()
        .expect("Ask appears over the source line")
        .mock_single_click(PointerEventButton::Left);
    assert!(ui.get_draft_text().contains("release notes.txt:72"));
}

fn unavailable_media_links_report_the_reason() {
    use akerflux::ui::MarkdownSelection;

    let dir = scratch();
    let outside = scratch();
    let sound = outside.path().canonicalize().unwrap().join("beep.wav");
    std::fs::write(&sound, "").unwrap();
    let missing = dir.path().canonicalize().unwrap().join("missing.wav");
    let mut controller = Controller::load(None, fixture());
    controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    let git = ui.global::<GitPanelModel>();
    for (link, reason) in [
        (missing.display().to_string(), "Could not find the file."),
        (sound.display().to_string(), "The link must point to a file"),
        (format!("akerflux-show-in-folder:{}", sound.display()), "The link must point to a file"),
    ] {
        ui.set_right_tab(0);
        assert!(ui.global::<MarkdownSelection>().invoke_open_file_link(link.into()));
        assert_eq!(ui.get_right_tab(), 2);
        pump_until(&bridge, &ui, |_| git.get_diff_source_status().starts_with(reason));
    }
}

#[cfg(unix)]
#[test]
fn child_approvals_follow_rapid_sidebar_selection() {
    use akerflux::agents::ConnectorTemplate;
    use akerflux::api::approvals::{ApprovalAttempt, ApprovalStatus};
    use akerflux::api::{ApiServer, Profile};

    i_slint_backend_testing::init_no_event_loop();
    let dir = scratch();
    let profile = Profile::new(dir.path());
    let server = ApiServer::start(&profile).expect("start fixture host");
    let approvals = server.approvals().clone();
    let provider: LaunchProvider = Arc::new(|_| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "permission"]))
    });
    let mut controller = Controller::load(None, provider);
    server.apply_launch_environment(&mut controller);
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    assert!(controller.rename(parent, "Parent Chat"));
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Review Connector".into())
        .expect("enabled child connector");
    let child = controller
        .create_subagent(parent, agent, "Review Child", None, None)
        .expect("create child");
    assert!(controller.send_subagent(child, "Review this change".into()).unwrap());
    let (request, _) = approvals.request(ApprovalAttempt {
        owning_thread: Some(child),
        requester: "opencode".into(),
        capability: "threads.read".into(),
        target: parent.get().to_string(),
        scope: "thread".into(),
        reason: "Read the parent chat".into(),
    }).expect("shared approval owned by the child");

    let ui = AppWindow::new().expect("headless window");
    let bridge = AppBridge::attach_with_api(
        &ui,
        Rc::new(RefCell::new(controller)),
        agent_configs(),
        Some(server),
    );
    ui.window().set_size(LogicalSize::new(1280.0, 900.0));
    ui.show().expect("show window");
    pump_until(&bridge, &ui, |controller| controller.permission_for(child).is_some());
    assert_eq!(bridge.controller.borrow().selection(), Some(parent));
    assert!(!ui.get_permission_open());
    assert_eq!(ui.get_active_approvals().row_count(), 0);
    let thread_rows = ui.get_threads();
    let parent_row = thread_rows.iter().position(|row| row.id == parent.to_string()).unwrap();
    let child_row = thread_rows.iter().position(|row| row.id == child.to_string()).unwrap();
    assert!(!thread_rows.row_data(parent_row).unwrap().needs_approval);
    assert!(thread_rows.row_data(child_row).unwrap().needs_approval);

    let mut alerts = ElementHandle::find_by_accessible_label(&ui, "Action required");
    let alert = alerts.next().expect("child approval indicator");
    assert!(alerts.next().is_none());
    alert.mock_single_click(PointerEventButton::Left);
    assert_eq!(bridge.controller.borrow().selection(), Some(child));
    assert!(ui.get_permission_open());
    assert_eq!(ui.get_active_approvals().row_data(0).unwrap().id, request.id);

    // Both models must follow selection immediately, before the next host poll.
    ui.invoke_select_thread(parent_row as i32);
    assert!(!ui.get_permission_open());
    assert_eq!(ui.get_active_approvals().row_count(), 0);
    ui.invoke_approval_approve(request.id.clone().into(), "thread".into());
    assert_eq!(approvals.request_record(&request.id).unwrap().status, ApprovalStatus::Pending);
    ui.invoke_select_thread(child_row as i32);
    assert!(ui.get_permission_open());
    assert_eq!(ui.get_active_approvals().row_data(0).unwrap().id, request.id);
    ui.invoke_approval_deny(request.id.clone().into(), "thread".into());
    ui.invoke_permission_cancel();
    pump_until(&bridge, &ui, |controller| controller.permission_for(child).is_none());
    assert!(ElementHandle::find_by_accessible_label(&ui, "Action required").next().is_none());
    bridge.controller.borrow_mut().shutdown();
}

#[test]
fn issue_16_manage_script_row_controls_accept_pointer_clicks() {
    use akerflux::scripts::{ScriptScope, ScriptStore};

    i_slint_backend_testing::init_no_event_loop();
    let dir = scratch();
    let scripts = ScriptStore::new(dir.path());
    scripts
        .add(&ScriptScope::Global, "build", "Compile the workspace", "echo build")
        .expect("seed script");
    let mut controller = Controller::load(Some(Store::new(dir.path().join("state.json"))), fixture());
    controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    ui.show().expect("show scripts window");

    let click_id = |id: &str| {
        ElementHandle::find_by_element_id(&ui, id)
            .next()
            .unwrap_or_else(|| panic!("missing {id}"))
            .mock_single_click(PointerEventButton::Left);
    };
    let click_label = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| panic!("missing {label}"))
            .mock_single_click(PointerEventButton::Left);
    };

    click_id("ChatPane::scripts-manage-button");
    assert!(ui.get_scripts_manage_open());
    click_id("ScriptManageRow::check");
    assert_eq!(ui.get_scripts_selected_count(), 1, "the checkbox receives the click");
    click_id("ScriptManageRow::check");
    assert_eq!(ui.get_scripts_selected_count(), 0);

    click_label("Edit build");
    assert!(ui.get_scripts_editor_open());
    assert_eq!(ui.get_scripts_editor_name(), "build");
    ui.set_scripts_editor_description("Compile and check".into());
    click_id("ScriptEditorDialog::save-button");
    assert!(!ui.get_scripts_editor_open());
    let saved = scripts.get(&ScriptScope::Global, "build").expect("saved script");
    assert_eq!(saved.script.description, "Compile and check");

    click_label("Delete build");
    assert!(ui.get_scripts_confirm_open());
    assert!(scripts.get(&ScriptScope::Global, "build").is_ok());
    click_id("ScriptsManageDialog::confirm-delete-button");
    assert_eq!(ui.get_manage_scripts().row_count(), 0);
    assert!(scripts.get(&ScriptScope::Global, "build").is_err());

    ui.invoke_scripts_add_clicked();
    assert_eq!(ui.get_scripts_editor_folder().as_str(), dir.path().to_str().unwrap());
    ui.set_scripts_editor_scope(1);
    ui.set_scripts_editor_name("check".into());
    ui.set_scripts_editor_command("echo check".into());
    assert!(ElementHandle::find_by_accessible_label(&ui, "Browse…").next().is_none());
    click_id("ScriptEditorDialog::save-button");
    assert!(scripts.get(&ScriptScope::Folder(dir.path().into()), "check").is_ok());
    bridge.controller.borrow_mut().shutdown();
}

#[test]
fn issue_16_run_popup_closes_and_clears_filter_on_chat_or_workspace_change() {
    use akerflux::scripts::{ScriptScope, ScriptStore};

    i_slint_backend_testing::init_no_event_loop();
    let dir = scratch();
    let workspace_a = dir.path().join("alpha");
    let workspace_b = dir.path().join("beta");
    std::fs::create_dir_all(&workspace_a).expect("alpha workspace");
    std::fs::create_dir_all(&workspace_b).expect("beta workspace");
    let workspace_a = std::fs::canonicalize(&workspace_a).expect("canonical alpha workspace");
    let workspace_b = std::fs::canonicalize(&workspace_b).expect("canonical beta workspace");

    let scripts = ScriptStore::new(dir.path());
    let scope_a = ScriptScope::Folder(workspace_a.clone());
    scripts
        .add(&scope_a, "build", "Compile the workspace", "echo build")
        .expect("seed build script");
    scripts
        .add(&scope_a, "dev-db", "Start the local database", "echo db")
        .expect("seed database script");

    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store), fixture());
    let alpha_one = controller.create_thread(AgentId::OpenCode, workspace_a.clone());
    assert!(controller.rename(alpha_one, "Alpha One"));
    let alpha_two = controller.create_thread(AgentId::OpenCode, workspace_a.clone());
    assert!(controller.rename(alpha_two, "Alpha Two"));
    let beta = controller.create_thread(AgentId::OpenCode, workspace_b);
    assert!(controller.rename(beta, "Beta Workspace"));
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    ui.show().expect("show scripts window");

    let click_thread = |title: &str| {
        ElementHandle::find_by_accessible_label(&ui, title)
            .next()
            .expect("sidebar row")
            .mock_single_click(PointerEventButton::Left);
    };

    // Beta has no applicable script, so Run is neither rendered nor populated.
    assert_eq!(bridge.controller.borrow().selection(), Some(beta));
    assert!(!ui.get_scripts_available());
    assert_eq!(ui.get_run_scripts().row_count(), 0);
    assert!(!ui.get_scripts_run_open());
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::scripts-run-button")
            .next()
            .is_none(),
        "the Run button is hidden when no script applies to the workspace"
    );

    click_thread("Alpha One");
    assert_eq!(bridge.controller.borrow().selection(), Some(alpha_one));
    assert!(ui.get_scripts_available());
    assert_eq!(ui.get_run_scripts().row_count(), 2);
    let run_button = ElementHandle::find_by_element_id(&ui, "ChatPane::scripts-run-button")
        .next()
        .expect("Run button for the workspace with scripts");
    run_button.mock_single_click(PointerEventButton::Left);
    assert!(ui.get_scripts_run_open());
    assert_eq!(ui.get_scripts_filter().as_str(), "");
    assert_eq!(ui.get_run_scripts().row_count(), 2);

    let filter = ElementHandle::find_by_element_id(&ui, "ScriptRunPopup::run-filter-input")
        .next()
        .expect("Run popup filter input");
    filter.mock_single_click(PointerEventButton::Left);
    type_text(&ui, "DATABASE");
    assert_eq!(ui.get_scripts_filter().as_str(), "DATABASE");
    let rows = ui.get_run_scripts();
    assert_eq!(rows.row_count(), 1);
    assert_eq!(rows.row_data(0).expect("filtered script").name, "dev-db");

    shortcut(&ui, 'a', false);
    key_event(&ui, Key::Backspace.into(), true);
    key_event(&ui, Key::Backspace.into(), false);
    type_text(&ui, "BUILD");
    assert_eq!(ui.get_scripts_filter().as_str(), "BUILD");
    let rows = ui.get_run_scripts();
    assert_eq!(rows.row_count(), 1);
    assert_eq!(rows.row_data(0).expect("filtered script").name, "build");

    // Selecting another chat in the same workspace closes the popup and
    // clears the filter immediately, without waiting for the next poll.
    click_thread("Alpha Two");
    assert_eq!(bridge.controller.borrow().selection(), Some(alpha_two));
    assert!(
        !ui.get_scripts_run_open(),
        "switching chats closes the Run popup immediately"
    );
    assert_eq!(
        ui.get_scripts_filter().as_str(),
        "",
        "switching chats clears the Run filter immediately"
    );
    assert_eq!(ui.get_run_scripts().row_count(), 2);
    assert!(
        ElementHandle::find_by_element_id(&ui, "ScriptRunPopup::run-filter-input")
            .next()
            .is_none(),
        "the Run popup is removed when another chat is selected"
    );

    // Reopen and filter again, then switch to a chat in another workspace.
    ElementHandle::find_by_element_id(&ui, "ChatPane::scripts-run-button")
        .next()
        .expect("Run button on the second chat")
        .mock_single_click(PointerEventButton::Left);
    assert!(ui.get_scripts_run_open());
    ElementHandle::find_by_element_id(&ui, "ScriptRunPopup::run-filter-input")
        .next()
        .expect("Run popup filter input")
        .mock_single_click(PointerEventButton::Left);
    type_text(&ui, "DATABASE");
    assert_eq!(ui.get_scripts_filter().as_str(), "DATABASE");

    click_thread("Beta Workspace");
    assert_eq!(bridge.controller.borrow().selection(), Some(beta));
    assert!(!ui.get_scripts_run_open());
    assert_eq!(ui.get_scripts_filter().as_str(), "");
    assert_eq!(ui.get_run_scripts().row_count(), 0);
    assert!(!ui.get_scripts_available());
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::scripts-run-button")
            .next()
            .is_none(),
        "the Run button hides again after switching workspaces"
    );

    bridge.controller.borrow_mut().shutdown();
}

fn named_connectors_in_the_chat_picker() {
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let mut state = PersistedState::empty(UiSettings::default());
    state.agents.agents.push(AgentSetting {
        id: AgentId::Codex.as_str().into_owned(),
        command: AgentId::Codex.adapter().into(),
        enabled: true,
        archived: true,
        ..Default::default()
    });
    store.save(&state).unwrap();
    let (ui, bridge) = window_with_configs(
        Controller::load(Some(store.clone()), fixture()),
        Rc::new(VecModel::default()),
    );
    assert!(ui.invoke_connector_added("claude-code".into(), "Claude Code Private".into()));
    assert!(ui.invoke_connector_added("claude-code".into(), "Claude Code Teams".into()));
    let rows = ui.get_agent_configs();
    let private = rows.row_data(1).unwrap();
    let teams = rows.row_data(2).unwrap();
    assert_eq!(private.command, "claude-agent-acp");
    assert_eq!(teams.command, private.command);
    assert_ne!(private.id, teams.id);
    assert!(!rows.row_data(0).unwrap().enabled);
    assert!(private.can_install && teams.can_install);
    assert!(!ui.get_agents().iter().any(|name| name == "Codex"));
    let teams_index = ui
        .get_agents()
        .iter()
        .position(|name| name == "Claude Code Teams")
        .unwrap() as i32;

    ui.invoke_new_thread();
    ui.set_new_thread_agent_index(teams_index);
    ui.set_new_thread_workspace(dir.path().to_str().unwrap().into());
    ui.invoke_new_thread_submit();
    let thread = bridge.controller.borrow().selection().unwrap();
    assert_eq!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .unwrap()
            .agent
            .as_str(),
        teams.id.as_str()
    );

    ui.invoke_agent_edited(2, "name".into(), "Work".into());
    assert_eq!(ui.get_threads().row_data(0).unwrap().agent, "Work");
    ui.invoke_agent_edited(2, "enabled".into(), "0".into());
    assert!(!ui.get_agents().iter().any(|name| name == "Work"));

    ui.window().set_size(LogicalSize::new(1360.0, 980.0));
    ElementHandle::find_by_element_id(&ui, "Sidebar::settings-ta")
        .next()
        .expect("settings shortcut")
        .mock_single_click(PointerEventButton::Left);
    ElementHandle::find_by_element_id(&ui, "SettingsDialog::nav-ta")
        .nth(2)
        .expect("Agents page")
        .mock_single_click(PointerEventButton::Left);
    let add = ElementHandle::find_by_element_id(&ui, "AgentsPage::add-connector")
        .next()
        .expect("Add connector");
    let rescan = ElementHandle::find_by_element_id(&ui, "AgentsPage::rescan-agents")
        .next()
        .expect("Rescan");
    assert_eq!(add.absolute_position().y, rescan.absolute_position().y);

    add.mock_single_click(PointerEventButton::Left);
    let field = ElementHandle::find_by_element_id(&ui, "AgentsPage::connector-name")
        .next()
        .expect("connector name field");
    let input = ElementHandle::find_by_element_id(&ui, "SingleLineInput::input")
        .find(|input| input.absolute_position().y == field.absolute_position().y)
        .expect("connector name text input");
    let home_x = input.absolute_position().x;
    field.mock_single_click(PointerEventButton::Left);
    type_text(&ui, &"Connector name ".repeat(20));
    assert!(input.absolute_position().x < home_x - 20.0);
    key_event(&ui, Key::Home.into(), true);
    key_event(&ui, Key::Home.into(), false);
    assert!((input.absolute_position().x - home_x).abs() <= 1.0);
    for _ in 0..100 {
        key_event(&ui, Key::RightArrow.into(), true);
        key_event(&ui, Key::RightArrow.into(), false);
    }
    assert!(input.absolute_position().x < home_x - 20.0);
    for _ in 0..100 {
        key_event(&ui, Key::LeftArrow.into(), true);
        key_event(&ui, Key::LeftArrow.into(), false);
    }
    assert!((input.absolute_position().x - home_x).abs() <= 1.0);
    add.mock_single_click(PointerEventButton::Left);

    // The template picker must create the chosen template, not the first one.
    add.mock_single_click(PointerEventButton::Left);
    let picker = ElementHandle::find_by_element_id(&ui, "AgentsPage::template-dropdown")
        .next()
        .expect("template dropdown");
    picker.mock_single_click(PointerEventButton::Left);
    // Popup item positions are popup-relative; the popup opens 6px above the
    // dropdown with 4 rows of 30px plus 10px padding.
    let option = ElementHandle::find_by_element_id(&ui, "Dropdown::item-ta")
        .nth(2)
        .expect("OpenCode template option");
    let popup_y = picker.absolute_position().y - (4.0 * 30.0 + 10.0) - 6.0;
    let at = LogicalPosition::new(
        picker.absolute_position().x + option.absolute_position().x + option.size().width / 2.0,
        popup_y + option.absolute_position().y + option.size().height / 2.0,
    );
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
    let before = ui.get_agent_configs().row_count();
    // Click the left edge: the page is slightly wider than the settings
    // viewport, so the button's center sits under the vertical scrollbar.
    let confirm = ElementHandle::find_by_element_id(&ui, "AgentsPage::add-confirm")
        .next()
        .expect("Add button");
    let at = LogicalPosition::new(
        confirm.absolute_position().x + 6.0,
        confirm.absolute_position().y + confirm.size().height / 2.0,
    );
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
    let configs = ui.get_agent_configs();
    assert_eq!(configs.row_count(), before + 1);
    assert!(
        configs
            .iter()
            .any(|config| config.id.starts_with("opencode:") && config.name == "OpenCode"),
        "the OpenCode template must create an OpenCode connector: {:?}",
        configs
            .iter()
            .map(|config| (config.id, config.name))
            .collect::<Vec<_>>()
    );
    let added = configs
        .iter()
        .position(|config| config.id.starts_with("opencode:"))
        .expect("added connector row");
    ui.invoke_connector_removed(added as i32);
    assert_eq!(ui.get_agent_configs().row_count(), before);

    ElementHandle::find_by_element_id(&ui, "AgentCard::enabled-switch")
        .next()
        .expect("switch on the previously archived card")
        .mock_single_click(PointerEventButton::Left);
    assert!(ui.get_agents().iter().any(|name| name == "Codex"));

    ElementHandle::find_by_element_id(&ui, "AgentCard::delete-connector")
        .nth(2)
        .expect("Delete connector on the card with a thread")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(rows.row_count(), 2);
    assert_eq!(ui.get_threads().row_count(), 1);
    assert_eq!(ui.get_threads().row_data(0).unwrap().state, "disconnected");
    ElementHandle::find_by_element_id(&ui, "AgentCard::delete-connector")
        .next()
        .expect("Delete connector on the legacy card")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(rows.row_count(), 1);
    assert_eq!(ui.get_agents().iter().collect::<Vec<_>>(), [private.name]);
    let mut controller = bridge.controller.borrow_mut();
    controller.save().unwrap();
    let saved = store.load().unwrap();
    assert_eq!(saved.agents.agents[0].id, private.id.as_str());
    assert!(saved.agents.is_missing(AgentId::Codex));
    assert_eq!(saved.threads[0].id, thread);
    controller.shutdown();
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
        [("Alpha".into(), "Zebra, apple".into()), ("Beta".into(), "Middle, Legacy".into())]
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
    choose("Chat Name");
    assert_eq!(groups()[0], ("Alpha".into(), "Zebra, apple".into()));
    ElementHandle::find_by_element_id(&ui, "Sidebar::sort-direction")
        .next()
        .expect("sort direction")
        .query_descendants()
        .match_id("Segmented::seg-ta")
        .find_all()[0]
        .mock_single_click(PointerEventButton::Left);
    settle_transcript(&ui, &bridge);
    assert_eq!(groups()[0], ("Alpha".into(), "apple, Zebra".into()));
    assert_eq!(groups()[1], ("Beta".into(), "Legacy, Middle".into()));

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
    assert_eq!(groups(), [("Beta".into(), "Middle".into())]);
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

    let viewport_y = viewport.absolute_position().y;
    let end_y = input.absolute_position().y;
    assert!(
        end_y < viewport_y,
        "typing follows the caret past the first page"
    );

    viewport.scroll(0.0, 120.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    assert!(
        input.absolute_position().y > end_y,
        "the mouse wheel scrolls the draft"
    );

    for (key, expected_at_top) in [(Key::Home, true), (Key::End, false)] {
        key_event(&ui, Key::Control.into(), true);
        key_event(&ui, key.into(), true);
        key_event(&ui, key.into(), false);
        key_event(&ui, Key::Control.into(), false);
        let expected = if expected_at_top { viewport_y } else { end_y };
        assert!((input.absolute_position().y - expected).abs() <= 2.0);
    }

    key_event(&ui, Key::PageUp.into(), true);
    key_event(&ui, Key::PageUp.into(), false);
    assert!(
        input.absolute_position().y > end_y,
        "Page Up follows the caret"
    );
}

fn voice_input_layout_and_shortcut() {
    // The microphone is hidden until a default provider is ready.
    let ui = AppWindow::new().expect("headless Slint window");
    ui.window().set_size(LogicalSize::new(960.0, 700.0));
    ui.set_current_thread(0);
    ui.set_voice_available(false);
    let idle = Thread {
        id: "voice-thread".into(),
        title: "Voice".into(),
        state: "idle".into(),
        ..Default::default()
    };
    ui.set_threads(ModelRc::new(VecModel::from(vec![idle.clone()])));
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::voice-action")
            .next()
            .is_none(),
        "no microphone without a default provider"
    );

    // At the minimum window width the mic, stop and send stay layout siblings
    // of the input, so the draft never runs underneath a button.
    let running = Thread {
        running: true,
        state: "running".into(),
        ..idle.clone()
    };
    ui.set_threads(ModelRc::new(VecModel::from(vec![running.clone()])));
    ui.set_voice_available(true);
    ui.set_voice_state("idle".into());
    ui.set_draft_text("long draft ".repeat(200).into());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));

    let voice = ElementHandle::find_by_element_id(&ui, "ChatPane::voice-action")
        .next()
        .expect("voice action");
    let send = ElementHandle::find_by_element_id(&ui, "ChatPane::send-action")
        .next()
        .expect("send action");
    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("composer input");
    let scrollbar = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-scrollbar")
        .next()
        .expect("composer scrollbar");
    let voice_position = voice.absolute_position();
    let send_position = send.absolute_position();
    assert!(
        voice_position.x + voice.size().width <= send_position.x + 0.5,
        "the microphone sits left of send"
    );
    assert!(
        input.absolute_position().x + input.size().width <= voice_position.x + 0.5,
        "composer text never runs under the microphone"
    );
    assert!(
        scrollbar.absolute_position().x + scrollbar.size().width <= voice_position.x + 0.5,
        "the composer scrollbar never runs under the microphone"
    );

    ui.set_voice_state("recording".into());
    ui.set_voice_seconds(12);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    let voice = ElementHandle::find_by_element_id(&ui, "ChatPane::voice-action")
        .next()
        .expect("recording action");
    let activity = ElementHandle::find_by_element_id(&ui, "ChatPane::voice-recording-activity")
        .next()
        .expect("recording activity");
    assert!(activity.size().width > 0.0);
    assert!(
        voice.size().width > 30.0,
        "the elapsed label widens the action"
    );
    assert!(
        voice.absolute_position().x + voice.size().width <= send.absolute_position().x + 0.5,
        "the recording pill stays left of send at the minimum width"
    );

    // A deterministic fake microphone exercises the shortcut, the pipeline and
    // caret insertion without touching a real device.
    let dir = scratch();
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, dir.path());
    let mut settings = VoiceSettings::default();
    settings.providers.push(VoiceProvider {
        id: "voice-1".into(),
        name: "Fixture API".into(),
        kind: VoiceProviderKind::Api {
            base_url: "http://127.0.0.1:9".into(),
            model: "whisper-1".into(),
            key_file: None,
            keyring: false,
        },
    });
    settings.default = Some("voice-1".into());
    assert!(controller.set_voice_settings(settings));
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(960.0, 700.0));
    bridge.set_voice_test_input(vec![0.2f32; 48_000], 48_000, 2, "dictated text");
    bridge.refresh(&ui);
    assert!(ui.get_voice_available(), "the API provider is ready");

    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("composer input");
    input.mock_single_click(PointerEventButton::Left);
    shortcut(&ui, ' ', true);
    assert_eq!(ui.get_voice_state().as_str(), "recording");
    shortcut(&ui, ' ', true);
    let deadline = Instant::now() + TIMEOUT;
    while ui.get_voice_state().as_str() != "idle" {
        bridge.pump(&ui);
        assert!(
            Instant::now() < deadline,
            "timed out transcribing fake audio"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("dictated text"),
        "the transcript is inserted, not sent"
    );
    assert!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .is_some_and(|thread| thread.messages.is_empty()),
        "dictation never sends the prompt"
    );

    // Esc cancels an active recording without touching the draft.
    ui.invoke_voice_shortcut();
    assert_eq!(ui.get_voice_state().as_str(), "recording");
    key_event(&ui, Key::Escape.into(), true);
    key_event(&ui, Key::Escape.into(), false);
    assert_eq!(ui.get_voice_state().as_str(), "idle");
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("dictated text"),
        "cancel keeps the existing draft"
    );

    // A file reference is stored as typed; a relative path is rejected and
    // keeps the saved one. Neither contacts the Secret Service.
    let key_file = || match &bridge.controller.borrow().voice_settings().providers[0].kind {
        VoiceProviderKind::Api { key_file, .. } => key_file.clone(),
        _ => None,
    };
    ui.invoke_voice_save_key("voice-1".into(), " {file:/missing/openai} ".into());
    assert_eq!(key_file().as_deref(), Some("{file:/missing/openai}"));
    assert_eq!(ui.get_voice_settings_error().as_str(), "");
    assert!(ui.get_voice_notice().contains("reference saved"));
    assert_eq!(
        ui.get_voice_providers().row_data(0).unwrap().key_hint,
        "Key: read from {file:/missing/openai} when you dictate."
    );
    ui.invoke_voice_save_key("voice-1".into(), "{file:openai}".into());
    assert_eq!(key_file().as_deref(), Some("{file:/missing/openai}"));
    assert_eq!(ui.get_voice_notice().as_str(), "");
    assert!(ui.get_voice_settings_error().contains("absolute path"));

    // A key file problem is reported before the recording starts.
    ui.invoke_voice_shortcut();
    assert_eq!(ui.get_voice_state().as_str(), "error");
    assert_eq!(
        ui.get_voice_error().as_str(),
        "Voice API key file not found: /missing/openai"
    );
    let key = dir.path().join("openai");
    std::fs::write(&key, "sk-fixture\n").unwrap();
    ui.invoke_voice_save_key(
        "voice-1".into(),
        format!("{{file:{}}}", key.display()).into(),
    );
    ui.invoke_voice_shortcut();
    assert_eq!(ui.get_voice_state().as_str(), "recording");
    assert_eq!(ui.get_voice_error().as_str(), "");
    ui.invoke_voice_cancel();
}

fn working_badge_overlays_transcript() {
    let ui = AppWindow::new().expect("headless Slint window");
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.set_current_thread(0);
    ui.set_context_usage("108908 / 450000 tokens".into());
    let mut row = Thread {
        id: "thread-1".into(),
        ..Default::default()
    };
    ui.set_threads(ModelRc::new(VecModel::from(vec![row.clone()])));
    ui.set_items(ModelRc::new(VecModel::from(vec![
        ChatItem {
            kind: ItemKind::User,
            text: "A message in the transcript".into(),
            ..Default::default()
        };
        30
    ])));
    let transcript = ElementHandle::find_by_element_id(&ui, "ChatPane::transcript-scrollbar")
        .next()
        .expect("scrollbar sized to the visible transcript");
    let transcript_height = transcript.size().height;
    row.running = true;
    row.state = "running".into();
    ui.set_threads(ModelRc::new(VecModel::from(vec![row])));
    let badge = ElementHandle::find_by_element_id(&ui, "ChatPane::working-badge")
        .next()
        .expect("working badge");
    let usage = ElementHandle::find_by_element_id(&ui, "ChatPane::usage-label")
        .next()
        .expect("token usage");
    let bottom = transcript.absolute_position().y + transcript.size().height;
    assert_eq!(transcript.size().height, transcript_height);
    assert!(badge.absolute_position().y + badge.size().height <= bottom);
    assert!((0.0..=4.5).contains(&(usage.absolute_position().y - bottom)));
}

fn tool_details_are_hidden_until_expanded() {
    let ui = AppWindow::new().expect("headless Slint window");
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    let settings = ui.global::<Settings>();
    settings.set_tool_expanded(false);
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        kind: ItemKind::Tool,
        title: "Run a command".into(),
        tool_command: format!("printf first\n{}\nprintf last", "x".repeat(900)).into(),
        ..Default::default()
    }])));
    let preview = || ElementHandle::find_by_element_id(&ui, "ToolCall::details-preview").next();
    assert!(preview().is_none());
    settings.set_tool_expanded(true);
    let shown = preview().expect("expanded tool command");
    let details = ElementHandle::find_by_element_id(&ui, "ToolCall::details-text")
        .next().expect("full tool command");
    assert!((shown.size().height - details.size().height).abs() <= 1.0);
    settings.set_tool_expanded(false);
    assert!(preview().is_none());
}

fn subagent_chat_is_nested_with_composer() {
    use akerflux::domain::{ChatState, Subagent};

    let dir = scratch();
    let store = Store::new(dir.path().join("subagents.json"));
    let mut chat = ChatState::default();
    let parent = chat.create_thread("Parent", dir.path(), AgentId::OpenCode);
    let child = chat.create_thread("Review", dir.path(), AgentId::Codex);
    let thread = chat.thread_mut(child).unwrap();
    thread.agent_created = true;
    thread.subagent = Some(Subagent {
        parent,
        model: None,
        effort: None,
        stopped_by: None,
    });
    chat.select(parent);
    store
        .save(&PersistedState::from_chat(
            &chat,
            Default::default(),
            Default::default(),
        ))
        .unwrap();

    let (ui, bridge) = window(Controller::load(Some(store), fixture()));
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    let row = ElementHandle::find_by_element_id(&ui, "Sidebar::subagent-row")
        .next()
        .expect("nested subagent row");
    row.mock_single_click(PointerEventButton::Left);
    assert_eq!(bridge.controller.borrow().selection(), Some(child));
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::input")
            .next()
            .is_some(),
        "the child composer stays visible"
    );
    assert!(!ui.invoke_send("must not reach the subagent".into()));
    assert!(ui.get_child_confirm_open());
    ElementHandle::find_by_element_id(&ui, "ChatPane::child-confirm-cancel")
        .next()
        .expect("confirmation cancel")
        .mock_single_click(PointerEventButton::Left);
    assert!(!ui.get_child_confirm_open());
    assert!(
        bridge
            .controller
            .borrow()
            .thread(child)
            .unwrap()
            .messages
            .is_empty()
    );

    ui.invoke_delete_thread(ui.get_current_thread());
    assert!(bridge.controller.borrow().thread(child).is_none());
    assert_eq!(bridge.controller.borrow().selection(), Some(parent));
    bridge.controller.borrow_mut().shutdown();
}

fn subagent_send_confirmation_keeps_draft_on_cancel_and_sends_on_confirm() {
    use akerflux::agents::ConnectorTemplate;

    let dir = scratch();
    let provider: LaunchProvider = Arc::new(|agent| {
        let mode = if agent.template_key() == "codex" {
            "subagent-child"
        } else {
            "basic"
        };
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", mode]))
    });
    let mut controller = Controller::load(None, provider);
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    assert!(controller.rename(parent, "Parent Lead"));
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Dev B1 (Luna)", None, None)
        .expect("child");
    controller.select(child);
    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    pump_until(&bridge, &ui, |controller| {
        controller.session_config(child).options.len() >= 3
    });
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "Dropdown").count() >= 3,
        "the child shows model, effort and mode selectors"
    );
    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("child composer input");
    input.mock_single_click(PointerEventButton::Left);
    type_text(&ui, "Hello child");
    assert_eq!(input.accessible_value().as_deref(), Some("Hello child"));

    ElementHandle::find_by_element_id(&ui, "ChatPane::send-action")
        .next()
        .expect("send action")
        .mock_single_click(PointerEventButton::Left);
    assert!(ui.get_child_confirm_open());
    let body = "Are you sure? This message will be delivered to the subagent directly, bypassing the orchestrator «Parent Lead».";
    assert!(
        ElementHandle::find_by_accessible_label(&ui, body)
            .next()
            .is_some(),
        "confirmation names the actual parent"
    );
    assert!(
        bridge
            .controller
            .borrow()
            .thread(child)
            .is_some_and(|thread| thread.messages.is_empty() && thread.queue.is_empty())
    );
    ElementHandle::find_by_element_id(&ui, "ChatPane::child-confirm-cancel")
        .next()
        .expect("confirm cancel")
        .mock_single_click(PointerEventButton::Left);
    assert!(!ui.get_child_confirm_open());
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("Hello child"),
        "Cancel preserves the draft"
    );
    assert!(
        bridge
            .controller
            .borrow()
            .thread(child)
            .is_some_and(|thread| thread.messages.is_empty() && thread.queue.is_empty()),
        "Cancel sends nothing"
    );

    ElementHandle::find_by_element_id(&ui, "ChatPane::send-action")
        .next()
        .expect("send action")
        .mock_single_click(PointerEventButton::Left);
    ElementHandle::find_by_element_id(&ui, "ChatPane::child-confirm-send")
        .next()
        .expect("confirm send")
        .mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |controller| {
        controller.thread(child).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread
                    .messages
                    .iter()
                    .any(|message| message.kind == MessageKind::User && message.text == "Hello child")
        })
    });
    assert_eq!(ui.get_draft_text().as_str(), "");
    assert_eq!(input.accessible_value().as_deref(), Some(""));
    pump_until(&bridge, &ui, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread
                .messages
                .iter()
                .any(|message| message.text.contains("[Akerflux] Subagent update"))
                || thread
                    .queue
                    .iter()
                    .any(|entry| entry.text.contains("[Akerflux] Subagent update"))
        })
    });
    let parent = bridge.controller.borrow().thread(parent).unwrap().clone();
    let notice = parent
        .messages
        .iter()
        .map(|message| message.text.clone())
        .chain(parent.queue.iter().map(|entry| entry.text.clone()))
        .find(|text| text.contains("[Akerflux] Subagent update"))
        .expect("parent update");
    assert!(
        notice.contains("started by the user directly"),
        "{notice}"
    );
    bridge.controller.borrow_mut().shutdown();
}

fn subagent_stop_controls_follow_the_running_child() {
    use akerflux::agents::ConnectorTemplate;

    let dir = scratch();
    let mut controller = Controller::load(None, fixture());
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let first = controller
        .create_subagent(parent, agent, "First", None, None)
        .expect("first child");
    assert!(
        controller
            .send_subagent(first, "cancel the first".into())
            .unwrap()
    );
    controller.select(first);

    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(first) == "running"
    });
    let child_stop = || ElementHandle::find_by_element_id(&ui, "ChatPane::child-stop-action");
    assert_eq!(
        child_stop().count(),
        1,
        "a running child shows its stop action"
    );
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::actions-menu-button")
            .next()
            .is_none(),
        "child chats do not show the parent actions menu"
    );
    child_stop()
        .next()
        .unwrap()
        .mock_single_click(PointerEventButton::Left);
    let stopping_button = child_stop().next().unwrap();
    assert_eq!(
        stopping_button.accessible_label().as_deref(),
        Some("Stopping…"),
        "a cancelling child keeps its Stopping label"
    );
    assert_eq!(
        stopping_button.accessible_enabled(),
        Some(false),
        "the child Stop action is disabled while cancelling"
    );
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(first) == "idle"
    });
    assert_eq!(
        bridge
            .controller
            .borrow()
            .thread(first)
            .and_then(|thread| thread.subagent.as_ref())
            .and_then(|subagent| subagent.stopped_by),
        Some(akerflux::domain::StoppedBy::User)
    );
    assert_eq!(
        child_stop().count(),
        0,
        "an idle child hides its stop action"
    );
    assert!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::input")
            .next()
            .is_some(),
        "the composer stays visible when the child is idle"
    );

    bridge.controller.borrow_mut().shutdown();
}

#[test]
fn stop_all_menu_stops_only_running_direct_children() {
    use akerflux::agents::ConnectorTemplate;

    i_slint_backend_testing::init_no_event_loop();
    let dir = scratch();
    let mut controller = Controller::load(None, fixture());
    let parent = controller.create_thread(AgentId::OpenCode, dir.path());
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let stopping = controller
        .create_subagent(parent, agent, "Stopping child", None, None)
        .expect("stopping child");
    let running = controller
        .create_subagent(parent, agent, "Running child", None, None)
        .expect("running child");
    let idle = controller
        .create_subagent(parent, agent, "Idle child", None, None)
        .expect("idle child");
    assert!(controller.send(parent, "cancel the parent turn"));
    assert!(
        controller
            .send_subagent(stopping, "cancel the first child".into())
            .expect("first child prompt")
    );
    assert!(
        controller
            .send_subagent(running, "cancel the second child".into())
            .expect("second child prompt")
    );
    controller.select(parent);

    let (ui, bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(parent) == "running"
            && controller.thread_state(stopping) == "running"
            && controller.thread_state(running) == "running"
            && [stopping, running].iter().all(|id| {
                controller.thread(*id).is_some_and(|thread| {
                    thread.messages.iter().any(|message| message.kind == MessageKind::Agent && message.text == "Hello")
                })
            })
    });
    let session_id = |child| {
        bridge
            .controller
            .borrow()
            .thread(child)
            .and_then(|thread| thread.segments.last())
            .and_then(|segment| segment.session_id.clone())
            .expect("running child session")
    };
    let sessions = (session_id(stopping), session_id(running));

    let actions = || ElementHandle::find_by_element_id(&ui, "ChatPane::actions-menu-button");
    actions()
        .next()
        .expect("parent actions button")
        .mock_single_click(PointerEventButton::Left);
    let parent_stop = ElementHandle::find_by_element_id(&ui, "ChatPane::parent-stop-menu-item")
        .next()
        .expect("Stop menu item while the parent runs");
    assert_eq!(parent_stop.accessible_label().as_deref(), Some("Stop"));
    assert_eq!(parent_stop.accessible_enabled(), Some(true));
    let stop_all = || ElementHandle::find_by_element_id(&ui, "ChatPane::stop-all-action");
    let stop_all_item = stop_all().next().expect("Stop all menu item");
    assert_eq!(
        stop_all_item.accessible_label().as_deref(),
        Some("Stop all")
    );
    assert_eq!(stop_all_item.accessible_enabled(), Some(true));
    let popup = ElementHandle::find_by_element_id(&ui, "ChatPane::actions-menu-frame")
        .next()
        .expect("actions popup frame");
    for (label, row) in [("Stop", parent_stop), ("Stop all", stop_all_item)] {
        let popup_top = popup.absolute_position().y;
        let popup_bottom = popup_top + popup.size().height;
        let row_top = row.absolute_position().y;
        let row_bottom = row_top + row.size().height;
        assert!(
            row_top >= popup_top - 0.5 && row_bottom <= popup_bottom + 0.5,
            "{label} row [{row_top}, {row_bottom}] must fit popup [{popup_top}, {popup_bottom}]"
        );
    }
    // The testing backend does not route pointer clicks into PopupWindow content.
    ui.invoke_stop_all();

    let controller = bridge.controller.borrow();
    assert_eq!(controller.thread_state(stopping), "cancelling");
    assert_eq!(controller.thread_state(running), "cancelling");
    assert_eq!(controller.thread_state(idle), "idle");
    assert_eq!(controller.thread_state(parent), "running");
    for child in [stopping, running] {
        assert_eq!(
            controller
                .thread(child)
                .and_then(|thread| thread.subagent.as_ref())
                .and_then(|subagent| subagent.stopped_by),
            Some(akerflux::domain::StoppedBy::User)
        );
    }
    assert_eq!(
        controller
            .thread(idle)
            .and_then(|thread| thread.subagent.as_ref())
            .and_then(|subagent| subagent.stopped_by),
        None
    );
    drop(controller);

    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(stopping) == "idle" && controller.thread_state(running) == "idle"
    });
    {
        let controller = bridge.controller.borrow();
        let parent_thread = controller.thread(parent).expect("parent thread");
        let notices = parent_thread
            .queue
            .iter()
            .filter(|entry| entry.host)
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(notices.len(), 1, "child updates share one owner notice");
        assert!(notices[0].contains("Stopping child"));
        assert!(notices[0].contains("Running child"));
        assert!(notices[0].contains("Wait for the user's instructions"));
        assert_eq!(controller.thread_state(parent), "running");
        for child in [stopping, running] {
            assert!(
                controller.thread(child).is_some_and(|thread| thread
                    .messages
                    .iter()
                    .any(|message| { message.kind == MessageKind::User })),
                "stopping keeps each child transcript"
            );
            assert!(
                controller
                    .thread(child)
                    .and_then(|thread| thread.segments.last())
                    .and_then(|segment| segment.session_id.as_deref())
                    .is_some_and(|session| !session.is_empty()),
                "stopping keeps each child session"
            );
        }
        assert_eq!(
            controller
                .thread(stopping)
                .and_then(|thread| thread.segments.last())
                .and_then(|segment| segment.session_id.as_deref()),
            Some(sessions.0.as_str())
        );
        assert_eq!(
            controller
                .thread(running)
                .and_then(|thread| thread.segments.last())
                .and_then(|segment| segment.session_id.as_deref()),
            Some(sessions.1.as_str())
        );
    }
    bridge.controller.borrow_mut().shutdown();
}

fn stop_all_menu_stays_visible_when_children_are_idle() {
    let ui = AppWindow::new().expect("headless Slint window");
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "parent".into(),
        title: "Parent".into(),
        direct_child_count: 1,
        ..Default::default()
    }])));
    ui.set_current_thread(0);

    ElementHandle::find_by_element_id(&ui, "ChatPane::actions-menu-button")
        .next()
        .expect("parent actions button")
        .mock_single_click(PointerEventButton::Left);
    let stop_all = ElementHandle::find_by_element_id(&ui, "ChatPane::stop-all-action")
        .next()
        .expect("Stop all stays visible with idle children");
    assert_eq!(stop_all.accessible_label().as_deref(), Some("Stop all"));
    assert_eq!(stop_all.accessible_enabled(), Some(false));
}

fn parent_stop_menu_is_disabled_while_cancelling() {
    let ui = AppWindow::new().expect("headless Slint window");
    ui.window().set_size(LogicalSize::new(1360.0, 900.0));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "parent".into(),
        title: "Parent".into(),
        running: true,
        state: "cancelling".into(),
        direct_child_count: 1,
        running_direct_child_count: 1,
        ..Default::default()
    }])));
    ui.set_current_thread(0);

    ElementHandle::find_by_element_id(&ui, "ChatPane::actions-menu-button")
        .next()
        .expect("parent actions button")
        .mock_single_click(PointerEventButton::Left);
    let stopping = ElementHandle::find_by_element_id(&ui, "ChatPane::parent-stop-menu-item")
        .next()
        .expect("Stopping menu item");
    assert_eq!(stopping.accessible_label().as_deref(), Some("Stopping…"));
    assert_eq!(stopping.accessible_enabled(), Some(false));
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::stop-all-action")
            .next()
            .and_then(|item| item.accessible_enabled()),
        Some(true)
    );
}

fn file_drop_uses_the_draft_insertion_point() {
    use i_slint_core::input::BackendDragEvent;
    use i_slint_core::items::{AllowedDragActions, DragAction, DropEvent};

    let dir = scratch();
    let pdf = dir.path().join("notes #1.pdf");
    let md = dir.path().join("notes.md");
    std::fs::write(&pdf, "%PDF-1.4").unwrap();
    std::fs::write(&md, "# Notes").unwrap();
    let mut controller = Controller::load(None, fixture());
    controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, _bridge) = window(controller);
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("composer");
    input.mock_single_click(PointerEventButton::Left);
    type_text(&ui, "before after");
    for _ in 0..6 {
        key_event(&ui, Key::LeftArrow.into(), true);
        key_event(&ui, Key::LeftArrow.into(), false);
    }

    let mut event = DropEvent::default();
    event.position = LogicalPosition::new(650.0, 500.0);
    event.data.set_file_paths([pdf, md]);
    event.proposed_action = DragAction::Move;
    let allowed = AllowedDragActions {
        copy: true,
        move_: true,
        link: false,
    };
    let window = WindowInner::from_pub(ui.window());
    ui.set_new_thread_open(true);
    assert_eq!(
        window.process_drag_event(BackendDragEvent::Move {
            event: event.clone(),
            allowed
        }),
        None
    );
    ui.set_new_thread_open(false);
    assert_eq!(
        window.process_drag_event(BackendDragEvent::Move {
            event: event.clone(),
            allowed
        }),
        Some(DragAction::Copy)
    );
    assert_eq!(
        window.process_drag_event(BackendDragEvent::Drop { event, allowed }),
        Some(DragAction::Copy)
    );
    assert_eq!(ui.get_draft_attachments().row_count(), 2);
    assert_eq!(
        ui.get_draft_text(),
        "before [file 1: notes #1.pdf] [file 2: notes.md] after"
    );
}

// Run with a disposable display/clipboard. The clipboard backend is real
// even though Slint dispatches the keyboard events through its test backend.
fn clipboard_file_and_screenshot_attachments() {
    use akerflux::domain::AttachmentContent;
    let dir = scratch();
    let path = dir.path().join("sample #1.pdf");
    std::fs::write(&path, "%PDF-1.4").expect("synthetic PDF");
    let log_path = dir.path().join("prompt.log");
    let launch = {
        let log_path = log_path.clone();
        Arc::new(move |_| {
            Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture"))
                .args(["--mode", "cancel", "--marker-file"])
                .arg(log_path.as_os_str()))
        })
    };
    let mut controller = Controller::load(None, launch);
    let thread = controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    pump_until(&bridge, &ui, |_| ui.get_chat_activity().is_empty());

    let mut clipboard = arboard::Clipboard::new().expect("disposable clipboard");
    clipboard
        .set()
        .file_list(&[&path])
        .expect("copy the PDF path");
    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .expect("composer input");
    input.mock_single_click(PointerEventButton::Left);
    type_text(&ui, "See the PDF:");
    shortcut(&ui, 'v', false);
    assert_eq!(ui.get_draft_attachments().row_count(), 1);
    assert!(ui.get_draft_text().contains("[file 1: sample #1.pdf]"));

    type_text(&ui, "then compare");
    clipboard
        .set_image(arboard::ImageData {
            width: 2,
            height: 1,
            bytes: vec![255, 0, 0, 255, 0, 255, 0, 255].into(),
        })
        .expect("copy synthetic screenshot");
    shortcut(&ui, 'v', false);
    assert_eq!(ui.get_draft_attachments().row_count(), 2);
    assert!(ui.get_draft_text().ends_with("[image 2] "));
    ElementHandle::find_by_element_id(&ui, "ChatPane::remove-attachment")
        .nth(1)
        .expect("Remove image button")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_draft_attachments().row_count(), 1);
    assert!(!ui.get_draft_text().contains("[image 2]"));
    shortcut(&ui, 'v', false);
    type_text(&ui, "\n");
    wait_for_turns(&bridge, &ui, thread, 1);
    assert_eq!(ui.get_draft_attachments().row_count(), 0);
    let controller = bridge.controller.borrow();
    let message = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .find(|message| message.kind == MessageKind::User)
        .expect("sent attachments");
    assert!(message.text.contains("then compare [image 3]"));
    assert_eq!(message.attachments.len(), 2);
    assert!(
        matches!(&message.attachments[0].content, AttachmentContent::File(file) if file == &path)
    );
    assert!(matches!(
        message.attachments[1].content,
        AttachmentContent::Image(_)
    ));
    let log = std::fs::read_to_string(log_path).expect("fixture log");
    assert!(
        log.lines()
            .any(|line| line == "prompt-blocks:text,resource_link,text,image,text")
    );
    assert!(
        log.lines()
            .any(|line| line.ends_with("/sample%20%231.pdf:application/pdf"))
    );
}

fn composer_long_text_attachment() {
    use akerflux::domain::AttachmentContent;
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture());
    let other = controller.create_thread(AgentId::OpenCode, dir.path());
    let thread = controller.create_thread(AgentId::OpenCode, dir.path());
    assert!(controller.send(thread, "cancel me"));
    let (ui, bridge) = window(controller);
    pump_until(&bridge, &ui, |controller| {
        controller
            .thread(thread)
            .unwrap()
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::Agent)
    });
    assert!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::activity-column")
            .next()
            .is_some()
    );
    let input = ElementHandle::find_by_element_id(&ui, "ChatPane::input")
        .next()
        .unwrap();
    input.mock_single_click(PointerEventButton::Left);
    type_text(&ui, "до XX после");
    for _ in 0..6 {
        key_event(&ui, Key::LeftArrow.into(), true);
        key_event(&ui, Key::LeftArrow.into(), false);
    }
    key_event(&ui, Key::Shift.into(), true);
    for _ in 0..2 {
        key_event(&ui, Key::LeftArrow.into(), true);
        key_event(&ui, Key::LeftArrow.into(), false);
    }
    key_event(&ui, Key::Shift.into(), false);

    let pasted = "Long context\n".repeat(26);
    WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .set_clipboard_text(&pasted, Clipboard::DefaultClipboard);
    shortcut(&ui, 'v', false);
    assert_eq!(ui.get_draft_text().as_str(), "до [Long context] после");
    assert_eq!(ui.get_draft_attachments().row_count(), 1);
    assert_eq!(
        input.accessible_value().as_deref(),
        Some("до [Long context] после")
    );

    bridge.controller.borrow_mut().select(other);
    bridge.refresh(&ui);
    assert_eq!(ui.get_draft_text().as_str(), "");
    assert_eq!(ui.get_draft_attachments().row_count(), 0);
    bridge.controller.borrow_mut().select(thread);
    bridge.refresh(&ui);
    assert_eq!(ui.get_draft_text().as_str(), "до [Long context] после");
    assert_eq!(ui.get_draft_attachments().row_count(), 1);

    let origin = input.absolute_position();
    let position = slint::LogicalPosition::new(
        origin.x + input.size().width - 12.0,
        origin.y + input.size().height / 2.0,
    );
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    type_text(&ui, "\n");
    bridge.save().unwrap();
    assert!(ui.get_draft_text().is_empty());
    assert_eq!(ui.get_draft_attachments().row_count(), 0);
    let state = store.load().expect("stored queue");
    let queued = &state
        .threads
        .iter()
        .find(|row| row.id == thread)
        .unwrap()
        .queue[0];
    assert_eq!(queued.text, "до [Long context] после");
    assert!(
        matches!(&queued.attachments[0].content, AttachmentContent::Text(text) if text.as_ref() == pasted)
    );
}

fn right_panel_fills_the_window() {
    let controller = Controller::load(None, fixture());
    let (ui, _bridge) = window(controller);
    ui.set_right_tab(1);

    for (tab, pane) in [(1, "GitPane"), (2, "DiffPane")] {
        ui.set_right_tab(tab);
        for width in [810.0, 960.0, 1480.0, 1800.0] {
            ui.window().set_size(LogicalSize::new(width, 900.0));
            let chat = ElementHandle::find_by_element_type_name(&ui, "ChatPane")
                .next()
                .expect("chat pane");
            let right = ElementHandle::find_by_element_type_name(&ui, pane)
                .next()
                .expect("right pane");
            let chat_size = chat.size();
            let diff_position = right.absolute_position();
            let diff_size = right.size();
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
    ui.set_right_tab(1);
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

    let long = format!("\n first\n\n{}", "long-input".repeat(4096));
    assert!(ui.invoke_send(long.clone().into()));
    assert!(ui.invoke_send("second".into()));
    bridge.refresh(&ui);
    assert_eq!(ui.get_queue().row_count(), 2);
    assert_eq!(ui.get_queue().row_data(0).expect("queued row").text, long);
    let preview = ui.get_queue().row_data(0).expect("queued row").preview;
    assert!(preview.starts_with("first long-input") && preview.ends_with('…'));
    ui.window().set_size(LogicalSize::new(810.0, 700.0));
    let viewport = ElementHandle::find_by_element_id(&ui, "ChatPane::queue-viewport")
        .next()
        .expect("queue viewport");
    let previews =
        ElementHandle::find_by_element_id(&ui, "QueueRow::queue-preview").collect::<Vec<_>>();
    assert_eq!(previews.len(), 2);
    let first_offset = previews[0].absolute_position().y - viewport.absolute_position().y;
    for index in 0..6 {
        assert!(ui.invoke_send(format!("Extra queued message {index}").into()));
    }
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    let viewport = ElementHandle::find_by_element_id(&ui, "ChatPane::queue-viewport")
        .next()
        .expect("expanded queue viewport");
    let rows = ElementHandle::find_by_element_id(&ui, "ChatPane::queue-rows")
        .next()
        .expect("all queue rows");
    assert!(rows.size().height > viewport.size().height + 68.0);
    let scrolled_first = ElementHandle::find_by_element_id(&ui, "QueueRow::queue-preview")
        .next()
        .expect("first row before scrolling");
    let queue_position = viewport.absolute_position();
    let pointer = LogicalPosition::new(queue_position.x + 16.0, queue_position.y + 16.0);
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: pointer });
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: pointer,
        delta_x: 0.0,
        delta_y: -90.0,
    });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    assert!(
        scrolled_first.absolute_position().y < viewport.absolute_position().y - 34.0,
        "the long queue can scroll past the first row: row at {:?}, viewport at {:?}, size {:?}",
        scrolled_first.absolute_position(),
        viewport.absolute_position(),
        viewport.size()
    );
    for index in (2..8).rev() {
        ui.invoke_queue_cancel(index);
    }
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    let viewport = ElementHandle::find_by_element_id(&ui, "ChatPane::queue-viewport")
        .next()
        .expect("queue shrunk back to two rows");
    let first = ElementHandle::find_by_element_id(&ui, "QueueRow::queue-preview")
        .next()
        .expect("first preview is still present");
    assert!(
        (first.absolute_position().y - viewport.absolute_position().y - first_offset).abs() <= 1.0,
        "shrinking the queue restores the first row to its original position"
    );
    assert!(first.size().width >= 80.0, "the preview has room for text");

    let bounds = viewport.absolute_position();
    for id in [
        "send-now-button",
        "edit-queue-button",
        "cancel-queue-button",
    ] {
        let buttons =
            ElementHandle::find_by_element_id(&ui, &format!("QueueRow::{id}")).collect::<Vec<_>>();
        assert_eq!(buttons.len(), 2);
        for button in buttons {
            let position = button.absolute_position();
            let size = button.size();
            assert!(
                size.width >= 24.0 && size.height >= 24.0,
                "{id} has a usable hit area"
            );
            assert!(
                position.x >= bounds.x && position.y >= bounds.y,
                "{id} starts inside the queue viewport"
            );
            assert!(
                position.x + size.width <= bounds.x + viewport.size().width + 1.0
                    && position.y + size.height <= bounds.y + viewport.size().height + 1.0,
                "{id} stays inside the queue viewport"
            );
        }
    }

    let first_id = ui.get_queue().row_data(0).expect("first queued row").id;
    ElementHandle::find_by_element_id(&ui, "QueueRow::edit-queue-button")
        .next()
        .expect("first Edit button")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_editing_queue(), first_id);
    key_event(&ui, Key::Escape.into(), true);
    key_event(&ui, Key::Escape.into(), false);
    assert!(ui.get_editing_queue().is_empty());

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

    ElementHandle::find_by_element_id(&ui, "QueueRow::cancel-queue-button")
        .next()
        .expect("first Cancel button")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_queue().row_count(), 1);
    ElementHandle::find_by_element_id(&ui, "QueueRow::send-now-button")
        .next()
        .expect("first Send now button")
        .mock_single_click(PointerEventButton::Left);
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

fn queue_steer_button_respects_opt_in_and_capability() {
    let dir = scratch();
    let workspace = dir.path().join("steer");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let launch: LaunchProvider = Arc::new(|_agent| {
        Ok(Launch::new(env!("CARGO_BIN_EXE_acp-fixture")).args(["--mode", "steer"]))
    });
    let mut controller = Controller::load(None, launch);
    let mut setting = controller
        .agent_setting(AgentId::Codex)
        .expect("codex setting");
    setting.enabled = true;
    setting.archived = false;
    controller.upsert_agent_setting(setting);
    let thread = controller.create_thread(AgentId::Codex, workspace);
    let (ui, bridge) = window(controller);

    assert!(ui.invoke_send("first task".into()));
    pump_until(&bridge, &ui, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.messages.iter().any(|message| {
                message.kind == MessageKind::Agent && message.text.contains("working:first task")
            })
        })
    });
    assert!(ui.invoke_send("adjust plan".into()));
    bridge.refresh(&ui);
    let entry = bridge
        .controller
        .borrow()
        .thread(thread)
        .expect("thread")
        .queue[0]
        .id;
    assert!(!ui.get_queue().row_data(0).expect("queued row").can_steer);
    assert!(
        ElementHandle::find_by_element_id(&ui, "QueueRow::steer-button")
            .next()
            .is_none(),
        "off by default"
    );

    ui.invoke_agent_edited(1, "steering".into(), "1".into());
    pump_until(&bridge, &ui, |controller| {
        controller.can_steer(thread, entry)
    });
    bridge.refresh(&ui);
    assert!(ui.get_queue().row_data(0).expect("queued row").can_steer);
    let steer = ElementHandle::find_by_element_id(&ui, "QueueRow::steer-button")
        .next()
        .expect("steer button");
    steer.mock_single_click(PointerEventButton::Left);
    let row = ui.get_queue().row_data(0).expect("steering row");
    assert!(row.steering);
    assert!(!row.can_steer);
    pump_until(&bridge, &ui, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.queue.is_empty()
                && thread.messages.iter().any(|message| {
                    message.kind == MessageKind::User && message.text == "adjust plan"
                })
        })
    });
    bridge.refresh(&ui);
    assert_eq!(ui.get_queue().row_count(), 0);
    assert_eq!(
        ui.get_agent_configs()
            .row_data(1)
            .expect("codex config")
            .steering,
        true
    );
    assert!(bridge.controller.borrow_mut().stop(thread));
    pump_until(&bridge, &ui, |controller| {
        controller.thread_state(thread) == "idle"
    });
    bridge.controller.borrow_mut().shutdown();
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

fn open_first_commit_changes(ui: &AppWindow) {
    let panel = ui.global::<GitPanelModel>();
    let commit = panel.get_commits().row_data(0).expect("first commit");
    panel.invoke_action("commit-diff".into(), commit.id);
}

fn selected_workspace_git_diff() {
    let dir = scratch();
    let workspace = git_workspace(dir.path());
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    let (ui, bridge) = window(controller);
    let panel = ui.global::<GitPanelModel>();
    assert_eq!(ui.get_right_tab(), 1, "Git is the default right tab");

    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && snapshot.revision > 0)
            && panel.get_available()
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
        ElementHandle::find_by_element_type_name(&ui, "GitPane")
            .next()
            .is_some()
    );
    assert!(
        ui.get_diff_files().iter().all(|file| file.lines.row_count() == 0),
        "contents are not loaded while the Diff tab is closed"
    );
    ui.set_right_tab(2);
    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && !snapshot.summary_only)
    });
    bridge.pump(&ui);
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "DiffPane")
            .next()
            .is_some()
    );
    assert!(
        paths
            .iter()
            .any(|path| ui.invoke_diff_reference(0, 0, 0).starts_with(path))
    );
    assert!(
        ui.invoke_diff_reference(0, 0, 0)
            .ends_with(" (uncommitted changes)")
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
    assert_eq!(
        draft.trim(),
        format!(
            "{} (uncommitted changes)",
            ui.get_diff_files().row_data(0).unwrap().path.as_str()
        )
    );
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.set_right_tab(1);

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

    let stage_all = ElementHandle::find_by_element_id(&ui, "GitPane::stage-all-button")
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
    ElementHandle::find_by_element_id(&ui, "GitPane::unstage-all-button")
        .next()
        .expect("Unstage all button")
        .mock_single_click(PointerEventButton::Left);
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
    pump_until(&bridge, &ui, |_| panel.get_commit_files().row_count() == 3);
    open_first_commit_changes(&ui);
    pump_until(&bridge, &ui, |_| {
        panel.get_diff_history() && panel.get_diff_history_files().row_count() == 3
    });
    assert_eq!(ui.get_right_tab(), 2);
    assert!(panel.get_diff_history_title() == "Record workspace changes");
    assert!(!panel.get_diff_history_commit().is_empty());
    assert!(
        ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
            .next()
            .is_some()
    );
    ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
        .next()
        .expect("Close history")
        .mock_single_click(PointerEventButton::Left);
    assert!(!panel.get_diff_history());
    assert_eq!(ui.get_right_tab(), 2);

    ui.set_right_tab(1);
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
    bridge.save().expect("save state");
}

fn issue_12_git_rows_selection_discard_and_scroll() {
    const TRACKED_FILES: usize = 24;
    let dir = scratch();
    let workspace = dir.path().join("git-rows");
    std::fs::create_dir_all(&workspace).expect("workspace");
    git(&workspace, &["init", "-q", "-b", "main"]);
    let paths = (0..TRACKED_FILES)
        .map(|index| {
            let prefix = if index < 10 { "file" } else { "more" };
            workspace.join(format!("{prefix}-{index}.txt"))
        })
        .collect::<Vec<_>>();
    for path in &paths {
        std::fs::write(path, "base\n").expect("file");
    }
    git(&workspace, &["add", "-A"]);
    git(&workspace, &["commit", "-q", "-m", "Initial"]);
    for (index, path) in paths.iter().enumerate() {
        let body = (0..12)
            .map(|line| format!("changed {index} {line}\n"))
            .collect::<String>();
        std::fs::write(path, body).expect("changed file");
    }
    std::fs::write(workspace.join("notes.txt"), "untracked\n").expect("untracked");
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    let (ui, bridge) = window(controller);
    let panel = ui.global::<GitPanelModel>();
    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && snapshot.files.len() > TRACKED_FILES)
            && panel.get_available()
            && panel.get_unstaged().row_count() == TRACKED_FILES + 1
    });
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.show().expect("show Git panel");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    assert_eq!(ui.get_right_tab(), 1);
    assert_eq!(panel.get_selected_count(), 0);

    let checkbox = ElementHandle::find_by_accessible_label(&ui, "Select file-1.txt")
        .next()
        .expect("file checkbox");
    checkbox.invoke_accessible_default_action();
    assert_eq!(panel.get_selected_count(), 1);
    assert_eq!(ui.get_right_tab(), 1, "the checkbox must not open File Diff");
    assert!(panel.get_selected_file().is_empty());
    let checked = |path: &str| {
        panel
            .get_unstaged()
            .iter()
            .find(|row| row.path == path)
            .is_some_and(|row| row.checked)
    };
    assert!(checked("file-1.txt"));
    assert!(!checked("file-0.txt"));
    ElementHandle::find_by_accessible_label(&ui, "Select file-3.txt")
        .next()
        .expect("second file checkbox")
        .invoke_accessible_default_action();
    assert_eq!(panel.get_selected_count(), 2);

    ElementHandle::find_by_accessible_label(&ui, "Toggle changes")
        .next()
        .expect("changes group toggle")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_right_tab(), 1, "a group header must not open File Diff");
    assert_eq!(panel.get_unstaged().row_count(), TRACKED_FILES + 1);
    ElementHandle::find_by_accessible_label(&ui, "Toggle changes")
        .next()
        .expect("changes group toggle")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_right_tab(), 1);

    std::fs::write(workspace.join("extra.txt"), "later\n").expect("extra file");
    panel.invoke_action("refresh".into(), "".into());
    pump_until(&bridge, &ui, |_| {
        panel.get_unstaged().row_count() == TRACKED_FILES + 2 && !panel.get_loading()
    });
    assert_eq!(
        panel.get_selected_count(),
        2,
        "selection survives refresh"
    );
    assert!(checked("file-1.txt"));
    assert!(checked("file-3.txt"));
    assert!(!checked("extra.txt"));

    ElementHandle::find_by_element_id(&ui, "GitPane::discard-selected-button")
        .next()
        .expect("Discard Selected")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(panel.get_dialog_title(), "Discard changes?");
    assert!(panel.get_dialog_danger());
    assert!(std::fs::read_to_string(workspace.join("file-1.txt"))
        .unwrap()
        .contains("changed"));
    panel.invoke_action("cancel".into(), "".into());
    assert_eq!(panel.get_selected_count(), 2, "cancel keeps the selection");
    ElementHandle::find_by_element_id(&ui, "GitPane::discard-selected-button")
        .next()
        .expect("Discard Selected")
        .mock_single_click(PointerEventButton::Left);
    panel.invoke_action("confirm".into(), "".into());
    pump_until(&bridge, &ui, |_| {
        !panel.get_busy() && !panel.get_loading()
            && panel.get_selected_count() == 0
            && panel.get_unstaged().row_count() == TRACKED_FILES
    });
    assert_eq!(
        std::fs::read_to_string(workspace.join("file-1.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("file-3.txt")).unwrap(),
        "base\n"
    );
    assert!(
        std::fs::read_to_string(workspace.join("file-0.txt"))
            .unwrap()
            .contains("changed"),
        "unchecked files stay changed"
    );

    // Scrolling the Git list survives a round trip to File Diff.
    let first_row = ElementHandle::find_by_accessible_label(&ui, "file-0.txt")
        .next()
        .expect("first row");
    let changes_list = ElementHandle::find_by_element_id(&ui, "GitPane::changes-list")
        .next()
        .expect("Changes list");
    let position = changes_list.absolute_position();
    assert!(changes_list.size().height > 500.0);
    let pointer = LogicalPosition::new(position.x + 120.0, position.y + 400.0);
    let first_before = first_row.absolute_position().y;
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: pointer });
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: pointer,
        delta_x: 0.0,
        delta_y: -120.0,
    });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    let scrolled_y = first_row.absolute_position().y;
    assert!(
        scrolled_y < first_before - 40.0,
        "the Git list scrolled: {first_before} -> {scrolled_y}"
    );
    let anchor_y = ElementHandle::find_by_accessible_label(&ui, "file-4.txt")
        .next()
        .expect("visible row after scrolling")
        .absolute_position()
        .y;
    let key = panel
        .get_unstaged()
        .iter()
        .find(|row| row.path == "file-4.txt")
        .expect("file-4 row")
        .key;
    panel.invoke_action("file".into(), key.clone());
    assert_eq!(ui.get_right_tab(), 2);
    assert_eq!(panel.get_selected_file(), key);
    assert_eq!(panel.get_diff_reveal_path(), "file-4.txt");
    ui.set_right_tab(1);
    bridge.pump(&ui);
    bridge.pump(&ui);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    assert_eq!(ui.get_right_tab(), 1);
    let restored_y = ElementHandle::find_by_accessible_label(&ui, "file-4.txt")
        .next()
        .expect("visible row after return")
        .absolute_position()
        .y;
    assert!(
        (restored_y - anchor_y).abs() <= 1.5,
        "Git scroll position survives the round trip: {anchor_y} -> {restored_y}"
    );

    // Opening a row scrolls File Diff to that file, while headers do not open it.
    std::fs::write(workspace.join("notes.txt"), "updated for the diff refresh\n")
        .expect("edit a different diff file");
    let revision_before_open = bridge
        .controller
        .borrow()
        .diff_snapshot(thread)
        .unwrap()
        .revision;
    panel.invoke_action("file".into(), key.clone());
    assert_eq!(ui.get_right_tab(), 2);
    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && !snapshot.summary_only)
    });
    bridge.pump(&ui);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    let list = ElementHandle::find_by_element_id(&ui, "DiffPane::file-list")
        .next()
        .expect("File Diff list");
    let list_top = list.absolute_position().y;
    let target = ElementHandle::find_by_accessible_label(&ui, "Toggle file-4.txt")
        .next()
        .expect("target file header");
    let target_y = target.absolute_position().y;
    assert!(
        target_y >= list_top - 1.0 && target_y <= list_top + list.size().height,
        "the clicked file is visible in File Diff: {target_y} outside {list_top}"
    );
    let first_file = ElementHandle::find_by_accessible_label(&ui, "Toggle file-0.txt")
        .next();
    assert!(
        first_file.is_none_or(|first| first.absolute_position().y < list_top - 20.0),
        "File Diff scrolled away from the top to reach the file"
    );
    pump_until(&bridge, &ui, |controller| {
        controller.diff_snapshot(thread).is_some_and(|snapshot| {
            !snapshot.loading && snapshot.revision != revision_before_open
        })
    });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    let refreshed_top = ElementHandle::find_by_element_id(&ui, "DiffPane::file-list")
        .next()
        .expect("refreshed File Diff list")
        .absolute_position()
        .y;
    let refreshed_target = ElementHandle::find_by_accessible_label(&ui, "Toggle file-4.txt")
        .next()
        .expect("clicked file stays visible after the diff refresh")
        .absolute_position()
        .y;
    assert!(
        ((refreshed_target - refreshed_top) - (target_y - list_top)).abs() <= 2.0,
        "File Diff jumped after the diff refresh: {target_y} at {list_top} -> {refreshed_target} at {refreshed_top}"
    );

    // Discard All confirms first and removes every remaining change.
    ui.set_right_tab(1);
    bridge.pump(&ui);
    ElementHandle::find_by_element_id(&ui, "GitPane::discard-all-button")
        .next()
        .expect("Discard All")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(panel.get_dialog_title(), "Discard changes?");
    assert!(panel.get_dialog_danger());
    panel.invoke_action("cancel".into(), "".into());
    assert!(std::fs::read_to_string(workspace.join("file-0.txt"))
        .unwrap()
        .contains("changed"));
    ElementHandle::find_by_element_id(&ui, "GitPane::discard-all-button")
        .next()
        .expect("Discard All")
        .mock_single_click(PointerEventButton::Left);
    panel.invoke_action("confirm".into(), "".into());
    pump_until(&bridge, &ui, |_| {
        !panel.get_busy() && panel.get_change_count() == 0
    });
    assert_eq!(
        std::fs::read_to_string(workspace.join("file-0.txt")).unwrap(),
        "base\n"
    );
    assert!(!workspace.join("notes.txt").exists());
    assert!(!workspace.join("extra.txt").exists());
}

fn issue_12_file_diff_history_provenance() {
    let dir = scratch();
    let workspace = dir.path().join("git-history");
    std::fs::create_dir_all(&workspace).expect("workspace");
    git(&workspace, &["init", "-q", "-b", "main"]);
    let base = (0..18)
        .map(|line| format!("old line {line}\n"))
        .collect::<String>();
    for name in ["alpha.txt", "beta.txt", "gamma.txt", "work.txt"] {
        std::fs::write(workspace.join(name), &base).expect("base file");
    }
    git(&workspace, &["add", "-A"]);
    git(&workspace, &["commit", "-q", "-m", "Initial"]);
    for (index, name) in ["alpha.txt", "beta.txt", "gamma.txt"].iter().enumerate() {
        let body = (0..18)
            .map(|line| format!("new line {index} {line}\n"))
            .collect::<String>();
        std::fs::write(workspace.join(name), body).expect("commit file");
    }
    git(&workspace, &["add", "-A"]);
    git(&workspace, &["commit", "-q", "-m", "Fix queue delivery"]);
    let full_hash = {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&workspace)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("hash");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    std::fs::write(
        workspace.join("work.txt"),
        (0..8)
            .map(|line| format!("working {line}\n"))
            .collect::<String>(),
    )
    .expect("working change");
    let mut controller = Controller::load(None, fixture());
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    let (ui, bridge) = window(controller);
    let panel = ui.global::<GitPanelModel>();
    pump_until(&bridge, &ui, |controller| {
        controller
            .diff_snapshot(thread)
            .is_some_and(|snapshot| !snapshot.loading && !snapshot.files.is_empty())
            && panel.get_available()
    });
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.show().expect("show Git history");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    let work_reference = ui.invoke_diff_reference(0, 0, 0);
    assert!(
        work_reference.ends_with(" (uncommitted changes)"),
        "{work_reference}"
    );
    assert!(!work_reference.contains("commit "));

    ElementHandle::find_by_element_type_name(&ui, "GitViewTab")
        .nth(1)
        .expect("History tab")
        .mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |_| panel.get_commit_files().row_count() == 3);
    // Commit click toggles the file list.
    let has_file = || {
        ElementHandle::find_by_element_type_name(&ui, "GitFileLine")
            .any(|row| row.accessible_label().as_deref() == Some("beta.txt"))
    };
    let activate_commit = || {
        ElementHandle::find_by_accessible_label(&ui, "Fix queue delivery")
            .next()
            .expect("commit row")
            .invoke_accessible_default_action();
    };
    if !has_file() {
        activate_commit();
        pump_until(&bridge, &ui, |_| has_file());
    }
    activate_commit();
    assert!(!has_file());
    activate_commit();
    pump_until(&bridge, &ui, |_| has_file());

    ElementHandle::find_by_accessible_label(&ui, "beta.txt")
        .next()
        .expect("beta commit file")
        .invoke_accessible_default_action();
    pump_until(&bridge, &ui, |_| {
        panel.get_diff_history() && panel.get_diff_history_files().row_count() == 3
    });
    assert_eq!(ui.get_right_tab(), 2);
    assert_eq!(panel.get_diff_history_commit(), full_hash);
    assert_eq!(panel.get_diff_history_title(), "Fix queue delivery");
    assert_eq!(panel.get_diff_history_branch(), "main");
    let close = ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
        .next()
        .expect("history close bar");
    let bar_y = close.absolute_position().y;
    let list = ElementHandle::find_by_element_id(&ui, "DiffPane::file-list")
        .next()
        .expect("history diff list");
    let list_top = list.absolute_position().y;
    let beta_header = ElementHandle::find_by_accessible_label(&ui, "Toggle beta.txt")
        .next()
        .expect("beta history header");
    let beta_y = beta_header.absolute_position().y;
    assert!(
        beta_y >= list_top - 1.0 && beta_y <= list_top + list.size().height,
        "commit file opens scrolled to beta: {beta_y} outside {list_top}"
    );
    let history_reference = ui.invoke_diff_reference(1, 0, 0);
    assert!(
        history_reference.contains(&format!("commit {full_hash}"))
            && history_reference.contains("branch main")
            && history_reference.contains("\"Fix queue delivery\"")
            && !history_reference.contains("uncommitted changes"),
        "{history_reference}"
    );
    let line_reference = ui.invoke_diff_annotate_reference("beta.txt:7".into());
    assert!(
        line_reference.starts_with("beta.txt:7 (commit ")
            && line_reference.contains(&full_hash)
            && line_reference.contains("branch main")
            && line_reference.contains("\"Fix queue delivery\""),
        "{line_reference}"
    );

    // The pinned history bar stays put while the diff scrolls.
    let pointer = LogicalPosition::new(
        list.absolute_position().x + 120.0,
        list.absolute_position().y + 80.0,
    );
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: pointer });
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: pointer,
        delta_x: 0.0,
        delta_y: -140.0,
    });
    assert!(
        (close.absolute_position().y - bar_y).abs() <= 1.0,
        "the history bar is pinned to the top"
    );

    // Switching tabs keeps history mode until it is closed.
    ui.set_right_tab(1);
    bridge.pump(&ui);
    assert!(panel.get_diff_history());
    ui.set_right_tab(2);
    bridge.pump(&ui);
    assert!(panel.get_diff_history());
    assert!(
        ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
            .next()
            .is_some()
    );
    ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
        .next()
        .expect("close history")
        .mock_single_click(PointerEventButton::Left);
    assert!(!panel.get_diff_history());
    assert!(
        ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
            .next()
            .is_none()
    );
    let restored_reference = ui.invoke_diff_reference(0, 0, 0);
    assert!(restored_reference.ends_with(" (uncommitted changes)"));
    assert!(!restored_reference.contains("commit "));

    // View changes opens history mode at the top of the file list.
    ui.set_right_tab(1);
    bridge.pump(&ui);
    open_first_commit_changes(&ui);
    pump_until(&bridge, &ui, |_| panel.get_diff_history());
    assert!(panel.get_diff_reveal_path().is_empty());
    assert_eq!(ui.get_right_tab(), 2);
    let first_header = ElementHandle::find_by_accessible_label(&ui, "Toggle alpha.txt")
        .next()
        .expect("first history file");
    let list = ElementHandle::find_by_element_id(&ui, "DiffPane::file-list")
        .next()
        .expect("history file list");
    assert!(
        (first_header.absolute_position().y - list.absolute_position().y).abs() < 4.0,
        "View changes opens at the top"
    );

    // Clicking a working-tree file leaves history mode.
    ui.set_right_tab(1);
    bridge.pump(&ui);
    ElementHandle::find_by_element_type_name(&ui, "GitViewTab")
        .next()
        .expect("Changes tab")
        .mock_single_click(PointerEventButton::Left);
    pump_until(&bridge, &ui, |_| panel.get_unstaged().row_count() == 1);
    ElementHandle::find_by_accessible_label(&ui, "work.txt")
        .next()
        .expect("working tree row")
        .mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_right_tab(), 2);
    assert!(!panel.get_diff_history());
    assert_eq!(panel.get_diff_reveal_path(), "work.txt");
    assert!(
        ElementHandle::find_by_element_id(&ui, "DiffPane::history-close")
            .next()
            .is_none()
    );
}

fn issue_12_not_a_repository_state() {
    let dir = scratch();
    // Keep Git from discovering the enclosing repository through the fixture.
    std::fs::write(dir.path().join(".git"), "gitdir: missing-metadata\n")
        .expect("invalid repository marker");
    let mut controller = Controller::load(None, fixture());
    controller.create_thread(AgentId::OpenCode, dir.path());
    let (ui, bridge) = window(controller);
    let panel = ui.global::<GitPanelModel>();
    pump_until(&bridge, &ui, |_| {
        panel.get_not_repository() && !panel.get_available() && !panel.get_loading()
    });
    assert_eq!(ui.get_right_tab(), 1);
}

fn file_diff_scrollbar_tracks_the_pointer() {
    let ui = AppWindow::new().expect("headless Slint window");
    ui.on_diff_annotate_reference(|reference| reference);
    ui.window().set_size(LogicalSize::new(1480.0, 900.0));
    ui.set_right_tab(2);
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    let files = Rc::new(VecModel::from(
        [67, 1, 48, 3, 16, 29, 2, 9, 3, 1]
            .into_iter()
            .enumerate()
            .map(|(index, count)| DiffFile {
                path: format!("file-{index}.txt").into(),
                body: vec!["changed"; count].join("\n").into(),
                lines: ModelRc::new(VecModel::from(
                    (1..=count)
                        .map(|line| DiffLine {
                            kind: 1,
                            new_no: line.to_string().into(),
                            text: "changed".into(),
                            ..Default::default()
                        })
                        .collect::<Vec<_>>(),
                )),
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
    viewport.scroll(0.0, -180.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    let header = element("FileSection::header");
    assert!((header.absolute_position().y - view_top).abs() <= 1.0);
    let header_ask = element("FileSection::ask-button");
    header_ask.mock_single_click(PointerEventButton::Left);
    assert_eq!(ui.get_draft_text().as_str(), "file-0.txt ");
    let visible_row = ElementHandle::find_by_element_type_name(&ui, "DiffRow")
        .find(|row| row.absolute_position().y >= view_top + header.size().height + 2.0)
        .expect("visible row in the scrolled file");
    let row_position = visible_row.absolute_position();
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(row_position.x + 120.0, row_position.y + 3.0),
    });
    let ask_line = element("DiffBody::ask-line");
    let line = ask_line
        .accessible_label()
        .expect("line Ask label")
        .split_whitespace()
        .last()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(line > 1 && line <= 67);
    ask_line.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        ui.get_draft_text().as_str(),
        format!("file-0.txt file-0.txt:{line} ")
    );
    viewport.scroll(0.0, 1_000_000.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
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
    let thumb = ElementHandle::find_by_element_id(&ui, "VerticalScrollbar::thumb")
        .next()
        .expect("transcript thumb");

    let tail = transcript_bottom(&ui);
    let pointer_x = view.x + viewport.size().width / 2.0;
    let pointer_y = view.y + viewport.size().height / 2.0;
    assert!(ui.invoke_scroll_chat_wheel(pointer_x, pointer_y, 120.0));
    assert!(
        transcript_bottom(&ui) > tail + 50.0,
        "a regular wheel step moves before the animation clock advances"
    );
    assert!(ui.invoke_scroll_chat_wheel(pointer_x, pointer_y, -120.0));
    settle_transcript(&ui, &bridge);
    viewport.scroll(0.0, 4.0);
    settle_transcript(&ui, &bridge);
    assert!(
        transcript_bottom(&ui) > tail + 2.0,
        "a small wheel movement leaves the bottom while the chat is idle"
    );
    let near_bottom = visible_transcript_anchor(&ui, &viewport);
    assert!(ui.invoke_send("near the bottom".into()));
    wait_for_turns(&bridge, &ui, thread, 2);
    settle_transcript(&ui, &bridge);
    assert!(
        (visible_transcript_anchor(&ui, &viewport) - near_bottom).abs() <= 1.0,
        "a small upward scroll also disables following the next reply"
    );
    let thumb_height = thumb.size().height;

    viewport.scroll(0.0, 900.0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
    settle_transcript(&ui, &bridge);
    let anchored = visible_transcript_anchor(&ui, &viewport);
    assert!((thumb.size().height - thumb_height).abs() <= 1.0);
    assert!(
        anchored.is_finite() && transcript_bottom(&ui) > view_bottom,
        "the transcript scrolled away from the bottom"
    );

    assert!(ui.invoke_send("anchor".into()));
    wait_for_turns(&bridge, &ui, thread, 3);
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
    wait_for_turns(&bridge, &ui, thread, 4);
    settle_transcript(&ui, &bridge);
    let view = viewport.absolute_position();
    let view_bottom = view.y + viewport.size().height;
    assert!(
        (transcript_bottom(&ui) - (view_bottom - 34.0)).abs() <= 4.0,
        "streaming follows the tail while the user is at the bottom"
    );
}

fn transcript_wheel_steps_accumulate_distance() {
    let (ui, _bridge) = window(Controller::load(None, fixture()));
    ui.window().set_size(LogicalSize::new(1360.0, 720.0));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "wheel-test".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    let text = "A line of chat history\n".repeat(150);
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        kind: ItemKind::Notice,
        text: text.into(),
        ..Default::default()
    }])));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    let viewport = transcript_viewport(&ui);
    let view = viewport.absolute_position();
    let x = view.x + viewport.size().width / 2.0;
    let y = view.y + viewport.size().height / 2.0;
    assert!(ui.invoke_scroll_chat_wheel(x, y, 100000.0));
    let start = transcript_bottom(&ui);
    assert!(!ui.invoke_scroll_chat_wheel(view.x - 2.0, y, -120.0));
    for (count, delta) in [(1, 120.0), (4, 30.0), (8, 15.0)] {
        for _ in 0..count {
            assert!(ui.invoke_scroll_chat_wheel(x, y, -delta));
        }
    }
    let after = transcript_bottom(&ui);
    assert!((start - after - 360.0).abs() <= 1.0);
    assert!(ui.invoke_scroll_chat_wheel(x, y, 360.0));
    assert!((transcript_bottom(&ui) - start).abs() <= 1.0);
}

fn streaming_transcript_reserves_tail_height() {
    let (ui, _bridge) = window(Controller::load(None, fixture()));
    ui.window().set_size(LogicalSize::new(1200.0, 700.0));
    ui.global::<Settings>().set_text_spacing_percent(160);
    let threads = Rc::new(VecModel::from(vec![Thread {
        id: "streaming".into(),
        running: true,
        state: "running".into(),
        ..Default::default()
    }]));
    ui.set_threads(ModelRc::from(threads.clone()));
    ui.set_current_thread(0);

    let reply = |text| ChatItem {
        id: "streaming-reply".into(),
        kind: ItemKind::Agent,
        blocks: ModelRc::new(VecModel::from(vec![MarkdownBlock {
            kind: "paragraph".into(),
            rich_text: slint::StyledText::from_plain_text(text),
            ..Default::default()
        }])),
        ..Default::default()
    };
    let items = Rc::new(VecModel::from(vec![reply("One line")]));
    ui.set_items(ModelRc::from(items.clone()));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    let item = ElementHandle::find_by_element_type_name(&ui, "AgentMessage")
        .next()
        .expect("streaming reply");
    let reserved = item.size().height;

    items.set_row_data(0, reply("One line\nTwo lines"));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    assert!((item.size().height - reserved).abs() <= 1.0);

    items.set_row_data(0, reply("One line\nTwo lines\nThree lines"));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    let expanded = item.size().height;
    assert!(expanded > reserved);

    let mut thread = threads.row_data(0).expect("streaming thread");
    thread.running = false;
    thread.state = "idle".into();
    threads.set_row_data(0, thread);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    assert!(item.size().height < expanded);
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

    let blocks = || {
        // User prompts now render through MarkdownText too; the agent rows
        // follow the first user bubble.
        ElementHandle::find_by_element_type_name(&ui, "MarkdownText")
            .skip(1)
            .collect::<Vec<_>>()
    };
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
    let tail_offset = transcript_bottom(&ui) - (view.y + viewport.size().height - 34.0);
    assert!(
        tail_offset.abs() <= 4.0,
        "the bottom stays reachable after scrolling through a large transcript: {tail_offset}px from the tail"
    );
}

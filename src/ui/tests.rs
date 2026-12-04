use super::connectors::login_status;
use super::transcript::{TRANSCRIPT_CACHE_LIMIT, chat_item, markdown_blocks, styled_text};
use super::*;
use crate::agents;
use crate::domain::{Message, MessageId, ToolStatus};
use std::sync::Arc;

#[cfg(all(target_os = "linux", feature = "wayland-file-drop"))]
#[test]
fn qt_zoom_keeps_text_layout_and_painting_at_the_same_scale() {
    let Some(snapshot) = std::env::var_os("AKERFLUX_TEST_QT_SNAPSHOT") else {
        return;
    };
    use i_slint_backend_testing::ElementHandle;
    use slint::LogicalSize;

    slint::BackendSelector::new()
        .backend_name("qt".into())
        .select()
        .unwrap();
    let ui = AppWindow::new().unwrap();
    crate::ui_scale::init(&ui, 135, true);
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    let items = Rc::new(VecModel::from(vec![
        ChatItem {
            kind: ItemKind::Tool,
            title: "Test command".into(),
            status: "ok".into(),
            ..Default::default()
        },
        ChatItem {
            kind: ItemKind::Thinking,
            text: "First line\nSecond line\nThird line\nFourth line\nLast thought with descenders gyp.".into(),
            thinking_overridden: true,
            ..Default::default()
        },
        chat_item(&Message::new(
            MessageId::new(1),
            None,
            MessageKind::Agent,
            "The same zoom applies to **formatted text**, [links](https://example.com) and `inline code`. Gridded geometry guides glyph placement. ".repeat(3),
        )),
    ]));
    ui.set_items(ModelRc::from(items.clone()));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Test conversation".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    assert_eq!(ui.window().scale_factor(), 1.0);
    assert_eq!(ui.global::<Settings>().get_content_zoom(), 1.35);

    let composer = ElementHandle::find_by_element_id(&ui, "ChatPane::composer-viewport")
        .next()
        .expect("composer");
    ui.set_draft_text("First line\n\nThird line".into());
    let height = composer.size().height;
    ui.set_draft_text("First line\n\nThird line\nLast line with descenders gyp.".into());
    assert!(composer.size().height > height);

    let thinking_height = || {
        ElementHandle::find_by_element_type_name(&ui, "Thinking")
            .next()
            .expect("thinking block")
            .size()
            .height
    };
    ui.window().take_snapshot().expect("collapsed Qt frame");
    let collapsed_height = thinking_height();
    let mut expanded = items.row_data(1).unwrap();
    expanded.thinking_expanded = true;
    items.set_row_data(1, expanded);
    let image = ui.window().take_snapshot().expect("Qt snapshot");
    image::save_buffer(
        snapshot,
        image.as_bytes(),
        image.width(),
        image.height(),
        image::ColorType::Rgba8,
    )
    .expect("save Qt render");
    assert!(thinking_height() > collapsed_height);
}

#[cfg(akerflux_qt_wheel)]
#[test]
fn qt_native_chat_wheel_counts_full_and_fractional_detents() {
    if std::env::var_os("AKERFLUX_TEST_NATIVE_WHEEL").is_none() {
        return;
    }
    use i_slint_backend_testing::ElementHandle;
    use std::{cell::Cell, time::Instant};

    slint::BackendSelector::new()
        .backend_name("qt".into())
        .select()
        .unwrap();
    let ui = AppWindow::new().unwrap();
    crate::ui_scale::init(&ui, 100, true);
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "native-wheel".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        kind: ItemKind::Notice,
        text: "Scrolling history\n".repeat(150).into(),
        ..Default::default()
    }])));
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1260.0, 840.0));
    ui.show().unwrap();
    let row = ElementHandle::find_by_element_id(&ui, "TranscriptRow::transcript-row")
        .next()
        .expect("transcript row");
    let distance = Rc::new(Cell::new(0.0));
    let ready = Instant::now();
    let timer = Timer::default();
    let expected_distance = 324.0;
    {
        let ui = ui.as_weak();
        let distance = distance.clone();
        let start = Cell::new(None);
        let positioned = Cell::new(false);
        timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            if let Some(y) = start.get() {
                let moved: f32 = y - row.absolute_position().y;
                if (moved - distance.replace(moved)).abs() >= 1.0 {
                    println!("native wheel distance {moved}");
                }
                if moved >= expected_distance || ready.elapsed() > Duration::from_secs(12) {
                    slint::quit_event_loop().unwrap();
                }
            } else if !positioned.get() && ready.elapsed() >= Duration::from_millis(150) {
                let ui = ui.unwrap();
                assert!(ui.invoke_scroll_chat_wheel(700.0, 500.0, 100000.0));
                positioned.set(true);
            } else if positioned.get() && ready.elapsed() >= Duration::from_millis(300) {
                start.set(Some(row.absolute_position().y));
                println!("ready for native wheel events");
            }
        });
    }
    slint::run_event_loop().unwrap();
    assert!((distance.get() - expected_distance).abs() <= 1.0);
}

#[test]
fn queue_snapshots_compare_stable_ids_and_text() {
    let queue = QueueEntry {
        id: crate::domain::QueueEntryId::new(1),
        text: "one".into(),
        screenshots: Vec::new(),
        attachments: Vec::new(),
    };
    let other = QueueEntry {
        id: crate::domain::QueueEntryId::new(2),
        text: "two".into(),
        screenshots: Vec::new(),
        attachments: Vec::new(),
    };
    let model = VecModel::default();
    assert!(queue_matches(&model, &[]));
    model.set_vec(vec![queue_row(&queue), queue_row(&other)]);
    assert!(queue_matches(&model, &[queue.clone(), other.clone()]));
    assert!(!queue_matches(&model, &[other.clone(), queue.clone()]));
    assert!(!queue_matches(
        &model,
        &[
            queue,
            QueueEntry {
                text: "edited".into(),
                ..other
            },
        ]
    ));
}

#[test]
fn thread_snapshots_update_changed_rows_only() {
    let thread = Thread {
        id: "thread-1".into(),
        title: "One".into(),
        agent: "OpenCode".into(),
        time: "".into(),
        running: false,
        workspace_editable: false,
        state: "idle".into(),
        ..Default::default()
    };
    let model = VecModel::default();
    sync_rows(&model, vec![thread.clone()]);
    sync_rows(&model, vec![thread.clone()]);
    assert_eq!(model.row_data(0), Some(thread.clone()));
    let mut running = thread;
    running.running = true;
    running.state = "running".into();
    sync_rows(&model, vec![running.clone()]);
    assert_eq!(model.row_count(), 1);
    assert_eq!(model.row_data(0), Some(running));
}

#[test]
fn spaced_markdown_items_keep_numbering_and_nested_text() {
    let blocks = markdown_blocks("5. **First**\n   - Nested\n6. Second");
    let rendered: Vec<_> = blocks
        .iter()
        .map(|block| {
            assert_eq!(block.kind, "list-item");
            i_slint_core::styled_text::get_raw_text(&block.rich_text).into_owned()
        })
        .collect();
    assert_eq!(rendered.len(), 2);
    assert!(rendered[0].starts_with("5. First"));
    assert!(rendered[0].contains("Nested"));
    assert_eq!(rendered[1], "6. Second");
}

#[test]
fn agent_messages_render_markdown_blocks_without_raw_markup() {
    let markdown = concat!(
        "**Текст**: текст.\n\n",
        "## Новости\n\n",
        "| Сегмент | Что вышло |\n",
        "| --- | --- |\n",
        "| **Desktop** | [Ryzen](https://amd.com) |"
    );
    let message = Message::new(
        crate::domain::MessageId::new(1),
        None,
        MessageKind::Agent,
        markdown.into(),
    );
    let item = chat_item(&message);
    assert_eq!(item.text, markdown);
    let blocks = item.blocks.iter().collect::<Vec<_>>();
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0].kind, "paragraph");
    assert_eq!(
        blocks[0].rich_text,
        slint::StyledText::from_markdown("**Текст**: текст.").expect("supported inline Markdown")
    );
    assert_eq!(blocks[1].kind, "heading");
    assert_eq!(blocks[1].level, 2);
    assert_eq!(
        blocks[1].rich_text,
        slint::StyledText::from_markdown("**Новости**").expect("heading")
    );
    assert_eq!(blocks[2].kind, "table");
    let rows = blocks[2].rows.iter().collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].header);
    let header = rows[0].cells.iter().collect::<Vec<_>>();
    assert_eq!(
        header[0].rich_text,
        slint::StyledText::from_markdown("**Сегмент**").expect("header")
    );
    let body = rows[1].cells.iter().collect::<Vec<_>>();
    assert_eq!(
        body[1].rich_text,
        slint::StyledText::from_markdown("[Ryzen](https://amd.com)").expect("link")
    );
}

#[test]
fn tool_details_show_the_full_command_once_and_keep_other_fields() {
    let mut message = Message::new(
        crate::domain::MessageId::new(2),
        None,
        MessageKind::Tool,
        "first line\nsecond line".into(),
    );
    message.tool = Some(crate::domain::ToolState {
        title: "Run a command".into(),
        status: ToolStatus::Completed,
        raw_input: Some(r#"{"command":"printf hello\nprintf world","cwd":"/workspace"}"#.into()),
        raw_output: Some("raw output\nwithout truncation".into()),
    });
    let item = chat_item(&message);
    assert_eq!(
        item.tool_details,
        "Input\n{\n  \"cwd\": \"/workspace\"\n}\n\nRaw output\nraw output\nwithout truncation\n\nContent\nfirst line\nsecond line"
    );
    assert_eq!(item.tool_command, "printf hello\nprintf world");
    assert_eq!(item.title, "Run a command");
}

#[test]
fn config_option_view_preserves_ids_groups_and_selection() {
    let option = crate::app::ConfigOption {
        id: "model".into(),
        label: "Model".into(),
        description: Some("Adapter model".into()),
        category: "model".into(),
        legacy_mode: false,
        legacy_model: false,
        control: ConfigControl::Select {
            current: "gpt-5".into(),
            choices: vec![
                crate::app::ConfigChoice {
                    value: "claude-sonnet".into(),
                    label: "Claude Sonnet".into(),
                    group: "Anthropic".into(),
                },
                crate::app::ConfigChoice {
                    value: "gpt-5".into(),
                    label: "GPT-5".into(),
                    group: "OpenAI".into(),
                },
                crate::app::ConfigChoice {
                    value: "gpt-5-mini".into(),
                    label: "GPT-5 mini".into(),
                    group: "OpenAI".into(),
                },
            ],
        },
    };
    let view = config_option(&option);
    assert_eq!(view.id, "model");
    assert_eq!(view.label, "Model");
    assert_eq!(view.category, "model");
    assert_eq!(view.description, "Adapter model");
    assert_eq!(view.current_index, 1);
    assert_eq!(view.value, "gpt-5");
    assert_eq!(view.value_label, "GPT-5");
    assert_eq!(
        view.values.iter().collect::<Vec<_>>(),
        ["claude-sonnet", "gpt-5", "gpt-5-mini"]
    );
    assert_eq!(
        view.groups.iter().collect::<Vec<_>>(),
        ["Anthropic", "OpenAI", "OpenAI"]
    );
    assert_eq!(view.group_count, 2);
}

#[test]
fn edit_submission_releases_the_shared_controller_borrow() {
    let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::load(
        None,
        Arc::new(agents::launch_for),
    )));
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, "/workspace");
    let submission = submit_edit(
        &controller,
        thread,
        "Renamed".into(),
        AgentId::OpenCode,
        false,
    );
    assert!(submission.result.is_ok());
    assert!(!submission.pending);
    assert!(submission.error.is_none());
    assert_eq!(
        controller.borrow().thread(thread).expect("thread").title,
        "Renamed"
    );
}

#[test]
fn edit_dialog_stays_open_until_a_submitted_target_commits() {
    let mut controller = Controller::load(None, Arc::new(agents::launch_for));
    let thread = controller.create_thread(AgentId::OpenCode, "/workspace");
    assert!(
        !edit_change_committed(&controller, thread, None),
        "opening the dialog must not close it"
    );
    assert!(edit_change_committed(
        &controller,
        thread,
        Some(AgentId::OpenCode)
    ));
    assert!(
        !edit_change_committed(&controller, thread, Some(AgentId::Codex)),
        "a prepared CLI change closes only after the binding commits"
    );
}

#[test]
fn auth_failures_are_actionable_and_env_is_not_reported() {
    let config = AgentConfig {
        id: "opencode".into(),
        ..Default::default()
    };
    let (status, detail) = login_status(
        &config,
        "session/new failed: Authentication required (-32000)",
    );
    assert_eq!(status, "login-required");
    assert!(detail.contains("opencode auth login"), "{detail}");
    let (status, _) = login_status(&config, "fixture prompt failure");
    assert_eq!(status, "failed");
}

#[test]
fn new_thread_agent_resolves_enabled_agents_by_stable_id() {
    let mut controller = Controller::load(None, Arc::new(agents::launch_for));
    let selected = controller.create_thread(AgentId::OpenCode, "/workspace");
    let configs = VecModel::from(vec![
        AgentConfig {
            id: "opencode".into(),
            name: "OpenCode".into(),
            enabled: false,
            ..Default::default()
        },
        AgentConfig {
            id: "codex".into(),
            name: "Codex".into(),
            enabled: true,
            ..Default::default()
        },
    ]);
    assert_eq!(
        new_thread_agent(&controller, &configs),
        Some(AgentId::Codex)
    );
    assert_eq!(controller.selection(), Some(selected));

    let mut settings = controller.ui_settings().clone();
    settings.default_agent = Some(AgentId::OpenCode);
    controller.set_ui_settings(settings);
    assert_eq!(
        new_thread_agent(&controller, &configs),
        Some(AgentId::Codex),
        "a disabled default is ignored"
    );

    let mut opencode = configs.row_data(0).expect("OpenCode config");
    opencode.enabled = true;
    configs.set_row_data(0, opencode);
    let mut settings = controller.ui_settings().clone();
    settings.default_agent = Some(AgentId::Codex);
    controller.set_ui_settings(settings);
    assert_eq!(
        new_thread_agent(&controller, &configs),
        Some(AgentId::Codex),
        "the enabled default wins over the current thread"
    );
}

#[test]
fn diff_references_follow_the_displayed_snapshot() {
    let lines = vec![
        DiffLine {
            kind: 3,
            old_no: "".into(),
            new_no: "".into(),
            text: "@@ -10,3 +10,4 @@".into(),
        },
        DiffLine {
            kind: 0,
            old_no: "10".into(),
            new_no: "10".into(),
            text: "context".into(),
        },
        DiffLine {
            kind: 2,
            old_no: "11".into(),
            new_no: "".into(),
            text: "removed".into(),
        },
        DiffLine {
            kind: 1,
            old_no: "".into(),
            new_no: "11".into(),
            text: "added".into(),
        },
        DiffLine {
            kind: 1,
            old_no: "".into(),
            new_no: "12".into(),
            text: "added too".into(),
        },
    ];
    let body = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let file = DiffFile {
        path: "src/snapshot.rs".into(),
        added: 2,
        removed: 1,
        body: body.clone().into(),
        lines: ModelRc::new(VecModel::from(lines)),
        collapsed: false,
    };
    assert_eq!(
        diff_reference(Some(&file), 0, 0),
        "src/snapshot.rs:10-12",
        "whole-file references cover the displayed snapshot"
    );
    let start = body.find("added").expect("first added line");
    let end = body.find("added too").expect("second added line") + "added too".len();
    assert_eq!(
        diff_reference(Some(&file), start as i32, end as i32),
        "src/snapshot.rs:11-12"
    );
    assert_eq!(diff_reference(None, 0, 0), "");
}

#[test]
fn truncated_diffs_are_visible_with_files_and_without_them() {
    let file = crate::git_diff::DiffFile {
        path: "src/truncated.rs".into(),
        added: 0,
        removed: 0,
        lines: Vec::new(),
        body: String::new(),
        binary: false,
        truncated: false,
    };
    let snapshot = DiffSnapshot {
        branch: "main".into(),
        files: vec![file],
        error: None,
        truncated: true,
        loading: false,
        revision: 1,
    };
    assert_eq!(diff_status(Some(&snapshot)), "Changes truncated");
    let snapshot = DiffSnapshot {
        truncated: false,
        ..snapshot
    };
    assert_eq!(diff_status(Some(&snapshot)), "");
    let snapshot = DiffSnapshot {
        files: Vec::new(),
        truncated: true,
        ..snapshot
    };
    assert_eq!(diff_status(Some(&snapshot)), "Changes truncated");
}

#[cfg(unix)]
#[test]
fn service_api_publishes_desktop_controller_changes() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp/akerflux-acp/09-local-api-cli/unit");
    std::fs::create_dir_all(&root).expect("test root");
    let dir = tempfile::Builder::new()
        .prefix("service-api-")
        .tempdir_in(root)
        .expect("temporary profile");
    let profile = crate::api::Profile::new(dir.path());
    let server = crate::api::ApiServer::start(&profile).expect("start host");
    let api: Shared<Option<crate::api::ApiServer>> = Rc::new(RefCell::new(Some(server)));
    let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::production(None)));

    service_api(&api, &controller);
    let baseline = api.borrow().as_ref().expect("host").event_sequence();

    let mut settings = controller.borrow().ui_settings().clone();
    settings.theme = "ember".into();
    assert!(controller.borrow_mut().set_ui_settings(settings));

    let (changed, stopped) = service_api(&api, &controller);
    assert!(!changed, "no API request changed the controller");
    assert!(!stopped);
    let published = api.borrow().as_ref().expect("host").event_sequence();
    assert_eq!(
        published,
        baseline + 1,
        "a controller-only change must publish one event"
    );
}

#[test]
fn autosave_persists_a_dirty_controller() {
    let root =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/03-live-chat");
    std::fs::create_dir_all(&root).expect("test root");
    let dir = tempfile::Builder::new()
        .prefix("autosave-")
        .tempdir_in(root)
        .expect("temporary directory");
    let store = Store::new(dir.path().join("state.json"));
    let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::load(
        Some(store.clone()),
        Arc::new(agents::launch_for),
    )));
    assert!(!save_if_dirty(&controller).expect("a clean controller is not saved"));
    controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, dir.path());
    assert!(controller.borrow().dirty());
    assert!(save_if_dirty(&controller).expect("dirty controller saves"));
    assert!(!controller.borrow().dirty());
    let (state, error) = store.load_recovering();
    assert!(error.is_none(), "saved state must load cleanly: {error:?}");
    assert_eq!(state.threads.len(), 1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TranscriptEvent {
    Changed(usize),
    Added(usize, usize),
    Removed(usize, usize),
    Reset,
}

struct TranscriptRecorder(Rc<RefCell<Vec<TranscriptEvent>>>);

impl slint::private_unstable_api::re_exports::ModelChangeListener for TranscriptRecorder {
    fn row_changed(self: std::pin::Pin<&Self>, row: usize) {
        self.0.borrow_mut().push(TranscriptEvent::Changed(row));
    }

    fn row_added(self: std::pin::Pin<&Self>, index: usize, count: usize) {
        self.0
            .borrow_mut()
            .push(TranscriptEvent::Added(index, count));
    }

    fn row_removed(self: std::pin::Pin<&Self>, index: usize, count: usize) {
        self.0
            .borrow_mut()
            .push(TranscriptEvent::Removed(index, count));
    }

    fn reset(self: std::pin::Pin<&Self>) {
        self.0.borrow_mut().push(TranscriptEvent::Reset);
    }
}

fn transcript_controller() -> Shared<Controller> {
    let launch: crate::app::LaunchProvider =
        Arc::new(|_| Err(crate::agents::LaunchError::Disabled));
    Rc::new(RefCell::new(Controller::load(None, launch)))
}

fn transcript_message(id: u64, kind: MessageKind, text: impl Into<String>) -> Message {
    Message::new(MessageId::new(id), None, kind, text.into())
}

fn record_transcript(
    model: &TranscriptModel,
) -> (
    Rc<RefCell<Vec<TranscriptEvent>>>,
    slint::private_unstable_api::re_exports::ModelChangeListenerBox<TranscriptRecorder>,
) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let listener = slint::private_unstable_api::re_exports::ModelChangeListenerBox::new(
        TranscriptRecorder(events.clone()),
    );
    model
        .model_tracker()
        .attach_peer(listener.as_ref().model_peer());
    (events, listener)
}

fn transcript_events(events: &Rc<RefCell<Vec<TranscriptEvent>>>) -> Vec<TranscriptEvent> {
    std::mem::take(&mut *events.borrow_mut())
}

fn transcript_workspace() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn transcript_model_emits_exact_lazy_row_changes() {
    let controller = transcript_controller();
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let model = TranscriptModel::new(&controller);
    let (events, _listener) = record_transcript(&model);

    controller.borrow_mut().test_seed_transcript(
        thread,
        vec![
            transcript_message(100, MessageKind::User, "first"),
            transcript_message(2, MessageKind::Agent, "**second**"),
        ],
    );
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);
    assert_eq!(model.row_count(), 2);
    assert_eq!(model.row_data(0).expect("first row").id, "message-100");
    assert_eq!(model.row_data(1).expect("second row").id, "message-2");

    controller.borrow_mut().test_insert_transcript(
        thread,
        2,
        vec![transcript_message(7, MessageKind::Thinking, "tail")],
    );
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Added(2, 1)]);
    assert_eq!(model.row_count(), 3);

    controller
        .borrow_mut()
        .test_edit_transcript(thread, MessageId::new(2), "**second streamed**");
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Changed(1)]);
    assert_eq!(
        model.row_data(1).expect("streamed row").text,
        "**second streamed**"
    );

    controller.borrow_mut().test_insert_transcript(
        thread,
        0,
        vec![transcript_message(999, MessageKind::Notice, "prefix")],
    );
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Added(0, 1)]);
    assert_eq!(
        model
            .iter()
            .map(|item| item.id.to_string())
            .collect::<Vec<_>>(),
        ["message-999", "message-100", "message-2", "message-7"],
        "numeric ID order must not replace transcript order"
    );

    controller.borrow_mut().test_insert_transcript(
        thread,
        2,
        vec![transcript_message(4, MessageKind::Plan, "middle")],
    );
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Added(2, 1)]);
    assert_eq!(
        model
            .iter()
            .map(|item| item.id.to_string())
            .collect::<Vec<_>>(),
        [
            "message-999",
            "message-100",
            "message-4",
            "message-2",
            "message-7"
        ]
    );

    controller.borrow_mut().test_edit_transcript_kind(
        thread,
        MessageId::new(7),
        MessageKind::Compacted,
        "Context compacted.",
    );
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Changed(4)]);
    assert_eq!(
        model.row_data(4).expect("compaction row").kind,
        ItemKind::Compacted
    );
}

#[test]
fn transcript_model_removes_replay_rows_from_high_indices() {
    let controller = transcript_controller();
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let model = TranscriptModel::new(&controller);
    let (events, _listener) = record_transcript(&model);
    let rows = |ids: &[u64]| {
        ids.iter()
            .map(|id| transcript_message(*id, MessageKind::Agent, format!("body {id}")))
            .collect::<Vec<_>>()
    };
    controller
        .borrow_mut()
        .test_seed_transcript(thread, rows(&[1, 2, 3, 4, 5]));
    model.reconcile(&controller.borrow(), Some(thread));
    transcript_events(&events);

    controller
        .borrow_mut()
        .test_seed_transcript(thread, rows(&[1, 3, 5]));
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(
        transcript_events(&events),
        [
            TranscriptEvent::Removed(3, 1),
            TranscriptEvent::Removed(1, 1)
        ]
    );
    assert_eq!(
        model
            .iter()
            .map(|item| item.id.to_string())
            .collect::<Vec<_>>(),
        ["message-1", "message-3", "message-5"]
    );
}

#[test]
fn transcript_model_resets_only_on_thread_switch() {
    let controller = transcript_controller();
    let first = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let second = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    controller
        .borrow_mut()
        .test_seed_transcript(first, vec![transcript_message(1, MessageKind::User, "one")]);
    controller.borrow_mut().test_seed_transcript(
        second,
        vec![transcript_message(2, MessageKind::User, "two")],
    );
    let model = TranscriptModel::new(&controller);
    let (events, _listener) = record_transcript(&model);

    model.reconcile(&controller.borrow(), Some(first));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);
    controller
        .borrow_mut()
        .test_edit_transcript(first, MessageId::new(1), "one updated");
    model.reconcile(&controller.borrow(), Some(first));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Changed(0)]);
    model.reconcile(&controller.borrow(), Some(first));
    assert!(transcript_events(&events).is_empty());

    model.reconcile(&controller.borrow(), Some(second));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);
    model.reconcile(&controller.borrow(), Some(first));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);

    model.reconcile(&controller.borrow(), None);
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);
    model.reconcile(&controller.borrow(), None);
    assert!(transcript_events(&events).is_empty());
}

#[test]
fn selecting_long_thread_opens_at_recent_messages_on_first_layout() {
    use i_slint_backend_testing::ElementHandle;
    use std::time::Duration;

    i_slint_backend_testing::init_no_event_loop();
    let controller = transcript_controller();
    let old = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let long = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    {
        let mut controller = controller.borrow_mut();
        controller.test_seed_transcript(
            old,
            vec![transcript_message(1, MessageKind::Notice, "Short chat.")],
        );
        let mut messages = (2..=4000)
            .map(|id| transcript_message(id, MessageKind::Agent, "**Earlier reply.**"))
            .collect::<Vec<_>>();
        messages.push(transcript_message(
            4001,
            MessageKind::Notice,
            "Latest message.\n".repeat(12),
        ));
        controller.test_seed_transcript(long, messages);
        controller.select(old);
    }

    let ui = AppWindow::new().unwrap();
    let bridge = AppBridge::attach(&ui, controller, Rc::new(VecModel::default()));
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));
    ui.show().unwrap();
    let rows = || ElementHandle::find_by_element_id(&ui, "TranscriptRow::transcript-row");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
    assert!(rows().count() > 0);
    let transcript = bridge.view.borrow().transcript.clone();
    let before = transcript.materializations();
    let index = bridge
        .view
        .borrow()
        .ids
        .iter()
        .position(|id| *id == long)
        .unwrap() as i32;

    ui.invoke_select_thread(index);
    i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
    let viewport = ElementHandle::find_by_element_id(&ui, "ChatPane::transcript")
        .next()
        .unwrap();
    let bottom = viewport.absolute_position().y + viewport.size().height;
    let last = rows()
        .last()
        .expect("first layout contains the latest message");
    assert!(
        last.size().height > 180.0,
        "the distinctive last row is laid out"
    );
    let tail = last.absolute_position().y + last.size().height;
    assert!(
        (tail - (bottom - 34.0)).abs() <= 4.0,
        "the latest message is aligned to the bottom on the first layout: {tail} vs {bottom}"
    );
    assert!(transcript.materializations() - before < 100);
    assert_eq!(transcript.row_count(), 4000);
}

#[test]
fn transcript_model_restores_expansion_overrides_after_cache_clear() {
    let controller = transcript_controller();
    let first = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let second = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    controller.borrow_mut().test_seed_transcript(
        first,
        vec![
            transcript_message(1, MessageKind::User, "one"),
            transcript_message(2, MessageKind::Thinking, "reasoning"),
        ],
    );
    controller.borrow_mut().test_seed_transcript(
        second,
        vec![transcript_message(3, MessageKind::User, "two")],
    );
    let model = TranscriptModel::new(&controller);
    let (events, _listener) = record_transcript(&model);
    model.reconcile(&controller.borrow(), Some(first));
    transcript_events(&events);

    assert!(model.toggle_expansion(1, "thinking", false));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Changed(1)]);
    let item = model.row_data(1).expect("thinking row");
    assert!(item.thinking_overridden);
    assert!(item.thinking_expanded);

    model.reconcile(&controller.borrow(), Some(second));
    transcript_events(&events);
    model.reconcile(&controller.borrow(), Some(first));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);
    let restored = model.row_data(1).expect("restored thinking row");
    assert!(restored.thinking_overridden);
    assert!(restored.thinking_expanded);
    assert!(!restored.tool_overridden);
}

#[test]
fn streamed_markdown_keeps_the_existing_block_model() {
    let controller = transcript_controller();
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    controller.borrow_mut().test_seed_transcript(
        thread,
        vec![transcript_message(
            1,
            MessageKind::Agent,
            "**First paragraph.**",
        )],
    );
    let model = TranscriptModel::new(&controller);
    model.reconcile(&controller.borrow(), Some(thread));
    let before = model.row_data(0).expect("first projection");

    controller.borrow_mut().test_edit_transcript(
        thread,
        MessageId::new(1),
        "**First paragraph.**\n\nSecond paragraph.\n\n## Heading",
    );
    model.reconcile(&controller.borrow(), Some(thread));
    let after = model.row_data(0).expect("updated projection");
    assert_eq!(before.blocks, after.blocks);
    assert_eq!(after.blocks.row_count(), 3);
    assert_eq!(
        after.blocks.row_data(0).unwrap().rich_text,
        styled_text("**First paragraph.**")
    );
}

#[test]
fn transcript_model_bounds_cached_items_for_large_mixed_history() {
    let controller = transcript_controller();
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let messages = (0..4000)
        .map(|index| {
            let id = index as u64 * 7 + 3;
            match index % 3 {
                0 => transcript_message(
                    id,
                    MessageKind::Agent,
                    format!("**block {index}**\n\n- wrapped content that is long enough to parse"),
                ),
                1 => transcript_message(
                    id,
                    MessageKind::Thinking,
                    format!("reasoning {index}\nwith a second line"),
                ),
                _ => {
                    let mut message =
                        transcript_message(id, MessageKind::Tool, format!("tool output {index}"));
                    message.tool = Some(crate::domain::ToolState {
                        title: format!("tool {index}"),
                        status: ToolStatus::Completed,
                        raw_input: Some(format!("{{\"index\":{index}}}")),
                        raw_output: Some(format!("raw {index}")),
                    });
                    message
                }
            }
        })
        .collect::<Vec<_>>();
    controller
        .borrow_mut()
        .test_seed_transcript(thread, messages);
    let model = TranscriptModel::new(&controller);
    let (events, _listener) = record_transcript(&model);
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(transcript_events(&events), [TranscriptEvent::Reset]);
    assert_eq!(
        controller.borrow().thread(thread).unwrap().messages.len(),
        4000
    );
    assert_eq!(model.row_count(), 4000);

    for (start, end) in [(0, 40), (1900, 1940), (3960, 4000)] {
        for row in start..end {
            let item = model.row_data(row).expect("visible row");
            assert_eq!(item.id, format!("message-{}", row as u64 * 7 + 3));
        }
        assert!(
            model.cached_len() <= TRANSCRIPT_CACHE_LIMIT,
            "materialized rows stay bounded"
        );
    }

    controller.borrow_mut().test_edit_transcript(
        thread,
        MessageId::new(1900 * 7 + 3),
        "**edited block**",
    );
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(
        transcript_events(&events),
        [TranscriptEvent::Changed(1900)],
        "an unrelated delta reports only the changed row"
    );
    let baseline = model.materializations();
    for row in 3960..4000 {
        model.row_data(row).expect("still materialized");
    }
    assert_eq!(
        model.materializations(),
        baseline,
        "cached rows are not rebuilt by unrelated updates"
    );
    assert!(
        model.cached_len() <= TRANSCRIPT_CACHE_LIMIT,
        "cache eviction keeps the working set bounded"
    );
}

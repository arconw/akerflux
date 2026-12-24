use super::connectors::login_status;
use super::transcript::{
    SegmentOptions, TRANSCRIPT_CACHE_LIMIT, chat_item, markdown_blocks, styled_text, table_columns,
    user_styled_text,
};
use super::*;
use crate::agents;
use crate::store::Store;
use crate::domain::{
    Message, MessageId, MessageOrigin, PeerDirection, PeerMessage, PeerNotice, PeerStatus,
    QueueEntryId, QueuedPeerMetadata, ThreadId, ToolStatus,
};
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
fn terminal_tab_is_created_only_for_the_fourth_segment() {
    use i_slint_backend_testing::ElementHandle;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    ui.set_right_visible(true);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.set_right_tab(0);
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    let terminal = || {
        ElementHandle::find_by_element_id(&ui, "TerminalPane::terminal-root")
            .next()
            .is_some()
    };
    assert!(
        !terminal(),
        "the agent tab must not instantiate the terminal"
    );
    ui.set_right_tab(2);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    assert!(!terminal(), "the File Diff tab must not instantiate the terminal");
    ui.set_right_tab(3);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    assert!(terminal(), "the terminal tab must instantiate the terminal");
    ui.set_right_visible(false);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    assert!(!terminal(), "a hidden right pane must drop the terminal");
    ui.set_right_visible(true);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    ui.set_right_tab(1);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    assert!(!terminal(), "the Git tab must not instantiate the terminal");
}

#[test]
fn dictation_inserts_at_the_byte_caret_without_splitting_characters() {
    let insertion = insert_at_selection("abc def", 3, 3, "XYZ ");
    assert_eq!(insertion.text.as_str(), "abcXYZ  def");
    assert_eq!(insertion.cursor, 7);

    let selection = insert_at_selection("abc def", 6, 2, ">");
    assert_eq!(selection.text.as_str(), "ab>f");
    assert_eq!(selection.cursor, 3);

    let multibyte = insert_at_selection("Привет", 4, 7, "X");
    assert_eq!(multibyte.text.as_str(), "ПрXет");
    assert_eq!(multibyte.cursor, 5);

    let clamped = insert_at_selection("ok", 99, 99, "!");
    assert_eq!(clamped.text.as_str(), "ok!");
    assert_eq!(clamped.cursor, 3);

    let invalid = insert_at_selection("ok", -4, -4, "!");
    assert_eq!(invalid.text.as_str(), "!ok");
    assert_eq!(invalid.cursor, 1);
}

#[test]
fn terminal_focus_routes_keys_and_leaves_with_the_tab() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let keys = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let keys = keys.clone();
        ui.on_terminal_key(move |text, _control, _shift, _alt, _meta| {
            keys.borrow_mut().push(text.to_string());
            true
        });
    }
    ui.set_right_visible(true);
    ui.set_right_tab(3);
    ui.window()
        .set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let press = |text: &str| {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.into() });
    };
    press("x");
    assert_eq!(keys.borrow().as_slice(), ["x"]);
    ui.set_right_tab(0);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    press("y");
    assert_eq!(
        keys.borrow().as_slice(),
        ["x"],
        "leaving the terminal tab must release keyboard focus"
    );
}

#[test]
fn queue_snapshots_compare_stable_ids_and_text() {
    let queue = QueueEntry {
        id: crate::domain::QueueEntryId::new(1),
        text: "one".into(),
        screenshots: Vec::new(),
        attachments: Vec::new(),
        host: false,
        steer: None,
        steer_error: None,
    };
    let other = QueueEntry {
        id: crate::domain::QueueEntryId::new(2),
        text: "two".into(),
        screenshots: Vec::new(),
        attachments: Vec::new(),
        host: false,
        steer: None,
        steer_error: None,
    };
    let model = VecModel::default();
    assert!(queue_matches(&model, &[]));
    let first = queue_row(&queue, None, false);
    let second = queue_row(&other, None, false);
    model.set_vec(vec![first.clone(), second.clone()]);
    assert!(queue_matches(&model, &[first.clone(), second.clone()]));
    assert!(!queue_matches(&model, &[second.clone(), first.clone()]));
    assert!(!queue_matches(
        &model,
        &[
            first,
            queue_row(
                &QueueEntry {
                    text: "edited".into(),
                    ..other
                },
                None,
                false
            ),
        ]
    ));
}

#[test]
fn peer_origin_renders_distinct_from_user_and_keeps_plain_clipboard() {
    use i_slint_backend_testing::ElementHandle;

    let payload = "**literal** [image 1]";
    let mut message = Message::new(MessageId::new(2), None, MessageKind::User, payload.into());
    message.origin = Some(MessageOrigin::Agent {
        thread: ThreadId::new(9),
        title: "Design".into(),
        role: Some("Design".into()),
        agent: "claude-code".into(),
    });
    message.peer = Some(PeerMessage {
        id: "peer-1".into(),
        direction: PeerDirection::Incoming,
        recipient_thread: ThreadId::new(14),
        status: PeerStatus::Delivered,
        turn: None,
        reason: None,
    });
    let item = chat_item(&message);
    assert_eq!(item.kind, ItemKind::Peer);
    assert_eq!(item.title, "Peer message");
    assert_eq!(item.text, payload);
    assert_eq!(item.peer_title, "Design");
    assert_eq!(item.peer_thread, "#9");
    assert_eq!(item.peer_role, "", "a role equal to the title stays hidden");
    assert_eq!(item.peer_agent, "Claude Code");
    assert_eq!(item.blocks.row_count(), 0, "peer payload is not Markdown");
    assert_eq!(item.user_text, slint::StyledText::default());

    let mut lead = message.clone();
    lead.origin = Some(MessageOrigin::Agent {
        thread: ThreadId::new(3),
        title: "Architect".into(),
        role: Some("Reviewer".into()),
        agent: "codex".into(),
    });
    let lead_item = chat_item(&lead);
    assert_eq!(lead_item.peer_title, "Architect");
    assert_eq!(lead_item.peer_role, "Reviewer");
    assert_eq!(lead_item.peer_agent, "Codex");

    let typed = Message::new(MessageId::new(1), None, MessageKind::User, payload.into());
    let typed_item = chat_item(&typed);
    assert_eq!(typed_item.kind, ItemKind::User);
    assert_eq!(
        typed_item.user_text,
        slint::StyledText::from_plain_text(payload)
    );
    assert_eq!(typed_item.peer_title, "");

    let mut receipt = Message::new(
        MessageId::new(3),
        None,
        MessageKind::User,
        "peer receipt".into(),
    );
    receipt.host = true;
    receipt.origin = Some(MessageOrigin::Host);
    receipt.peer = Some(PeerMessage {
        id: "peer-1".into(),
        direction: PeerDirection::Outgoing,
        recipient_thread: ThreadId::new(14),
        status: PeerStatus::Queued,
        turn: None,
        reason: None,
    });
    let receipt_item = chat_item(&receipt);
    assert_eq!(receipt_item.kind, ItemKind::Notice);
    assert_eq!(receipt_item.text, "peer receipt");
    assert_eq!(receipt_item.peer_title, "");

    let mut notice = Message::new(MessageId::new(4), None, MessageKind::Notice, String::new());
    notice.host = true;
    notice.origin = Some(MessageOrigin::Host);
    notice.peer_notice = Some(PeerNotice {
        sender_thread: ThreadId::new(9),
        recipient_thread: ThreadId::new(14),
        reason: "rate_limited".into(),
        count: 1,
        retry_after_ms: Some(42_000),
        started_at_ms: 0,
    });
    let notice_item = chat_item(&notice);
    assert_eq!(notice_item.kind, ItemKind::Notice);
    assert_eq!(notice_item.text, "");

    let queued = crate::domain::QueueEntry {
        id: QueueEntryId::new(4),
        text: "queued payload".into(),
        screenshots: Vec::new(),
        attachments: Vec::new(),
        host: false,
        steer: None,
        steer_error: None,
    };
    let queued_peer = QueuedPeerMetadata {
        origin: message.origin.clone(),
        peer: Some(PeerMessage {
            id: "peer-1".into(),
            direction: PeerDirection::Incoming,
            recipient_thread: ThreadId::new(14),
            status: PeerStatus::Queued,
            turn: None,
            reason: None,
        }),
        peer_hops: Some(1),
        peer_chain: vec![ThreadId::new(9), ThreadId::new(14)],
    };
    let peer_row = queue_row(&queued, Some(&queued_peer), false);
    assert!(peer_row.peer);
    assert!(!peer_row.host);
    assert_eq!(peer_row.text, "queued payload");
    assert_eq!(peer_row.peer_title, "Design");
    assert_eq!(peer_row.peer_thread, "#9");
    assert_eq!(peer_row.peer_role, "");
    assert_eq!(peer_row.peer_agent, "Claude Code");
    let user_row = queue_row(&queued, None, false);
    assert!(!user_row.peer);
    assert_eq!(user_row.peer_title, "");
    assert_ne!(peer_row, user_row);

    let model = VecModel::from(vec![item.clone()]);
    let copied = super::markdown_selection::copy_selection(
        &model,
        &super::markdown_selection::Endpoint {
            row: 0,
            id: item.id.to_string(),
            segment: 0,
            offset: 0,
        },
        &super::markdown_selection::Endpoint {
            row: 0,
            id: item.id.to_string(),
            segment: 0,
            offset: i32::MAX,
        },
        &super::transcript::SegmentOptions::default(),
    );
    assert_eq!(copied, payload);

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(vec![
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::User,
            text: "typed".into(),
            user_text: user_styled_text("typed", &[]),
            ..Default::default()
        },
        item,
    ])));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Recipient".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let peer = ElementHandle::find_by_element_type_name(&ui, "PeerMessage")
        .next()
        .expect("peer card");
    let user = ElementHandle::find_by_element_type_name(&ui, "UserMessage")
        .next()
        .expect("user bubble");
    assert!(
        peer.absolute_position().x < user.absolute_position().x,
        "the peer card is left-aligned while the user bubble stays right-aligned"
    );
    ElementHandle::find_by_element_id(&ui, "PeerMessage::peer-text")
        .next()
        .expect("peer payload uses the selectable plain-text row");

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_copy_chat();
    assert_eq!(
        clipboard_text(&ui),
        "**User:**\ntyped\n\n**Peer:**\n**literal** [image 1]"
    );
    assert!(!selection.get_active());
    assert_eq!(selection.get_checked_count(), 0);
}

#[test]
fn queued_peer_is_marked_and_hides_user_actions() {
    use i_slint_backend_testing::ElementHandle;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Recipient".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_queue(ModelRc::new(VecModel::from(vec![
        Queued {
            id: "queue-1".into(),
            text: "peer payload".into(),
            preview: "peer payload".into(),
            peer: true,
            peer_title: "Design".into(),
            peer_thread: "#9".into(),
            peer_agent: "Claude Code".into(),
            ..Default::default()
        },
        Queued {
            id: "queue-2".into(),
            text: "typed".into(),
            preview: "typed".into(),
            ..Default::default()
        },
    ])));
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "QueueRow::queue-preview").count(),
        2,
        "both payloads stay visible"
    );
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "QueueRow::sender-badge").count(),
        1,
        "only the peer row carries sender provenance"
    );
    for id in [
        "send-now-button",
        "edit-queue-button",
        "cancel-queue-button",
    ] {
        assert_eq!(
            ElementHandle::find_by_element_id(&ui, &format!("QueueRow::{id}")).count(),
            1,
            "peer rows omit the user queue action {id}"
        );
    }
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
fn user_text_stays_literal_and_only_markers_are_styled() {
    let text = "  *not bold* _not italic_\n[image 1] and [x](y)\n\nlast line\t\n";
    let markers = vec!["[image 1]".to_owned()];
    let styled = user_styled_text(text, &markers);
    assert_eq!(
        i_slint_core::styled_text::get_raw_text(&styled),
        text,
        "user text must round-trip byte for byte"
    );
    assert_ne!(
        styled,
        slint::StyledText::from_plain_text(text),
        "the marker gets a link span"
    );
    let plain = user_styled_text(text, &[]);
    assert_eq!(plain, slint::StyledText::from_plain_text(text));
}

#[test]
fn user_typed_brackets_without_attachments_stay_plain() {
    let text = "typed [plain text] and [image 1]";
    let message = Message::new(MessageId::new(1), None, MessageKind::User, text.into());
    let item = chat_item(&message);
    assert_eq!(item.markers.row_count(), 0);
    assert_eq!(item.user_text, slint::StyledText::from_plain_text(text));
}

#[test]
fn marker_hover_hit_tests_only_link_spans() {
    ensure_testing_backend();
    let marker = "[image 1]";
    let text = format!("{marker} plus plain text");
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        id: "message-1".into(),
        kind: ItemKind::User,
        text: text.clone().into(),
        user_text: user_styled_text(&text, &[marker.to_owned()]),
        markers: ModelRc::new(VecModel::from(vec![SharedString::from(marker)])),
        ..Default::default()
    }])));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let text_element =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "MarkdownText")
            .next()
            .expect("user message text");
    let origin = text_element.absolute_position();
    let size = text_element.size();
    let selection = ui.global::<MarkdownSelection>();
    let marker_point = slint::LogicalPosition::new(origin.x + 4.0, origin.y + size.height / 2.0);
    assert_eq!(selection.invoke_marker_at(marker_point), marker);
    let plain_point =
        slint::LogicalPosition::new(origin.x + size.width - 4.0, origin.y + size.height / 2.0);
    assert_eq!(selection.invoke_marker_at(plain_point), "");
}

#[test]
fn clicking_a_thumbnail_previews_the_matching_attachment() {
    use crate::domain::{Attachment, AttachmentContent, Screenshot};

    ensure_testing_backend();
    let launch: crate::app::LaunchProvider =
        Arc::new(|_| Err(crate::agents::LaunchError::Disabled));
    let mut controller = Controller::load(None, launch);
    let thread = controller.create_thread(AgentId::OpenCode, transcript_workspace());
    let png = |color: [u8; 4]| {
        let image = image::RgbaImage::from_pixel(2, 1, image::Rgba(color));
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        Screenshot::from_png(&bytes)
    };
    let first = "[image 1]";
    let second = "[image 2]";
    let mut message = Message::new(
        MessageId::new(1),
        None,
        MessageKind::User,
        format!("first {first} second {second}"),
    );
    for (marker, color) in [(first, [255, 0, 0, 255]), (second, [0, 0, 255, 255])] {
        message.attachments.push(Attachment {
            marker: marker.into(),
            content: AttachmentContent::Image(png(color)),
        });
    }
    controller.test_seed_transcript(thread, vec![message]);
    controller.select(thread);

    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(
        &ui,
        Rc::new(RefCell::new(controller)),
        Rc::new(VecModel::default()),
    );
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));

    let thumbnails = i_slint_backend_testing::ElementHandle::find_by_element_id(
        &ui,
        "UserMessage::thumbnail-ta",
    )
    .collect::<Vec<_>>();
    assert_eq!(thumbnails.len(), 2);
    thumbnails[1].mock_single_click(slint::platform::PointerEventButton::Left);
    assert!(ui.get_attachment_preview_open());
    assert_eq!(ui.get_attachment_preview_kind(), "image");
    assert_eq!(ui.get_attachment_preview_detail(), second);
}

#[test]
fn plain_marker_click_still_opens_the_preview() {
    use crate::domain::{Attachment, AttachmentContent, Screenshot};
    use i_slint_core::items::PointerEventKind;

    ensure_testing_backend();
    let launch: crate::app::LaunchProvider =
        Arc::new(|_| Err(crate::agents::LaunchError::Disabled));
    let mut controller = Controller::load(None, launch);
    let thread = controller.create_thread(AgentId::OpenCode, transcript_workspace());
    let marker = "[image 1]";
    let text = format!("prefix {marker} suffix");
    let image = image::RgbaImage::from_pixel(2, 1, image::Rgba([255, 0, 0, 255]));
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let mut message = Message::new(MessageId::new(1), None, MessageKind::User, text);
    message.attachments.push(Attachment {
        marker: marker.into(),
        content: AttachmentContent::Image(Screenshot::from_png(&bytes)),
    });
    controller.test_seed_transcript(thread, vec![message]);
    controller.select(thread);

    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(
        &ui,
        Rc::new(RefCell::new(controller)),
        Rc::new(VecModel::default()),
    );
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));

    let text_element =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "MarkdownText")
            .next()
            .expect("user message text");
    let origin = text_element.absolute_position();
    let size = text_element.size();
    let selection = ui.global::<MarkdownSelection>();
    let y = origin.y + size.height / 2.0;
    let mut point = None;
    let mut x = origin.x + 1.0;
    while x < origin.x + size.width {
        let candidate = slint::LogicalPosition::new(x, y);
        if selection.invoke_marker_at(candidate) == marker {
            point = Some(candidate);
            break;
        }
        x += 2.0;
    }
    let point = point.expect("point inside the marker");
    selection.invoke_pointer(PointerEventKind::Down, point, false);
    selection.invoke_pointer(PointerEventKind::Up, point, false);
    assert!(ui.get_attachment_preview_open());
    assert_eq!(ui.get_attachment_preview_detail(), marker);
    let span = selection.invoke_span("message-1".into(), 0, 0, 0);
    assert_eq!(span.from, span.to, "a plain click leaves no selection");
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

fn table_test_row(header: bool, cells: &[&str]) -> crate::markdown::TableRow {
    crate::markdown::TableRow {
        header,
        cells: cells.iter().map(|cell| (*cell).to_owned()).collect(),
    }
}

#[test]
fn table_columns_keep_labels_compact_and_stretch_long_text() {
    let rows = vec![
        table_test_row(true, &["Узел", "Роль"]),
        table_test_row(
            false,
            &["Десктоп", "Полная реплика: метаданные и все чанки"],
        ),
        table_test_row(
            false,
            &[
                "Телефон",
                "Частичная реплика: все метаданные, чанки только по запросу",
            ],
        ),
        table_test_row(
            false,
            &[
                "VPS",
                "Полная слепая реплика: хранит чанки и журнал, но ключей не имеет",
            ],
        ),
    ];
    let columns = table_columns(&rows);
    assert_eq!(columns.min_widths.len(), 2);
    assert!(
        columns.min_widths[0] < columns.min_widths[1],
        "label column should keep a smaller minimum: {:?}",
        columns.min_widths
    );
    assert!(
        columns
            .min_widths
            .iter()
            .all(|width| (48.0..=220.0).contains(width))
    );
    assert!(
        columns.stretches[0] < columns.stretches[1],
        "long text column should get more leftover width: {:?}",
        columns.stretches
    );
    let shares: f32 = columns.min_width_shares.iter().sum();
    assert!((shares - 1.0).abs() < 1e-6);
}

#[test]
fn table_columns_cap_a_single_huge_token() {
    let huge = "x".repeat(500);
    let columns = table_columns(&[table_test_row(false, &[&huge])]);
    assert_eq!(columns.min_widths, vec![220.0]);
    assert_eq!(columns.stretches, vec![48.0]);
}

#[test]
fn table_columns_share_the_minimum_budget_across_many_columns() {
    let cells = (0..8)
        .map(|index| format!("column {index}"))
        .collect::<Vec<_>>();
    let cells = cells.iter().map(String::as_str).collect::<Vec<_>>();
    let columns = table_columns(&[table_test_row(true, &cells)]);
    assert_eq!(columns.min_widths.len(), 8);
    assert!(
        columns
            .min_widths
            .iter()
            .all(|width| (48.0..=220.0).contains(width))
    );
    let shares: f32 = columns.min_width_shares.iter().sum();
    assert!((shares - 1.0).abs() < 1e-6);
    assert!(columns.stretches.iter().all(|stretch| *stretch >= 1.0));
}

#[test]
fn table_columns_measure_cjk_wider_than_cyrillic() {
    let columns = table_columns(&[table_test_row(false, &["中文字符", "Те"])]);
    assert_eq!(columns.min_widths.len(), 2);
    assert!(
        columns.min_widths[0] > columns.min_widths[1],
        "CJK glyphs take a full em: {:?}",
        columns.min_widths
    );
    assert_eq!(columns.min_widths[1], 48.0);
}

#[test]
fn table_blocks_carry_column_layout_metrics() {
    let blocks =
        markdown_blocks("| Узел | Роль |\n|---|---|\n| VPS | Длинное описание роли с переносом |")
            .iter()
            .collect::<Vec<_>>();
    let block = &blocks[0];
    assert_eq!(block.kind, "table");
    assert_eq!(block.columns, 2);
    let rows = block.rows.iter().collect::<Vec<_>>();
    let first = rows[0].cells.iter().collect::<Vec<_>>();
    assert!(first[0].min_width < first[1].min_width);
    assert!(first[0].stretch <= first[1].stretch);
    assert!(first[0].min_width_share < first[1].min_width_share);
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
fn first_line_skips_blank_lines_and_marks_more_content() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    let first_line = |text: &str| ui.global::<Logic>().invoke_first_line(text.into());
    assert_eq!(first_line("\n \nfirst  \n\nsecond").as_str(), "first …");
    assert_eq!(first_line("first\n \n").as_str(), "first");
    assert_eq!(first_line(" \n\t").as_str(), "");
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
            ..Default::default()
        },
        DiffLine {
            kind: 0,
            old_no: "10".into(),
            new_no: "10".into(),
            text: "context".into(),
            ..Default::default()
        },
        DiffLine {
            kind: 2,
            old_no: "11".into(),
            new_no: "".into(),
            text: "removed".into(),
            ..Default::default()
        },
        DiffLine {
            kind: 1,
            old_no: "".into(),
            new_no: "11".into(),
            text: "added".into(),
            ..Default::default()
        },
        DiffLine {
            kind: 1,
            old_no: "".into(),
            new_no: "12".into(),
            text: "added too".into(),
            ..Default::default()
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
        ..Default::default()
    };
    assert_eq!(
        diff_reference(Some(&file), 0, 0),
        "src/snapshot.rs:10-12 (uncommitted changes)",
        "whole-file references cover the displayed snapshot"
    );
    let start = body.find("added").expect("first added line");
    let end = body.find("added too").expect("second added line") + "added too".len();
    assert_eq!(
        diff_reference(Some(&file), start as i32, end as i32),
        "src/snapshot.rs:11-12 (uncommitted changes)"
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
        summary_only: false,
        read_at: None,
        branch: "main".into(),
        files: vec![file],
        error: None,
        truncated: true,
        loading: false,
        revision: 1,
    };
    assert_eq!(diff_status(Some(&snapshot)), "Changes truncated");
    let snapshot = DiffSnapshot {
        summary_only: false,
        truncated: false,
        ..snapshot
    };
    assert_eq!(diff_status(Some(&snapshot)), "");
    let snapshot = DiffSnapshot {
        summary_only: false,
        files: Vec::new(),
        truncated: true,
        ..snapshot
    };
    assert_eq!(diff_status(Some(&snapshot)), "Changes truncated");
}

#[cfg(unix)]
#[test]
fn service_api_publishes_desktop_controller_changes() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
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

#[test]
fn programmatic_text_input_selection_renders_without_focus() {
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::TextInput;
    use i_slint_core::window::WindowInner;
    use std::ops::ControlFlow;

    i_slint_core::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        id: "message-1".into(),
        kind: ItemKind::Thinking,
        text: "\n\nselect me\nThe full reasoning is below.".into(),
        title: "Thinking".into(),
        ..Default::default()
    }])));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let mut found = None;
    root.visit_descendants::<()>(|item| {
        if let Some(text) = item.downcast::<TextInput>()
            && text.as_pin_ref().text() == "select me …"
        {
            found = Some(text);
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    let text = found.expect("thinking TranscriptText");
    assert!(!text.as_pin_ref().has_focus());
    let before = ui.window().take_snapshot().expect("snapshot before");
    text.as_pin_ref().anchor_position_byte_offset.set(0);
    text.as_pin_ref().cursor_position_byte_offset.set(5);
    assert_eq!(
        text.as_pin_ref().visual_representation().selection_range,
        0..5
    );
    let after = ui.window().take_snapshot().expect("snapshot after");
    assert_ne!(
        before.as_bytes(),
        after.as_bytes(),
        "the unfocused TextInput paints its programmatic selection"
    );
}

#[test]
fn model_copy_spans_user_agent_and_collapsed_tool_rows() {
    use super::markdown_selection::{Endpoint, copy_selection};
    use super::transcript::SegmentOptions;

    let model = VecModel::from(vec![
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::User,
            text: "question".into(),
            ..Default::default()
        },
        ChatItem {
            id: "message-2".into(),
            kind: ItemKind::Agent,
            text: "**Answer**".into(),
            blocks: markdown_blocks("**Answer**"),
            ..Default::default()
        },
        ChatItem {
            id: "message-3".into(),
            kind: ItemKind::Tool,
            title: "Run command".into(),
            tool_details: "first\nsecond\nthird".into(),
            ..Default::default()
        },
    ]);
    let anchor = Endpoint {
        row: 0,
        id: "message-1".into(),
        segment: 0,
        offset: 0,
    };
    let focus = Endpoint {
        row: 2,
        id: "message-3".into(),
        segment: 1,
        offset: i32::MAX,
    };
    let options = SegmentOptions {
        ..Default::default()
    };
    assert_eq!(
        copy_selection(&model, &anchor, &focus, &options),
        "question\nAnswer\nRun command"
    );

    let expanded = SegmentOptions {
        tool_expanded: true,
        ..Default::default()
    };
    assert_eq!(
        copy_selection(&model, &anchor, &focus, &expanded),
        "question\nAnswer\nRun command\nfirst\nsecond\nthird"
    );
}

#[test]
fn model_copy_reads_rows_that_were_never_instantiated() {
    use super::markdown_selection::{Endpoint, copy_selection};
    use super::transcript::SegmentOptions;

    let controller = transcript_controller();
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let mut tool = transcript_message(3, MessageKind::Tool, "first\nsecond\nthird");
    tool.tool = Some(crate::domain::ToolState {
        title: "Run command".into(),
        status: ToolStatus::Completed,
        raw_input: None,
        raw_output: None,
    });
    controller.borrow_mut().test_seed_transcript(
        thread,
        vec![
            transcript_message(1, MessageKind::User, "question"),
            transcript_message(2, MessageKind::Agent, "**Answer**"),
            tool,
        ],
    );
    let model = TranscriptModel::new(&controller);
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(model.materializations(), 0);

    let anchor = Endpoint {
        row: 0,
        id: "message-1".into(),
        segment: 0,
        offset: 0,
    };
    let focus = Endpoint {
        row: 2,
        id: "message-3".into(),
        segment: 1,
        offset: i32::MAX,
    };
    assert_eq!(
        copy_selection(
            &model,
            &anchor,
            &focus,
            &SegmentOptions {
                ..Default::default()
            },
        ),
        "question\nAnswer\nRun command"
    );
    assert!(model.materializations() > 0, "copy reads the backing model");
}

#[test]
fn transcript_drag_stays_within_the_starting_message() {
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::{PointerEventKind, StyledTextItem, TextInput};
    use i_slint_core::lengths::LogicalRect;
    use i_slint_core::platform::Clipboard;
    use i_slint_core::styled_text::get_raw_text;
    use i_slint_core::window::WindowInner;
    use std::ops::ControlFlow;

    i_slint_core::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.global::<Settings>().set_tool_expanded(true);
    ui.set_items(ModelRc::new(VecModel::from(vec![
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::User,
            text: "alpha".into(),
            user_text: slint::StyledText::from_plain_text("alpha"),
            ..Default::default()
        },
        ChatItem {
            id: "message-2".into(),
            kind: ItemKind::Agent,
            text: "**beta**".into(),
            blocks: markdown_blocks("**beta**"),
            ..Default::default()
        },
        ChatItem {
            id: "message-3".into(),
            kind: ItemKind::Tool,
            title: "Run command".into(),
            tool_details: "gamma\ndelta".into(),
            ..Default::default()
        },
    ])));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1000.0, 800.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let text_rect = |needle: &str| {
        let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
        let mut found: Option<LogicalRect> = None;
        root.visit_descendants::<()>(|item| {
            let matches = if let Some(input) = item.downcast::<TextInput>() {
                input.as_pin_ref().text() == needle
            } else if let Some(text) = item.downcast::<StyledTextItem>() {
                get_raw_text(&text.as_pin_ref().text()) == needle
            } else {
                false
            };
            if matches {
                let geometry = item.geometry();
                let origin = item.map_to_window(geometry.origin);
                let far = item.map_to_window(geometry.max());
                found = Some(LogicalRect::new(origin, (far - origin).to_size()));
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        found.unwrap_or_else(|| panic!("text {needle:?}"))
    };

    let start = text_rect("alpha");
    let end = text_rect("gamma\ndelta");
    let selection = ui.global::<MarkdownSelection>();
    selection.invoke_pointer(
        PointerEventKind::Down,
        slint::LogicalPosition::new(start.min_x(), start.min_y() + start.height() / 2.0),
        false,
    );
    selection.invoke_pointer(
        PointerEventKind::Move,
        slint::LogicalPosition::new(end.min_x(), end.max_y() + 2.0),
        false,
    );
    selection.invoke_pointer(
        PointerEventKind::Up,
        slint::LogicalPosition::new(end.min_x(), end.max_y() + 2.0),
        false,
    );
    selection.invoke_copy();
    let copied = WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::DefaultClipboard)
        .expect("clipboard");
    assert_eq!(copied, "alpha");

    let user_span = selection.invoke_span("message-1".into(), 0, 0, 0);
    assert_eq!((user_span.from, user_span.to), (0, 5));
    let agent_span = selection.invoke_span("message-2".into(), 1, 0, 0);
    assert_eq!((agent_span.from, agent_span.to), (0, 0));
    let tool_header = selection.invoke_span("message-3".into(), 2, 0, 0);
    assert_eq!((tool_header.from, tool_header.to), (0, 0));

    // Dragging upwards stops at the start of the starting message.
    let tool = text_rect("gamma\ndelta");
    selection.invoke_pointer(
        PointerEventKind::Down,
        slint::LogicalPosition::new(tool.max_x() - 1.0, tool.max_y() - 2.0),
        false,
    );
    selection.invoke_pointer(
        PointerEventKind::Up,
        slint::LogicalPosition::new(start.min_x(), start.min_y() + 1.0),
        false,
    );
    selection.invoke_copy();
    let copied = WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::DefaultClipboard)
        .expect("clipboard");
    assert!(
        copied.starts_with("Run command\n") && !copied.contains("alpha"),
        "{copied:?}"
    );
}

fn ensure_testing_backend() {
    let _ = i_slint_core::platform::set_platform(Box::new(
        i_slint_backend_testing::TestingBackend::new(
            i_slint_backend_testing::TestingBackendOptions {
                mock_time: true,
                threading: false,
                renderer_name: Some("software".into()),
            },
        ),
    ));
}

fn clipboard_text(ui: &AppWindow) -> String {
    use i_slint_core::platform::Clipboard;
    use i_slint_core::window::WindowInner;

    WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::DefaultClipboard)
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the isolated akerflux-test Wayland compositor"]
fn wayland_text_copy_replaces_an_image_offer() {
    assert_eq!(
        std::env::var("WAYLAND_DISPLAY").as_deref(),
        Ok("akerflux-test")
    );
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .unwrap();
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();
    let result = Rc::new(RefCell::new(None));
    let weak = ui.as_weak();
    let output = result.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
        *output.borrow_mut() = Some((|| {
            let mut native = arboard::Clipboard::new()?;
            native.set_image(arboard::ImageData {
                width: 1,
                height: 1,
                bytes: vec![0, 0, 0, 255].into(),
            })?;
            native.get_image()?;
            set_text_clipboard(
                &weak.upgrade().unwrap(),
                "copied from Akerflux",
                i_slint_core::platform::Clipboard::DefaultClipboard,
            );
            Ok::<_, arboard::Error>((native.get_text()?, native.get_image().err()))
        })());
        slint::quit_event_loop().unwrap();
    });
    slint::run_event_loop().unwrap();
    let (text, image_error) = result.borrow_mut().take().unwrap().unwrap();
    assert_eq!(text, "copied from Akerflux");
    assert!(matches!(
        image_error,
        Some(arboard::Error::ContentNotAvailable)
    ));
}

fn select_mode_items() -> Vec<ChatItem> {
    vec![
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::User,
            text: "one".into(),
            ..Default::default()
        },
        ChatItem {
            id: "message-2".into(),
            kind: ItemKind::Agent,
            text: "two".into(),
            ..Default::default()
        },
        ChatItem {
            id: "message-3".into(),
            kind: ItemKind::User,
            text: "three".into(),
            ..Default::default()
        },
    ]
}

#[test]
fn select_mode_copy_chat_reads_offscreen_rows() {
    ensure_testing_backend();
    let controller = transcript_controller();
    let thread = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let messages = (1..=300)
        .map(|id| transcript_message(id, MessageKind::Agent, format!("body {id}")))
        .collect();
    controller
        .borrow_mut()
        .test_seed_transcript(thread, messages);
    let model = Rc::new(TranscriptModel::new(&controller));
    model.reconcile(&controller.borrow(), Some(thread));
    assert_eq!(model.materializations(), 0);

    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, controller, Rc::new(VecModel::default()));
    ui.set_items(ModelRc::from(model.clone()));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_copy_chat();

    let copied = clipboard_text(&ui);
    assert!(
        copied.starts_with("**Agent:**\nbody 1\n\n**Agent:**\nbody 2"),
        "{copied:?}"
    );
    assert!(copied.ends_with("**Agent:**\nbody 300"), "{copied:?}");
    assert!(!selection.get_active());
    assert!(model.materializations() > 0, "copy reads the backing model");
}

#[test]
fn select_mode_copy_selected_uses_transcript_order_and_checks() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_toggle("message-3".into());
    selection.invoke_toggle("message-1".into());
    assert_eq!(selection.get_checked_count(), 2);
    selection.invoke_copy_selected();

    assert_eq!(clipboard_text(&ui), "**User:**\none\n\n**User:**\nthree");
    assert!(!selection.get_active());
    assert_eq!(selection.get_checked_count(), 0);
}

#[test]
fn select_mode_quote_appends_to_the_draft() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.set_draft_text("Existing".into());
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_toggle("message-1".into());
    selection.invoke_toggle("message-2".into());
    selection.invoke_quote();

    assert_eq!(
        ui.get_draft_text().as_str(),
        "Existing\n\n> **User:**\n> one\n> \n> **Agent:**\n> two\n\n"
    );
    assert!(!selection.get_active());
}

#[test]
fn select_mode_checked_state_survives_row_recreation() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_toggle("message-2".into());
    let revision = selection.get_revision();
    assert!(selection.invoke_is_selected("message-2".into(), revision));

    // The ListView rebuilds delegates after scrolling; the checked id stays.
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    let revision = selection.get_revision();
    assert!(selection.invoke_is_selected("message-2".into(), revision));
    assert!(!selection.invoke_is_selected("message-1".into(), revision));
}

#[test]
fn select_mode_cancel_clears_checked_messages() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_toggle("message-1".into());
    assert!(selection.get_active());
    assert_eq!(selection.get_checked_count(), 1);

    selection.invoke_cancel();
    assert!(!selection.get_active());
    assert_eq!(selection.get_checked_count(), 0);
    assert!(!selection.invoke_is_selected("message-1".into(), selection.get_revision()));
}

#[test]
fn select_mode_escape_cancels_from_the_select_button() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    i_slint_backend_testing::ElementHandle::find_by_element_id(&ui, "ChatPane::select-button")
        .next()
        .expect("select button")
        .mock_single_click(slint::platform::PointerEventButton::Left);
    let selection = ui.global::<TranscriptSelection>();
    assert!(selection.get_active());

    ui.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
    assert!(!selection.get_active());
}

#[test]
fn select_mode_switching_thread_clears_the_choice() {
    ensure_testing_backend();
    let controller = transcript_controller();
    let first = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    let second = controller
        .borrow_mut()
        .create_thread(AgentId::OpenCode, transcript_workspace());
    controller.borrow_mut().select(first);
    let ui = AppWindow::new().unwrap();
    let bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_toggle("message-1".into());
    assert!(selection.get_active());

    controller.borrow_mut().select(second);
    bridge.refresh(&ui);

    assert!(!selection.get_active());
    assert_eq!(selection.get_checked_count(), 0);
    assert!(!selection.invoke_is_selected("message-1".into(), selection.get_revision()));
}

#[test]
fn select_mode_checkbox_toggles_a_message() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(select_mode_items())));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let checks = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "Check")
        .collect::<Vec<_>>();
    assert_eq!(checks.len(), 3, "one checkbox per visible message");
    for check in &checks {
        assert_eq!(check.size().width, 20.0);
        assert_eq!(check.size().height, 20.0);
    }
    checks[1].mock_single_click(slint::platform::PointerEventButton::Left);
    assert_eq!(selection.get_checked_count(), 1);
    assert!(selection.invoke_is_selected("message-2".into(), selection.get_revision()));
}

#[test]
fn select_mode_copy_preserves_markdown_source() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(vec![
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::User,
            text: "**bold** and `code`".into(),
            ..Default::default()
        },
        ChatItem {
            id: "message-2".into(),
            kind: ItemKind::Agent,
            text: "- item\n\n[link](https://example.com)".into(),
            ..Default::default()
        },
    ])));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_copy_chat();

    assert_eq!(
        clipboard_text(&ui),
        "**User:**\n**bold** and `code`\n\n**Agent:**\n- item\n\n[link](https://example.com)"
    );
}

#[test]
fn select_mode_tool_fence_outgrows_inner_backticks() {
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        id: "message-1".into(),
        kind: ItemKind::Tool,
        title: "Run command".into(),
        tool_details: "before ``` after".into(),
        ..Default::default()
    }])));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();

    let selection = ui.global::<TranscriptSelection>();
    selection.invoke_begin();
    selection.invoke_copy_chat();

    assert_eq!(
        clipboard_text(&ui),
        "**Tool:** Run command\n\n````\nbefore ``` after\n````"
    );
}

#[test]
fn collapsed_tool_details_do_not_steal_selection_from_the_next_message() {
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::{PointerEventKind, StyledTextItem};
    use i_slint_core::lengths::LogicalRect;
    use i_slint_core::platform::Clipboard;
    use i_slint_core::window::WindowInner;
    use std::ops::ControlFlow;

    i_slint_core::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    let reply = "first words of the reply and some more text";
    ui.set_items(ModelRc::new(VecModel::from(vec![
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::Tool,
            title: "Run command".into(),
            tool_details: (1..=30)
                .map(|line| format!("hidden output line {line}"))
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
            ..Default::default()
        },
        ChatItem {
            id: "message-2".into(),
            kind: ItemKind::Agent,
            text: reply.into(),
            blocks: markdown_blocks(reply),
            ..Default::default()
        },
    ])));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1000.0, 800.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let mut found: Option<LogicalRect> = None;
    root.visit_descendants::<()>(|item| {
        if let Some(text) = item.downcast::<StyledTextItem>()
            && i_slint_core::styled_text::get_raw_text(&text.as_pin_ref().text()) == reply
        {
            let geometry = item.geometry();
            let origin = item.map_to_window(geometry.origin);
            let far = item.map_to_window(geometry.max());
            found = Some(LogicalRect::new(origin, (far - origin).to_size()));
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    let rect = found.expect("agent reply text");
    let y = rect.min_y() + rect.height() / 2.0;
    let selection = ui.global::<MarkdownSelection>();
    selection.invoke_pointer(
        PointerEventKind::Down,
        slint::LogicalPosition::new(rect.min_x() + 1.0, y),
        false,
    );
    selection.invoke_pointer(
        PointerEventKind::Up,
        slint::LogicalPosition::new(rect.min_x() + 80.0, y),
        false,
    );
    selection.invoke_copy();
    let copied = WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::DefaultClipboard)
        .expect("clipboard");
    assert!(
        reply.starts_with(&copied) && !copied.is_empty(),
        "selection stays in the reply under the collapsed tool card: {copied:?}"
    );
}

fn sidebar_thread(id: &str, title: &str, subagent: bool, state: &str) -> Thread {
    Thread {
        id: id.into(),
        title: title.into(),
        agent: "OpenCode".into(),
        agent_id: "opencode".into(),
        agent_template: "OpenCode".into(),
        time: "12:00".into(),
        running: matches!(state, "running" | "cancelling"),
        subagent,
        state: state.into(),
        ..Default::default()
    }
}

fn sidebar_children(rows: &[i32], count: usize) -> ModelRc<ThreadChildren> {
    let empty = || ThreadChildren {
        rows: ModelRc::new(VecModel::default()),
    };
    let mut children = vec![empty(); count];
    if let Some(parent) = children.first_mut() {
        parent.rows = ModelRc::new(VecModel::from(rows.to_vec()));
    }
    ModelRc::new(VecModel::from(children))
}

#[test]
fn sidebar_subagent_pill_reports_the_family_and_toggles_it() {
    use i_slint_backend_testing::ElementHandle;
    use std::time::Duration;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    // Keep the manually seeded sidebar models instead of refreshing an empty controller.
    ui.on_select_thread(|_| {});
    ui.set_threads(ModelRc::new(VecModel::from(vec![
        Thread {
            subagents_running: true,
            ..sidebar_thread("parent", "Parent chat", false, "idle")
        },
        sidebar_thread("child-1", "Child one", true, "running"),
        sidebar_thread("child-2", "Child two", true, "failed"),
    ])));
    ui.set_thread_groups(ModelRc::new(VecModel::from(vec![ThreadGroup {
        key: "".into(),
        title: "".into(),
        path: "".into(),
        collapsed: false,
        rows: ModelRc::new(VecModel::from(vec![0])),
    }])));
    ui.set_thread_children(sidebar_children(&[1, 2], 3));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 700.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));

    let pill = || ElementHandle::find_by_element_id(&ui, "ThreadRow::subagent-pill").next();
    let handle = pill().expect("a parent with subagents shows the family pill");
    assert_eq!(handle.accessible_label().as_deref(), Some("2 subagents"));
    assert_eq!(handle.accessible_expanded(), Some(true));
    assert!(handle.size().width > 0.0 && handle.size().height > 0.0);
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::subagent-running-dot").count(),
        1,
        "a running child adds one status dot"
    );
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::pill-chevron").count(),
        1,
        "the pill carries a chevron"
    );
    assert_eq!(
        ElementHandle::find_by_element_type_name(&ui, "CollapsedSubagents").count(),
        0,
        "the stacked-stripes hint is gone"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Child one").count() > 0,
        "the family starts expanded"
    );

    pill()
        .expect("pill")
        .mock_single_click(slint::platform::PointerEventButton::Left);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    assert_eq!(
        pill().expect("pill").accessible_expanded(),
        Some(false),
        "the pill collapses the family"
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "Child one").count(),
        0
    );

    ui.set_current_thread(2);
    ElementHandle::find_by_element_type_name(&ui, "ThreadRow")
        .find(|row| row.accessible_label().as_deref() == Some("Parent chat"))
        .expect("parent row")
        .mock_single_click(slint::platform::PointerEventButton::Left);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    assert_eq!(ui.get_current_thread(), 0, "the parent row still selects");
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "Child one").count(),
        0,
        "selecting the parent no longer expands the family"
    );

    pill()
        .expect("pill")
        .mock_single_click(slint::platform::PointerEventButton::Left);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    assert_eq!(pill().expect("pill").accessible_expanded(), Some(true));
    assert!(ElementHandle::find_by_accessible_label(&ui, "Child two").count() > 0);

    ui.set_thread_children(sidebar_children(&[1], 3));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    assert_eq!(
        pill().expect("pill").accessible_label().as_deref(),
        Some("1 subagent"),
        "the label is singular for one child"
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "Child two").count(),
        0
    );

    ui.set_thread_children(sidebar_children(&[], 3));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    assert!(pill().is_none(), "a family without children has no pill");
}

#[test]
fn running_rows_show_pixel_indicators_with_expected_geometry() {
    use i_slint_backend_testing::ElementHandle;
    use std::time::Duration;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    // Keep the manually seeded sidebar models instead of refreshing an empty controller.
    ui.on_select_thread(|_| {});
    ui.set_threads(ModelRc::new(VecModel::from(vec![
        Thread {
            running: true,
            subagents_running: true,
            ..sidebar_thread("parent", "Parent chat", false, "running")
        },
        sidebar_thread("child-1", "Child one", true, "running"),
    ])));
    ui.set_thread_groups(ModelRc::new(VecModel::from(vec![ThreadGroup {
        key: "".into(),
        title: "".into(),
        path: "".into(),
        collapsed: false,
        rows: ModelRc::new(VecModel::from(vec![0])),
    }])));
    ui.set_thread_children(sidebar_children(&[1], 2));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 700.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));

    let rows = || ElementHandle::find_by_element_type_name(&ui, "ThreadRow").collect::<Vec<_>>();
    let row = |label: &str| {
        rows()
            .into_iter()
            .find(|handle| handle.accessible_label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("row {label}"))
    };
    let columns =
        || ElementHandle::find_by_element_id(&ui, "ThreadRow::activity-column").collect::<Vec<_>>();
    let center = |handle: &ElementHandle| handle.absolute_position().y + handle.size().height / 2.0;

    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::agent-spinner").count(),
        0,
        "the rotating avatar arc is gone"
    );
    assert_eq!(columns().len(), 2, "parent and running child columns");
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::subagent-running-dot").count(),
        1,
        "the family pill keeps one running indicator"
    );

    let working = ElementHandle::find_by_element_id(&ui, "ChatPane::working-activity")
        .next()
        .expect("working indicator");
    assert_eq!(working.size().width, 7.0, "2x2 cells plus a 1px gap");
    assert_eq!(working.size().height, 7.0);
    assert!(
        working.size().width <= 8.0,
        "the grid fits the old 8px dot box"
    );

    for (label, main_height, row_center) in [("Parent chat", 52.0, 26.0), ("Child one", 42.0, 21.0)]
    {
        let row = row(label);
        let top = row.absolute_position().y;
        let bottom = top + row.size().height;
        let column = columns()
            .into_iter()
            .find(|handle| (top..=bottom).contains(&center(handle)))
            .unwrap_or_else(|| panic!("column for {label}"));
        let relative = center(&column) - top;
        assert!(
            (relative - row_center).abs() <= 2.0,
            "{label} column is vertically centered: {relative}"
        );
        let ratio = column.size().height / main_height;
        assert!(
            (0.7..=0.9).contains(&ratio),
            "{label} column is about 80% of the main area: {ratio}"
        );
        assert_eq!(column.size().width, 5.0, "two 2px cells plus a 1px gap");
    }

    let parent = row("Parent chat");
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(
                parent.absolute_position().x + parent.size().width / 2.0,
                parent.absolute_position().y + 26.0,
            ),
        });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert_eq!(
        columns().len(),
        1,
        "hover actions replace the parent column instead of overlapping it"
    );

    ui.set_threads(ModelRc::new(VecModel::from(vec![
        sidebar_thread("parent", "Parent chat", false, "idle"),
        sidebar_thread("child-1", "Child one", true, "idle"),
    ])));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::activity-column").count(),
        0
    );
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ThreadRow::subagent-running-dot").count(),
        0
    );
    assert_eq!(
        ElementHandle::find_by_element_id(&ui, "ChatPane::working-activity").count(),
        0,
        "idle windows have no indicator cells or reserved space"
    );
}

#[test]
fn motion_tick_stops_when_no_indicator_is_visible() {
    use std::time::Duration;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let controller = transcript_controller();
    let view = ViewState::new(&controller);
    let timer = Timer::default();
    let active = Cell::new(false);
    let phase = || ui.global::<Motion>().get_phase();

    sync_motion(&ui, &timer, &active, &view);
    assert!(!active.get());
    assert!(!timer.running());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(270));
    assert_eq!(phase(), 0);

    view.threads.push(Thread {
        id: "running".into(),
        running: true,
        state: "running".into(),
        ..Default::default()
    });
    sync_motion(&ui, &timer, &active, &view);
    assert!(active.get());
    assert!(
        timer.running(),
        "the repeated 90 ms tick starts with a running row"
    );

    view.threads.set_vec(Vec::new());
    sync_motion(&ui, &timer, &active, &view);
    assert!(!active.get());
    assert!(!timer.running());
    assert_eq!(phase(), 0, "an idle window resets and stops the tick");
}

#[test]
fn scroll_to_bottom_button_follows_the_transcript_tail() {
    use i_slint_backend_testing::ElementHandle;
    use std::time::Duration;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, transcript_controller(), Rc::new(VecModel::default()));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Thread".into(),
        ..Default::default()
    }])));
    ui.set_items(ModelRc::new(VecModel::from(vec![ChatItem {
        id: "message-1".into(),
        kind: ItemKind::Notice,
        text: "Scrolling history\n".repeat(150).into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));

    let button = || ElementHandle::find_by_element_id(&ui, "ChatPane::scroll-bottom-button").next();
    assert!(
        button().is_none(),
        "the button hides while the transcript follows the tail"
    );

    let permissions = ui.global::<crate::ui::ChatPermissionsModel>();
    permissions.set_open(true);
    assert!(!ui.invoke_scroll_chat_wheel(700.0, 300.0, 100000.0));
    permissions.set_open(false);
    assert!(ui.invoke_scroll_chat_wheel(700.0, 300.0, 100000.0));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    let handle = button().expect("the button appears after scrolling up");
    assert_eq!(
        handle.accessible_label().as_deref(),
        Some("Scroll to bottom")
    );

    handle.mock_single_click(slint::platform::PointerEventButton::Left);
    // Let the UI process the follow state before the hide timer can elapse.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    assert!(
        button().is_none(),
        "clicking scrolls back to the tail and hides the button"
    );
}

#[test]
fn one_long_row_does_not_distort_the_transcript_scrollbar() {
    use std::time::Duration;

    let pause = || i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let controller = transcript_controller();
    {
        let mut controller = controller.borrow_mut();
        let chat = controller.create_thread(AgentId::OpenCode, "transcript-scroll");
        let messages = (1..=60)
            .map(|id| {
                let text = if id == 50 { "output\n".repeat(400) } else { "short".into() };
                transcript_message(id, MessageKind::Notice, text)
            })
            .collect();
        controller.test_seed_transcript(chat, messages);
    }
    let _bridge = AppBridge::attach(&ui, controller, Rc::new(VecModel::default()));
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().unwrap();
    for _ in 0..10 {
        pause();
    }
    // Walk up through the history so that the rows are measured.
    for _ in 0..80 {
        ui.invoke_scroll_chat_wheel(500.0, 300.0, 200.0);
        pause();
    }
    let metrics = ui.global::<crate::ui::TranscriptScroll>();
    let total = metrics.get_total();
    // Sixty short rows and one of 400 lines: far less than sixty tall rows.
    assert!(total > 6000.0 && total < 16000.0, "estimated height {total}");
}

fn model_select_option() -> ConfigOption {
    let choice = |value: &str, label: &str, group: &str| crate::app::ConfigChoice {
        value: value.into(),
        label: label.into(),
        group: group.into(),
    };
    config_option(&crate::app::ConfigOption {
        id: "model".into(),
        label: "Model".into(),
        description: None,
        category: "model".into(),
        legacy_mode: false,
        legacy_model: false,
        control: ConfigControl::Select {
            current: "haiku-5-5".into(),
            choices: vec![
                choice("opus-5-5", "Opus 5.5", "Anthropic"),
                choice("haiku-5-5", "Haiku 5.5", "Anthropic"),
                choice("haiku-4-5", "Haiku 4.5", "Anthropic"),
                choice(
                    "deepseek/v4.1-flash-1017",
                    "DeepSeek V4.1 Flash",
                    "DeepSeek",
                ),
                choice("gpt-6-2-sol", "GPT-6.2 Sol", "OpenAI"),
            ],
        },
    })
}

/// Opens the composer model dropdown and returns the recorded
/// `config-select` calls. The bridge installs the `Logic` search handlers
/// and must stay alive.
fn open_model_select(ui: &AppWindow) -> (Rc<RefCell<Vec<(String, String)>>>, AppBridge) {
    use i_slint_backend_testing::ElementHandle;

    let bridge = AppBridge::attach(ui, transcript_controller(), Rc::new(VecModel::default()));
    let picked = Rc::new(RefCell::new(Vec::new()));
    {
        let picked = picked.clone();
        ui.on_config_select(move |id, value| {
            picked
                .borrow_mut()
                .push((id.to_string(), value.to_string()));
        });
    }
    ui.set_config_options(ModelRc::new(VecModel::from(vec![model_select_option()])));
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Test conversation".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    let trigger = ElementHandle::find_by_element_type_name(ui, "Dropdown")
        .next()
        .expect("the composer renders the model dropdown");
    trigger.mock_single_click(slint::platform::PointerEventButton::Left);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    assert!(picked.borrow().is_empty(), "opening must not select");
    (picked, bridge)
}

fn press_keys(ui: &AppWindow, keys: &[slint::SharedString]) {
    for key in keys {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: key.clone() });
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: key.clone() });
    }
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
}

fn typed(text: &str) -> Vec<slint::SharedString> {
    text.chars().map(|c| c.to_string().into()).collect()
}

#[test]
fn attachment_arrow_moves_one_visible_page() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;
    use std::time::Duration;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    ui.set_threads(ModelRc::new(VecModel::from(vec![Thread {
        id: "thread-1".into(),
        title: "Test conversation".into(),
        ..Default::default()
    }])));
    ui.set_current_thread(0);
    ui.set_right_visible(false);
    ui.set_draft_attachments(ModelRc::new(VecModel::from(
        (0..20).map(|id| DraftAttachment {
            marker: format!("Attachment {id}").into(),
            ..Default::default()
        }).collect::<Vec<_>>(),
    )));
    ui.window().set_size(slint::LogicalSize::new(900.0, 620.0));
    ui.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(150));
    let viewport = ElementHandle::find_by_element_id(&ui, "ChatPane::attachment-view")
        .next().expect("attachment viewport");
    let first = ElementHandle::find_by_element_id(&ui, "ChatPane::draft-attachment")
        .next().expect("first attachment");
    let next = ElementHandle::find_by_accessible_label(&ui, "Scroll to later attachments")
        .next().expect("next page arrow");
    let start = first.absolute_position().x;
    let width = viewport.size().width;
    next.mock_single_click(PointerEventButton::Left);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    let moving = start - first.absolute_position().x;
    assert!(moving > 0.0 && moving < width, "The page animates through intermediate positions.");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(155));
    let moved = start - first.absolute_position().x;
    assert!((moved - width).abs() <= 2.0, "Scrolled {moved}px for a {width}px viewport.");
}

#[test]
fn clicking_a_filtered_model_selects_the_original_option() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let (picked, _bridge) = open_model_select(&ui);
    press_keys(&ui, &typed("anthropic haiku 4"));
    let option = ElementHandle::find_by_element_id(&ui, "Dropdown::item-ta")
        .next()
        .expect("one matching model");
    option.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        picked.borrow().as_slice(),
        &[("model".into(), "haiku-4-5".into())],
    );
}

#[test]
fn model_search_selects_the_original_index_of_a_filtered_option() {
    use slint::platform::Key;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let (picked, _bridge) = open_model_select(&ui);
    // Group and label span: "anthropic haiku 4" is only the third option.
    press_keys(&ui, &typed("Anthropic haiku 4"));
    press_keys(&ui, &[Key::Return.into()]);
    assert_eq!(
        picked.borrow().as_slice(),
        [("model".to_owned(), "haiku-4-5".to_owned())]
    );
}

#[test]
fn model_search_moves_the_highlight_with_arrows() {
    use slint::platform::Key;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let (picked, _bridge) = open_model_select(&ui);
    press_keys(&ui, &typed("haiku"));
    // The highlight starts on the current Haiku 5.5; Down reaches Haiku 4.5
    // and stops at the end, Up returns, Down and Enter pick Haiku 4.5.
    press_keys(&ui, &[Key::DownArrow.into(), Key::DownArrow.into()]);
    press_keys(
        &ui,
        &[
            Key::UpArrow.into(),
            Key::DownArrow.into(),
            Key::Return.into(),
        ],
    );
    assert_eq!(
        picked.borrow().as_slice(),
        [("model".to_owned(), "haiku-4-5".to_owned())]
    );
}

#[test]
fn model_search_without_results_ignores_enter_and_escape_keeps_the_value() {
    use slint::platform::Key;

    ensure_testing_backend();
    let ui = AppWindow::new().unwrap();
    let (picked, _bridge) = open_model_select(&ui);
    press_keys(&ui, &typed("gemini"));
    press_keys(&ui, &[Key::Return.into()]);
    assert!(picked.borrow().is_empty());
    press_keys(&ui, &[Key::Escape.into()]);
    assert!(picked.borrow().is_empty());
}
#[test]
fn import_age_uses_whole_units_and_preserves_invalid_timestamps() {
    let updated = "2026-11-22T14:30:52+01:00";
    let timestamp = chrono::DateTime::parse_from_rfc3339(updated).unwrap();
    for (seconds, expected) in [
        (59, "just now"),
        (60, "1 minute ago"),
        (59 * 60, "59 minutes ago"),
        (60 * 60, "1 hour ago"),
        (23 * 3600, "23 hours ago"),
        (86400, "1 day ago"),
        (23 * 86400, "23 days ago"),
    ] {
        let now = timestamp.to_utc() + chrono::TimeDelta::seconds(seconds);
        assert_eq!(import_age(updated, now), (expected.into(), Some(timestamp)));
    }
    assert_eq!(
        import_age("unknown timestamp", timestamp.to_utc()),
        ("unknown timestamp".into(), None),
    );
}

fn desktop_action_scratch(prefix: &str) -> (tempfile::TempDir, std::path::PathBuf, Store) {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-issue-22");
    std::fs::create_dir_all(&root).expect("create scratch root");
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(&root)
        .expect("create scratch");
    let state_dir = dir.path().join("state");
    let store = Store::new(state_dir.join("state.json"));
    (dir, state_dir, store)
}

fn break_desktop_action_store(state_dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(state_dir);
    std::fs::write(state_dir, b"not a directory").expect("break store directory");
}

fn heal_desktop_action_store(state_dir: &std::path::Path) {
    std::fs::remove_file(state_dir).expect("remove broken store marker");
    std::fs::create_dir_all(state_dir).expect("restore store directory");
}

fn desktop_action_launch() -> crate::app::LaunchProvider {
    Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand))
}

fn raw_desktop_action_store(store: &Store) -> serde_json::Value {
    let bytes = std::fs::read(store.path()).expect("read saved state");
    serde_json::from_slice(&bytes).expect("parse saved state")
}

fn add_running_thread_for_desktop_test(
    state: &mut crate::store::PersistedState,
    title: &str,
    workspace: &std::path::Path,
    parent: Option<ThreadId>,
) -> (ThreadId, crate::domain::TurnTicket) {
    let id = state.ids.thread();
    let mut thread =
        crate::domain::Thread::new(id, title, workspace.to_path_buf(), AgentId::OpenCode);
    thread.agent_created = parent.is_some();
    thread.subagent = parent.map(|parent| crate::domain::Subagent {
        parent,
        model: None,
        effort: None,
        stopped_by: None,
    });
    let segment = thread.add_segment(&mut state.ids, AgentId::OpenCode);
    assert!(thread.bind_session(segment, format!("session-{}", id.get())));
    let ticket = thread
        .start_compaction(&mut state.ids, "/compact")
        .expect("running test turn")
        .ticket();
    state.threads.push(thread);
    (id, ticket)
}

fn add_idle_thread_for_desktop_test(
    state: &mut crate::store::PersistedState,
    title: &str,
    workspace: &std::path::Path,
    parent: Option<ThreadId>,
) -> ThreadId {
    let id = state.ids.thread();
    let mut thread =
        crate::domain::Thread::new(id, title, workspace.to_path_buf(), AgentId::OpenCode);
    thread.agent_created = parent.is_some();
    thread.subagent = parent.map(|parent| crate::domain::Subagent {
        parent,
        model: None,
        effort: None,
        stopped_by: None,
    });
    state.threads.push(thread);
    id
}

#[test]
fn desktop_stop_store_failure_keeps_turn_and_retry_clears_notice() {
    ensure_testing_backend();
    let (dir, state_dir, store) = desktop_action_scratch("stop-");
    let mut state = crate::store::PersistedState::empty(UiSettings::default());
    let (thread, ticket) =
        add_running_thread_for_desktop_test(&mut state, "Review release tests", dir.path(), None);
    let queued = state.ids.queue_entry();
    state
        .threads
        .iter_mut()
        .find(|row| row.id == thread)
        .expect("seeded thread")
        .queue
        .push(crate::domain::QueueEntry {
            id: queued,
            text: "queued follow-up".into(),
            screenshots: Vec::new(),
            attachments: Vec::new(),
            host: false,
            steer: None,
            steer_error: None,
        });
    state.selection = Some(thread);
    store.save(&state).expect("seed state");
    let controller = Rc::new(RefCell::new(Controller::new(
        Some(store.clone()),
        state,
        None,
        desktop_action_launch(),
    )));
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));
    ui.set_startup_notice("".into());

    break_desktop_action_store(&state_dir);
    ui.invoke_stop();

    let notice = ui.get_startup_notice();
    assert!(
        notice.starts_with("Could not stop chat. "),
        "stop failure must use the chat error banner: {notice:?}"
    );
    assert!(notice.contains("could not access"), "{notice:?}");
    {
        let controller = controller.borrow();
        let thread = controller
            .thread(thread)
            .expect("failed stop keeps the chat");
        assert_eq!(thread.status, crate::domain::ThreadStatus::Running);
        assert_eq!(thread.active_ticket(), Some(ticket));
        assert_eq!(thread.queue.len(), 1);
        assert_eq!(thread.queue[0].id, queued);
        assert_eq!(thread.queue[0].text, "queued follow-up");
        assert!(thread.pending_send_now.is_none());
    }

    heal_desktop_action_store(&state_dir);
    ui.invoke_stop();

    assert_eq!(ui.get_startup_notice().as_str(), "");
    {
        let controller = controller.borrow();
        let thread = controller.thread(thread).expect("retry stops the chat");
        assert_eq!(thread.status, crate::domain::ThreadStatus::Cancelling);
        assert_eq!(thread.queue.len(), 1);
        assert_eq!(thread.pending_send_now, Some(queued));
    }
    let saved = raw_desktop_action_store(&store);
    let saved = saved["threads"]
        .as_array()
        .expect("saved threads")
        .iter()
        .find(|row| row["id"].as_u64() == Some(thread.get()))
        .expect("saved thread");
    assert_eq!(saved["status"], "cancelling");
    controller.borrow_mut().shutdown();
}

#[test]
fn desktop_stop_all_reports_failures_and_continues_through_children() {
    ensure_testing_backend();
    let (dir, state_dir, store) = desktop_action_scratch("stop-all-");
    let mut state = crate::store::PersistedState::empty(UiSettings::default());
    let (parent, parent_ticket) =
        add_running_thread_for_desktop_test(&mut state, "Parent", dir.path(), None);
    let (first, first_ticket) =
        add_running_thread_for_desktop_test(&mut state, "First child", dir.path(), Some(parent));
    let (second, second_ticket) =
        add_running_thread_for_desktop_test(&mut state, "Second child", dir.path(), Some(parent));
    let idle = add_idle_thread_for_desktop_test(&mut state, "Idle child", dir.path(), Some(parent));
    state.selection = Some(parent);
    store.save(&state).expect("seed state");
    let controller = Rc::new(RefCell::new(Controller::new(
        Some(store.clone()),
        state,
        None,
        desktop_action_launch(),
    )));
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));
    ui.set_startup_notice("".into());

    break_desktop_action_store(&state_dir);
    ui.invoke_stop_all();

    let notice = ui.get_startup_notice();
    assert!(
        notice.starts_with("Could not stop all chats. "),
        "Stop all failure must report through the banner: {notice:?}"
    );
    assert!(notice.contains("First child"), "{notice:?}");
    assert!(notice.contains("Second child"), "{notice:?}");
    assert!(notice.contains("could not access"), "{notice:?}");
    {
        let controller = controller.borrow();
        assert_eq!(
            controller.thread(parent).unwrap().active_ticket(),
            Some(parent_ticket)
        );
        assert_eq!(
            controller.thread(first).unwrap().status,
            crate::domain::ThreadStatus::Running
        );
        assert_eq!(
            controller.thread(first).unwrap().active_ticket(),
            Some(first_ticket)
        );
        assert_eq!(
            controller.thread(second).unwrap().status,
            crate::domain::ThreadStatus::Running
        );
        assert_eq!(
            controller.thread(second).unwrap().active_ticket(),
            Some(second_ticket)
        );
        assert_eq!(
            controller.thread(idle).unwrap().status,
            crate::domain::ThreadStatus::Idle
        );
    }

    heal_desktop_action_store(&state_dir);
    ui.invoke_stop_all();

    assert_eq!(ui.get_startup_notice().as_str(), "");
    {
        let controller = controller.borrow();
        assert_eq!(
            controller.thread(parent).unwrap().active_ticket(),
            Some(parent_ticket)
        );
        for child in [first, second] {
            let thread = controller.thread(child).expect("stopped child");
            assert_eq!(thread.status, crate::domain::ThreadStatus::Cancelling);
            assert_eq!(
                thread
                    .subagent
                    .as_ref()
                    .and_then(|subagent| subagent.stopped_by),
                Some(crate::domain::StoppedBy::User)
            );
        }
        let idle = controller.thread(idle).expect("idle child");
        assert_eq!(idle.status, crate::domain::ThreadStatus::Idle);
        assert!(
            idle.subagent
                .as_ref()
                .is_some_and(|subagent| subagent.stopped_by.is_none())
        );
    }
    let saved = raw_desktop_action_store(&store);
    for child in [first, second] {
        let saved = saved["threads"]
            .as_array()
            .expect("saved threads")
            .iter()
            .find(|row| row["id"].as_u64() == Some(child.get()))
            .expect("saved child");
        assert_eq!(saved["status"], "cancelling");
    }
    controller.borrow_mut().shutdown();
}

#[test]
fn desktop_delete_store_failure_keeps_selection_and_retry_clears_notice() {
    ensure_testing_backend();
    let (dir, state_dir, store) = desktop_action_scratch("delete-");
    let mut state = crate::store::PersistedState::empty(UiSettings::default());
    let target = add_idle_thread_for_desktop_test(&mut state, "Delete me", dir.path(), None);
    let keep = add_idle_thread_for_desktop_test(&mut state, "Keep me", dir.path(), None);
    state.selection = Some(target);
    store.save(&state).expect("seed state");
    let controller = Rc::new(RefCell::new(Controller::new(
        Some(store.clone()),
        state,
        None,
        desktop_action_launch(),
    )));
    let ui = AppWindow::new().unwrap();
    let _bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));
    ui.set_startup_notice("".into());

    break_desktop_action_store(&state_dir);
    ui.invoke_delete_thread(0);

    let notice = ui.get_startup_notice();
    assert!(
        notice.starts_with("Could not delete chat. "),
        "delete failure must use the chat error banner: {notice:?}"
    );
    assert!(notice.contains("could not access"), "{notice:?}");
    {
        let controller = controller.borrow();
        assert!(
            controller.thread(target).is_some(),
            "failed delete keeps the chat"
        );
        assert_eq!(controller.selection(), Some(target));
        assert_eq!(controller.threads().len(), 2);
    }
    assert_eq!(ui.get_threads().row_count(), 2);
    assert_eq!(ui.get_current_thread(), 0);

    heal_desktop_action_store(&state_dir);
    ui.invoke_delete_thread(0);

    assert_eq!(ui.get_startup_notice().as_str(), "");
    {
        let controller = controller.borrow();
        assert!(controller.thread(target).is_none());
        assert!(controller.thread(keep).is_some());
        assert_eq!(controller.selection(), Some(keep));
        assert_eq!(controller.threads().len(), 1);
    }
    assert_eq!(ui.get_threads().row_count(), 1);
    assert_eq!(
        ui.get_threads()
            .row_data(0)
            .expect("remaining row")
            .id
            .as_str(),
        keep.to_string()
    );
    let saved = store.load().expect("load saved delete");
    assert_eq!(saved.threads.len(), 1);
    assert_eq!(saved.threads[0].id, keep);
    assert_eq!(saved.selection, Some(keep));
    controller.borrow_mut().shutdown();
}

#[test]
fn a_chat_with_a_large_end_shows_the_loader_before_its_messages() {
    use i_slint_backend_testing::ElementHandle;

    i_slint_backend_testing::init_no_event_loop();
    let controller = transcript_controller();
    let [short, large] = [(); 2].map(|()| {
        controller.borrow_mut().create_thread(AgentId::OpenCode, transcript_workspace())
    });
    {
        let mut controller = controller.borrow_mut();
        controller.test_seed_transcript(
            short,
            vec![transcript_message(1, MessageKind::Agent, "Short chat.")],
        );
        controller.test_seed_transcript(
            large,
            vec![
                transcript_message(2, MessageKind::Agent, "Earlier reply."),
                transcript_message(3, MessageKind::Agent, "A long line of text.\n".repeat(4000)),
            ],
        );
        controller.select(short);
    }
    let ui = AppWindow::new().unwrap();
    let bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));
    ui.set_right_visible(false);
    ui.show().unwrap();
    let transcript = bridge.view.borrow().transcript.clone();
    let select = |id| {
        let index = bridge.view.borrow().ids.iter().position(|row| *row == id).unwrap();
        ui.invoke_select_thread(index as i32);
        assert_eq!(ui.get_current_thread(), index as i32);
    };
    let state = || {
        let loader = ElementHandle::find_by_accessible_label(&ui, "Loading messages…").next();
        (loader.is_some(), transcript.row_count() > 0)
    };
    let due = |after| bridge.view.borrow_mut().pending_transcript = Some(Instant::now() + after);
    let (loading, loaded) = ((true, false), (false, true));
    assert_eq!(state(), loaded);

    select(large);
    assert_eq!(state(), loading);
    // A refresh before the delay ends must not lay the messages out early.
    due(Duration::from_secs(60));
    bridge.refresh(&ui);
    bridge.pump(&ui);
    assert_eq!(state(), loading);
    due(Duration::ZERO);
    bridge.pump(&ui);
    assert_eq!(state(), loaded);

    select(short);
    assert_eq!(state(), loaded, "a small chat needs no loader");
    // Leaving a chat that still loads drops the pending load.
    select(large);
    select(short);
    assert_eq!(state(), loaded);
    assert!(bridge.view.borrow().pending_transcript.is_none());
}

#[test]
fn only_text_shown_at_the_end_of_a_chat_makes_it_open_slowly() {
    let controller = transcript_controller();
    let id = controller.borrow_mut().create_thread(AgentId::OpenCode, transcript_workspace());
    let model = TranscriptModel::new(&controller);
    let options = |tool_expanded| SegmentOptions { thinking_expanded: false, tool_expanded };
    let slow = |messages, tool_expanded| {
        controller.borrow_mut().test_seed_transcript(id, messages);
        model.opens_slowly(controller.borrow().thread(id).unwrap(), options(tool_expanded))
    };
    let large = "word ".repeat(20_000);

    let tool = || vec![transcript_message(1, MessageKind::Tool, large.clone())];
    assert!(!slow(tool(), false), "collapsed output is not laid out");
    assert!(slow(tool(), true));
    let mut covered = vec![transcript_message(1, MessageKind::Agent, large.clone())];
    covered.extend((2..60).map(|id| transcript_message(id, MessageKind::Agent, "Reply.")));
    assert!(!slow(covered, false), "newer messages fill the window");
}

#[test]
fn diff_lines_appear_before_their_colors_and_keep_them() {
    use crate::git_diff::{DiffLine as Line, LineKind};

    let line = |number, text: &str| Line {
        kind: LineKind::Added,
        old_no: None,
        new_no: Some(number),
        text: text.into(),
    };
    let file = |lines: Vec<Line>| crate::git_diff::DiffFile {
        path: "sample.rs".into(),
        added: lines.len(),
        removed: 0,
        body: lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n"),
        lines,
        binary: false,
        truncated: false,
    };
    let source = file(vec![line(1, "const NAME: &str = \"name\";")]);
    let model = VecModel::default();
    update_diff_files(&model, vec![diff_file(&source, Vec::new())]);
    let lines = model.row_data(0).unwrap().lines;
    assert_eq!(lines.row_data(0).unwrap().tokens.row_count(), 0);

    let mut job = diff_syntax::Job::start(vec![(source.clone(), lines.clone())]).unwrap();
    assert!(job.waits_for(&lines));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while job.waits_for(&lines) && std::time::Instant::now() < deadline {
        job.apply();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(lines.row_data(0).unwrap().tokens.iter().any(|token| token.kind == 2));

    update_diff_files(&model, vec![diff_file(&source, Vec::new())]);
    assert!(model.row_data(0).unwrap().lines == lines, "an unchanged file keeps its colors");
    let changed = file(vec![line(1, "const NAME: &str = \"other\";")]);
    update_diff_files(&model, vec![diff_file(&changed, Vec::new())]);
    assert!(model.row_data(0).unwrap().lines != lines);
}

#[test]
fn chats_of_one_folder_keep_the_diff_and_git_state_on_screen() {
    i_slint_backend_testing::init_no_event_loop();
    let root = transcript_workspace().join(".tmp");
    std::fs::create_dir_all(&root).unwrap();
    let directory = tempfile::tempdir_in(root).unwrap();
    let folder = directory.path().join("work");
    let elsewhere = directory.path().join("elsewhere");
    for folder in [&folder, &elsewhere] {
        std::fs::create_dir_all(folder).unwrap();
        let git = std::process::Command::new("git")
            .arg("-C").arg(folder).args(["init", "-q"]).output().unwrap();
        assert!(git.status.success());
        std::fs::write(folder.join("new.rs"), "let one = 1;\n").unwrap();
    }
    let controller = transcript_controller();
    let [other, second, first] = [&elsewhere, &folder, &folder].map(|folder| {
        controller.borrow_mut().create_thread(AgentId::OpenCode, folder)
    });
    let ui = AppWindow::new().unwrap();
    let bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));
    ui.set_right_visible(true);
    let panel = ui.global::<GitPanelModel>();
    let settle = |ready: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            bridge.pump(&ui);
            if ready() { break; }
            assert!(Instant::now() < deadline, "the folder state did not load");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let select = |id| {
        let index = bridge.view.borrow().ids.iter().position(|row| *row == id).unwrap();
        ui.invoke_select_thread(index as i32);
    };
    let revision = |id| controller.borrow().diff_snapshot(id).unwrap().revision;
    let loaded = || {
        ui.get_diff_files().row_data(0).is_some_and(|file| file.lines.row_count() > 0)
            && panel.get_diff_checked().starts_with("checked ")
    };
    ui.set_right_tab(1);
    settle(&|| panel.get_available() && !panel.get_loading());
    assert!(panel.get_checked().starts_with("checked "));
    ui.set_right_tab(2);
    settle(&loaded);
    ui.set_right_tab(1);
    settle(&|| !panel.get_loading() && !bridge.view.borrow().git.is_reading());

    let lines = ui.get_diff_files().row_data(0).unwrap().lines;
    let (diff, staged) = (revision(first), panel.get_unstaged().row_count());
    select(second);
    assert!(panel.get_available() && !panel.get_loading(), "the Git tab keeps its state");
    assert_eq!(panel.get_unstaged().row_count(), staged);
    bridge.pump(&ui);
    assert!(!panel.get_loading() && !bridge.view.borrow().git.is_reading());
    assert!(ui.get_diff_files().row_data(0).unwrap().lines == lines);
    assert!(loaded());
    assert_eq!(revision(second), diff);

    // An unwatched shell or an inactive window makes the next switch read.
    bridge.view.borrow().watch_outside_changes(&mut controller.borrow_mut(), true);
    select(first);
    assert!(!controller.borrow().diff_snapshot(first).unwrap().loading);
    bridge.view.borrow().watch_outside_changes(&mut controller.borrow_mut(), false);
    select(second);
    assert_eq!(panel.get_diff_checked(), "updating…");
    settle(&|| revision(second) > diff && loaded() && !panel.get_loading());

    #[cfg(unix)]
    {
        bridge.view.borrow_mut().terminal.run_script_command(&ui, &folder, "true").unwrap();
        bridge.view.borrow().watch_outside_changes(&mut controller.borrow_mut(), true);
        select(first);
        assert!(controller.borrow().diff_snapshot(first).unwrap().loading);
        settle(&|| loaded() && !panel.get_loading());
    }

    select(other);
    assert_eq!(ui.get_diff_files().row_count(), 0, "nothing of the old folder stays");
    assert_eq!(ui.get_diff_status(), "Loading changes…");
    assert_eq!(panel.get_diff_checked(), "");
    assert!(!panel.get_available() && panel.get_checked().is_empty());
    settle(&|| panel.get_available());
    let diff = revision(other);
    panel.invoke_action("refresh".into(), "".into());
    settle(&|| revision(other) > diff && !panel.get_loading());
    controller.borrow_mut().shutdown();
}

#[test]
fn the_diff_age_names_the_day_only_for_an_older_read() {
    use chrono::TimeZone;
    let time = |day, hour| chrono::Local.with_ymd_and_hms(2026, 12, day, hour, 5, 0).unwrap();
    let snapshot = |loading, read_at| DiffSnapshot { loading, read_at, ..Default::default() };
    let age = |snapshot: &DiffSnapshot| diff_age(Some(snapshot), time(24, 12));
    assert_eq!(age(&snapshot(false, Some(time(24, 9)))), "checked 09:05");
    assert_eq!(age(&snapshot(false, Some(time(3, 18)))), "checked Dec 3 18:05");
    assert_eq!(age(&snapshot(true, Some(time(24, 9)))), "updating…");
    assert_eq!(age(&snapshot(true, None)), "");
    assert_eq!(diff_status(Some(&snapshot(true, None))), "Loading changes…");
}

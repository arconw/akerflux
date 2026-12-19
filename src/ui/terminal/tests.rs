use super::*;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::vte::ansi::Processor;
use std::time::Duration;

fn palette() -> Palette {
    let rgb = |r, g, b| Pixel::new(r, g, b);
    Palette {
        foreground: rgb(220, 220, 220),
        background: rgb(20, 20, 20),
        cursor: rgb(120, 160, 255),
        selection_background: rgb(120, 160, 255),
        selection_foreground: rgb(10, 10, 10),
        ansi: [
            rgb(40, 40, 40),
            rgb(220, 80, 80),
            rgb(100, 200, 100),
            rgb(220, 200, 100),
            rgb(90, 140, 240),
            rgb(200, 120, 240),
            rgb(100, 200, 220),
            rgb(220, 220, 220),
            rgb(100, 100, 100),
            rgb(255, 120, 120),
            rgb(140, 240, 140),
            rgb(255, 230, 130),
            rgb(130, 180, 255),
            rgb(230, 150, 255),
            rgb(140, 230, 240),
            rgb(255, 255, 255),
        ],
    }
}

fn term(cols: usize, rows: usize) -> Term<VoidListener> {
    Term::new(
        alacritty_terminal::term::Config::default(),
        &TermSize { cols, rows },
        VoidListener,
    )
}

fn feed(term: &mut Term<VoidListener>, bytes: &[u8]) {
    let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
    parser.advance(term, bytes);
}

fn key(key: slint::platform::Key) -> String {
    char::from(key).to_string()
}

fn models<T: Clone>(model: &slint::ModelRc<T>) -> Vec<T> {
    model.iter().collect()
}

#[cfg(unix)]
fn ui_rows_text(ui: &AppWindow) -> String {
    let mut text = String::new();
    let cell_width = ui.get_terminal_cell_width().max(1.0);
    for row in ui.get_terminal_rows().iter() {
        let mut column = 0;
        for run in row.runs.iter() {
            let start = (run.x / cell_width).round() as usize;
            text.extend(std::iter::repeat_n(' ', start.saturating_sub(column)));
            text.push_str(&run.text);
            column = start + unicode_width::UnicodeWidthStr::width(run.text.as_str());
        }
        text.push('\n');
    }
    text
}

#[test]
fn key_table_covers_control_alt_arrows_function_keys_and_paste() {
    let plain = KeyModifiers::default();
    let control = KeyModifiers {
        control: true,
        ..KeyModifiers::default()
    };
    let shift = KeyModifiers {
        shift: true,
        ..KeyModifiers::default()
    };
    let alt = KeyModifiers {
        alt: true,
        ..KeyModifiers::default()
    };
    let ctrl_shift = KeyModifiers {
        control: true,
        shift: true,
        ..KeyModifiers::default()
    };
    let mode = TermMode::default();
    let app = TermMode::APP_CURSOR;

    assert_eq!(encode_key("c", control, mode).as_deref(), Some(&[0x03][..]));
    assert_eq!(encode_key("C", ctrl_shift, mode), None);
    assert_eq!(encode_key("v", ctrl_shift, mode), None);
    assert_eq!(
        encode_key("f", alt, mode).as_deref(),
        Some(&[0x1b, b'f'][..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::UpArrow), plain, mode).as_deref(),
        Some(&b"\x1b[A"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::UpArrow), plain, app).as_deref(),
        Some(&b"\x1bOA"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::LeftArrow), shift, mode).as_deref(),
        Some(&b"\x1b[1;2D"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::F5), plain, mode).as_deref(),
        Some(&b"\x1b[15~"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::F1), plain, mode).as_deref(),
        Some(&b"\x1bOP"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::Tab), plain, mode).as_deref(),
        Some(&b"\t"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::Backtab), plain, mode).as_deref(),
        Some(&b"\x1b[Z"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::Return), plain, mode).as_deref(),
        Some(&b"\r"[..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::Backspace), plain, mode).as_deref(),
        Some(&[0x7f][..])
    );
    assert_eq!(
        encode_key(&key(slint::platform::Key::Delete), plain, mode).as_deref(),
        Some(&b"\x1b[3~"[..])
    );
    assert_eq!(
        encode_key("界", plain, mode).as_deref(),
        Some("界".as_bytes())
    );
    assert_eq!(paste_bytes("one\ntwo", true), b"\x1b[200~one\ntwo\x1b[201~");
    assert_eq!(paste_bytes("one", false), b"one");
}

#[test]
fn app_shortcuts_and_meta_chords_are_not_encoded() {
    let ctrl_shift = KeyModifiers {
        control: true,
        shift: true,
        ..KeyModifiers::default()
    };
    let meta = KeyModifiers {
        meta: true,
        ..KeyModifiers::default()
    };
    let mode = TermMode::default();
    assert_eq!(encode_key(" ", ctrl_shift, mode), None);
    assert_eq!(encode_key("a", meta, mode), None);
    assert_eq!(encode_key(&key(slint::platform::Key::F4), meta, mode), None);
    assert_eq!(
        encode_key(
            &key(slint::platform::Key::Tab),
            KeyModifiers {
                control: true,
                ..KeyModifiers::default()
            },
            mode
        ),
        None
    );
    // Control letters that do produce terminal input stay encoded.
    assert_eq!(
        encode_key("a", ctrl_shift, mode).as_deref(),
        Some(&[0x01][..])
    );
}

#[test]
fn grid_cells_convert_to_colors_wide_cells_and_selection() {
    let mut term = term(20, 4);
    feed(
        &mut term,
        b"\x1b[31mABC\x1b[0m \x1b[1;32mD\x1b[0m \xe7\x95\x8c \x1b[7mX\x1b[0m",
    );
    let palette = palette();
    let selection = SelectionRange::new(
        Point::new(Line(0), Column(0)),
        Point::new(Line(0), Column(1)),
        false,
    );
    let row = build_row_model(&term, 0, 0, Some(selection), &palette);
    assert_eq!(row.cells[0].character, 'A');
    assert_eq!(row.cells[0].foreground, palette.selection_foreground);
    assert_eq!(row.cells[0].background, palette.selection_background);
    assert!(row.cells[0].selected);
    assert_eq!(row.cells[1].foreground, palette.selection_foreground);
    assert_eq!(row.cells[2].foreground, palette.ansi[1]);
    assert!(!row.cells[2].selected);
    assert_eq!(row.cells[4].character, 'D');
    assert!(row.cells[4].bold);
    assert_eq!(row.cells[4].foreground, palette.ansi[10]);
    assert_eq!(row.cells[6].character, '界');
    assert_eq!(row.cells[6].width, 2);
    assert_eq!(row.cells[7].width, 0);
    let inverse = row.cells.iter().find(|cell| cell.character == 'X').unwrap();
    assert_eq!(inverse.background, palette.foreground);
    assert_eq!(inverse.foreground, palette.background);
    assert!(row.text().contains("ABC D 界 X"));
}

#[test]
fn rows_become_text_runs_fills_and_rules() {
    let mut term = term(20, 2);
    feed(
        &mut term,
        b"A\x1b[1;32mB\x1b[0m C\x1b[4mD\x1b[0m \x1b[9mE\x1b[0m",
    );
    let palette = palette();
    let selection = SelectionRange::new(
        Point::new(Line(0), Column(0)),
        Point::new(Line(0), Column(0)),
        false,
    );
    let model = build_row_model(&term, 0, 0, Some(selection), &palette);
    let row = terminal_row(&model, &palette, None, 10.0, 20.0);

    let runs = models(&row.runs);
    assert_eq!(
        runs.iter().map(|run| run.text.as_str()).collect::<Vec<_>>(),
        ["A", "B", "CD", "E"]
    );
    assert_eq!(
        runs.iter().map(|run| run.x).collect::<Vec<_>>(),
        [0.0, 10.0, 30.0, 60.0]
    );
    assert_eq!(runs[0].foreground, palette.selection_foreground.color());
    assert!(runs[1].bold);
    assert_eq!(runs[1].foreground, palette.ansi[10].color());

    let fills = models(&row.fills);
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].x, 0.0);
    assert_eq!(fills[0].width, 10.0);
    assert_eq!(fills[0].color, palette.selection_background.color());

    let rules = models(&row.rules);
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].color, palette.foreground.color());
    assert_eq!(rules[1].color, palette.foreground.color());
}

#[test]
fn block_cursor_is_a_fill_with_inverted_text() {
    let mut term = term(10, 2);
    feed(&mut term, b"\x1b[34mABC");
    let palette = palette();
    let model = build_row_model(&term, 0, 0, None, &palette);
    let row = terminal_row(&model, &palette, Some((2, CursorShape::Block)), 10.0, 20.0);

    let fills = models(&row.fills);
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].x, 20.0);
    assert_eq!(fills[0].width, 10.0);
    assert_eq!(fills[0].color, palette.cursor.color());

    let runs = models(&row.runs);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].text.as_str(), "AB");
    assert_eq!(runs[1].text.as_str(), "C");
    assert_eq!(runs[1].foreground, palette.background.color());

    let cursor_run = terminal_row(&model, &palette, Some((1, CursorShape::Block)), 10.0, 20.0);
    let runs = models(&cursor_run.runs);
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[1].text.as_str(), "B");
    assert_eq!(runs[1].foreground, palette.background.color());
}

#[test]
fn wide_glyphs_get_their_own_run_and_keep_the_grid() {
    let mut term = term(10, 1);
    feed(&mut term, "界A".as_bytes());
    let palette = palette();
    let model = build_row_model(&term, 0, 0, None, &palette);
    let row = terminal_row(&model, &palette, None, 10.0, 20.0);
    let runs = models(&row.runs);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].text.as_str(), "界");
    assert_eq!(runs[0].x, 0.0);
    assert_eq!(runs[1].text.as_str(), "A");
    assert_eq!(runs[1].x, 20.0);
}

#[test]
fn scroll_display_changes_visible_rows() {
    let mut term = term(8, 2);
    feed(&mut term, b"one\r\ntwo\r\nthree\r\nfour");
    term.scroll_display(Scroll::Delta(2));
    let palette = palette();
    let top = build_row_model(&term, 0, term.grid().display_offset(), None, &palette);
    let bottom = build_row_model(&term, 1, term.grid().display_offset(), None, &palette);
    assert!(top.text().contains("one"));
    assert!(bottom.text().contains("two"));
}

#[cfg(unix)]
fn screen_text(session: &TerminalSession) -> String {
    let term = session.term().lock();
    let palette = palette();
    let mut text = String::new();
    for row in 0..term.screen_lines() {
        text.push_str(
            &build_row_model(&term, row, term.grid().display_offset(), None, &palette).text(),
        );
        text.push('\n');
    }
    text
}

#[cfg(unix)]
fn wait_for(session: &TerminalSession, needle: &str, timeout: Duration) -> String {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let _ = session.drain();
        let text = screen_text(session);
        if text.contains(needle) {
            return text;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out waiting for {needle:?} in:\n{text}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn pty_spawn_echo_and_resize_round_trip() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/terminal-tests");
    std::fs::create_dir_all(&root).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("pty-")
        .tempdir_in(&root)
        .unwrap();
    let mut session = TerminalSession::spawn("/bin/sh", directory.path(), 40, 12).unwrap();
    session.write(b"printf 'akerflux-echo\\n'\n");
    let text = wait_for(&session, "akerflux-echo", Duration::from_secs(5));
    assert!(text.contains("akerflux-echo"));

    session.write(b"stty size\n");
    wait_for(&session, "12 40", Duration::from_secs(5));
    session.resize(60, 20);
    session.write(b"stty size\n");
    let text = wait_for(&session, "20 60", Duration::from_secs(5));
    assert!(text.contains("20 60"));
    session.write(b"exit\n");
    session.shutdown();
}

#[cfg(unix)]
fn testing_ui() -> AppWindow {
    let _ = i_slint_core::platform::set_platform(Box::new(
        i_slint_backend_testing::TestingBackend::new(
            i_slint_backend_testing::TestingBackendOptions {
                mock_time: true,
                threading: false,
                renderer_name: Some("software".into()),
            },
        ),
    ));
    let ui = AppWindow::new().unwrap();
    ui.set_right_visible(true);
    ui.set_right_tab(3);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    ui
}

#[cfg(unix)]
#[test]
fn terminal_ui_pumps_pty_output_into_the_window_rows() {
    let ui = testing_ui();

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/terminal-tests");
    std::fs::create_dir_all(&root).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("ui-pump-")
        .tempdir_in(&root)
        .unwrap();
    let session = TerminalSession::spawn("/bin/sh", directory.path(), 40, 12).unwrap();
    session.write(b"printf 'ui-render-check\\n'\n");
    let workspace = directory.path().to_path_buf();
    let mut terminal = TerminalUi::new();
    terminal.slots.insert(
        workspace.clone(),
        WorkspaceTerminal {
            session: Some(session),
            view: TerminalView::default(),
            exited: false,
            spawn_error: String::new(),
        },
    );
    terminal.active = Some(workspace.clone());

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        terminal.pump_active(&ui);
        let text = screen_text(
            terminal
                .slots
                .get(&workspace)
                .and_then(|slot| slot.session.as_ref())
                .expect("session"),
        );
        if text.contains("ui-render-check") {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out waiting for the terminal rows:\n{text}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    terminal.pump_active(&ui);
    let rows = ui.get_terminal_rows();
    assert!(rows.row_count() > 0);
    assert!(ui.get_terminal_cell_width() > 1.0);
    assert!(ui.get_terminal_cell_height() > 1.0);
    let snapshot = ui.window().take_snapshot().unwrap();
    assert!(snapshot.width() > 0 && snapshot.height() > 0);
    assert_eq!(ui.get_terminal_message().as_str(), "");

    // Output that arrives without a key event must still drain its wakeup and
    // replace the visible rows.
    terminal.pump_active(&ui);
    terminal
        .slots
        .get(&workspace)
        .and_then(|slot| slot.session.as_ref())
        .expect("session")
        .write(b"printf 'second-wakeup\\n'\n");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        terminal.pump_active(&ui);
        if ui_rows_text(&ui).contains("second-wakeup") {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "timed out waiting for the second wakeup in:\n{}",
                ui_rows_text(&ui)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let before = terminal.last_geometry.expect("initial terminal geometry");
    ui.window()
        .set_size(slint::LogicalSize::new(1660.0, 1000.0));
    ui.set_right_width(760.0);
    terminal.pump_active(&ui);
    let after = terminal.last_geometry.expect("resized terminal geometry");
    assert!(after.cols > before.cols && after.rows > before.rows);
    let pane =
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "TerminalPane")
            .next()
            .expect("visible terminal pane")
            .size();
    assert_eq!(
        after.cols,
        ((pane.width - 2.0 * PADDING) / after.cell_width) as usize
    );
    assert_eq!(
        after.rows,
        ((pane.height - 2.0 * PADDING) / after.cell_height) as usize
    );
    assert_eq!(ui.get_terminal_rows().row_count(), after.rows);

    let session = terminal.slots[&workspace].session.as_ref().unwrap();
    session.write(b"stty size\n");
    wait_for(
        session,
        &format!("{} {}", after.rows, after.cols),
        Duration::from_secs(5),
    );

    let row = after.rows - 1;
    let col = after.cols - 4;
    session.write(format!("printf '\\033[{};{}Hedge\\033[1;1H'\n", row + 1, col + 1).as_bytes());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        terminal.pump_active(&ui);
        let last_row = ui.get_terminal_rows().row_data(row).expect("last row");
        if last_row.runs.iter().any(|run| run.text.ends_with("edge")) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "output never reached the bottom of the expanded pane"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let x = PADDING + (col as f32 + 0.1) * after.cell_width;
    let y = PADDING + (row as f32 + 0.5) * after.cell_height;
    let modifiers = KeyModifiers::default();
    terminal.mouse_pressed(&ui, 0, x, y, modifiers);
    terminal.mouse_moved(x + after.cell_width * 3.8, y, modifiers);
    terminal.mouse_released(&ui, x + after.cell_width * 3.8, y, modifiers);
    assert_eq!(
        terminal.slots[&workspace]
            .session
            .as_ref()
            .unwrap()
            .term
            .lock()
            .selection_to_string()
            .as_deref(),
        Some("edge")
    );

    {
        let slot = terminal.slots.get_mut(&workspace).expect("slot");
        if let Some(mut session) = slot.session.take() {
            session.shutdown();
        }
        slot.exited = true;
        slot.view.message = "Shell exited. Press Enter to restart.".into();
    }
    let enter = char::from(slint::platform::Key::Return).to_string();
    assert!(terminal.key(&ui, &enter, KeyModifiers::default()));
    let slot = terminal.slots.get(&workspace).expect("slot");
    assert!(!slot.exited);
    assert!(slot.session.is_some());
    drop(terminal);
}

#[cfg(unix)]
#[test]
fn script_runs_multiline_input_in_the_workspace_shell() {
    let ui = testing_ui();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    let directory = tempfile::tempdir_in(root).unwrap();
    let workspace = directory.path();
    let session = TerminalSession::spawn("/bin/sh", workspace, 60, 20).unwrap();
    let mut terminal = TerminalUi::new();
    terminal.slots.insert(
        workspace.to_path_buf(),
        WorkspaceTerminal {
            session: Some(session),
            view: TerminalView::default(),
            exited: false,
            spawn_error: String::new(),
        },
    );
    terminal
        .run_script_command(
            &ui,
            workspace,
            "printf 'first\\n' > script-result\nprintf 'second\\n' >> script-result\nexit",
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let session = terminal.slots[workspace].session.as_ref().unwrap();
    while !session
        .drain()
        .iter()
        .any(|event| matches!(event, TerminalEvent::ChildExit(_) | TerminalEvent::Exit))
    {
        assert!(Instant::now() < deadline, "script shell did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(workspace.join("script-result")).unwrap(),
        "first\nsecond\n"
    );
    terminal
        .slots
        .get_mut(workspace)
        .unwrap()
        .session
        .as_mut()
        .unwrap()
        .shutdown();
}

#[cfg(unix)]
#[test]
fn sgr_mouse_reports_pointer_release_at_its_cell_and_shift_drag_selects() {
    let ui = testing_ui();
    ui.window().set_size(slint::LogicalSize::new(1660.0, 900.0));
    ui.set_right_width(760.0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&root).expect("scratch root");
    let directory = tempfile::tempdir_in(root).expect("scratch directory");
    let workspace = directory.path().to_path_buf();
    let session = TerminalSession::spawn("/bin/sh", &workspace, 60, 20).expect("test shell");
    session.write(b"stty -icanon -echo; printf '\\033[?1002h\\033[?1006h'; od -An -tx1 -N28 | tr -d ' \\n'; printf '\\n'\n");
    let mut slot = WorkspaceTerminal::new();
    slot.session = Some(session);
    let mut terminal = TerminalUi::new();
    terminal.slots.insert(workspace.clone(), slot);
    terminal.active = Some(workspace.clone());
    terminal.pump_active(&ui);
    let geometry = terminal.last_geometry.expect("terminal geometry");
    let session = terminal.slots[&workspace].session.as_ref().unwrap();
    let modes = TermMode::SGR_MOUSE | TermMode::MOUSE_DRAG;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.term().lock().mode().contains(modes) {
        assert!(
            Instant::now() < deadline,
            "shell did not enable mouse reporting"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let cell_x = |col: f32| PADDING + (col + 0.5) * geometry.cell_width;
    let cell_y = |row: f32| PADDING + (row + 0.5) * geometry.cell_height;
    let shift = KeyModifiers {
        shift: true,
        ..KeyModifiers::default()
    };
    terminal.mouse_pressed(&ui, 0, cell_x(1.0), cell_y(0.0), shift);
    terminal.mouse_moved(cell_x(3.0), cell_y(0.0), shift);
    terminal.mouse_released(&ui, cell_x(3.0), cell_y(0.0), shift);
    assert!(
        terminal.slots[&workspace]
            .session
            .as_ref()
            .unwrap()
            .term()
            .lock()
            .selection
            .is_some()
    );

    let plain = KeyModifiers::default();
    terminal.mouse_pressed(&ui, 0, cell_x(1.0), cell_y(1.0), plain);
    terminal.mouse_moved(cell_x(2.0), cell_y(1.0), plain);
    // The release arrives in another cell without an intervening move event.
    terminal.mouse_released(&ui, cell_x(4.0), cell_y(3.0), plain);
    let session = terminal.slots[&workspace].session.as_ref().unwrap();
    let expected: String = b"\x1b[<0;2;2M\x1b[<32;3;2M\x1b[<0;5;4m"
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    wait_for(session, &expected, Duration::from_secs(5));
    session.write(b"exit\n");
}

#[cfg(unix)]
#[test]
fn selection_starts_after_drag_and_clears_on_input() {
    let ui = testing_ui();

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/terminal-tests");
    std::fs::create_dir_all(&root).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("ui-selection-")
        .tempdir_in(&root)
        .unwrap();
    let session = TerminalSession::spawn("/bin/sh", directory.path(), 40, 12).unwrap();
    let workspace = directory.path().to_path_buf();
    let mut terminal = TerminalUi::new();
    terminal.slots.insert(
        workspace.clone(),
        WorkspaceTerminal {
            session: Some(session),
            view: TerminalView::default(),
            exited: false,
            spawn_error: String::new(),
        },
    );
    terminal.active = Some(workspace.clone());
    terminal.pump_active(&ui);

    let geometry = terminal.last_geometry.expect("geometry");
    let x = geometry.padding + geometry.cell_width * 2.0;
    let y = geometry.padding + geometry.cell_height;
    let has_selection = |terminal: &TerminalUi| {
        let slot = terminal.slots.get(&workspace).expect("slot");
        let session = slot.session.as_ref().expect("session");
        let term = session.term().lock();
        term.selection
            .as_ref()
            .and_then(|selection| selection.to_range(&term))
            .is_some()
    };

    // A click with no movement must not leave a one-cell selection behind.
    terminal.mouse_pressed(&ui, 0, x, y, KeyModifiers::default());
    terminal.mouse_moved(x, y, KeyModifiers::default());
    terminal.mouse_released(&ui, x, y, KeyModifiers::default());
    assert!(!has_selection(&terminal));

    // Click history survives release, so repeated clicks select a word and line.
    terminal.slots.get_mut(&workspace).unwrap().view.pointer = PointerState::default();
    for (expected, selection_type) in [
        (1, None),
        (2, Some(SelectionType::Semantic)),
        (3, Some(SelectionType::Lines)),
    ] {
        terminal.mouse_pressed(&ui, 0, x, y, KeyModifiers::default());
        let pointer = &terminal.slots.get(&workspace).unwrap().view.pointer;
        assert_eq!(pointer.click_count, expected);
        if let Some(selection_type) = selection_type {
            let session = terminal
                .slots
                .get(&workspace)
                .unwrap()
                .session
                .as_ref()
                .unwrap();
            assert_eq!(
                session.term().lock().selection.as_ref().unwrap().ty,
                selection_type
            );
        }
        terminal.mouse_released(&ui, x, y, KeyModifiers::default());
        assert_eq!(
            terminal
                .slots
                .get(&workspace)
                .unwrap()
                .view
                .pointer
                .click_count,
            expected,
            "release preserves the click count"
        );
    }

    // Dragging to another cell selects text.
    let drag_x = x + geometry.cell_width * 6.0;
    terminal.mouse_pressed(&ui, 0, drag_x, y, KeyModifiers::default());
    let end_x = drag_x + geometry.cell_width * 4.0;
    terminal.mouse_moved(end_x, y, KeyModifiers::default());
    terminal.mouse_released(&ui, end_x, y, KeyModifiers::default());
    assert!(has_selection(&terminal));

    assert!(terminal.mouse_pressed(&ui, 2, drag_x, y, KeyModifiers::default()));
    assert!(
        has_selection(&terminal),
        "the context menu keeps the current selection"
    );

    // Typing clears the selection.
    terminal.key(&ui, "x", KeyModifiers::default());
    assert!(!has_selection(&terminal));

    // App shortcuts are not consumed by the terminal.
    let ctrl_shift = KeyModifiers {
        control: true,
        shift: true,
        ..KeyModifiers::default()
    };
    assert!(!terminal.key(&ui, " ", ctrl_shift));

    {
        let slot = terminal.slots.get_mut(&workspace).expect("slot");
        if let Some(mut session) = slot.session.take() {
            // End the fixture's shell with a command after the typing check.
            // PTY shutdown alone waits on a shell that can ignore SIGHUP.
            session.write(b"\x15exit\n");
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if session
                    .drain()
                    .iter()
                    .any(|event| matches!(event, TerminalEvent::ChildExit(_) | TerminalEvent::Exit))
                {
                    break;
                }
                assert!(Instant::now() < deadline, "the fixture shell did not exit");
                std::thread::sleep(Duration::from_millis(10));
            }
            session.shutdown();
        }
    }
    drop(terminal);
}

#[test]
#[ignore = "manual headless performance check"]
fn terminal_render_benchmark() {
    let _ = i_slint_core::platform::set_platform(Box::new(
        i_slint_backend_testing::TestingBackend::new(
            i_slint_backend_testing::TestingBackendOptions {
                mock_time: true,
                threading: false,
                renderer_name: Some("software".into()),
            },
        ),
    ));

    let cols = 120;
    let rows = 40;
    let mut main_term = term(cols, rows);
    let mut payload = String::with_capacity(cols * rows);
    for row in 0..rows {
        payload.push_str(&format!(
            "{row:02} the quick brown fox jumps over the lazy dog 0123456789 {}\r\n",
            "x".repeat(cols / 2)
        ));
    }
    feed(&mut main_term, payload.as_bytes());

    let palette = palette();
    let ui = AppWindow::new().unwrap();
    ui.set_right_visible(true);
    ui.set_right_tab(3);
    ui.set_right_width(420.0);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    let cell_width = ui.get_terminal_cell_width().max(8.0);
    let cell_height = ui.get_terminal_cell_height().max(16.0);

    let rows_model = Rc::new(VecModel::from(vec![TerminalRow::default(); rows]));
    let repaint = |term: &Term<VoidListener>, rows_model: &Rc<VecModel<TerminalRow>>| {
        let (selection, cursor, display_offset) = {
            let content = term.renderable_content();
            (content.selection, content.cursor, content.display_offset)
        };
        for row in 0..rows {
            let model = build_row_model(term, row, display_offset, selection, &palette);
            let cursor = (cursor_row(&cursor, display_offset, rows) == Some(row))
                .then_some((cursor.point.column.0, cursor.shape));
            rows_model.set_row_data(
                row,
                terminal_row(&model, &palette, cursor, cell_width, cell_height),
            );
        }
        ui.set_terminal_rows(ModelRc::new(rows_model.clone()));
        let _ = ui.window().take_snapshot().unwrap();
    };

    for _ in 0..5 {
        repaint(&main_term, &rows_model);
    }
    let mut timings = Vec::new();
    for _ in 0..60 {
        let started = std::time::Instant::now();
        repaint(&main_term, &rows_model);
        timings.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    timings.sort_by(f64::total_cmp);
    let median = timings[timings.len() / 2];
    let p95 = timings[timings.len() * 95 / 100];
    println!(
        "full grid rows {:}x{:} cells, {}x{} px cells: median {median:.2} ms, p95 {p95:.2} ms",
        cols, rows, cell_width, cell_height
    );

    for (label, bytes) in [
        (
            "seq 1 200000",
            (1..=200_000).map(|n| format!("{n}\n")).collect::<String>(),
        ),
        ("yes | head -c 5M", "y\n".repeat(2_500_000)),
    ] {
        let mut scroll_term = term(cols, rows);
        let scroll_rows = Rc::new(VecModel::from(vec![TerminalRow::default(); rows]));
        let mut parse = std::time::Duration::ZERO;
        let mut paint = std::time::Duration::ZERO;
        let mut frames = 0;
        for chunk in bytes.as_bytes().chunks(64 * 1024) {
            let started = std::time::Instant::now();
            feed(&mut scroll_term, chunk);
            parse += started.elapsed();
            let started = std::time::Instant::now();
            let damage = take_damage(&mut scroll_term);
            let (selection, cursor, display_offset) = {
                let content = scroll_term.renderable_content();
                (content.selection, content.cursor, content.display_offset)
            };
            let dirty = match damage {
                Damage::Full => (0..rows).collect::<Vec<_>>(),
                Damage::Rows(rows) => rows,
            };
            for row in dirty {
                let model = build_row_model(&scroll_term, row, display_offset, selection, &palette);
                let cursor = (cursor_row(&cursor, display_offset, rows) == Some(row))
                    .then_some((cursor.point.column.0, cursor.shape));
                scroll_rows.set_row_data(
                    row,
                    terminal_row(&model, &palette, cursor, cell_width, cell_height),
                );
            }
            ui.set_terminal_rows(ModelRc::new(scroll_rows.clone()));
            let _ = ui.window().take_snapshot().unwrap();
            paint += started.elapsed();
            frames += 1;
        }
        let painted_ms = paint.as_secs_f64() * 1000.0;
        println!(
            "{label}: {} bytes, parse {:.1} ms, {frames} painted frames {painted_ms:.1} ms total, {:.2} ms/frame",
            bytes.len(),
            parse.as_secs_f64() * 1000.0,
            painted_ms / frames as f64
        );
    }

    #[cfg(unix)]
    for (label, command) in [
        ("pty seq 1 200000", "seq 1 200000; exit\n"),
        ("pty yes | head -c 5M", "yes | head -c 5000000; exit\n"),
    ] {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/terminal-tests");
        std::fs::create_dir_all(&root).unwrap();
        let started = std::time::Instant::now();
        let mut session = TerminalSession::spawn("/bin/sh", &root, cols, rows).unwrap();
        session.write(command.as_bytes());
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let events = session.drain();
            if events
                .iter()
                .any(|event| matches!(event, TerminalEvent::ChildExit(_) | TerminalEvent::Exit))
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("pty benchmark timed out for {label}");
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let elapsed = started.elapsed();
        let text = {
            let term = session.term().lock();
            build_row_model(&term, 0, term.grid().display_offset(), None, &palette).text()
        };
        println!(
            "{label}: pty and parser completed in {:.1} ms; first visible row {:?}",
            elapsed.as_secs_f64() * 1000.0,
            text
        );
        session.shutdown();
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the isolated akerflux-test Wayland compositor and Vim/htop packages"]
fn wayland_terminal_paints_fullscreen_apps_and_fast_output() {
    use std::cell::RefCell;

    assert_eq!(
        std::env::var("WAYLAND_DISPLAY").as_deref(),
        Ok("akerflux-test")
    );
    let packages = PathBuf::from(std::env::var_os("AKERFLUX_TUI_SMOKE_ROOT").unwrap());
    let binary = |name| {
        shell_words::quote(packages.join("usr/bin").join(name).to_str().unwrap()).into_owned()
    };
    let vim = binary("vim");
    let htop = binary("htop");
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia".into())
        .select()
        .unwrap();
    let ui = AppWindow::new().unwrap();
    ui.set_right_tab(3);
    ui.set_right_width(560.0);
    ui.window().set_size(slint::LogicalSize::new(1024.0, 768.0));
    ui.show().unwrap();

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    let scratch = tempfile::tempdir_in(root).unwrap();
    let workspace = scratch.path().to_path_buf();
    std::fs::write(workspace.join("smoke.txt"), "akerflux-wayland-vim\n").unwrap();
    let session = TerminalSession::spawn("/bin/sh", &workspace, 74, 34).unwrap();
    session.write(format!("LC_ALL=C {vim} -u NONE -i NONE -n smoke.txt && LC_ALL=C {htop} -p $$ && seq 1 200000 && printf '\\nFAST-OUTPUT-END\\n'\n").as_bytes());
    let mut terminal = TerminalUi::new();
    terminal.active = Some(workspace.clone());
    terminal.slots.insert(
        workspace.clone(),
        WorkspaceTerminal {
            session: Some(session),
            view: TerminalView::default(),
            exited: false,
            spawn_error: String::new(),
        },
    );

    let start = Instant::now();
    let mut stage = 0;
    let outcome = Rc::new(RefCell::new(None));
    let result = outcome.clone();
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(16),
        move || {
            let ui = weak.upgrade().unwrap();
            terminal.pump_active(&ui);
            let rendered = ui_rows_text(&ui);
            let command = match stage {
                0 if rendered.contains("akerflux-wayland-vim") => Some(":qa!\r"),
                1 if rendered.contains("Tasks:") => Some("q"),
                2 if rendered
                    .lines()
                    .any(|line| line.trim() == "FAST-OUTPUT-END")
                    && rendered.lines().any(|line| line.trim() == "200000") =>
                {
                    Some("exit\n")
                }
                _ => None,
            };
            if let Some(command) = command {
                let session = terminal.slots[&workspace].session.as_ref().unwrap();
                session.write(command.as_bytes());
                stage += 1;
            }
            if stage == 3 && terminal.slots[&workspace].exited {
                result.replace(Some(Ok(start.elapsed())));
                slint::quit_event_loop().unwrap();
            } else if start.elapsed() >= Duration::from_secs(30) {
                result.replace(Some(Err(format!(
                    "timed out at TUI stage {stage}\n{rendered}"
                ))));
                slint::quit_event_loop().unwrap();
            }
        },
    );
    slint::run_event_loop().unwrap();
    timer.stop();
    eprintln!(
        "Vim, htop and 200,000 lines painted in {:?}",
        outcome.take().unwrap().unwrap()
    );
}

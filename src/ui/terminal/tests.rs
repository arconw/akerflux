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
#[test]
fn terminal_ui_pumps_pty_output_into_the_window_image() {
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
    ui.set_right_tab(2);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();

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
    terminal.resized(400.0, 320.0);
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
            panic!("timed out waiting for the terminal image:\n{text}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    terminal.pump_active(&ui);
    let image = ui.get_terminal_image();
    assert!(image.size().width > 0 && image.size().height > 0);
    assert_eq!(ui.get_terminal_message().as_str(), "");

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

    let mut font = TerminalFont::new(FONT_SIZE);
    let palette = palette();
    let geometry = Geometry {
        width: (cols as f32 * font.metrics.cell_width + PADDING * 2.0) as u32,
        height: (rows as f32 * font.metrics.cell_height + PADDING * 2.0) as u32,
        cols,
        rows,
        cell_width: font.metrics.cell_width,
        cell_height: font.metrics.cell_height,
        ascent: font.metrics.ascent,
        padding: PADDING,
    };
    let mut frame = Frame::new(geometry);
    let ui = AppWindow::new().unwrap();
    ui.set_right_visible(true);
    ui.set_right_tab(2);
    ui.set_right_width(geometry.width as f32);
    ui.window().set_size(slint::LogicalSize::new(
        geometry.width as f32 + 820.0,
        560.0,
    ));
    ui.show().unwrap();

    let mut warmup = |frame: &mut Frame, term: &mut Term<VoidListener>| {
        frame.paint(term, &mut font, &palette, true);
        ui.set_terminal_image(Image::from_rgba8(frame.buffer.clone()));
        let _ = ui.window().take_snapshot().unwrap();
    };
    for _ in 0..5 {
        warmup(&mut frame, &mut main_term);
    }
    drop(warmup);
    let mut timings = Vec::new();
    for _ in 0..60 {
        let started = std::time::Instant::now();
        frame.paint(&mut main_term, &mut font, &palette, true);
        ui.set_terminal_image(Image::from_rgba8(frame.buffer.clone()));
        let _ = ui.window().take_snapshot().unwrap();
        timings.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    timings.sort_by(f64::total_cmp);
    let median = timings[timings.len() / 2];
    let p95 = timings[timings.len() * 95 / 100];
    println!(
        "full grid repaint {:}x{:} cells, {}x{} px: median {median:.2} ms, p95 {p95:.2} ms",
        cols, rows, geometry.width, geometry.height
    );

    for (label, bytes) in [
        (
            "seq 1 200000",
            (1..=200_000).map(|n| format!("{n}\n")).collect::<String>(),
        ),
        ("yes | head -c 5M", "y\n".repeat(2_500_000)),
    ] {
        let mut scroll_term = term(cols, rows);
        let mut scroll_frame = Frame::new(geometry);
        let mut parse = std::time::Duration::ZERO;
        let mut paint = std::time::Duration::ZERO;
        let mut frames = 0;
        for chunk in bytes.as_bytes().chunks(64 * 1024) {
            let started = std::time::Instant::now();
            feed(&mut scroll_term, chunk);
            parse += started.elapsed();
            let started = std::time::Instant::now();
            scroll_frame.paint(&mut scroll_term, &mut font, &palette, false);
            ui.set_terminal_image(Image::from_rgba8(scroll_frame.buffer.clone()));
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

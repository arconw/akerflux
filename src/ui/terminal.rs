//! Native terminal for the right pane.
//!
//! `alacritty_terminal` parses VT output, owns the grid and scrollback, and
//! runs the pty event loop. This module turns visible grid cells into styled
//! Slint text runs with rectangle fills and rules, and translates Slint key
//! and pointer events back into pty bytes.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as AlacrittyEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg, State as EventLoopState};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{RenderableCursor, Term, TermDamage};
use alacritty_terminal::tty::{self, Options as PtyOptions, Pty, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use unicode_width::UnicodeWidthChar;

use super::{AppWindow, Settings, TerminalRect, TerminalRow, TerminalRun, Theme};

/// Terminal font size at 100% content zoom, in logical pixels.
const FONT_SIZE: f32 = 13.0;
/// Logical pixels around the cell grid.
const PADDING: f32 = 4.0;
const DEFAULT_PANE_WIDTH: f32 = 420.0;
const DEFAULT_PANE_HEIGHT: f32 = 600.0;
/// A wheel step is about three cells tall.
const WHEEL_STEP_PX: f32 = 36.0;
/// Two presses closer than this select a word or a line.
const CLICK_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyModifiers {
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pixel {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Pixel {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    fn from_color(color: slint::Color) -> Self {
        Self {
            r: color.red(),
            g: color.green(),
            b: color.blue(),
        }
    }

    fn color(self) -> slint::Color {
        slint::Color::from_rgb_u8(self.r, self.g, self.b)
    }

    fn mix(self, other: Pixel, other_weight: u8) -> Pixel {
        let a = 255 - other_weight;
        Pixel {
            r: ((u32::from(self.r) * u32::from(a) + u32::from(other.r) * u32::from(other_weight))
                / 255) as u8,
            g: ((u32::from(self.g) * u32::from(a) + u32::from(other.g) * u32::from(other_weight))
                / 255) as u8,
            b: ((u32::from(self.b) * u32::from(a) + u32::from(other.b) * u32::from(other_weight))
                / 255) as u8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub foreground: Pixel,
    pub background: Pixel,
    pub cursor: Pixel,
    pub selection_background: Pixel,
    pub selection_foreground: Pixel,
    pub ansi: [Pixel; 16],
}

impl Palette {
    fn from_theme(colors: super::TerminalColors) -> Self {
        let mut ansi = [Pixel::new(0, 0, 0); 16];
        for (slot, color) in ansi.iter_mut().zip(colors.ansi.iter()) {
            *slot = Pixel::from_color(color);
        }
        Self {
            foreground: Pixel::from_color(colors.foreground),
            background: Pixel::from_color(colors.background),
            cursor: Pixel::from_color(colors.cursor),
            selection_background: Pixel::from_color(colors.selection_background),
            selection_foreground: Pixel::from_color(colors.selection_foreground),
            ansi,
        }
    }

    fn color(&self, color: Color) -> Pixel {
        match color {
            Color::Spec(rgb) => Pixel::new(rgb.r, rgb.g, rgb.b),
            Color::Indexed(index) => self.indexed(index),
            Color::Named(name) => self.named(name),
        }
    }

    fn named(&self, name: NamedColor) -> Pixel {
        match name {
            NamedColor::Foreground => self.foreground,
            NamedColor::Background => self.background,
            NamedColor::Cursor => self.cursor,
            NamedColor::Black => self.ansi[0],
            NamedColor::Red => self.ansi[1],
            NamedColor::Green => self.ansi[2],
            NamedColor::Yellow => self.ansi[3],
            NamedColor::Blue => self.ansi[4],
            NamedColor::Magenta => self.ansi[5],
            NamedColor::Cyan => self.ansi[6],
            NamedColor::White => self.ansi[7],
            NamedColor::BrightBlack => self.ansi[8],
            NamedColor::BrightRed => self.ansi[9],
            NamedColor::BrightGreen => self.ansi[10],
            NamedColor::BrightYellow => self.ansi[11],
            NamedColor::BrightBlue => self.ansi[12],
            NamedColor::BrightMagenta => self.ansi[13],
            NamedColor::BrightCyan => self.ansi[14],
            NamedColor::BrightWhite => self.ansi[15],
            // Bold text must stay legible on a light background; using ANSI
            // 15 here would turn bold default text almost white.
            NamedColor::BrightForeground => self.foreground,
            NamedColor::DimBlack => self.ansi[0].mix(self.background, 128),
            NamedColor::DimRed => self.ansi[1].mix(self.background, 128),
            NamedColor::DimGreen => self.ansi[2].mix(self.background, 128),
            NamedColor::DimYellow => self.ansi[3].mix(self.background, 128),
            NamedColor::DimBlue => self.ansi[4].mix(self.background, 128),
            NamedColor::DimMagenta => self.ansi[5].mix(self.background, 128),
            NamedColor::DimCyan => self.ansi[6].mix(self.background, 128),
            NamedColor::DimWhite => self.ansi[7].mix(self.background, 128),
            NamedColor::DimForeground => self.foreground.mix(self.background, 128),
        }
    }

    fn indexed(&self, index: u8) -> Pixel {
        match index {
            0..=15 => self.ansi[usize::from(index)],
            16..=231 => {
                let value = index - 16;
                let steps = [0, 95, 135, 175, 215, 255];
                Pixel::new(
                    steps[usize::from(value / 36)],
                    steps[usize::from((value % 36) / 6)],
                    steps[usize::from(value % 6)],
                )
            }
            232..=255 => {
                let gray = 8 + (index - 232) * 10;
                Pixel::new(gray, gray, gray)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    cols: usize,
    rows: usize,
    cell_width: f32,
    cell_height: f32,
    padding: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CellModel {
    pub character: char,
    pub foreground: Pixel,
    pub background: Pixel,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub double_underline: bool,
    pub strikeout: bool,
    pub hidden: bool,
    pub selected: bool,
    /// 0 for wide-character spacers, 1 for normal cells, 2 for wide glyphs.
    pub width: u8,
    pub zerowidth: Vec<char>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowModel {
    pub cells: Vec<CellModel>,
}

impl RowModel {
    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        self.cells
            .iter()
            .filter(|cell| cell.width > 0)
            .map(|cell| cell.character)
            .collect()
    }
}

/// Converts one visible terminal row into the renderer's cell model.
pub(crate) fn build_row_model<T>(
    term: &Term<T>,
    row: usize,
    display_offset: usize,
    selection: Option<SelectionRange>,
    palette: &Palette,
) -> RowModel {
    let grid = term.grid();
    let line = Line(row as i32 - display_offset as i32);
    let columns = grid.columns();
    let mut cells = Vec::with_capacity(columns);
    for column in 0..columns {
        let column = Column(column);
        let cell = &grid[line][column];
        let point = Point::new(line, column);
        let selected = selection.is_some_and(|range| range.contains(point));
        let mut foreground = palette.color(cell.fg);
        let mut background = palette.color(cell.bg);
        if cell.flags.contains(Flags::BOLD) {
            foreground = brighten(cell.fg, foreground, palette);
        }
        if cell.flags.contains(Flags::DIM) {
            foreground = foreground.mix(background, 128);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut foreground, &mut background);
        }
        if selected {
            foreground = palette.selection_foreground;
            background = palette.selection_background;
        }
        let spacer = cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
        let width = if spacer {
            0
        } else {
            UnicodeWidthChar::width(cell.c).unwrap_or(1).clamp(1, 2) as u8
        };
        cells.push(CellModel {
            character: if spacer { ' ' } else { cell.c },
            foreground,
            background,
            bold: cell.flags.contains(Flags::BOLD),
            italic: cell.flags.contains(Flags::ITALIC),
            underline: cell.flags.contains(Flags::UNDERLINE),
            double_underline: cell.flags.contains(Flags::DOUBLE_UNDERLINE),
            strikeout: cell.flags.contains(Flags::STRIKEOUT),
            hidden: cell.flags.contains(Flags::HIDDEN),
            selected,
            width,
            zerowidth: cell.zerowidth().map_or_else(Vec::new, <[char]>::to_vec),
        });
    }
    RowModel { cells }
}

fn brighten(color: Color, resolved: Pixel, palette: &Palette) -> Pixel {
    match color {
        Color::Named(name) => {
            if name.to_bright() == name {
                resolved
            } else {
                palette.named(name.to_bright())
            }
        }
        Color::Indexed(index) if index < 8 => palette.indexed(index + 8),
        _ => resolved,
    }
}

/// Converts a cell row into Slint fills, text runs and rules.
pub(crate) fn terminal_row(
    model: &RowModel,
    palette: &Palette,
    cursor: Option<(usize, CursorShape)>,
    cell_width: f32,
    cell_height: f32,
) -> TerminalRow {
    let mut fills = Vec::new();
    let mut runs = Vec::new();
    let mut rules = Vec::new();
    let thickness = (cell_height / 14.0).max(1.0);
    let cursor_column = cursor.map(|(column, _)| column);
    let cursor_shape = cursor.map(|(_, shape)| shape);

    // Backgrounds, selection and the block cursor are painted behind text.
    let mut span: Option<(usize, usize, Pixel)> = None;
    for (column, cell) in model.cells.iter().enumerate() {
        if cell.width == 0 {
            continue;
        }
        let mut background = cell.background;
        if cursor_column == Some(column) && cursor_shape == Some(CursorShape::Block) {
            background = palette.cursor;
        }
        if background == palette.background {
            if let Some((start, end, color)) = span.take() {
                push_fill(&mut fills, start, end, color, cell_width, cell_height);
            }
            continue;
        }
        match span.as_mut() {
            Some((_, end, color)) if *color == background && *end == column => {
                *end = column + usize::from(cell.width);
            }
            _ => {
                if let Some((start, end, color)) = span.take() {
                    push_fill(&mut fills, start, end, color, cell_width, cell_height);
                }
                span = Some((column, column + usize::from(cell.width), background));
            }
        }
    }
    if let Some((start, end, color)) = span.take() {
        push_fill(&mut fills, start, end, color, cell_width, cell_height);
    }

    // Text runs skip spaces and break around wide glyphs so every run starts
    // at the exact grid column.
    let mut current: Option<(usize, usize, String, Pixel, bool, bool)> = None;
    for (column, cell) in model.cells.iter().enumerate() {
        if cell.width == 0 || cell.hidden || cell.character == ' ' || cell.character.is_control() {
            flush_run(&mut runs, &mut current, cell_width);
            continue;
        }
        let foreground =
            if cursor_column == Some(column) && cursor_shape == Some(CursorShape::Block) {
                palette.background
            } else {
                cell.foreground
            };
        let style = (foreground, cell.bold, cell.italic);
        let width = usize::from(cell.width);
        let extend = current
            .as_ref()
            .is_some_and(|(_, end, _, fg, bold, italic)| {
                *end == column && (*fg, *bold, *italic) == style
            });
        if !extend {
            flush_run(&mut runs, &mut current, cell_width);
            current = Some((
                column,
                column + width,
                String::new(),
                foreground,
                cell.bold,
                cell.italic,
            ));
        }
        if let Some((_, end, text, _, _, _)) = current.as_mut() {
            text.push(cell.character);
            text.extend(cell.zerowidth.iter());
            *end = column + width;
        }
        if cell.width > 1 {
            flush_run(&mut runs, &mut current, cell_width);
        }
    }
    flush_run(&mut runs, &mut current, cell_width);

    // Underlines and strikeouts sit above the text.
    push_decorations(
        &mut rules,
        model,
        cell_width,
        cell_height,
        |cell| cell.underline,
        |_| cell_height - thickness,
        thickness,
    );
    push_decorations(
        &mut rules,
        model,
        cell_width,
        cell_height,
        |cell| cell.double_underline,
        |_| cell_height - thickness * 2.0,
        thickness,
    );
    push_decorations(
        &mut rules,
        model,
        cell_width,
        cell_height,
        |cell| cell.double_underline,
        |_| cell_height - thickness,
        thickness,
    );
    push_decorations(
        &mut rules,
        model,
        cell_width,
        cell_height,
        |cell| cell.strikeout,
        |height| (height / 2.0).round() - thickness / 2.0,
        thickness,
    );

    if let Some((column, shape)) = cursor {
        let width = model
            .cells
            .get(column)
            .map_or(cell_width, |cell| cell_width * f32::from(cell.width.max(1)));
        let x = column as f32 * cell_width;
        match shape {
            CursorShape::Block | CursorShape::Hidden => {}
            CursorShape::Underline => push_rule(
                &mut rules,
                x,
                cell_height - thickness,
                width,
                thickness,
                palette.cursor,
            ),
            CursorShape::Beam => {
                push_rule(&mut rules, x, 0.0, thickness, cell_height, palette.cursor)
            }
            CursorShape::HollowBlock => {
                push_rule(&mut rules, x, 0.0, width, thickness, palette.cursor);
                push_rule(
                    &mut rules,
                    x,
                    cell_height - thickness,
                    width,
                    thickness,
                    palette.cursor,
                );
                push_rule(&mut rules, x, 0.0, thickness, cell_height, palette.cursor);
                push_rule(
                    &mut rules,
                    x + width - thickness,
                    0.0,
                    thickness,
                    cell_height,
                    palette.cursor,
                );
            }
        }
    }

    TerminalRow {
        fills: ModelRc::new(VecModel::from(fills)),
        runs: ModelRc::new(VecModel::from(runs)),
        rules: ModelRc::new(VecModel::from(rules)),
    }
}

fn push_fill(
    fills: &mut Vec<TerminalRect>,
    start: usize,
    end: usize,
    color: Pixel,
    cell_width: f32,
    cell_height: f32,
) {
    if start >= end {
        return;
    }
    fills.push(TerminalRect {
        x: start as f32 * cell_width,
        y: 0.0,
        width: (end - start) as f32 * cell_width,
        height: cell_height,
        color: color.color(),
    });
}

fn push_rule(rules: &mut Vec<TerminalRect>, x: f32, y: f32, width: f32, height: f32, color: Pixel) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    rules.push(TerminalRect {
        x,
        y,
        width,
        height,
        color: color.color(),
    });
}

fn flush_run(
    runs: &mut Vec<TerminalRun>,
    current: &mut Option<(usize, usize, String, Pixel, bool, bool)>,
    cell_width: f32,
) {
    let Some((column, _, text, foreground, bold, italic)) = current.take() else {
        return;
    };
    if text.is_empty() {
        return;
    }
    runs.push(TerminalRun {
        x: column as f32 * cell_width,
        text: SharedString::from(text),
        foreground: foreground.color(),
        bold,
        italic,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_decorations(
    rules: &mut Vec<TerminalRect>,
    model: &RowModel,
    cell_width: f32,
    cell_height: f32,
    enabled: impl Fn(&CellModel) -> bool,
    top: impl Fn(f32) -> f32,
    height: f32,
) {
    let mut span: Option<(usize, usize, Pixel)> = None;
    for (column, cell) in model.cells.iter().enumerate() {
        let active = cell.width > 0 && !cell.hidden && enabled(cell);
        if active {
            match span.as_mut() {
                Some((_, end, color)) if *color == cell.foreground && *end == column => {
                    *end = column + usize::from(cell.width);
                }
                _ => {
                    if let Some((start, end, color)) = span.take() {
                        push_decoration(
                            &mut *rules,
                            start,
                            end,
                            color,
                            cell_width,
                            top(cell_height),
                            height,
                        );
                    }
                    span = Some((column, column + usize::from(cell.width), cell.foreground));
                }
            }
        } else if let Some((start, end, color)) = span.take() {
            push_decoration(
                &mut *rules,
                start,
                end,
                color,
                cell_width,
                top(cell_height),
                height,
            );
        }
    }
    if let Some((start, end, color)) = span {
        push_decoration(
            rules,
            start,
            end,
            color,
            cell_width,
            top(cell_height),
            height,
        );
    }
}

fn push_decoration(
    rules: &mut Vec<TerminalRect>,
    start: usize,
    end: usize,
    color: Pixel,
    cell_width: f32,
    top: f32,
    height: f32,
) {
    push_rule(
        rules,
        start as f32 * cell_width,
        top,
        (end - start) as f32 * cell_width,
        height,
        color,
    );
}

/// Maps the terminal modifier state to pty bytes. `None` means the key is
/// reserved for the app (copy/paste, voice), is a Super/Meta chord, or is not
/// printable. Only `Some` is written to the terminal.
pub(crate) fn encode_key(text: &str, modifiers: KeyModifiers, mode: TermMode) -> Option<Vec<u8>> {
    if text.is_empty() || modifiers.meta {
        return None;
    }
    if modifiers.control && modifiers.shift {
        let lower = text.to_ascii_lowercase();
        if lower == "c" || lower == "v" || lower == " " {
            return None;
        }
    }
    // Ctrl+Tab is the app's pane switching chord, not terminal input.
    if modifiers.control
        && (text == char::from(slint::platform::Key::Tab).to_string()
            || text == char::from(slint::platform::Key::Backtab).to_string())
    {
        return None;
    }
    let chars = text.chars().collect::<Vec<_>>();
    if chars.len() != 1 {
        // IME commit and multi-character key text.
        return Some(text.as_bytes().to_vec());
    }
    let ch = chars[0];
    let mut out = Vec::new();
    let csi_modifier = 1
        + usize::from(modifiers.shift)
        + 2 * usize::from(modifiers.alt)
        + 4 * usize::from(modifiers.control);
    let alt_prefix = modifiers.alt;

    if ch == char::from(slint::platform::Key::UpArrow) {
        app_cursor_sequence(&mut out, b'A', mode, csi_modifier);
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::DownArrow) {
        app_cursor_sequence(&mut out, b'B', mode, csi_modifier);
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::RightArrow) {
        app_cursor_sequence(&mut out, b'C', mode, csi_modifier);
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::LeftArrow) {
        app_cursor_sequence(&mut out, b'D', mode, csi_modifier);
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Home) {
        if csi_modifier == 1 {
            out.extend_from_slice(if mode.contains(TermMode::APP_CURSOR) {
                b"\x1bOH"
            } else {
                b"\x1b[H"
            });
        } else {
            out.extend_from_slice(format!("\x1b[1;{csi_modifier}H").as_bytes());
        }
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::End) {
        if csi_modifier == 1 {
            out.extend_from_slice(if mode.contains(TermMode::APP_CURSOR) {
                b"\x1bOF"
            } else {
                b"\x1b[F"
            });
        } else {
            out.extend_from_slice(format!("\x1b[1;{csi_modifier}F").as_bytes());
        }
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Insert) {
        if csi_modifier == 1 {
            out.extend_from_slice(b"\x1b[2~");
        } else {
            out.extend_from_slice(format!("\x1b[2;{csi_modifier}~").as_bytes());
        }
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Delete) {
        if csi_modifier == 1 {
            out.extend_from_slice(b"\x1b[3~");
        } else {
            out.extend_from_slice(format!("\x1b[3;{csi_modifier}~").as_bytes());
        }
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::PageUp) {
        if csi_modifier == 1 {
            out.extend_from_slice(b"\x1b[5~");
        } else {
            out.extend_from_slice(format!("\x1b[5;{csi_modifier}~").as_bytes());
        }
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::PageDown) {
        if csi_modifier == 1 {
            out.extend_from_slice(b"\x1b[6~");
        } else {
            out.extend_from_slice(format!("\x1b[6;{csi_modifier}~").as_bytes());
        }
        return Some(out);
    }
    if let Some(sequence) = function_key(ch, csi_modifier) {
        out.extend_from_slice(sequence.as_bytes());
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Tab)
        || ch == char::from(slint::platform::Key::Backtab)
    {
        if modifiers.shift || ch == char::from(slint::platform::Key::Backtab) {
            out.extend_from_slice(b"\x1b[Z");
        } else {
            out.push(b'\t');
        }
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Return) {
        if alt_prefix {
            out.push(0x1b);
        }
        out.push(b'\r');
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Escape) {
        out.push(0x1b);
        return Some(out);
    }
    if ch == char::from(slint::platform::Key::Backspace) {
        if alt_prefix {
            out.push(0x1b);
        }
        out.push(if modifiers.control { 0x08 } else { 0x7f });
        return Some(out);
    }
    if modifiers.control {
        if (ch as u32) < 0x20 {
            if alt_prefix {
                out.push(0x1b);
            }
            out.push(ch as u8);
            return Some(out);
        }
        let byte = match ch {
            'a'..='z' => ch as u8 - b'a' + 1,
            'A'..='Z' => ch as u8 - b'A' + 1,
            '[' => 0x1b,
            '\\' => 0x1c,
            ']' => 0x1d,
            '^' => 0x1e,
            '_' => 0x1f,
            ' ' | '@' => 0,
            _ => return None,
        };
        if alt_prefix {
            out.push(0x1b);
        }
        out.push(byte);
        return Some(out);
    }

    if alt_prefix {
        out.push(0x1b);
    }
    out.extend_from_slice(ch.to_string().as_bytes());
    Some(out)
}

fn app_cursor_sequence(out: &mut Vec<u8>, final_byte: u8, mode: TermMode, csi_modifier: usize) {
    if csi_modifier == 1 && mode.contains(TermMode::APP_CURSOR) {
        out.extend_from_slice(&[0x1b, b'O', final_byte]);
    } else if csi_modifier == 1 {
        out.extend_from_slice(&[0x1b, b'[', final_byte]);
    } else {
        out.extend_from_slice(format!("\x1b[1;{csi_modifier}").as_bytes());
        out.push(final_byte);
    }
}

fn function_key(ch: char, csi_modifier: usize) -> Option<String> {
    let functions = [
        (slint::platform::Key::F1, 1),
        (slint::platform::Key::F2, 2),
        (slint::platform::Key::F3, 3),
        (slint::platform::Key::F4, 4),
        (slint::platform::Key::F5, 5),
        (slint::platform::Key::F6, 6),
        (slint::platform::Key::F7, 7),
        (slint::platform::Key::F8, 8),
        (slint::platform::Key::F9, 9),
        (slint::platform::Key::F10, 10),
        (slint::platform::Key::F11, 11),
        (slint::platform::Key::F12, 12),
    ];
    let number = functions
        .iter()
        .find_map(|(key, number)| (ch == char::from(*key)).then_some(*number))?;
    if number <= 4 {
        let final_byte = (b'P' + number as u8 - 1) as char;
        return Some(if csi_modifier == 1 {
            format!("\x1bO{final_byte}")
        } else {
            format!("\x1b[1;{csi_modifier}{final_byte}")
        });
    }
    let code = match number {
        5 => 15,
        6 => 17,
        7 => 18,
        8 => 19,
        9 => 20,
        10 => 21,
        11 => 23,
        12 => 24,
        _ => return None,
    };
    Some(if csi_modifier == 1 {
        format!("\x1b[{code}~")
    } else {
        format!("\x1b[{code};{csi_modifier}~")
    })
}

pub(crate) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        text.as_bytes().to_vec()
    }
}

// ---------------------------------------------------------------------------
// Pty session
// ---------------------------------------------------------------------------

pub(crate) enum TerminalEvent {
    Wakeup,
    ChildExit(String),
    Title(String),
    ClipboardStore(String),
    ClipboardLoad(Arc<dyn Fn(&str) -> String + Send + Sync>),
    ColorRequest(usize, Arc<dyn Fn(Rgb) -> String + Send + Sync>),
    PtyWrite(String),
    TextAreaSizeRequest(Arc<dyn Fn(WindowSize) -> String + Send + Sync>),
    Bell,
    Exit,
    Other,
}

#[derive(Clone)]
struct TerminalListener {
    events: Sender<TerminalEvent>,
}

impl EventListener for TerminalListener {
    fn send_event(&self, event: AlacrittyEvent) {
        let event = match event {
            AlacrittyEvent::Wakeup => TerminalEvent::Wakeup,
            AlacrittyEvent::ChildExit(status) => TerminalEvent::ChildExit(status.to_string()),
            AlacrittyEvent::Title(title) => TerminalEvent::Title(title),
            AlacrittyEvent::ResetTitle => TerminalEvent::Title("Terminal".into()),
            AlacrittyEvent::ClipboardStore(_, text) => TerminalEvent::ClipboardStore(text),
            AlacrittyEvent::ClipboardLoad(_, format) => TerminalEvent::ClipboardLoad(format),
            AlacrittyEvent::ColorRequest(index, format) => {
                TerminalEvent::ColorRequest(index, format)
            }
            AlacrittyEvent::PtyWrite(text) => TerminalEvent::PtyWrite(text),
            AlacrittyEvent::TextAreaSizeRequest(format) => {
                TerminalEvent::TextAreaSizeRequest(format)
            }
            AlacrittyEvent::Bell => TerminalEvent::Bell,
            AlacrittyEvent::Exit => TerminalEvent::Exit,
            _ => TerminalEvent::Other,
        };
        let _ = self.events.send(event);
    }
}

#[derive(Clone, Copy, Debug)]
struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

type PtyThread = JoinHandle<(EventLoop<Pty, TerminalListener>, EventLoopState)>;

pub(crate) struct TerminalSession {
    term: Arc<FairMutex<Term<TerminalListener>>>,
    sender: EventLoopSender,
    events: Receiver<TerminalEvent>,
    thread: Option<PtyThread>,
    size: TermSize,
}

impl TerminalSession {
    pub(crate) fn spawn(program: &str, cwd: &Path, cols: usize, rows: usize) -> io::Result<Self> {
        let size = TermSize {
            cols: cols.max(2),
            rows: rows.max(1),
        };
        let (events_tx, events) = mpsc::channel();
        let listener = TerminalListener { events: events_tx };
        let window_size = window_size(size);
        let mut env = HashMap::new();
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
        let pty = tty::new(
            &PtyOptions {
                shell: Some(Shell::new(program.to_owned(), Vec::new())),
                working_directory: Some(cwd.to_path_buf()),
                env,
                ..PtyOptions::default()
            },
            window_size,
            0,
        )?;
        let term = Arc::new(FairMutex::new(Term::new(
            alacritty_terminal::term::Config::default(),
            &size,
            listener.clone(),
        )));
        let event_loop = EventLoop::new(term.clone(), listener, pty, false, false)?;
        let sender = event_loop.channel();
        let thread = event_loop.spawn();
        Ok(Self {
            term,
            sender,
            events,
            thread: Some(thread),
            size,
        })
    }

    pub(crate) fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let _ = self.sender.send(Msg::Input(bytes.to_vec().into()));
    }

    fn write_script(&self, command: &str) -> bool {
        if self.thread.as_ref().is_none_or(|worker| worker.is_finished()) {
            return false;
        }
        let mut bytes = command.as_bytes().to_vec();
        bytes.push(b'\n');
        self.sender.send(Msg::Input(bytes.into())).is_ok()
    }

    pub(crate) fn resize(&mut self, cols: usize, rows: usize) {
        let size = TermSize {
            cols: cols.max(2),
            rows: rows.max(1),
        };
        if size.cols == self.size.cols && size.rows == self.size.rows {
            return;
        }
        self.size = size;
        self.term.lock().resize(size);
        let _ = self.sender.send(Msg::Resize(window_size(size)));
    }

    fn term(&self) -> &Arc<FairMutex<Term<TerminalListener>>> {
        &self.term
    }

    pub(crate) fn drain(&self) -> Vec<TerminalEvent> {
        self.events.try_iter().collect()
    }

    pub(crate) fn shutdown(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn window_size(size: TermSize) -> WindowSize {
    WindowSize {
        num_lines: size.rows.min(u16::MAX as usize) as u16,
        num_cols: size.cols.min(u16::MAX as usize) as u16,
        cell_width: 0,
        cell_height: 0,
    }
}

// ---------------------------------------------------------------------------
// Selection and mouse state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PointerState {
    anchor: Option<Point>,
    drag_select: bool,
    pressed: bool,
    reporting: bool,
    button: u8,
    last_reported: Option<Point>,
    click_count: u8,
    last_click: Option<(Instant, Point)>,
}

fn next_click_count(pointer: &PointerState, point: Point, now: Instant) -> u8 {
    if let Some((previous, previous_point)) = pointer.last_click
        && now.duration_since(previous) <= CLICK_INTERVAL
        && previous_point == point
    {
        return (pointer.click_count % 3) + 1;
    }
    1
}

fn cursor_row(cursor: &RenderableCursor, display_offset: usize, rows: usize) -> Option<usize> {
    let row = cursor.point.line.0 + display_offset as i32;
    (row >= 0 && (row as usize) < rows).then_some(row as usize)
}

fn add_selection_rows(
    rows: &mut HashSet<usize>,
    selection: Option<SelectionRange>,
    display_offset: usize,
    height: usize,
) {
    let Some(selection) = selection else {
        return;
    };
    let top = (selection.start.line.0 + display_offset as i32).max(0) as usize;
    let bottom = (selection.end.line.0 + display_offset as i32).max(0) as usize;
    for row in top..=bottom.min(height.saturating_sub(1)) {
        rows.insert(row);
    }
}

fn sgr_mouse(
    button: u8,
    point: Point,
    display_offset: usize,
    pressed: bool,
    modifiers: KeyModifiers,
) -> Vec<u8> {
    let code = button
        + 4 * u8::from(modifiers.shift)
        + 8 * u8::from(modifiers.alt)
        + 16 * u8::from(modifiers.control);
    let column = point.column.0 + 1;
    let row = point.line.0 + display_offset as i32 + 1;
    format!(
        "\x1b[<{code};{column};{row}{}",
        if pressed { 'M' } else { 'm' }
    )
    .into_bytes()
}

fn button_code(button: u8) -> u8 {
    match button {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// UI state
// ---------------------------------------------------------------------------

struct TerminalView {
    rows: Rc<VecModel<TerminalRow>>,
    geometry: Option<Geometry>,
    palette: Option<Palette>,
    message: String,
    needs_paint: bool,
    rendered_selection: Option<SelectionRange>,
    rendered_cursor_row: Option<usize>,
    rendered_offset: usize,
    wheel_pixels: f32,
    pointer: PointerState,
}

impl Default for TerminalView {
    fn default() -> Self {
        Self {
            rows: Rc::new(VecModel::default()),
            geometry: None,
            palette: None,
            message: String::new(),
            needs_paint: true,
            rendered_selection: None,
            rendered_cursor_row: None,
            rendered_offset: 0,
            wheel_pixels: 0.0,
            pointer: PointerState::default(),
        }
    }
}

struct WorkspaceTerminal {
    session: Option<TerminalSession>,
    view: TerminalView,
    exited: bool,
    spawn_error: String,
}

impl WorkspaceTerminal {
    fn new() -> Self {
        Self {
            session: None,
            view: TerminalView::default(),
            exited: false,
            spawn_error: String::new(),
        }
    }

    fn message(&self) -> &str {
        if !self.spawn_error.is_empty() {
            &self.spawn_error
        } else if self.exited {
            "Shell exited. Press Enter to restart."
        } else {
            &self.view.message
        }
    }
}

pub(crate) struct TerminalUi {
    slots: HashMap<PathBuf, WorkspaceTerminal>,
    active: Option<PathBuf>,
    last_geometry: Option<Geometry>,
    prune_countdown: u8,
    empty_message_shown: bool,
}

impl Default for TerminalUi {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalUi {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::new(),
            active: None,
            last_geometry: None,
            prune_countdown: 0,
            empty_message_shown: false,
        }
    }

    /// Drops shells whose workspace no longer belongs to any thread. Called
    /// roughly once a second by the always-on application poll.
    pub(crate) fn prune(&mut self, controller: &crate::app::Controller) {
        self.prune_countdown = self.prune_countdown.saturating_sub(1);
        if self.prune_countdown != 0 {
            return;
        }
        self.prune_countdown = 60;
        let workspaces = controller
            .threads()
            .iter()
            .map(|thread| thread.workspace.clone())
            .collect::<HashSet<_>>();
        self.slots.retain(|path, _| workspaces.contains(path));
    }

    /// Workspaces with a shell that has not reported its exit.
    pub(crate) fn open_folders(&self) -> impl Iterator<Item = &Path> {
        self.slots.iter()
            .filter(|(_, slot)| slot.session.is_some() && !slot.exited)
            .map(|(path, _)| path.as_path())
    }

    /// Selects the terminal for the active chat's workspace and starts its
    /// shell when needed.
    pub(crate) fn sync(&mut self, ui: &AppWindow, controller: &crate::app::Controller) {
        if !ui.get_right_visible() || ui.get_right_tab() != 3 {
            self.active = None;
            self.empty_message_shown = false;
            return;
        }
        let Some(thread) = controller.selection().and_then(|id| controller.thread(id)) else {
            self.active = None;
            if !self.empty_message_shown {
                self.empty_message_shown = true;
                ui.set_terminal_rows(ModelRc::default());
                ui.set_terminal_message("Select a chat to open its workspace terminal.".into());
            }
            return;
        };
        self.empty_message_shown = false;
        let workspace = thread.workspace.clone();
        self.prune(controller);

        let geometry = self.geometry(ui);
        self.last_geometry = Some(geometry);
        let changed_workspace = self.active.as_ref() != Some(&workspace);
        self.active = Some(workspace.clone());
        let needs_spawn = {
            let slot = self
                .slots
                .entry(workspace.clone())
                .or_insert_with(WorkspaceTerminal::new);
            slot.session.is_none() && !slot.exited && slot.spawn_error.is_empty()
        };
        if needs_spawn {
            self.spawn(&workspace, geometry);
        }
        let slot = self.slots.get_mut(&workspace).expect("slot");
        if changed_workspace {
            slot.view.needs_paint = true;
        }
    }

    /// Pumps pty events and repaints the active terminal when it changed.
    pub(crate) fn tick(&mut self, ui: &AppWindow, controller: &crate::app::Controller) {
        self.sync(ui, controller);
        self.pump_active(ui);
    }

    /// Sends a script command verbatim plus a newline to the workspace's
    /// terminal, starting the desktop shell when it has not been opened yet.
    /// Reports an exited or broken shell so the user can restart it explicitly.
    pub(crate) fn run_script_command(
        &mut self,
        ui: &AppWindow,
        workspace: &Path,
        command: &str,
    ) -> Result<(), crate::scripts::TerminalRunError> {
        use crate::scripts::TerminalRunError;
        if !workspace.is_dir() {
            return Err(TerminalRunError::Unavailable);
        }
        let geometry = self.geometry(ui);
        self.last_geometry = Some(geometry);
        let needs_spawn = {
            let slot = self
                .slots
                .entry(workspace.to_path_buf())
                .or_insert_with(WorkspaceTerminal::new);
            if !slot.spawn_error.is_empty() {
                return Err(TerminalRunError::Unavailable);
            }
            if slot.exited {
                return Err(TerminalRunError::Exited);
            }
            slot.session.is_none()
        };
        if needs_spawn {
            self.spawn(workspace, geometry);
        }
        let Some(slot) = self.slots.get_mut(workspace) else {
            return Err(TerminalRunError::Unavailable);
        };
        let Some(session) = slot.session.as_ref() else {
            return Err(TerminalRunError::Unavailable);
        };
        if !session.write_script(command) {
            return Err(TerminalRunError::Exited);
        }
        slot.view.needs_paint = true;
        Ok(())
    }

    fn pump_active(&mut self, ui: &AppWindow) {
        let Some(workspace) = self.active.clone() else {
            return;
        };
        let geometry = self.geometry(ui);
        self.last_geometry = Some(geometry);
        let palette = Palette::from_theme(ui.global::<Theme>().get_terminal());
        let Some(slot) = self.slots.get_mut(&workspace) else {
            return;
        };
        let mut resized = false;
        if let Some(session) = slot.session.as_mut() {
            let (cols, rows) = {
                let term = session.term().lock();
                (term.columns(), term.screen_lines())
            };
            if cols != geometry.cols || rows != geometry.rows {
                session.resize(geometry.cols, geometry.rows);
                resized = true;
            }
        }
        if resized {
            slot.view.needs_paint = true;
        }
        let events = slot
            .session
            .as_ref()
            .map(TerminalSession::drain)
            .unwrap_or_default();
        let mut wakeup = false;
        for event in events {
            match event {
                TerminalEvent::Wakeup => wakeup = true,
                TerminalEvent::ChildExit(status) => {
                    slot.exited = true;
                    slot.view.message = format!("Shell exited ({status}). Press Enter to restart.");
                    if let Some(mut session) = slot.session.take() {
                        session.shutdown();
                    }
                    slot.view.needs_paint = true;
                }
                TerminalEvent::Exit => {
                    slot.exited = true;
                    slot.view.message = "Shell exited. Press Enter to restart.".into();
                    if let Some(mut session) = slot.session.take() {
                        session.shutdown();
                    }
                    slot.view.needs_paint = true;
                }
                TerminalEvent::Title(title) => drop(title),
                TerminalEvent::ClipboardStore(text) => copy_to_clipboard(ui, &text),
                TerminalEvent::ClipboardLoad(format) => {
                    if let Some(text) = clipboard_text(ui, ClipboardKind::Default) {
                        let bytes = format(&text);
                        if let Some(session) = slot.session.as_ref() {
                            session.write(bytes.as_bytes());
                        }
                    }
                }
                TerminalEvent::PtyWrite(text) => {
                    if let Some(session) = slot.session.as_ref() {
                        session.write(text.as_bytes());
                    }
                }
                TerminalEvent::ColorRequest(index, format) => {
                    let color = palette_query(&palette, index);
                    if let Some(session) = slot.session.as_ref() {
                        session.write(format(color).as_bytes());
                    }
                }
                TerminalEvent::TextAreaSizeRequest(format) => {
                    let size = WindowSize {
                        num_lines: geometry.rows.min(u16::MAX as usize) as u16,
                        num_cols: geometry.cols.min(u16::MAX as usize) as u16,
                        cell_width: geometry.cell_width.max(1.0) as u16,
                        cell_height: geometry.cell_height.max(1.0) as u16,
                    };
                    if let Some(session) = slot.session.as_ref() {
                        session.write(format(size).as_bytes());
                    }
                }
                TerminalEvent::Bell | TerminalEvent::Other => {}
            }
        }
        if wakeup {
            slot.view.needs_paint = true;
        }
        let palette_changed = slot.view.palette.as_ref() != Some(&palette);
        let geometry_changed = slot.view.geometry != Some(geometry);
        if !slot.view.needs_paint && !palette_changed && !geometry_changed {
            return;
        }
        if geometry_changed {
            let rows = (0..geometry.rows)
                .map(|_| TerminalRow::default())
                .collect::<Vec<_>>();
            slot.view.rows = Rc::new(VecModel::from(rows));
            slot.view.geometry = Some(geometry);
            slot.view.rendered_selection = None;
            slot.view.rendered_cursor_row = None;
            slot.view.rendered_offset = 0;
        }
        let Some(session) = slot.session.as_ref() else {
            ui.set_terminal_rows(ModelRc::new(slot.view.rows.clone()));
            ui.set_terminal_message(slot.message().into());
            slot.view.palette = Some(palette);
            slot.view.needs_paint = false;
            return;
        };

        let mut term = session.term().lock();
        let (selection, cursor, display_offset) = {
            let content = term.renderable_content();
            (content.selection, content.cursor, content.display_offset)
        };
        let damage = take_damage(&mut term);
        let full = geometry_changed
            || palette_changed
            || matches!(damage, Damage::Full)
            || slot.view.rendered_offset != display_offset;
        let mut dirty = HashSet::new();
        if full {
            dirty.extend(0..geometry.rows);
        } else if let Damage::Rows(rows) = damage {
            dirty.extend(rows.into_iter().filter(|row| *row < geometry.rows));
        }
        add_selection_rows(
            &mut dirty,
            slot.view.rendered_selection,
            display_offset,
            geometry.rows,
        );
        add_selection_rows(&mut dirty, selection, display_offset, geometry.rows);
        let current_cursor_row = cursor_row(&cursor, display_offset, geometry.rows);
        if let Some(row) = current_cursor_row {
            dirty.insert(row);
        }
        if let Some(row) = slot.view.rendered_cursor_row {
            dirty.insert(row);
        }

        for row in dirty {
            let model = build_row_model(&term, row, display_offset, selection, &palette);
            let cursor =
                (current_cursor_row == Some(row)).then_some((cursor.point.column.0, cursor.shape));
            let view = terminal_row(
                &model,
                &palette,
                cursor,
                geometry.cell_width,
                geometry.cell_height,
            );
            slot.view.rows.set_row_data(row, view);
        }
        drop(term);

        slot.view.rendered_selection = selection;
        slot.view.rendered_cursor_row = current_cursor_row;
        slot.view.rendered_offset = display_offset;
        slot.view.palette = Some(palette);
        slot.view.needs_paint = false;
        ui.set_terminal_rows(ModelRc::new(slot.view.rows.clone()));
        ui.set_terminal_message(slot.message().into());
    }

    pub(crate) fn key(&mut self, ui: &AppWindow, text: &str, modifiers: KeyModifiers) -> bool {
        let Some(workspace) = self.active.clone() else {
            return false;
        };
        let exited = self.slots.get(&workspace).is_some_and(|slot| slot.exited);
        if exited {
            if is_return(text) {
                if let Some(slot) = self.slots.get_mut(&workspace) {
                    slot.exited = false;
                    slot.spawn_error.clear();
                    slot.view.message.clear();
                    slot.session = None;
                    slot.view.needs_paint = true;
                }
                let geometry = self.geometry(ui);
                self.last_geometry = Some(geometry);
                self.spawn(&workspace, geometry);
                return true;
            }
            return false;
        }
        if modifiers.control && modifiers.shift {
            let lower = text.to_ascii_lowercase();
            if lower == "c" || text == "\u{3}" {
                self.copy_selection(ui, &workspace);
                return true;
            }
            if lower == "v" || text == "\u{16}" {
                self.paste(ui, &workspace);
                return true;
            }
            // Ctrl+Shift+Space is the in-window voice shortcut.
            if lower == " " {
                return false;
            }
        }
        let Some(slot) = self.slots.get_mut(&workspace) else {
            return false;
        };
        let Some(session) = slot.session.as_ref() else {
            return false;
        };
        let bytes = {
            let mut term = session.term().lock();
            let mode = *term.mode();
            let Some(bytes) = encode_key(text, modifiers, mode) else {
                return false;
            };
            term.selection = None;
            bytes
        };
        session.write(&bytes);
        slot.view.needs_paint = true;
        true
    }

    pub(crate) fn mouse_pressed(
        &mut self,
        ui: &AppWindow,
        button: u8,
        x: f32,
        y: f32,
        modifiers: KeyModifiers,
    ) -> bool {
        let geometry = self
            .last_geometry
            .unwrap_or_else(|| self.fallback_geometry());
        let Some(slot) = self.active_slot_mut() else {
            return false;
        };
        let Some(session) = slot.session.as_ref() else {
            return false;
        };
        let (point, display_offset, mode, bracketed) = {
            let term = session.term().lock();
            let offset = term.grid().display_offset();
            let mode = *term.mode();
            (
                cell_point(geometry, offset, x, y),
                offset,
                mode,
                mode.contains(TermMode::BRACKETED_PASTE),
            )
        };
        let reporting = mode.contains(TermMode::SGR_MOUSE)
            && mode.intersects(TermMode::MOUSE_MODE)
            && !modifiers.shift;
        if button == 2 && !reporting {
            let can_copy = session
                .term()
                .lock()
                .selection_to_string()
                .is_some_and(|text| !text.is_empty());
            ui.set_terminal_can_copy(can_copy);
            return true;
        }
        let now = Instant::now();
        let click_count = if button == 0 {
            next_click_count(&slot.view.pointer, point, now)
        } else {
            1
        };
        {
            let mut term = session.term().lock();
            term.selection = None;
        }
        if reporting {
            slot.view.pointer = PointerState {
                pressed: true,
                reporting: true,
                button,
                last_reported: Some(point),
                click_count,
                last_click: Some((now, point)),
                ..PointerState::default()
            };
            session.write(&sgr_mouse(
                button_code(button),
                point,
                display_offset,
                true,
                modifiers,
            ));
            slot.view.needs_paint = true;
            return false;
        }
        let selecting = button == 0;
        slot.view.pointer = PointerState {
            anchor: selecting.then_some(point),
            drag_select: selecting && click_count == 1,
            pressed: true,
            reporting: false,
            button,
            click_count,
            last_click: Some((now, point)),
            ..PointerState::default()
        };
        if selecting && click_count >= 2 {
            let mut term = session.term().lock();
            let ty = if click_count == 2 {
                SelectionType::Semantic
            } else {
                SelectionType::Lines
            };
            let mut selection = Selection::new(ty, point, Side::Left);
            selection.update(point, Side::Right);
            term.selection = Some(selection);
        }
        #[cfg(target_os = "linux")]
        if button == 1
            && let Some(text) = clipboard_text(ui, ClipboardKind::Selection)
        {
            session.write(&paste_bytes(&text, bracketed));
        }
        slot.view.needs_paint = true;
        false
    }

    pub(crate) fn mouse_moved(&mut self, x: f32, y: f32, modifiers: KeyModifiers) {
        let geometry = self
            .last_geometry
            .unwrap_or_else(|| self.fallback_geometry());
        let Some(slot) = self.active_slot_mut() else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let (point, display_offset, mode) = {
            let term = session.term().lock();
            let offset = term.grid().display_offset();
            (cell_point(geometry, offset, x, y), offset, *term.mode())
        };
        if slot.view.pointer.reporting {
            let pressed = slot.view.pointer.pressed;
            let button = slot.view.pointer.button;
            let motion = mode.contains(TermMode::MOUSE_MOTION)
                || (mode.contains(TermMode::MOUSE_DRAG) && pressed);
            if motion && slot.view.pointer.last_reported != Some(point) {
                let code = if pressed {
                    button_code(button) + 32
                } else {
                    35
                };
                slot.view.pointer.last_reported = Some(point);
                session.write(&sgr_mouse(code, point, display_offset, true, modifiers));
            }
            return;
        }
        if !slot.view.pointer.drag_select {
            return;
        }
        let Some(anchor) = slot.view.pointer.anchor else {
            return;
        };
        let mut term = session.term().lock();
        if point == anchor {
            if term.selection.take().is_some() {
                slot.view.needs_paint = true;
            }
            return;
        }
        let side = if point < anchor {
            Side::Left
        } else {
            Side::Right
        };
        match term.selection.as_mut() {
            Some(selection) if selection.ty == SelectionType::Simple => {
                selection.update(point, side);
            }
            _ => {
                term.selection = Some(Selection::new(SelectionType::Simple, anchor, Side::Left));
            }
        }
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
        slot.view.needs_paint = true;
    }

    pub(crate) fn mouse_released(&mut self, ui: &AppWindow, x: f32, y: f32, modifiers: KeyModifiers) {
        let geometry = self
            .last_geometry
            .unwrap_or_else(|| self.fallback_geometry());
        let Some(slot) = self.active_slot_mut() else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let pointer = std::mem::take(&mut slot.view.pointer);
        let click_count = pointer.click_count;
        let last_click = pointer.last_click;
        if pointer.reporting && pointer.pressed {
            let offset = session.term().lock().grid().display_offset();
            let point = cell_point(geometry, offset, x, y);
            session.write(&sgr_mouse(
                button_code(pointer.button),
                point,
                offset,
                false,
                modifiers,
            ));
        } else if !pointer.reporting {
            #[cfg(target_os = "linux")]
            {
                let text = session.term().lock().selection_to_string();
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    set_clipboard_text(ui, &text, ClipboardKind::Selection);
                }
            }
        }
        slot.view.pointer = PointerState {
            click_count,
            last_click,
            ..PointerState::default()
        };
        slot.view.needs_paint = true;
    }

    pub(crate) fn mouse_cancelled(&mut self) {
        if let Some(slot) = self.active_slot_mut() {
            slot.view.pointer = PointerState::default();
            slot.view.needs_paint = true;
        }
    }

    pub(crate) fn wheel(&mut self, x: f32, y: f32, delta_y: f32, modifiers: KeyModifiers) {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return;
        }
        let geometry = self
            .last_geometry
            .unwrap_or_else(|| self.fallback_geometry());
        let Some(slot) = self.active_slot_mut() else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let (point, display_offset, mode) = {
            let term = session.term().lock();
            let offset = term.grid().display_offset();
            (cell_point(geometry, offset, x, y), offset, *term.mode())
        };
        if mode.contains(TermMode::SGR_MOUSE)
            && mode.intersects(TermMode::MOUSE_MODE)
            && !modifiers.shift
        {
            let button = if delta_y < 0.0 { 64 } else { 65 };
            session.write(&sgr_mouse(button, point, display_offset, true, modifiers));
            return;
        }
        slot.view.wheel_pixels += delta_y;
        let lines = (slot.view.wheel_pixels / WHEEL_STEP_PX).trunc() as i32;
        if lines == 0 {
            return;
        }
        slot.view.wheel_pixels -= lines as f32 * WHEEL_STEP_PX;
        let mut term = session.term().lock();
        term.scroll_display(Scroll::Delta(lines));
        slot.view.needs_paint = true;
    }

    fn active_slot_mut(&mut self) -> Option<&mut WorkspaceTerminal> {
        let workspace = self.active.as_ref()?;
        self.slots.get_mut(workspace)
    }

    fn fallback_geometry(&self) -> Geometry {
        let cell_width = FONT_SIZE;
        let cell_height = (FONT_SIZE * 1.3).ceil();
        Self::pane_geometry(DEFAULT_PANE_WIDTH, DEFAULT_PANE_HEIGHT, cell_width, cell_height)
    }

    fn pane_geometry(width: f32, height: f32, cell_width: f32, cell_height: f32) -> Geometry {
        let cols = (((width - PADDING * 2.0) / cell_width).floor() as usize).max(2);
        let rows = (((height - PADDING * 2.0) / cell_height).floor() as usize).max(1);
        Geometry {
            cols,
            rows,
            cell_width,
            cell_height,
            padding: PADDING,
        }
    }

    fn cell_size(&self, ui: &AppWindow) -> (f32, f32) {
        let width = ui.get_terminal_cell_width();
        let height = ui.get_terminal_cell_height();
        if width.is_finite() && height.is_finite() && width >= 1.0 && height >= 1.0 {
            (width, height)
        } else {
            let zoom = ui.global::<Settings>().get_content_zoom().clamp(0.5, 4.0);
            (FONT_SIZE * zoom, (FONT_SIZE * 1.3).ceil() * zoom)
        }
    }

    fn geometry(&self, ui: &AppWindow) -> Geometry {
        let (cell_width, cell_height) = self.cell_size(ui);
        let (width, height) = (ui.get_terminal_pane_width(), ui.get_terminal_pane_height());
        if width > 0.0 && height > 0.0 {
            Self::pane_geometry(width, height, cell_width, cell_height)
        } else {
            Self::pane_geometry(DEFAULT_PANE_WIDTH, DEFAULT_PANE_HEIGHT, cell_width, cell_height)
        }
    }

    fn spawn(&mut self, workspace: &Path, geometry: Geometry) {
        let shell = shell_program();
        let slot = self
            .slots
            .entry(workspace.to_path_buf())
            .or_insert_with(WorkspaceTerminal::new);
        if !workspace.is_dir() {
            slot.spawn_error = format!("Workspace not found: {}", workspace.display());
            slot.exited = true;
            slot.view.needs_paint = true;
            return;
        }
        let result = TerminalSession::spawn(&shell, workspace, geometry.cols, geometry.rows);
        match result {
            Ok(session) => {
                slot.session = Some(session);
                slot.exited = false;
                slot.spawn_error.clear();
                slot.view.message.clear();
                slot.view.geometry = None;
                slot.view.needs_paint = true;
            }
            Err(error) => {
                slot.spawn_error = format!("Could not start {shell}: {error}");
                slot.exited = true;
                slot.view.needs_paint = true;
            }
        }
    }

    fn copy_selection(&self, ui: &AppWindow, workspace: &Path) {
        let Some(slot) = self.slots.get(workspace) else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let text = session.term().lock().selection_to_string();
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            set_clipboard_text(ui, &text, ClipboardKind::Default);
        }
    }

    fn paste(&mut self, ui: &AppWindow, workspace: &Path) {
        let Some(text) = clipboard_text(ui, ClipboardKind::Default) else {
            return;
        };
        self.write_paste(workspace, &text);
    }

    fn write_paste(&mut self, workspace: &Path, text: &str) {
        let Some(slot) = self.slots.get_mut(workspace) else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let mode = {
            let mut term = session.term().lock();
            term.selection = None;
            *term.mode()
        };
        session.write(&paste_bytes(text, mode.contains(TermMode::BRACKETED_PASTE)));
        slot.view.needs_paint = true;
    }
}

fn take_damage<T>(term: &mut Term<T>) -> Damage {
    let damage = match term.damage() {
        TermDamage::Full => Damage::Full,
        TermDamage::Partial(lines) => Damage::Rows(lines.map(|line| line.line).collect()),
    };
    term.reset_damage();
    damage
}

enum Damage {
    Full,
    Rows(Vec<usize>),
}

fn is_return(text: &str) -> bool {
    text == char::from(slint::platform::Key::Return).to_string()
}

fn cell_point(geometry: Geometry, display_offset: usize, x: f32, y: f32) -> Point {
    let column = ((x - geometry.padding) / geometry.cell_width)
        .floor()
        .clamp(0.0, (geometry.cols - 1) as f32) as usize;
    let row = ((y - geometry.padding) / geometry.cell_height)
        .floor()
        .clamp(0.0, (geometry.rows - 1) as f32) as usize;
    let line = Line(row as i32 - display_offset as i32);
    Point::new(line, Column(column))
}

fn palette_query(palette: &Palette, index: usize) -> Rgb {
    let pixel = match index {
        256 => palette.foreground,
        257 => palette.background,
        258 => palette.cursor,
        0..=255 => palette.indexed(index as u8),
        _ => palette.foreground,
    };
    Rgb {
        r: pixel.r,
        g: pixel.g,
        b: pixel.b,
    }
}

fn shell_program() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
            } else {
                "/bin/sh".into()
            }
        })
}

#[derive(Clone, Copy)]
enum ClipboardKind {
    Default,
    Selection,
}

impl From<ClipboardKind> for i_slint_core::platform::Clipboard {
    fn from(kind: ClipboardKind) -> Self {
        match kind {
            ClipboardKind::Default => Self::DefaultClipboard,
            ClipboardKind::Selection => Self::SelectionClipboard,
        }
    }
}

fn copy_to_clipboard(ui: &AppWindow, text: &str) {
    set_clipboard_text(ui, text, ClipboardKind::Default);
}

fn set_clipboard_text(ui: &AppWindow, text: &str, kind: ClipboardKind) {
    use i_slint_core::platform::Clipboard;
    super::set_text_clipboard(ui, text, Clipboard::from(kind));
}

fn clipboard_text(ui: &AppWindow, kind: ClipboardKind) -> Option<String> {
    use i_slint_core::platform::Clipboard;
    use i_slint_core::window::WindowInner;
    WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::from(kind))
}

#[cfg(test)]
mod tests;

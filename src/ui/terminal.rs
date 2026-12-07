//! Bitmap terminal for the right pane.
//!
//! `alacritty_terminal` parses VT output, owns the grid and scrollback, and
//! runs the pty event loop. This module maps grid cells to styled runs,
//! rasterizes damaged rows into a `SharedPixelBuffer`, and translates Slint
//! key and pointer events back into pty bytes.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use alacritty_terminal::event::{Event as AlacrittyEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg, State as EventLoopState};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermDamage};
use alacritty_terminal::tty::{self, Options as PtyOptions, Pty, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer};
use unicode_width::UnicodeWidthChar;

use super::{AppWindow, Settings, Theme};

/// Rasterized at this size at 100% content zoom.
const FONT_SIZE: f32 = 13.0;
/// Logical pixels around the cell grid.
const PADDING: f32 = 4.0;
/// A wheel step is about three cells tall.
const WHEEL_STEP_PX: f32 = 36.0;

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
struct FontMetrics {
    px: f32,
    cell_width: f32,
    cell_height: f32,
    ascent: f32,
}

struct Glyph {
    width: usize,
    height: usize,
    xmin: i32,
    ymin: i32,
    bitmap: Vec<u8>,
}

struct TerminalFont {
    font: fontdue::Font,
    metrics: FontMetrics,
    glyphs: HashMap<char, Glyph>,
}

impl TerminalFont {
    fn new(px: f32) -> Self {
        let font = fontdue::Font::from_bytes(
            include_bytes!("../../ui/fonts/AdwaitaMono-Regular.ttf").as_slice(),
            fontdue::FontSettings::default(),
        )
        .expect("bundled Adwaita Mono parses");
        let mut this = Self {
            font,
            metrics: FontMetrics {
                px: 0.0,
                cell_width: px,
                cell_height: (px * 1.3).ceil(),
                ascent: px,
            },
            glyphs: HashMap::new(),
        };
        this.set_px(px);
        this
    }

    fn set_px(&mut self, px: f32) {
        if (self.metrics.px - px).abs() < 0.01 {
            return;
        }
        let line = self
            .font
            .horizontal_line_metrics(px)
            .unwrap_or(fontdue::LineMetrics {
                ascent: px,
                descent: -px * 0.25,
                line_gap: 0.0,
                new_line_size: px * 1.25,
            });
        let advance = self.font.metrics('M', px).advance_width;
        self.metrics = FontMetrics {
            px,
            cell_width: advance.ceil().max(1.0),
            cell_height: line.new_line_size.ceil().max(px + 2.0),
            ascent: line.ascent.ceil(),
        };
        self.glyphs.clear();
    }

    fn glyph(&mut self, character: char) -> &Glyph {
        let px = self.metrics.px;
        let font = &self.font;
        let glyphs = &mut self.glyphs;
        glyphs.entry(character).or_insert_with(|| {
            let (metrics, bitmap) = font.rasterize(character, px);
            Glyph {
                width: metrics.width,
                height: metrics.height,
                xmin: metrics.xmin,
                ymin: metrics.ymin,
                bitmap,
            }
        })
    }

    fn has_glyph(&self, character: char) -> bool {
        character == ' ' || self.font.lookup_glyph_index(character) != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    width: u32,
    height: u32,
    cols: usize,
    rows: usize,
    cell_width: f32,
    cell_height: f32,
    ascent: f32,
    padding: f32,
}

struct Frame {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
    geometry: Geometry,
}

impl Frame {
    fn new(geometry: Geometry) -> Self {
        Self {
            buffer: SharedPixelBuffer::new(geometry.width, geometry.height),
            geometry,
        }
    }

    fn paint<T: EventListener>(
        &mut self,
        term: &mut Term<T>,
        font: &mut TerminalFont,
        palette: &Palette,
        force_full: bool,
    ) -> Vec<usize> {
        let damage = take_damage(term);
        let full = force_full || matches!(damage, Damage::Full);
        let rows = if full {
            (0..self.geometry.rows).collect::<Vec<_>>()
        } else {
            match damage {
                Damage::Rows(rows) => rows,
                Damage::Full => unreachable!(),
            }
        };
        if rows.is_empty() {
            return rows;
        }

        let geometry = self.geometry;
        let content = term.renderable_content();
        let selection = content.selection;
        let display_offset = content.display_offset;
        let cursor = content.cursor;
        let width = geometry.width as usize;
        let pixels = self.buffer.make_mut_slice();
        if full {
            pixels.fill(Rgba8Pixel {
                r: palette.background.r,
                g: palette.background.g,
                b: palette.background.b,
                a: 255,
            });
        }

        for &row in &rows {
            if row >= geometry.rows {
                continue;
            }
            fill_rect(
                pixels,
                width,
                geometry.padding.round() as i32,
                (geometry.padding + row as f32 * geometry.cell_height).round() as i32,
                (geometry.padding + (row + 1) as f32 * geometry.cell_height).round() as i32,
                (geometry.padding + geometry.cols as f32 * geometry.cell_width).round() as i32,
                palette.background,
            );
            let model = build_row_model(term, row, display_offset, selection, palette);
            for (column, cell) in model.cells.iter().enumerate() {
                let x = geometry.padding + column as f32 * geometry.cell_width;
                let y = geometry.padding + row as f32 * geometry.cell_height;
                if cell.background != palette.background || cell.selected {
                    fill_rect(
                        pixels,
                        width,
                        x.round() as i32,
                        y.round() as i32,
                        (x + geometry.cell_width).round() as i32,
                        (y + geometry.cell_height).round() as i32,
                        cell.background,
                    );
                }
                if cell.hidden || cell.width == 0 || cell.character == ' ' {
                    continue;
                }
                draw_cell_text(
                    pixels,
                    width,
                    font,
                    cell,
                    x,
                    y,
                    geometry.cell_width,
                    geometry.cell_height,
                );
            }
        }

        paint_cursor(
            pixels,
            width,
            &self.geometry,
            term,
            font,
            palette,
            selection,
            display_offset,
            cursor,
        );
        rows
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CellModel {
    pub character: char,
    pub foreground: Pixel,
    pub background: Pixel,
    pub bold: bool,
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
            UnicodeWidthChar::width(cell.c).unwrap_or(1).min(2) as u8
        };
        cells.push(CellModel {
            character: if spacer { ' ' } else { cell.c },
            foreground,
            background,
            bold: cell.flags.contains(Flags::BOLD),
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

#[allow(clippy::too_many_arguments)]
fn draw_cell_text(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    font: &mut TerminalFont,
    cell: &CellModel,
    x: f32,
    row_top: f32,
    cell_width: f32,
    cell_height: f32,
) {
    let clip_x0 = x.round() as i32;
    let clip_x1 = if cell.width > 1 {
        (x + cell_width * 2.0).round() as i32
    } else {
        (x + cell_width).round() as i32
    };
    let clip_y0 = row_top.round() as i32;
    let clip_y1 = (row_top + cell_height).round() as i32;
    let baseline = clip_y0 + font.metrics.ascent.round() as i32;
    if font.has_glyph(cell.character) {
        draw_glyph(
            pixels,
            stride,
            font,
            cell.character,
            clip_x0,
            baseline,
            clip_x0,
            clip_x1,
            clip_y0,
            clip_y1,
            cell.foreground,
            cell.bold,
        );
    } else {
        draw_missing_glyph(
            pixels,
            stride,
            clip_x0,
            clip_y0,
            clip_x1,
            clip_y1,
            cell.foreground,
        );
    }
    for &mark in &cell.zerowidth {
        draw_glyph(
            pixels,
            stride,
            font,
            mark,
            clip_x0,
            baseline,
            clip_x0,
            clip_x1,
            clip_y0,
            clip_y1,
            cell.foreground,
            false,
        );
    }
    let thickness = (font.metrics.px / 13.0).round().max(1.0) as i32;
    if cell.underline {
        fill_rect(
            pixels,
            stride,
            clip_x0,
            clip_y1 - thickness,
            clip_x1,
            clip_y1,
            cell.foreground,
        );
    }
    if cell.double_underline {
        fill_rect(
            pixels,
            stride,
            clip_x0,
            clip_y1 - thickness * 2,
            clip_x1,
            clip_y1 - thickness,
            cell.foreground,
        );
    }
    if cell.strikeout {
        let y = clip_y0 + (clip_y1 - clip_y0) / 2;
        fill_rect(
            pixels,
            stride,
            clip_x0,
            y,
            clip_x1,
            y + thickness,
            cell.foreground,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    font: &mut TerminalFont,
    character: char,
    origin_x: i32,
    baseline: i32,
    clip_x0: i32,
    clip_x1: i32,
    clip_y0: i32,
    clip_y1: i32,
    color: Pixel,
    bold: bool,
) {
    if character == ' ' || character.is_control() {
        return;
    }
    let glyph = font.glyph(character);
    if glyph.width == 0 || glyph.height == 0 {
        return;
    }
    let glyph_x = origin_x + glyph.xmin;
    let glyph_y = baseline - (glyph.ymin + glyph.height as i32);
    let passes = if bold { 2 } else { 1 };
    for pass in 0..passes {
        let shift = pass;
        for y in 0..glyph.height {
            let py = glyph_y + y as i32;
            if py < clip_y0 || py >= clip_y1 || py < 0 || py >= (pixels.len() / stride) as i32 {
                continue;
            }
            let row = py as usize * stride;
            for x in 0..glyph.width {
                let px = glyph_x + x as i32 + shift;
                if px < clip_x0 || px >= clip_x1 {
                    continue;
                }
                let coverage = glyph.bitmap[y * glyph.width + x];
                if coverage == 0 {
                    continue;
                }
                let index = row + px as usize;
                let pixel = &mut pixels[index];
                let inverse = 255 - u16::from(coverage);
                pixel.r = ((u16::from(pixel.r) * inverse
                    + u16::from(color.r) * u16::from(coverage))
                    / 255) as u8;
                pixel.g = ((u16::from(pixel.g) * inverse
                    + u16::from(color.g) * u16::from(coverage))
                    / 255) as u8;
                pixel.b = ((u16::from(pixel.b) * inverse
                    + u16::from(color.b) * u16::from(coverage))
                    / 255) as u8;
                pixel.a = 255;
            }
        }
    }
}

fn draw_missing_glyph(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: Pixel,
) {
    let left = x0 + 1;
    let right = x1 - 1;
    let top = y0 + 2;
    let bottom = y1 - 2;
    if right <= left || bottom <= top {
        return;
    }
    fill_rect(pixels, stride, left, top, right, top + 1, color);
    fill_rect(pixels, stride, left, bottom - 1, right, bottom, color);
    fill_rect(pixels, stride, left, top, left + 1, bottom, color);
    fill_rect(pixels, stride, right - 1, top, right, bottom, color);
}

#[allow(clippy::too_many_arguments)]
fn paint_cursor<T: EventListener>(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    geometry: &Geometry,
    term: &Term<T>,
    font: &mut TerminalFont,
    palette: &Palette,
    selection: Option<SelectionRange>,
    display_offset: usize,
    cursor: alacritty_terminal::term::RenderableCursor,
) {
    if cursor.shape == CursorShape::Hidden {
        return;
    }
    let row = cursor.point.line.0 + display_offset as i32;
    if row < 0 || row >= geometry.rows as i32 {
        return;
    }
    let column = cursor.point.column.0;
    if column >= geometry.cols {
        return;
    }
    let x = geometry.padding + column as f32 * geometry.cell_width;
    let y = geometry.padding + row as f32 * geometry.cell_height;
    let x0 = x.round() as i32;
    let y0 = y.round() as i32;
    let x1 = (x + geometry.cell_width).round() as i32;
    let y1 = (y + geometry.cell_height).round() as i32;
    let thickness = (font.metrics.px / 13.0).round().max(1.0) as i32;
    match cursor.shape {
        CursorShape::Block => {
            fill_rect(pixels, stride, x0, y0, x1, y1, palette.cursor);
            let model = build_row_model(term, row as usize, display_offset, selection, palette);
            if let Some(cell) = model.cells.get(column) {
                let mut inverted = cell.clone();
                inverted.foreground = palette.background;
                draw_cell_text(
                    pixels,
                    stride,
                    font,
                    &inverted,
                    x,
                    y,
                    geometry.cell_width,
                    geometry.cell_height,
                );
            }
        }
        CursorShape::Underline => {
            fill_rect(pixels, stride, x0, y1 - thickness, x1, y1, palette.cursor);
        }
        CursorShape::Beam => {
            fill_rect(pixels, stride, x0, y0, x0 + thickness, y1, palette.cursor);
        }
        CursorShape::HollowBlock => {
            fill_rect(pixels, stride, x0, y0, x1, y0 + thickness, palette.cursor);
            fill_rect(pixels, stride, x0, y1 - thickness, x1, y1, palette.cursor);
            fill_rect(pixels, stride, x0, y0, x0 + thickness, y1, palette.cursor);
            fill_rect(pixels, stride, x1 - thickness, y0, x1, y1, palette.cursor);
        }
        CursorShape::Hidden => {}
    }
}

fn fill_rect(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: Pixel,
) {
    let x0 = x0.max(0);
    let y0 = y0.max(0);
    let x1 = x1.min(stride as i32);
    let y1 = y1.min((pixels.len() / stride) as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let pixel = Rgba8Pixel {
        r: color.r,
        g: color.g,
        b: color.b,
        a: 255,
    };
    for y in y0..y1 {
        let start = y as usize * stride + x0 as usize;
        let end = y as usize * stride + x1 as usize;
        pixels[start..end].fill(pixel);
    }
}

/// Maps the terminal modifier state to pty bytes. `None` means the key is
/// reserved for the terminal widget (copy/paste) or is not printable.
pub(crate) fn encode_key(text: &str, modifiers: KeyModifiers, mode: TermMode) -> Option<Vec<u8>> {
    if text.is_empty() {
        return None;
    }
    if modifiers.control && modifiers.shift {
        let lower = text.to_ascii_lowercase();
        if lower == "c" || lower == "v" {
            return None;
        }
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
    let alt_prefix = modifiers.alt || modifiers.meta;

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
// UI state
// ---------------------------------------------------------------------------

struct TerminalView {
    image: Image,
    frame: Option<Frame>,
    palette: Option<Palette>,
    message: String,
    dirty: bool,
    wheel_pixels: f32,
    dragging: Option<Point>,
}

impl Default for TerminalView {
    fn default() -> Self {
        Self {
            image: Image::default(),
            frame: None,
            palette: None,
            message: String::new(),
            dirty: false,
            wheel_pixels: 0.0,
            dragging: None,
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
    pane_width: f32,
    pane_height: f32,
    last_geometry: Option<Geometry>,
    prune_countdown: u8,
    empty_message_shown: bool,
    font: Option<TerminalFont>,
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
            pane_width: 420.0,
            pane_height: 600.0,
            last_geometry: None,
            prune_countdown: 0,
            empty_message_shown: false,
            font: None,
        }
    }

    pub(crate) fn resized(&mut self, width: f32, height: f32) {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return;
        }
        if (self.pane_width - width).abs() < 0.5 && (self.pane_height - height).abs() < 0.5 {
            return;
        }
        self.pane_width = width;
        self.pane_height = height;
        for slot in self.slots.values_mut() {
            slot.view.dirty = true;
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

    /// Selects the terminal for the active chat's workspace and starts its
    /// shell when needed.
    pub(crate) fn sync(&mut self, ui: &AppWindow, controller: &crate::app::Controller) {
        if !ui.get_right_visible() || ui.get_right_tab() != 2 {
            self.active = None;
            self.empty_message_shown = false;
            return;
        }
        let Some(thread) = controller.selection().and_then(|id| controller.thread(id)) else {
            self.active = None;
            if !self.empty_message_shown {
                self.empty_message_shown = true;
                ui.set_terminal_image(Image::default());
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
            slot.view.dirty = true;
        }
    }

    /// Pumps pty events and repaints the active terminal when it changed.
    pub(crate) fn tick(&mut self, ui: &AppWindow, controller: &crate::app::Controller) {
        self.sync(ui, controller);
        self.pump_active(ui);
    }

    fn pump_active(&mut self, ui: &AppWindow) {
        let Some(workspace) = self.active.clone() else {
            return;
        };
        let geometry = self.geometry(ui);
        self.last_geometry = Some(geometry);
        let palette = Palette::from_theme(ui.global::<Theme>().get_terminal());
        let Some(font) = self.font.as_mut() else {
            return;
        };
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
            slot.view.dirty = true;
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
                    slot.view.dirty = true;
                }
                TerminalEvent::Exit => {
                    slot.exited = true;
                    slot.view.message = "Shell exited. Press Enter to restart.".into();
                    if let Some(mut session) = slot.session.take() {
                        session.shutdown();
                    }
                    slot.view.dirty = true;
                }
                TerminalEvent::Title(title) => drop(title),
                TerminalEvent::ClipboardStore(text) => copy_to_clipboard(ui, &text),
                TerminalEvent::ClipboardLoad(format) => {
                    if let Some(text) = paste_from_clipboard(ui) {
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
            slot.view.dirty = true;
        }
        let force_full = slot.view.palette.as_ref() != Some(&palette)
            || slot
                .view
                .frame
                .as_ref()
                .is_none_or(|frame| frame.geometry != geometry);
        if !slot.view.dirty && !force_full {
            return;
        }
        let Some(session) = slot.session.as_ref() else {
            ui.set_terminal_image(slot.view.image.clone());
            ui.set_terminal_message(slot.message().into());
            return;
        };
        let mut term = session.term().lock();
        if slot.view.frame.is_none() || force_full {
            slot.view.frame = Some(Frame::new(geometry));
        }
        let frame = slot.view.frame.as_mut().expect("frame");
        let rows = frame.paint(&mut term, font, &palette, force_full);
        drop(term);
        if !rows.is_empty() || force_full {
            slot.view.image = Image::from_rgba8(frame.buffer.clone());
        }
        slot.view.palette = Some(palette);
        slot.view.dirty = false;
        ui.set_terminal_image(slot.view.image.clone());
        ui.set_terminal_message(slot.message().into());
    }

    pub(crate) fn key(&mut self, ui: &AppWindow, text: &str, modifiers: KeyModifiers) -> bool {
        let Some(workspace) = self.active.clone() else {
            return false;
        };
        let exited = self.slots.get(&workspace).is_some_and(|slot| slot.exited);
        if exited {
            if text
                == char::from(slint::platform::Key::Return)
                    .to_string()
                    .as_str()
            {
                if let Some(slot) = self.slots.get_mut(&workspace) {
                    slot.exited = false;
                    slot.spawn_error.clear();
                    slot.view.message.clear();
                    slot.session = None;
                    slot.view.dirty = true;
                }
                let geometry = self.geometry(ui);
                self.last_geometry = Some(geometry);
                self.spawn(&workspace, geometry);
            }
            return true;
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
        }
        let Some(slot) = self.slots.get_mut(&workspace) else {
            return false;
        };
        let Some(session) = slot.session.as_ref() else {
            return false;
        };
        let mode = *session.term().lock().mode();
        let Some(bytes) = encode_key(text, modifiers, mode) else {
            return true;
        };
        session.write(&bytes);
        slot.view.dirty = true;
        true
    }

    pub(crate) fn mouse_pressed(&mut self, x: f32, y: f32, _modifiers: KeyModifiers) {
        let geometry = self
            .last_geometry
            .unwrap_or_else(|| self.fallback_geometry());
        let Some(slot) = self.active_slot_mut() else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let mut term = session.term().lock();
        let point = cell_point(geometry, term.grid().display_offset(), x, y);
        // Mouse reporting is intentionally not implemented yet: dragging
        // always selects text, which is the MVP contract.
        term.selection = Some(Selection::new(SelectionType::Simple, point, Side::Left));
        slot.view.dragging = Some(point);
        slot.view.dirty = true;
    }

    pub(crate) fn mouse_moved(&mut self, x: f32, y: f32) {
        let geometry = self
            .last_geometry
            .unwrap_or_else(|| self.fallback_geometry());
        let Some(slot) = self.active_slot_mut() else {
            return;
        };
        let Some(start) = slot.view.dragging else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let mut term = session.term().lock();
        let point = cell_point(geometry, term.grid().display_offset(), x, y);
        let side = if point < start {
            Side::Left
        } else {
            Side::Right
        };
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
        slot.view.dirty = true;
    }

    pub(crate) fn mouse_released(&mut self) {
        if let Some(slot) = self.active_slot_mut() {
            slot.view.dragging = None;
        }
    }

    pub(crate) fn mouse_cancelled(&mut self) {
        self.mouse_released();
    }

    pub(crate) fn wheel(&mut self, delta_y: f32) {
        let Some(slot) = self.active_slot_mut() else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        if !delta_y.is_finite() || delta_y == 0.0 {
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
        slot.view.dirty = true;
    }

    fn active_slot_mut(&mut self) -> Option<&mut WorkspaceTerminal> {
        let workspace = self.active.as_ref()?;
        self.slots.get_mut(workspace)
    }

    fn fallback_geometry(&self) -> Geometry {
        let cell_width = FONT_SIZE;
        let cell_height = (FONT_SIZE * 1.3).ceil();
        let cols = ((self.pane_width / cell_width).floor() as usize).max(2);
        let rows = ((self.pane_height / cell_height).floor() as usize).max(1);
        Geometry {
            width: self.pane_width.max(1.0) as u32,
            height: self.pane_height.max(1.0) as u32,
            cols,
            rows,
            cell_width,
            cell_height,
            ascent: FONT_SIZE,
            padding: PADDING,
        }
    }

    fn geometry(&mut self, ui: &AppWindow) -> Geometry {
        let scale = self.scale_of(ui);
        let px = FONT_SIZE * scale;
        let font = self.font.get_or_insert_with(|| TerminalFont::new(px));
        font.set_px(px);
        let metrics = font.metrics;
        let width = (self.pane_width * scale).round().max(1.0) as u32;
        let height = (self.pane_height * scale).round().max(1.0) as u32;
        let padding = (PADDING * scale).max(1.0);
        let cols = (((width as f32 - padding * 2.0) / metrics.cell_width).floor() as usize).max(2);
        let rows =
            (((height as f32 - padding * 2.0) / metrics.cell_height).floor() as usize).max(1);
        Geometry {
            width,
            height,
            cols,
            rows,
            cell_width: metrics.cell_width,
            cell_height: metrics.cell_height,
            ascent: metrics.ascent,
            padding,
        }
    }

    fn scale_of(&self, ui: &AppWindow) -> f32 {
        let zoom = ui.global::<Settings>().get_content_zoom();
        (ui.window().scale_factor() * zoom).clamp(0.5, 4.0)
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
            slot.view.dirty = true;
            return;
        }
        let result = TerminalSession::spawn(&shell, workspace, geometry.cols, geometry.rows);
        match result {
            Ok(session) => {
                slot.session = Some(session);
                slot.exited = false;
                slot.spawn_error.clear();
                slot.view.message.clear();
                slot.view.frame = None;
                slot.view.dirty = true;
            }
            Err(error) => {
                slot.spawn_error = format!("Could not start {shell}: {error}");
                slot.exited = true;
                slot.view.dirty = true;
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
            copy_to_clipboard(ui, &text);
        }
    }

    fn paste(&mut self, ui: &AppWindow, workspace: &Path) {
        let Some(slot) = self.slots.get_mut(workspace) else {
            return;
        };
        let Some(session) = slot.session.as_ref() else {
            return;
        };
        let mode = *session.term().lock().mode();
        if let Some(text) = paste_from_clipboard(ui) {
            session.write(&paste_bytes(
                &text,
                mode.contains(TermMode::BRACKETED_PASTE),
            ));
            slot.view.dirty = true;
        }
    }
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

fn copy_to_clipboard(ui: &AppWindow, text: &str) {
    use i_slint_core::platform::Clipboard;
    use i_slint_core::window::WindowInner;
    if text.is_empty() {
        return;
    }
    WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .set_clipboard_text(text, Clipboard::DefaultClipboard);
}

fn paste_from_clipboard(ui: &AppWindow) -> Option<String> {
    use i_slint_core::platform::Clipboard;
    use i_slint_core::window::WindowInner;
    WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::DefaultClipboard)
}

#[cfg(test)]
mod tests;

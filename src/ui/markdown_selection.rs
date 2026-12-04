//! Selects text across the independently laid out Markdown blocks of one reply.

use super::{AppWindow, MarkdownSelection};
use i_slint_core::item_tree::{ItemRc, ItemWeak};
use i_slint_core::items::{PointerEventKind, StyledTextItem};
use i_slint_core::lengths::{LogicalPoint, LogicalRect, ScaleFactor};
use i_slint_core::platform::Clipboard;
use i_slint_core::styled_text::{clamp_byte_offset, get_raw_text, raw_text_len};
use i_slint_core::textlayout::sharedparley::{byte_offset_under_cursor, link_under_cursor};
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, LogicalPosition, Window};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn attach(ui: &AppWindow) {
    let callbacks = ui.global::<MarkdownSelection>();
    let selection = Rc::new(RefCell::new(Selection::default()));
    callbacks.on_pointer({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move |kind, point, shift| {
            ui.upgrade()
                .and_then(|ui| {
                    selection
                        .borrow_mut()
                        .pointer(ui.window(), kind, point, shift)
                })
                .unwrap_or_default()
                .into()
        }
    });
    callbacks.on_select_all({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                selection.borrow_mut().select_all(ui.window());
            }
        }
    });
    callbacks.on_select_word({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move |point| {
            if let Some(ui) = ui.upgrade() {
                selection.borrow_mut().select_word(ui.window(), point);
            }
        }
    });
    callbacks.on_copy({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                selection
                    .borrow()
                    .copy(ui.window(), Clipboard::DefaultClipboard);
            }
        }
    });
    callbacks.on_clear(move || selection.borrow_mut().clear());
}

#[derive(Clone, PartialEq, Eq)]
struct Endpoint {
    item: ItemWeak,
    offset: i32,
}

struct Highlight {
    item: ItemWeak,
    from: i32,
    to: i32,
}

#[derive(Default)]
struct Selection {
    anchor: Option<Endpoint>,
    highlights: Vec<Highlight>,
    dragging: bool,
    dragged: bool,
}

impl Selection {
    fn pointer(
        &mut self,
        window: &Window,
        kind: PointerEventKind,
        point: LogicalPosition,
        shift: bool,
    ) -> Option<String> {
        if kind == PointerEventKind::Cancel {
            self.dragging = false;
            return None;
        }
        if kind != PointerEventKind::Down && !self.dragging {
            return None;
        }

        let blocks = focused_blocks(window);
        let (endpoint, link) = hit_test(window, &blocks, point, kind == PointerEventKind::Up)?;
        if kind == PointerEventKind::Down {
            self.dragging = true;
            self.dragged = shift;
            if !shift || self.anchor.is_none() {
                self.anchor = Some(endpoint.clone());
            }
        }
        let anchor = self.anchor.clone()?;
        self.dragged |= anchor != endpoint;
        self.highlight(&blocks, &anchor, &endpoint);

        if kind == PointerEventKind::Up {
            self.dragging = false;
            self.copy(window, Clipboard::SelectionClipboard);
            if !self.dragged {
                return link;
            }
        }
        None
    }

    fn select_all(&mut self, window: &Window) {
        let blocks = focused_blocks(window);
        let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
            return;
        };
        let anchor = first.endpoint(0);
        self.highlight(&blocks, &anchor, &last.endpoint(last.len()));
        self.anchor = Some(anchor);
    }

    fn select_word(&mut self, window: &Window, point: LogicalPosition) {
        if !self.dragging || self.dragged {
            return;
        }
        let blocks = focused_blocks(window);
        let Some((endpoint, _)) = hit_test(window, &blocks, point, false) else {
            return;
        };
        let Some(item) = endpoint
            .item
            .upgrade()
            .and_then(|item| item.downcast::<StyledTextItem>())
        else {
            return;
        };
        let styled = item.as_pin_ref().text();
        let raw = get_raw_text(&styled);
        let offset = clamp_byte_offset(&styled, endpoint.offset);
        if let Some((start, word)) = raw
            .split_word_bound_indices()
            .find(|(start, word)| *start <= offset && offset < *start + word.len())
        {
            let anchor = Endpoint {
                offset: start as i32,
                ..endpoint.clone()
            };
            let end = Endpoint {
                offset: (start + word.len()) as i32,
                ..endpoint
            };
            self.highlight(&blocks, &anchor, &end);
            self.anchor = Some(anchor);
            self.dragging = false;
            self.copy(window, Clipboard::SelectionClipboard);
        }
    }

    fn highlight(&mut self, blocks: &[Block], anchor: &Endpoint, end: &Endpoint) {
        self.clear_highlights();
        let locate = |endpoint: &Endpoint| {
            blocks
                .iter()
                .position(|block| block.item.downgrade() == endpoint.item)
                .map(|index| (index, endpoint.offset))
        };
        let (Some(anchor), Some(end)) = (locate(anchor), locate(end)) else {
            return;
        };
        let ((first, start), (last, end)) = if anchor <= end {
            (anchor, end)
        } else {
            (end, anchor)
        };
        for (index, block) in blocks.iter().enumerate().take(last + 1).skip(first) {
            let from = if index == first { start } else { 0 };
            let to = if index == last { end } else { i32::MAX };
            if from == to {
                continue;
            }
            if let Some(text) = block.item.downcast::<StyledTextItem>() {
                let styled = text.as_pin_ref().text();
                let from = clamp_byte_offset(&styled, from) as i32;
                let to = clamp_byte_offset(&styled, to) as i32;
                text.as_pin_ref().set_selection_offsets(from, to);
                self.highlights.push(Highlight {
                    item: block.item.downgrade(),
                    from,
                    to,
                });
            }
        }
    }

    fn copy(&self, window: &Window, clipboard: Clipboard) {
        let mut copied = String::new();
        let mut previous: Option<LogicalRect> = None;
        for highlight in &self.highlights {
            let Some(item) = highlight.item.upgrade() else {
                continue;
            };
            let Some(text) = item.downcast::<StyledTextItem>() else {
                continue;
            };
            let styled = text.as_pin_ref().text();
            let from = clamp_byte_offset(&styled, highlight.from);
            let to = clamp_byte_offset(&styled, highlight.to);
            let raw = get_raw_text(&styled);
            let rect = window_rect(&item);
            if let Some(prev) = previous {
                // Adjacent cells in a table row are separated by tabs.
                copied.push(
                    if rect.min_x() >= prev.max_x() && rect.min_y() < prev.max_y() {
                        '\t'
                    } else {
                        '\n'
                    },
                );
            }
            copied.push_str(&raw[from..to]);
            previous = Some(rect);
        }
        if !copied.is_empty() {
            WindowInner::from_pub(window)
                .context()
                .platform()
                .set_clipboard_text(&copied, clipboard);
        }
    }

    fn clear(&mut self) {
        self.clear_highlights();
        self.anchor = None;
        self.dragging = false;
    }

    fn clear_highlights(&mut self) {
        for highlight in self.highlights.drain(..) {
            if let Some(item) = highlight.item.upgrade()
                && let Some(text) = item.downcast::<StyledTextItem>()
            {
                text.as_pin_ref().clear_selection();
            }
        }
    }
}

struct Block {
    item: ItemRc,
    rect: LogicalRect,
}

impl Block {
    fn endpoint(&self, offset: usize) -> Endpoint {
        Endpoint {
            item: self.item.downgrade(),
            offset: offset as i32,
        }
    }

    fn len(&self) -> usize {
        self.item
            .downcast::<StyledTextItem>()
            .map_or(0, |text| raw_text_len(&text.as_pin_ref().text()))
    }
}

fn window_rect(item: &ItemRc) -> LogicalRect {
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    let far_corner = item.map_to_window(geometry.max());
    LogicalRect::new(origin, (far_corner - origin).to_size())
}

fn focused_blocks(window: &Window) -> Vec<Block> {
    let focused = WindowInner::from_pub(window).focus_item.borrow().upgrade();
    let mut blocks = Vec::new();
    if let Some(focused) = focused {
        // The reply's FocusScope bounds this walk to its rendered Markdown.
        focused.visit_descendants::<()>(|item| {
            if item.downcast::<StyledTextItem>().is_some() {
                blocks.push(Block {
                    item: item.clone(),
                    rect: window_rect(item),
                });
            }
            ControlFlow::Continue(())
        });
    }
    blocks
}

fn hit_test(
    window: &Window,
    blocks: &[Block],
    point: LogicalPosition,
    detect_link: bool,
) -> Option<(Endpoint, Option<String>)> {
    let point = LogicalPoint::new(point.x as _, point.y as _);
    let distance = |value: i_slint_core::Coord, min, max| (value - value.clamp(min, max)).abs();
    let block = blocks.iter().min_by(|a, b| {
        let dy = |block: &Block| distance(point.y, block.rect.min_y(), block.rect.max_y());
        let dx = |block: &Block| distance(point.x, block.rect.min_x(), block.rect.max_x());
        dy(a)
            .total_cmp(&dy(b))
            .then_with(|| dx(a).total_cmp(&dx(b)))
    })?;
    if point.y < block.rect.min_y() {
        return Some((block.endpoint(0), None));
    }
    if point.y >= block.rect.max_y() {
        return Some((block.endpoint(block.len()), None));
    }
    let adapter = WindowInner::from_pub(window).window_adapter();
    let styled = block.item.downcast::<StyledTextItem>()?;
    let scale = ScaleFactor::new(window.scale_factor());
    let size = block.item.geometry().size;
    let offset = point - block.rect.origin;
    let local = LogicalPoint::new(
        offset.x * size.width / block.rect.size.width.max(1.0),
        offset.y * size.height / block.rect.size.height.max(1.0),
    ) * scale;
    let cache = adapter.renderer().text_layout_cache();
    let offset = byte_offset_under_cursor(
        scale,
        styled.as_pin_ref(),
        &block.item,
        size,
        local,
        window,
        cache,
    )?;
    let link = (detect_link && block.rect.contains(point))
        .then(|| {
            link_under_cursor(
                scale,
                styled.as_pin_ref(),
                &block.item,
                size,
                local,
                window,
                cache,
            )
        })
        .flatten();
    Some((block.endpoint(offset), link))
}

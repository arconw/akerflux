//! Selects text across the lazily laid out rows of the chat transcript.

use super::transcript::{SegmentOptions, VisibleSegment, visible_segments};
use super::{AppWindow, ChatItem, ItemKind, MarkdownSelection, SelectionSpan, Settings};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{PointerEventKind, SimpleText, StyledTextItem, TextInput};
use i_slint_core::lengths::{LogicalPoint, LogicalRect, ScaleFactor};
use i_slint_core::platform::Clipboard;
use i_slint_core::styled_text::get_raw_text;
use i_slint_core::textlayout::sharedparley::{
    byte_offset_under_cursor, link_under_cursor, text_input_byte_offset_for_position,
};
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, SharedString, Window};
use std::{cell::RefCell, collections::HashMap, ops::ControlFlow, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

const ROW_MARKER_PREFIX: &str = "akerflux-transcript-row:";
const TOOL_HEADER_MARKER: &str = "akerflux-tool-header";

pub(super) fn attach(ui: &AppWindow) {
    let callbacks = ui.global::<MarkdownSelection>();
    let selection = Rc::new(RefCell::new(Selection::default()));
    callbacks.on_pointer({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move |kind, point, shift| {
            let Some(window) = ui.upgrade() else {
                return "".into();
            };
            let outcome = update(&selection, |state| {
                state.pointer(&window, kind, point, shift)
            });
            if outcome.changed {
                bump_revision(&window);
            }
            outcome.url.unwrap_or_default().into()
        }
    });
    callbacks.on_select_all({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let changed = update(&selection, |state| state.select_all(&ui));
            if changed {
                bump_revision(&ui);
            }
        }
    });
    callbacks.on_select_word({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move |point| {
            let Some(ui) = ui.upgrade() else { return };
            let changed = update(&selection, |state| state.select_word(&ui, point));
            if changed {
                bump_revision(&ui);
            }
        }
    });
    callbacks.on_copy({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                selection.borrow().copy(&ui, Clipboard::DefaultClipboard);
            }
        }
    });
    callbacks.on_clear({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let changed = update(&selection, Selection::clear);
            if changed {
                bump_revision(&ui);
            }
        }
    });
    callbacks.on_span({
        let selection = selection.clone();
        let ui = ui.as_weak();
        move |row, index, segment, _revision| {
            let selection = selection.borrow();
            if selection.anchor.is_none() || selection.focus.is_none() {
                return SelectionSpan { from: 0, to: 0 };
            }
            ui.upgrade()
                .and_then(|ui| selection.span(&ui, row.as_str(), index as usize, segment as usize))
                .unwrap_or(SelectionSpan { from: 0, to: 0 })
        }
    });
    callbacks.on_marker_at({
        let ui = ui.as_weak();
        move |point| {
            let Some(ui) = ui.upgrade() else {
                return "".into();
            };
            marker_under(&ui, point).unwrap_or_default().into()
        }
    });
}

/// Updates a copy of the selection and stores it afterwards. Hit-testing can
/// instantiate transcript rows (e.g. after a wheel scroll during a drag) whose
/// `span` bindings read the selection, so no borrow is held across UI calls.
fn update<T>(selection: &RefCell<Selection>, apply: impl FnOnce(&mut Selection) -> T) -> T {
    let mut state = selection.borrow().clone();
    let result = apply(&mut state);
    *selection.borrow_mut() = state;
    result
}

fn bump_revision(ui: &AppWindow) {
    let callbacks = ui.global::<MarkdownSelection>();
    callbacks.set_revision(callbacks.get_revision().wrapping_add(1));
}

fn segment_options(ui: &AppWindow) -> SegmentOptions {
    let settings = ui.global::<Settings>();
    SegmentOptions {
        thinking_expanded: settings.get_thinking_expanded(),
        thinking_lines: settings.get_thinking_lines().max(0) as usize,
        tool_expanded: settings.get_tool_expanded(),
        tool_lines: settings.get_tool_lines().max(0) as usize,
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub row: usize,
    pub id: String,
    pub segment: usize,
    pub offset: i32,
}

impl Endpoint {
    fn key(&self) -> (usize, usize, i32) {
        (self.row, self.segment, self.offset)
    }
}

struct PointerOutcome {
    url: Option<String>,
    changed: bool,
}

#[derive(Clone, Default)]
struct Selection {
    anchor: Option<Endpoint>,
    focus: Option<Endpoint>,
    dragging: bool,
    dragged: bool,
}

impl Selection {
    fn pointer(
        &mut self,
        ui: &AppWindow,
        kind: PointerEventKind,
        point: LogicalPosition,
        shift: bool,
    ) -> PointerOutcome {
        if kind == PointerEventKind::Cancel {
            let changed = self.dragging;
            self.dragging = false;
            return PointerOutcome { url: None, changed };
        }
        if kind != PointerEventKind::Down && !self.dragging {
            return PointerOutcome {
                url: None,
                changed: false,
            };
        }

        let row = (kind != PointerEventKind::Down)
            .then(|| self.anchor.as_ref().map(|anchor| anchor.row))
            .flatten();
        let Some((mut endpoint, link)) = hit_test(ui, kind == PointerEventKind::Up, point, row)
        else {
            return PointerOutcome {
                url: None,
                changed: false,
            };
        };
        if kind != PointerEventKind::Down
            && let Some(anchor) = &self.anchor
            && anchor.row != endpoint.row
        {
            // Free selection stays within the message where it started.
            let Some(edge) = row_edge(ui, anchor, endpoint.row > anchor.row) else {
                return PointerOutcome {
                    url: None,
                    changed: false,
                };
            };
            endpoint = edge;
        }
        let mut changed = false;
        if kind == PointerEventKind::Down {
            self.dragging = true;
            self.dragged = shift;
            if (!shift || self.anchor.is_none()) && self.anchor.as_ref() != Some(&endpoint) {
                self.anchor = Some(endpoint.clone());
                changed = true;
            }
        }
        if self.focus.as_ref() != Some(&endpoint) {
            self.focus = Some(endpoint.clone());
            changed = true;
        }
        if let Some(anchor) = &self.anchor {
            self.dragged |= anchor != &endpoint;
        }

        if kind == PointerEventKind::Up {
            self.dragging = false;
            if !self.dragged {
                if let Some(marker) = marker_at(ui, &endpoint) {
                    ui.invoke_marker_preview(endpoint.id.clone().into(), marker.into());
                    return PointerOutcome { url: None, changed };
                }
                self.copy(ui, Clipboard::SelectionClipboard);
                return PointerOutcome { url: link, changed };
            }
            self.copy(ui, Clipboard::SelectionClipboard);
        }
        PointerOutcome { url: None, changed }
    }

    fn span(
        &self,
        ui: &AppWindow,
        row_id: &str,
        row_index: usize,
        segment: usize,
    ) -> Option<SelectionSpan> {
        let (anchor, focus) = self.anchor.as_ref().zip(self.focus.as_ref())?;
        let model = ui.get_items();
        let item = model
            .row_data(row_index)
            .filter(|item| item.id.as_str() == row_id)?;
        let options = segment_options(ui);
        let segments = cached_row_segments(ui, &item, row_index, &options);
        span_from_segments(
            anchor,
            focus,
            row_index,
            item.kind,
            segment,
            &item.markers,
            &segments,
        )
    }

    fn select_all(&mut self, ui: &AppWindow) -> bool {
        let Some(focused) = WindowInner::from_pub(ui.window())
            .focus_item
            .borrow()
            .upgrade()
        else {
            return false;
        };
        let Some(row) = row_for(&focused, &collect(ui.window()).row_roots) else {
            return false;
        };
        let Some(item) = model_row(ui, &row) else {
            return false;
        };
        let segments = cached_row_segments(ui, &item, row.index, &segment_options(ui));
        let Some(last) = segments.last() else {
            return false;
        };
        let anchor = Endpoint {
            row: row.index,
            id: row.id.clone(),
            segment: 0,
            offset: 0,
        };
        let focus = Endpoint {
            row: row.index,
            id: row.id,
            segment: segments.len() - 1,
            offset: last.text.len() as i32,
        };
        self.anchor = Some(anchor);
        self.focus = Some(focus);
        self.dragging = false;
        self.dragged = false;
        true
    }

    fn select_word(&mut self, ui: &AppWindow, point: LogicalPosition) -> bool {
        if !self.dragging || self.dragged {
            return false;
        }
        let Some((endpoint, _)) = hit_test(ui, false, point, None) else {
            return false;
        };
        let Some(item) = model_row(ui, &row_at(&endpoint)) else {
            return false;
        };
        let segments = cached_row_segments(ui, &item, endpoint.row, &segment_options(ui));
        let Some(segment) = segments.get(endpoint.segment) else {
            return false;
        };
        let text = &segment.text;
        let offset = clamp_offset(text, endpoint.offset);
        let (start, end) = if item.kind == ItemKind::Tool && endpoint.segment == 0 {
            (0, text.len())
        } else {
            let Some((start, word)) = text
                .split_word_bound_indices()
                .find(|(start, word)| *start <= offset && offset < *start + word.len())
            else {
                return false;
            };
            (start, start + word.len())
        };
        let anchor = Endpoint {
            offset: start as i32,
            ..endpoint.clone()
        };
        let focus = Endpoint {
            offset: end as i32,
            ..endpoint
        };
        self.anchor = Some(anchor);
        self.focus = Some(focus);
        self.dragging = false;
        self.dragged = false;
        self.copy(ui, Clipboard::SelectionClipboard);
        true
    }

    fn copy(&self, ui: &AppWindow, clipboard: Clipboard) {
        let (Some(anchor), Some(focus)) = (&self.anchor, &self.focus) else {
            return;
        };
        let model = ui.get_items();
        let copied = copy_selection(&model, anchor, focus, &segment_options(ui));
        if !copied.is_empty() {
            WindowInner::from_pub(ui.window())
                .context()
                .platform()
                .set_clipboard_text(&copied, clipboard);
        }
    }

    fn clear(&mut self) -> bool {
        let changed = self.anchor.is_some() || self.focus.is_some() || self.dragging;
        self.anchor = None;
        self.focus = None;
        self.dragging = false;
        self.dragged = false;
        changed
    }
}

/// The start or end of the message that contains `endpoint`.
fn row_edge(ui: &AppWindow, endpoint: &Endpoint, end: bool) -> Option<Endpoint> {
    let item = model_row(ui, &row_at(endpoint))?;
    let segments = cached_row_segments(ui, &item, endpoint.row, &segment_options(ui));
    let (segment, offset) = if end {
        let last = segments.last()?;
        (segments.len() - 1, last.text.len() as i32)
    } else {
        (0, 0)
    };
    Some(Endpoint {
        row: endpoint.row,
        id: endpoint.id.clone(),
        segment,
        offset,
    })
}

fn row_at(endpoint: &Endpoint) -> RowInfo {
    RowInfo {
        index: endpoint.row,
        id: endpoint.id.clone(),
    }
}

#[derive(Clone)]
struct RowInfo {
    index: usize,
    id: String,
}

struct Collected {
    row_roots: Vec<(ItemRc, RowInfo)>,
    header_markers: Vec<ItemRc>,
    selectable: Vec<(ItemRc, LogicalRect, Option<LogicalRect>)>,
}

fn collect(window: &Window) -> Collected {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    let mut rows = Vec::new();
    let mut header_markers = Vec::new();
    let mut selectable = Vec::new();
    root.visit_descendants::<()>(|item| {
        if let Some(text) = item.downcast::<SimpleText>() {
            let value = text.as_pin_ref().text();
            if let Some(row) = parse_row_marker(&value) {
                rows.push((item.clone(), row));
            } else if value.as_str() == TOOL_HEADER_MARKER {
                header_markers.push(item.clone());
            }
        } else if item.downcast::<StyledTextItem>().is_some()
            || item.downcast::<TextInput>().is_some()
        {
            let rect = window_rect(item);
            selectable.push((item.clone(), rect, visible_rect(item, rect)));
        }
        ControlFlow::Continue(())
    });
    let row_roots = rows
        .into_iter()
        .filter_map(|(marker, row)| row_root(&marker).map(|root| (root, row)))
        .collect();
    Collected {
        row_roots,
        header_markers,
        selectable,
    }
}

fn parse_row_marker(text: &str) -> Option<RowInfo> {
    let rest = text.strip_prefix(ROW_MARKER_PREFIX)?;
    let (index, id) = rest.split_once(':')?;
    Some(RowInfo {
        index: index.parse().ok()?,
        id: id.to_owned(),
    })
}

fn row_root(marker: &ItemRc) -> Option<ItemRc> {
    let mut current = marker.clone();
    while let Some(parent) =
        current.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::FindAllParents)
    {
        if parent.is_root() {
            return Some(parent);
        }
        current = parent;
    }
    None
}

fn row_for(item: &ItemRc, roots: &[(ItemRc, RowInfo)]) -> Option<RowInfo> {
    let mut current = item.clone();
    while let Some(parent) =
        current.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::FindAllParents)
    {
        if let Some((_, row)) = roots.iter().find(|(root, _)| root == &parent) {
            return Some(row.clone());
        }
        current = parent;
    }
    None
}

fn marker_under(ui: &AppWindow, point: LogicalPosition) -> Option<String> {
    let (endpoint, _) = hit_test(ui, false, point, None)?;
    marker_at(ui, &endpoint)
}

fn marker_at(ui: &AppWindow, endpoint: &Endpoint) -> Option<String> {
    let item = model_row(ui, &row_at(endpoint))?;
    let segments = cached_row_segments(ui, &item, endpoint.row, &segment_options(ui));
    let text = &segments.get(endpoint.segment)?.text;
    let offset = clamp_offset(text, endpoint.offset);
    item.markers.iter().find_map(|marker| {
        text.match_indices(marker.as_str())
            .any(|(start, _)| start < offset && offset < start + marker.len())
            .then(|| marker.to_string())
    })
}

fn model_row(ui: &AppWindow, row: &RowInfo) -> Option<ChatItem> {
    let model = ui.get_items();
    if let Some(item) = model.row_data(row.index)
        && item.id.as_str() == row.id
    {
        return Some(item);
    }
    (0..model.row_count()).find_map(|index| {
        model
            .row_data(index)
            .filter(|item| item.id.as_str() == row.id)
    })
}

enum SegmentTarget {
    Styled(ItemRc),
    Input(ItemRc),
    Header,
}

struct LiveSegment {
    row: RowInfo,
    segment: usize,
    rect: LogicalRect,
    /// The part of `rect` not clipped away by ancestors (collapsed tool
    /// details, scrolled-out rows); `None` when nothing is visible.
    visible: Option<LogicalRect>,
    text: String,
    target: SegmentTarget,
    atomic: bool,
}

fn live_segments(ui: &AppWindow, window: &Window) -> Vec<LiveSegment> {
    struct RowItems {
        row: RowInfo,
        header: Option<ItemRc>,
        texts: Vec<(ItemRc, LogicalRect, Option<LogicalRect>)>,
    }

    let collected = collect(window);
    let mut groups: Vec<RowItems> = Vec::new();
    let mut group_index: HashMap<usize, usize> = HashMap::new();
    let mut group_for = |row: RowInfo, groups: &mut Vec<RowItems>| {
        if let Some(index) = group_index.get(&row.index) {
            return *index;
        }
        let index = groups.len();
        group_index.insert(row.index, index);
        groups.push(RowItems {
            row,
            header: None,
            texts: Vec::new(),
        });
        index
    };
    for (marker, row) in collected
        .header_markers
        .into_iter()
        .filter_map(|marker| row_for(&marker, &collected.row_roots).map(|row| (marker, row)))
    {
        let index = group_for(row, &mut groups);
        groups[index].header = Some(marker);
    }
    for (item, rect, visible) in collected.selectable {
        let Some(row) = row_for(&item, &collected.row_roots) else {
            continue;
        };
        let index = group_for(row, &mut groups);
        groups[index].texts.push((item, rect, visible));
    }

    let options = segment_options(ui);
    let mut segments = Vec::new();
    for group in groups {
        let Some(model_item) = model_row(ui, &group.row) else {
            continue;
        };
        let text_segments = cached_row_segments(ui, &model_item, group.row.index, &options);
        if text_segments.is_empty() {
            continue;
        }
        let mut texts = group.texts;
        texts.sort_by(|(_, left, _), (_, right, _)| {
            left.min_y()
                .total_cmp(&right.min_y())
                .then_with(|| left.min_x().total_cmp(&right.min_x()))
        });
        let header = group
            .header
            .as_ref()
            .and_then(marker_container_rect)
            .filter(|rect| rect.width() > 0.0 && rect.height() > 0.0);
        if header.is_some()
            && let Some(segment) = text_segments.first()
        {
            segments.push(LiveSegment {
                row: group.row.clone(),
                segment: 0,
                rect: header.expect("checked"),
                visible: header,
                text: segment.text.clone(),
                target: SegmentTarget::Header,
                atomic: true,
            });
        }
        for (position, (item, rect, visible)) in texts.into_iter().enumerate() {
            let segment = if header.is_some() {
                position + 1
            } else {
                position
            };
            let text = text_segments
                .get(segment)
                .map(|segment| segment.text.clone())
                .unwrap_or_else(|| item_text(&item));
            let target = if item.downcast::<StyledTextItem>().is_some() {
                SegmentTarget::Styled(item)
            } else {
                SegmentTarget::Input(item)
            };
            segments.push(LiveSegment {
                row: group.row.clone(),
                segment,
                rect,
                visible,
                text,
                target,
                atomic: false,
            });
        }
    }
    segments
}

fn marker_container_rect(marker: &ItemRc) -> Option<LogicalRect> {
    let mut current = marker.clone();
    while let Some(parent) =
        current.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::FindAllParents)
    {
        let rect = window_rect(&parent);
        if rect.width() > 0.0 && rect.height() > 0.0 {
            return Some(rect);
        }
        if parent.is_root() {
            break;
        }
        current = parent;
    }
    None
}

/// Intersects `rect` with every clipping ancestor of `item`.
fn visible_rect(item: &ItemRc, rect: LogicalRect) -> Option<LogicalRect> {
    let mut visible = rect;
    let mut current =
        item.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = current {
        if ancestor.borrow().as_ref().clips_children() {
            visible = visible.intersection(&window_rect(&ancestor))?;
        }
        current =
            ancestor.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::StopAtPopups);
    }
    Some(visible)
}

fn window_rect(item: &ItemRc) -> LogicalRect {
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    let far_corner = item.map_to_window(geometry.max());
    LogicalRect::new(origin, (far_corner - origin).to_size())
}

fn item_text(item: &ItemRc) -> String {
    if let Some(text) = item.downcast::<StyledTextItem>() {
        get_raw_text(&text.as_pin_ref().text()).into_owned()
    } else if let Some(text) = item.downcast::<TextInput>() {
        text.as_pin_ref().text().to_string()
    } else {
        String::new()
    }
}

fn hit_test(
    ui: &AppWindow,
    detect_link: bool,
    point: LogicalPosition,
    row: Option<usize>,
) -> Option<(Endpoint, Option<String>)> {
    let window = ui.window();
    // Only visible text can be hit; while dragging, only the starting message.
    let segments = live_segments(ui, window)
        .into_iter()
        .filter(|segment| segment.visible.is_some())
        .filter(|segment| row.is_none_or(|row| segment.row.index == row))
        .collect::<Vec<_>>();
    let point = LogicalPoint::new(point.x as _, point.y as _);
    // Squeezed layouts can report negative sizes, so order the bounds first.
    let distance = |value: i_slint_core::Coord, a: i_slint_core::Coord, b: i_slint_core::Coord| {
        (value - value.clamp(a.min(b), a.max(b))).abs()
    };
    let segment = segments.iter().min_by(|a, b| {
        let dy = |segment: &LiveSegment| {
            let rect = segment.visible.unwrap_or(segment.rect);
            distance(point.y, rect.min_y(), rect.max_y())
        };
        let dx = |segment: &LiveSegment| {
            let rect = segment.visible.unwrap_or(segment.rect);
            distance(point.x, rect.min_x(), rect.max_x())
        };
        dy(a)
            .total_cmp(&dy(b))
            .then_with(|| dx(a).total_cmp(&dx(b)))
    })?;
    let offset = segment_offset(window, segment, point, detect_link)?;
    Some((
        Endpoint {
            row: segment.row.index,
            id: segment.row.id.clone(),
            segment: segment.segment,
            offset: offset.0,
        },
        offset.1,
    ))
}

fn segment_offset(
    window: &Window,
    segment: &LiveSegment,
    point: LogicalPoint,
    detect_link: bool,
) -> Option<(i32, Option<String>)> {
    let len = segment.text.len() as i32;
    if point.y < segment.rect.min_y() {
        return Some((0, None));
    }
    if point.y >= segment.rect.max_y() {
        return Some((len, None));
    }
    if segment.atomic {
        let middle = segment.rect.min_y() + segment.rect.height() / 2.0;
        return Some((if point.y < middle { 0 } else { len }, None));
    }
    let item = match &segment.target {
        SegmentTarget::Header => return Some((len, None)),
        SegmentTarget::Styled(item) | SegmentTarget::Input(item) => item,
    };
    let size = item.geometry().size;
    if segment.rect.width() <= 0.0 || segment.rect.height() <= 0.0 {
        return Some((0, None));
    }
    let offset = point - segment.rect.origin;
    let local = LogicalPoint::new(
        offset.x * size.width / segment.rect.width(),
        offset.y * size.height / segment.rect.height(),
    );
    let scale = ScaleFactor::new(window.scale_factor());
    let adapter = WindowInner::from_pub(window).window_adapter();
    let cache = adapter.renderer().text_layout_cache();
    let (raw, link) = match &segment.target {
        SegmentTarget::Styled(item) => {
            let styled = item.downcast::<StyledTextItem>()?;
            let physical = local * scale;
            let offset = byte_offset_under_cursor(
                scale,
                styled.as_pin_ref(),
                item,
                size,
                physical,
                window,
                cache,
            )
            .unwrap_or_default();
            let link = (detect_link && segment.rect.contains(point))
                .then(|| {
                    link_under_cursor(
                        scale,
                        styled.as_pin_ref(),
                        item,
                        size,
                        physical,
                        window,
                        cache,
                    )
                })
                .flatten();
            (offset, link)
        }
        SegmentTarget::Input(item) => {
            let input = item.downcast::<TextInput>()?;
            let (offset, _) = text_input_byte_offset_for_position(
                adapter.renderer(),
                input.as_pin_ref(),
                item,
                local,
                cache,
            );
            (offset, None)
        }
        SegmentTarget::Header => return Some((len, None)),
    };
    let offset = clamp_offset(&segment.text, raw as i32) as i32;
    Some((offset, link))
}

fn clamp_offset(text: &str, offset: i32) -> usize {
    let mut offset = offset.max(0) as usize;
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn coverage(
    first: &Endpoint,
    last: &Endpoint,
    row: usize,
    segment: usize,
    len: usize,
) -> Option<(usize, usize)> {
    if len == 0 || row < first.row || row > last.row {
        return None;
    }
    let from = if row == first.row {
        if segment < first.segment {
            return None;
        }
        if segment == first.segment {
            (first.offset.max(0) as usize).min(len)
        } else {
            0
        }
    } else {
        0
    };
    let to = if row == last.row {
        if segment > last.segment {
            return None;
        }
        if segment == last.segment {
            (last.offset.max(0) as usize).min(len)
        } else {
            len
        }
    } else {
        len
    };
    (from < to).then_some((from, to))
}

fn header_selected(first: &Endpoint, last: &Endpoint, row: usize) -> bool {
    if first.row > row || last.row < row {
        return false;
    }
    if first.row == row {
        if first.segment > 0 {
            return false;
        }
        if first.segment == 0 {
            if last.row == row && last.segment == 0 {
                return first.offset < last.offset;
            }
            return true;
        }
    }
    if last.row == row {
        return last.segment > 0 || last.offset > 0;
    }
    true
}

fn ordered<'a>(anchor: &'a Endpoint, focus: &'a Endpoint) -> (&'a Endpoint, &'a Endpoint) {
    if anchor.key() <= focus.key() {
        (anchor, focus)
    } else {
        (focus, anchor)
    }
}

fn cached_row_segments(
    ui: &AppWindow,
    item: &ChatItem,
    row: usize,
    options: &SegmentOptions,
) -> Rc<Vec<VisibleSegment>> {
    let model = ui.get_items();
    if let Some(model) = model
        .as_any()
        .downcast_ref::<super::transcript::TranscriptModel>()
        && let Some(segments) = model.cached_visible_segments(row, *options)
    {
        return segments;
    }
    Rc::new(visible_segments(item, options))
}

fn span_from_segments(
    anchor: &Endpoint,
    focus: &Endpoint,
    row_index: usize,
    kind: ItemKind,
    segment: usize,
    markers: &ModelRc<SharedString>,
    segments: &[VisibleSegment],
) -> Option<SelectionSpan> {
    let (first, last) = ordered(anchor, focus);
    let text = segments.get(segment)?.text.as_str();
    if text.is_empty() {
        return Some(SelectionSpan { from: 0, to: 0 });
    }
    let len = text.len();
    let range = if kind == ItemKind::Tool && segment == 0 {
        header_selected(first, last, row_index).then_some((0, len))
    } else {
        coverage(first, last, row_index, segment, len)
    };
    let Some((from, to)) = range else {
        return Some(SelectionSpan { from: 0, to: 0 });
    };
    let from = clamp_offset(text, from as i32);
    let to = clamp_offset(text, to as i32);
    let (from, to) = expand_marker_range(text, markers, from, to);
    Some(SelectionSpan {
        from: from as i32,
        to: to.max(from) as i32,
    })
}

/// Marker spans are atomic: a selection boundary strictly inside one expands
/// outward so the marker is either fully selected or not at all.
fn expand_marker_range(
    text: &str,
    markers: &ModelRc<SharedString>,
    from: usize,
    to: usize,
) -> (usize, usize) {
    if from >= to || markers.row_count() == 0 {
        return (from, to);
    }
    let (mut from, mut to) = (from, to);
    for marker in markers.iter() {
        if marker.is_empty() {
            continue;
        }
        for (start, matched) in text.match_indices(marker.as_str()) {
            let end = start + matched.len();
            if start < from && from < end {
                from = start;
            }
            if start < to && to < end {
                to = end;
            }
        }
    }
    (from, to)
}

fn locate_row<M: Model<Data = ChatItem>>(model: &M, endpoint: &Endpoint) -> Option<usize> {
    if let Some(item) = model.row_data(endpoint.row)
        && item.id.as_str() == endpoint.id
    {
        return Some(endpoint.row);
    }
    (0..model.row_count()).find(|index| {
        model
            .row_data(*index)
            .is_some_and(|item| item.id.as_str() == endpoint.id)
    })
}

pub(super) fn copy_selection<M: Model<Data = ChatItem>>(
    model: &M,
    anchor: &Endpoint,
    focus: &Endpoint,
    options: &SegmentOptions,
) -> String {
    let (Some(anchor_row), Some(focus_row)) = (locate_row(model, anchor), locate_row(model, focus))
    else {
        return String::new();
    };
    let mut first = anchor.clone();
    first.row = anchor_row;
    let mut last = focus.clone();
    last.row = focus_row;
    let (first, last) = if first.key() <= last.key() {
        (first, last)
    } else {
        (last, first)
    };

    let mut copied = String::new();
    for row in first.row..=last.row {
        let Some(item) = model.row_data(row) else {
            continue;
        };
        for (segment, piece) in visible_segments(&item, options).iter().enumerate() {
            let range = if item.kind == ItemKind::Tool && segment == 0 {
                header_selected(&first, &last, row).then_some((0, piece.text.len()))
            } else {
                coverage(&first, &last, row, segment, piece.text.len())
            };
            let Some((from, to)) = range else {
                continue;
            };
            let from = clamp_offset(&piece.text, from as i32);
            let to = clamp_offset(&piece.text, to as i32);
            let (from, to) = expand_marker_range(&piece.text, &item.markers, from, to);
            if from >= to {
                continue;
            }
            if !copied.is_empty() {
                copied.push_str(match piece.join {
                    super::transcript::SegmentJoin::Newline => "\n",
                    super::transcript::SegmentJoin::Tab => "\t",
                });
            }
            copied.push_str(&piece.text[from..to]);
        }
    }
    copied
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::VecModel;

    const TEXT: &str = "prefix [image 1] suffix";
    const MARKER: &str = "[image 1]";

    fn item(markers: &[&str]) -> ChatItem {
        ChatItem {
            id: "message-1".into(),
            kind: ItemKind::User,
            text: TEXT.into(),
            markers: ModelRc::new(VecModel::from(
                markers
                    .iter()
                    .map(|marker| SharedString::from(*marker))
                    .collect::<Vec<_>>(),
            )),
            ..Default::default()
        }
    }

    fn endpoint(offset: i32) -> Endpoint {
        Endpoint {
            row: 0,
            id: "message-1".into(),
            segment: 0,
            offset,
        }
    }

    fn copy(anchor: i32, focus: i32, markers: &[&str]) -> String {
        let model = VecModel::from(vec![item(markers)]);
        copy_selection(
            &model,
            &endpoint(anchor),
            &endpoint(focus),
            &SegmentOptions::default(),
        )
    }

    fn span(anchor: i32, focus: i32, markers: &[&str]) -> SelectionSpan {
        let item = item(markers);
        let segments = visible_segments(&item, &SegmentOptions::default());
        span_from_segments(
            &endpoint(anchor),
            &endpoint(focus),
            0,
            item.kind,
            0,
            &item.markers,
            &segments,
        )
        .expect("selection span")
    }

    #[test]
    fn drag_starting_inside_a_marker_selects_the_whole_marker_in_both_directions() {
        assert_eq!(copy(10, 20, &[MARKER]), "[image 1] suf");
        assert_eq!(copy(10, 2, &[MARKER]), "efix [image 1]");
    }

    #[test]
    fn drag_ending_inside_a_marker_selects_the_whole_marker_in_both_directions() {
        assert_eq!(copy(2, 10, &[MARKER]), "efix [image 1]");
        assert_eq!(copy(20, 10, &[MARKER]), "[image 1] suf");
    }

    #[test]
    fn a_selection_with_both_ends_inside_a_marker_selects_the_whole_marker() {
        assert_eq!(copy(8, 14, &[MARKER]), "[image 1]");
        assert_eq!(span(8, 14, &[MARKER]), SelectionSpan { from: 7, to: 16 });
    }

    #[test]
    fn selection_spans_expand_strictly_inside_markers() {
        assert_eq!(span(10, 20, &[MARKER]), SelectionSpan { from: 7, to: 20 });
        assert_eq!(span(2, 10, &[MARKER]), SelectionSpan { from: 2, to: 16 });
        assert_eq!(span(10, 2, &[MARKER]), SelectionSpan { from: 2, to: 16 });
        assert_eq!(span(20, 10, &[MARKER]), SelectionSpan { from: 7, to: 20 });
        assert_eq!(span(7, 16, &[MARKER]), SelectionSpan { from: 7, to: 16 });
    }

    #[test]
    fn rows_without_markers_keep_partial_offsets() {
        assert_eq!(copy(10, 20, &[]), "age 1] suf");
        assert_eq!(span(10, 20, &[]), SelectionSpan { from: 10, to: 20 });
        assert_eq!(span(10, 2, &[]), SelectionSpan { from: 2, to: 10 });
    }
}

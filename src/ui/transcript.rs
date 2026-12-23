use super::{ChatItem, ItemKind, MarkdownBlock, MarkdownCell, MarkdownRow, Shared, screenshots};
use crate::app::Controller;
use crate::domain::{
    Message, MessageId, MessageKind, MessageOrigin, ThreadId, ToolStatus, host_notice_text,
};
use i_slint_core::styled_text::get_raw_text;
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    rc::{Rc, Weak},
};

fn tool_details(message: &Message) -> (String, String) {
    let mut command = String::new();
    let mut sections = Vec::new();
    if let Some(tool) = &message.tool {
        if let Some(input) = tool.raw_input.as_ref().filter(|input| !input.is_empty()) {
            if let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(input)
                && let Some(key) = ["command", "cmd"].into_iter().find(|key| {
                    fields
                        .get(*key)
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|text| !text.is_empty())
                })
                && let Some(serde_json::Value::String(value)) = fields.remove(key)
            {
                command = value;
                if !fields.is_empty() {
                    let params = serde_json::Value::Object(fields);
                    let params = serde_json::to_string_pretty(&params)
                        .unwrap_or_else(|_| params.to_string());
                    sections.push(format!("Input\n{params}"));
                }
            } else if input == &tool.title {
                command.clone_from(input);
            } else {
                sections.push(format!("Input\n{input}"));
            }
        }
        if let Some(output) = tool.raw_output.as_ref().filter(|output| !output.is_empty()) {
            sections.push(format!("Raw output\n{output}"));
        }
    }
    if !message.text.is_empty() {
        sections.push(if sections.is_empty() {
            message.text.clone()
        } else {
            format!("Content\n{}", message.text)
        });
    }
    (command, sections.join("\n\n"))
}

/// A distinct peer role label, or empty when it duplicates the snapped title.
pub(super) fn sender_role(title: &str, role: Option<&str>) -> String {
    let title = title.trim();
    let Some(role) = role.map(str::trim).filter(|role| !role.is_empty()) else {
        return String::new();
    };
    if role == title {
        String::new()
    } else {
        role.to_owned()
    }
}

/// Connector display name used by the shared AgentColors mapping.
pub(super) fn sender_agent(agent: &str) -> String {
    crate::agents::AgentId::parse(agent)
        .map_or_else(|| agent.to_owned(), |id| id.display_name().to_owned())
}

pub(super) fn chat_item(message: &Message) -> ChatItem {
    let agent_origin = match &message.origin {
        Some(MessageOrigin::Agent {
            thread,
            title,
            role,
            agent,
        }) => Some((
            title.clone(),
            format!("#{}", thread.get()),
            sender_role(title, role.as_deref()),
            sender_agent(agent),
        )),
        _ => None,
    };
    let (kind, title, status) = match message.kind {
        MessageKind::User if message.host => (ItemKind::Notice, "", ""),
        MessageKind::User if agent_origin.is_some() => (
            ItemKind::Peer,
            if message.peer.is_some() {
                "Peer message"
            } else {
                "Agent message"
            },
            "",
        ),
        MessageKind::User => (ItemKind::User, "", ""),
        MessageKind::Agent => (ItemKind::Agent, "", ""),
        MessageKind::Thinking => (ItemKind::Thinking, "Thinking", ""),
        MessageKind::Plan => (ItemKind::Plan, "Plan", ""),
        MessageKind::Tool => {
            let (title, status) = message.tool.as_ref().map_or(("Tool call", ""), |tool| {
                (
                    tool.title.as_str(),
                    match tool.status {
                        ToolStatus::Running => "running",
                        ToolStatus::Completed => "ok",
                        ToolStatus::Failed => "failed",
                    },
                )
            });
            (ItemKind::Tool, title, status)
        }
        MessageKind::Compacted => (ItemKind::Compacted, "", ""),
        MessageKind::Error => (ItemKind::Error, "Error", ""),
        MessageKind::Notice => (ItemKind::Notice, "", ""),
    };
    let (tool_command, tool_details) = if message.kind == MessageKind::Tool {
        tool_details(message)
    } else {
        (String::new(), String::new())
    };
    let markers = message
        .attachments
        .iter()
        .filter(|item| !item.marker.is_empty())
        .map(|item| item.marker.clone())
        .collect::<Vec<_>>();
    let (peer_title, peer_thread, peer_role, peer_agent) = if kind == ItemKind::Peer {
        agent_origin.unwrap_or_default()
    } else {
        (String::new(), String::new(), String::new(), String::new())
    };
    ChatItem {
        id: message.id.to_string().into(),
        kind,
        text: if message.host && message.peer.is_none() {
            host_notice_text(&message.text).into()
        } else {
            message.text.clone().into()
        },
        user_text: if kind == ItemKind::User {
            user_styled_text(&message.text, &markers)
        } else {
            slint::StyledText::default()
        },
        blocks: if message.kind == MessageKind::Agent {
            markdown_blocks(&message.text)
        } else {
            ModelRc::new(VecModel::default())
        },
        screenshots: ModelRc::new(VecModel::from(
            message
                .images()
                .filter_map(screenshots::preview)
                .collect::<Vec<_>>(),
        )),
        markers: ModelRc::new(VecModel::from(
            markers
                .into_iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        )),
        tool_command: tool_command.into(),
        tool_details: tool_details.into(),
        title: title.into(),
        status: status.into(),
        meta: "".into(),
        peer_title: peer_title.into(),
        peer_thread: peer_thread.into(),
        peer_role: peer_role.into(),
        peer_agent: peer_agent.into(),
        thinking_expanded: false,
        thinking_overridden: false,
        tool_expanded: false,
        tool_overridden: false,
    }
}

pub(super) const TRANSCRIPT_CACHE_LIMIT: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SegmentJoin {
    Newline,
    Tab,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VisibleSegment {
    pub text: String,
    pub join: SegmentJoin,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct SegmentOptions {
    pub thinking_expanded: bool,
    pub tool_expanded: bool,
}

pub(super) fn first_line(text: &str) -> String {
    let mut lines = text.lines().skip_while(|line| line.trim().is_empty());
    let mut line = lines.next().unwrap_or_default().trim_end().to_owned();
    if lines.any(|line| !line.trim().is_empty()) {
        line.push_str(" …");
    }
    line
}

pub(super) fn tool_display_details(item: &ChatItem) -> String {
    let command = if !item.tool_command.is_empty() {
        item.tool_command.to_string()
    } else if item.title.lines().count() > 1 {
        item.title.to_string()
    } else {
        String::new()
    };
    if command.is_empty() {
        item.tool_details.to_string()
    } else if item.tool_details.is_empty() {
        command
    } else {
        format!("{command}\n\n{}", item.tool_details)
    }
}

/// The plain text segments a row shows, in reading order. Used by transcript-wide
/// selection so rows outside the viewport copy the same text as instantiated ones.
pub(super) fn visible_segments(item: &ChatItem, options: &SegmentOptions) -> Vec<VisibleSegment> {
    let segment = |text: String| VisibleSegment {
        text,
        join: SegmentJoin::Newline,
    };
    let segments = match item.kind {
        ItemKind::Agent => {
            let mut segments = Vec::new();
            for block in item.blocks.iter() {
                match block.kind.as_str() {
                    "paragraph" | "list-item" | "heading" | "quote" | "code" => {
                        segments.push(segment(get_raw_text(&block.rich_text).into_owned()));
                    }
                    "table" => {
                        for row in block.rows.iter() {
                            for (index, cell) in row.cells.iter().enumerate() {
                                segments.push(VisibleSegment {
                                    text: get_raw_text(&cell.rich_text).into_owned(),
                                    join: if index == 0 {
                                        SegmentJoin::Newline
                                    } else {
                                        SegmentJoin::Tab
                                    },
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            segments
        }
        ItemKind::Thinking => {
            let expanded = if item.thinking_overridden {
                item.thinking_expanded
            } else {
                options.thinking_expanded
            };
            let text = if expanded {
                item.text.to_string()
            } else {
                first_line(&item.text)
            };
            vec![segment(text)]
        }
        ItemKind::Tool => {
            let mut segments = vec![segment(first_line(&item.title))];
            let details = tool_display_details(item);
            if !details.is_empty() {
                let expanded = if item.tool_overridden {
                    item.tool_expanded
                } else {
                    options.tool_expanded
                };
                if expanded {
                    segments.push(segment(details));
                }
            }
            segments
        }
        ItemKind::Peer => vec![segment(item.text.to_string())],
        _ => vec![segment(item.text.to_string())],
    };
    segments
}

/// Lightweight row identity and UI-only revision. Message bodies stay in the
/// controller and are materialized only for rows Slint asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TranscriptRow {
    id: MessageId,
    revision: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TranscriptExpansion {
    thinking: Option<bool>,
    tool: Option<bool>,
}

#[derive(Default)]
struct TranscriptCache {
    entries: HashMap<(ThreadId, MessageId), (u64, ChatItem)>,
    segments: HashMap<((ThreadId, MessageId), SegmentOptions), (u64, Rc<Vec<VisibleSegment>>)>,
    order: VecDeque<(ThreadId, MessageId)>,
}

impl TranscriptCache {
    fn get(&mut self, id: (ThreadId, MessageId)) -> Option<(u64, ChatItem)> {
        let item = self.entries.get(&id)?.clone();
        self.touch(id);
        Some(item)
    }

    fn insert(&mut self, thread: ThreadId, row: TranscriptRow, item: ChatItem) {
        let id = (thread, row.id);
        if self.entries.insert(id, (row.revision, item)).is_none() {
            self.order.push_back(id);
        } else {
            self.touch(id);
        }
        while self.entries.len() > TRANSCRIPT_CACHE_LIMIT {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
            self.segments.retain(|(cached, _), _| *cached != oldest);
        }
    }

    fn remove(&mut self, id: (ThreadId, MessageId)) {
        if self.entries.remove(&id).is_some() {
            self.order.retain(|candidate| *candidate != id);
            self.segments.retain(|(cached, _), _| *cached != id);
        }
    }

    fn touch(&mut self, id: (ThreadId, MessageId)) {
        if let Some(index) = self.order.iter().position(|candidate| *candidate == id) {
            self.order.remove(index);
        }
        self.order.push_back(id);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.segments.clear();
        self.order.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Lazy Slint model over the selected thread's transcript. Only row identity
/// and revisions are indexed eagerly; each visible row is materialized on the
/// first `row_data` call and kept in a bounded LRU.
pub struct TranscriptModel {
    notify: ModelNotify,
    controller: Weak<RefCell<Controller>>,
    thread: RefCell<Option<ThreadId>>,
    rows: RefCell<Vec<TranscriptRow>>,
    cache: RefCell<TranscriptCache>,
    expansions: RefCell<HashMap<(ThreadId, MessageId), TranscriptExpansion>>,
    /// Last measured row heights, kept after a row leaves the screen.
    heights: RefCell<HashMap<(ThreadId, MessageId), f32>>,
    #[cfg(test)]
    materializations: std::cell::Cell<u64>,
}

impl TranscriptModel {
    pub(super) fn new(controller: &Shared<Controller>) -> Self {
        Self {
            notify: ModelNotify::default(),
            controller: Rc::downgrade(controller),
            thread: RefCell::new(None),
            rows: RefCell::new(Vec::new()),
            cache: RefCell::new(TranscriptCache::default()),
            expansions: RefCell::new(HashMap::new()),
            heights: RefCell::new(HashMap::new()),
            #[cfg(test)]
            materializations: std::cell::Cell::new(0),
        }
    }

    fn indexed_rows(controller: &Controller, thread: ThreadId) -> Vec<TranscriptRow> {
        controller.thread(thread).map_or_else(Vec::new, |thread| {
            thread
                .messages
                .iter()
                .map(|message| TranscriptRow {
                    id: message.id,
                    revision: controller.transcript_revision(thread.id, message.id),
                })
                .collect()
        })
    }

    /// Whether the messages at the end of the chat, where it opens, hold enough
    /// text or image data to block the window while they are laid out.
    pub(super) fn opens_slowly(
        &self,
        thread: &crate::domain::Thread,
        options: SegmentOptions,
    ) -> bool {
        // Text that fills any window; earlier messages are not laid out.
        const VISIBLE: usize = 16 * 1024;
        const ROW: usize = 512;
        const SLOW: usize = 64 * 1024;
        let expansions = self.expansions.borrow();
        let mut size = 0;
        for message in thread.messages.iter().rev() {
            let expansion = expansions.get(&(thread.id, message.id)).copied().unwrap_or_default();
            size += ROW + match message.kind {
                MessageKind::Thinking if !expansion.thinking.unwrap_or(options.thinking_expanded) => 0,
                MessageKind::Tool if !expansion.tool.unwrap_or(options.tool_expanded) => 0,
                _ => message.text.len() + message.tool.as_ref().map_or(0, |tool| {
                    tool.raw_input.as_ref().map_or(0, String::len)
                        + tool.raw_output.as_ref().map_or(0, String::len)
                }),
            };
            // Decoding an image takes about as long as text of a twentieth of its size.
            size += message.images().map(|image| image.base64().len() / 20).sum::<usize>();
            if size >= SLOW {
                return true;
            }
            if size >= VISIBLE {
                return false;
            }
        }
        false
    }

    /// Reconciles the lightweight index with the selected thread. A thread
    /// switch resets the model once; same-thread updates emit exact row
    /// notifications without rebuilding offscreen content.
    pub(super) fn reconcile(&self, controller: &Controller, thread: Option<ThreadId>) {
        if *self.thread.borrow() != thread {
            *self.thread.borrow_mut() = thread;
            let rows = thread.map_or_else(Vec::new, |id| Self::indexed_rows(controller, id));
            *self.rows.borrow_mut() = rows;
            self.notify.reset();
            return;
        }
        let Some(thread) = thread else {
            return;
        };
        let next = Self::indexed_rows(controller, thread);
        self.reconcile_rows(thread, next);
    }

    fn reconcile_rows(&self, thread: ThreadId, next: Vec<TranscriptRow>) {
        let current = {
            let mut rows = self.rows.borrow_mut();
            if *rows == next {
                return;
            }
            if rows.len() == next.len()
                && rows
                    .iter()
                    .zip(&next)
                    .all(|(left, right)| left.id == right.id)
            {
                let mut changed = Vec::new();
                for (index, (current, next)) in rows.iter_mut().zip(next).enumerate() {
                    if current.revision != next.revision {
                        *current = next;
                        changed.push(index);
                    }
                }
                drop(rows);
                for index in changed {
                    self.notify.row_changed(index);
                }
                return;
            }
            rows.clone()
        };
        let mut next_index = HashMap::with_capacity(next.len());
        for (index, row) in next.iter().enumerate() {
            next_index.insert(row.id, index);
        }
        let ordered = current
            .iter()
            .filter_map(|row| next_index.get(&row.id))
            .try_fold(None, |last, position| match last {
                Some(last) if last >= *position => None,
                _ => Some(Some(*position)),
            });
        if ordered.is_none() {
            self.cache.borrow_mut().clear();
            *self.rows.borrow_mut() = next;
            self.notify.reset();
            return;
        }
        let mut end = current.len();
        while end > 0 {
            if next_index.contains_key(&current[end - 1].id) {
                end -= 1;
                continue;
            }
            let mut start = end - 1;
            while start > 0 && !next_index.contains_key(&current[start - 1].id) {
                start -= 1;
            }
            for row in &current[start..end] {
                self.cache.borrow_mut().remove((thread, row.id));
            }
            self.rows.borrow_mut().drain(start..end);
            self.notify.row_removed(start, end - start);
            end = start;
        }

        let existing = current
            .iter()
            .map(|row| row.id)
            .filter(|id| next_index.contains_key(id))
            .collect::<HashSet<_>>();
        let mut cursor = 0;
        while cursor < next.len() {
            if existing.contains(&next[cursor].id) {
                let changed = {
                    let mut rows = self.rows.borrow_mut();
                    if rows[cursor].revision == next[cursor].revision {
                        false
                    } else {
                        rows[cursor].revision = next[cursor].revision;
                        true
                    }
                };
                if changed {
                    self.notify.row_changed(cursor);
                }
                cursor += 1;
                continue;
            }
            let start = cursor;
            while cursor < next.len() && !existing.contains(&next[cursor].id) {
                cursor += 1;
            }
            self.rows
                .borrow_mut()
                .splice(start..start, next[start..cursor].iter().copied());
            self.notify.row_added(start, cursor - start);
        }
    }

    /// Returns the row's selectable segments for the current options. The
    /// result is cached with the row revision so repeated selection spans and
    /// pointer hit-testing do not re-parse Markdown or allocate every time.
    pub(super) fn cached_visible_segments(
        &self,
        row: usize,
        options: SegmentOptions,
    ) -> Option<Rc<Vec<VisibleSegment>>> {
        let entry = *self.rows.borrow().get(row)?;
        let key = (((*self.thread.borrow())?, entry.id), options);
        if let Some((revision, segments)) = self.cache.borrow().segments.get(&key)
            && *revision == entry.revision
        {
            return Some(Rc::clone(segments));
        }
        let item = self.row_data(row)?;
        let segments = Rc::new(visible_segments(&item, &options));
        self.cache
            .borrow_mut()
            .segments
            .insert(key, (entry.revision, Rc::clone(&segments)));
        Some(segments)
    }

    /// Records a per-message expansion choice and refreshes that row. Without
    /// an override the delegate keeps following the global setting.
    pub(super) fn toggle_expansion(&self, row: usize, kind: &str, expanded: bool) -> bool {
        let Some(id) = self.rows.borrow().get(row).map(|row| row.id) else {
            return false;
        };
        let Some(thread) = *self.thread.borrow() else { return false };
        let id = (thread, id);
        let mut expansions = self.expansions.borrow_mut();
        let expansion = expansions.entry(id).or_default();
        match kind {
            "thinking" => expansion.thinking = Some(!expanded),
            "tool" => expansion.tool = Some(!expanded),
            _ => return false,
        }
        drop(expansions);
        {
            let mut cache = self.cache.borrow_mut();
            cache.segments.retain(|(cached, _), _| *cached != id);
        }
        self.cache.borrow_mut().remove(id);
        self.notify.row_changed(row);
        true
    }

    pub(super) fn set_row_height(&self, row: usize, height: f32) {
        let thread = *self.thread.borrow();
        let id = self.rows.borrow().get(row).map(|row| row.id);
        if let (Some(thread), Some(id)) = (thread, id)
            && height > 0.0
        {
            self.heights.borrow_mut().insert((thread, id), height);
        }
    }

    /// The height of every row of the shown chat, measured or estimated.
    pub(super) fn row_heights(&self) -> Vec<f32> {
        let Some(thread) = *self.thread.borrow() else {
            return Vec::new();
        };
        let heights = self.heights.borrow();
        super::transcript_scroll::filled(
            self.rows
                .borrow()
                .iter()
                .map(|row| heights.get(&(thread, row.id)).copied()),
        )
    }

    #[cfg(test)]
    pub(super) fn cached_len(&self) -> usize {
        self.cache.borrow().len()
    }

    #[cfg(test)]
    pub(super) fn materializations(&self) -> u64 {
        self.materializations.get()
    }
}

impl Model for TranscriptModel {
    type Data = ChatItem;

    fn row_count(&self) -> usize {
        self.rows.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let entry = *self.rows.borrow().get(row)?;
        let thread = (*self.thread.borrow())?;
        let cached = self.cache.borrow_mut().get((thread, entry.id));
        if let Some((revision, item)) = &cached
            && *revision == entry.revision
        {
            return Some(item.clone());
        }
        let controller = self.controller.upgrade()?;
        let controller = controller.try_borrow().ok()?;
        let messages = &controller.thread(thread)?.messages;
        // A notification can read rows while an insertion or removal is being
        // reconciled. The UI index and the domain indices may briefly differ.
        let message = messages
            .get(row)
            .filter(|message| message.id == entry.id)
            .or_else(|| messages.iter().find(|message| message.id == entry.id))?;
        let mut item = chat_item(message);
        if let Some((_, previous)) = cached
            && previous.kind == ItemKind::Agent
            && item.kind == ItemKind::Agent
            && item.text.starts_with(previous.text.as_str())
        {
            reuse_markdown_blocks(&mut item, previous);
        }
        #[cfg(test)]
        self.materializations.set(self.materializations.get() + 1);
        if let Some(expansion) = self.expansions.borrow().get(&(thread, entry.id)).copied() {
            if let Some(value) = expansion.thinking {
                item.thinking_expanded = value;
                item.thinking_overridden = true;
            }
            if let Some(value) = expansion.tool {
                item.tool_expanded = value;
                item.tool_overridden = true;
            }
        }
        self.cache.borrow_mut().insert(thread, entry, item.clone());
        Some(item)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub(super) fn styled_text(markdown: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(markdown)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(markdown))
}

/// Escapes literal text as numeric character references, so the Markdown parser
/// reproduces it byte for byte instead of interpreting user text as syntax.
fn encode_literal(text: &str, source: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for character in text.chars() {
        source.push_str("&#x");
        let mut value = character as u32;
        let mut digits = [0u8; 8];
        let mut count = 0;
        loop {
            digits[count] = HEX[(value & 0xf) as usize];
            count += 1;
            value >>= 4;
            if value == 0 {
                break;
            }
        }
        for digit in digits[..count].iter().rev() {
            source.push(char::from(*digit));
        }
        source.push(';');
    }
}

/// User text shown literally with attachment markers styled as links.
pub(super) fn user_styled_text(text: &str, markers: &[String]) -> slint::StyledText {
    if markers.is_empty() {
        return slint::StyledText::from_plain_text(text);
    }
    let mut spans = Vec::new();
    for marker in markers.iter().filter(|marker| !marker.is_empty()) {
        spans.extend(
            text.match_indices(marker.as_str())
                .map(|(start, matched)| (start, start + matched.len())),
        );
    }
    spans.sort_unstable();
    if spans.is_empty() {
        return slint::StyledText::from_plain_text(text);
    }
    let mut source = String::new();
    let mut cursor = 0;
    for (start, end) in spans {
        if start < cursor {
            continue;
        }
        encode_literal(&text[cursor..start], &mut source);
        source.push('[');
        encode_literal(&text[start..end], &mut source);
        // An empty destination keeps the marker click handled by the preview
        // callback instead of opening a URL.
        source.push_str("]()");
        cursor = end;
    }
    encode_literal(&text[cursor..], &mut source);
    slint::StyledText::from_markdown(&source)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(text))
}

fn bold_styled_text(markdown: &str) -> slint::StyledText {
    if markdown.is_empty() {
        return slint::StyledText::default();
    }
    styled_text(&format!("**{markdown}**"))
}

const TABLE_REFERENCE_FONT: f32 = 13.0;
const TABLE_CELL_PADDING: f32 = 16.0;
const TABLE_MIN_WIDTH_FLOOR: f32 = 48.0;
const TABLE_MIN_WIDTH_CAP: f32 = 220.0;
const TABLE_STRETCH_CAP: f32 = 48.0;

#[derive(Debug, Default, PartialEq)]
pub(super) struct TableColumns {
    pub min_widths: Vec<f32>,
    pub min_width_shares: Vec<f32>,
    pub stretches: Vec<f32>,
}

// Approximate glyph advances in em units; CJK and full-width forms take a
// full em, Latin/Cyrillic use conservative averages. Exact measuring would
// need a live renderer and font, while these bounds only seed the layout
// minimum and keep a little slack before a word can break.
fn character_em(character: char) -> f32 {
    match character {
        '\u{1100}'..='\u{115f}'
        | '\u{2e80}'..='\u{a4cf}'
        | '\u{ac00}'..='\u{d7a3}'
        | '\u{f900}'..='\u{faff}'
        | '\u{fe30}'..='\u{fe4f}'
        | '\u{ff00}'..='\u{ff60}'
        | '\u{ffe0}'..='\u{ffe6}'
        | '\u{1f300}'..='\u{1faff}' => 1.0,
        'm' | 'w' | 'M' | 'W' => 0.88,
        'A'..='Z' => 0.70,
        '\u{0400}'..='\u{04ff}' => 0.67,
        '0'..='9' => 0.62,
        _ => 0.60,
    }
}

fn text_em(text: &str) -> f32 {
    text.chars().map(character_em).sum()
}

fn longest_word_em(text: &str) -> f32 {
    text.split_whitespace().map(text_em).fold(0.0, f32::max)
}

/// Per-column minimum widths and stretch weights, computed once per table
/// block. Minimums keep the longest word intact; weights are capped text
/// measures so a huge column cannot consume the whole width.
pub(super) fn table_columns(rows: &[crate::markdown::TableRow]) -> TableColumns {
    let columns = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    let mut longest = vec![0.0f32; columns];
    let mut text = vec![0.0f32; columns];
    for row in rows {
        let bold = if row.header { 1.05 } else { 1.0 };
        for (index, cell) in row.cells.iter().enumerate() {
            longest[index] = longest[index].max(longest_word_em(cell) * bold);
            text[index] += text_em(cell) * bold;
        }
    }
    let min_widths = longest
        .iter()
        .map(|em| {
            (em * TABLE_REFERENCE_FONT + TABLE_CELL_PADDING)
                .clamp(TABLE_MIN_WIDTH_FLOOR, TABLE_MIN_WIDTH_CAP)
        })
        .collect::<Vec<_>>();
    let total: f32 = min_widths.iter().sum();
    let min_width_shares = min_widths
        .iter()
        .map(|width| if total > 0.0 { width / total } else { 0.0 })
        .collect();
    let stretches = text
        .iter()
        .map(|em| em.clamp(1.0, TABLE_STRETCH_CAP))
        .collect();
    TableColumns {
        min_widths,
        min_width_shares,
        stretches,
    }
}

fn markdown_block(block: crate::markdown::Block, segment: &mut i32) -> MarkdownBlock {
    match block {
        crate::markdown::Block::Text(text) => {
            let index = *segment;
            *segment += 1;
            MarkdownBlock {
                kind: "paragraph".into(),
                rich_text: styled_text(&text),
                segment: index,
                ..Default::default()
            }
        }
        crate::markdown::Block::ListItem(text) => {
            let index = *segment;
            *segment += 1;
            MarkdownBlock {
                kind: "list-item".into(),
                rich_text: styled_text(&text),
                segment: index,
                ..Default::default()
            }
        }
        crate::markdown::Block::Heading { level, text } => {
            let index = *segment;
            *segment += 1;
            MarkdownBlock {
                kind: "heading".into(),
                rich_text: bold_styled_text(&text),
                level: i32::from(level),
                segment: index,
                ..Default::default()
            }
        }
        crate::markdown::Block::Quote(text) => {
            let index = *segment;
            *segment += 1;
            MarkdownBlock {
                kind: "quote".into(),
                rich_text: styled_text(&text),
                segment: index,
                ..Default::default()
            }
        }
        crate::markdown::Block::Code { language, text } => {
            let index = *segment;
            *segment += 1;
            MarkdownBlock {
                kind: "code".into(),
                rich_text: slint::StyledText::from_plain_text(&text),
                text: text.into(),
                language: language.into(),
                segment: index,
                ..Default::default()
            }
        }
        crate::markdown::Block::Table { alignments, rows } => {
            let metrics = table_columns(&rows);
            let rows = rows
                .into_iter()
                .map(|row| {
                    let cells = row
                        .cells
                        .into_iter()
                        .enumerate()
                        .map(|(index, cell)| {
                            let segment_index = *segment;
                            *segment += 1;
                            MarkdownCell {
                                rich_text: if row.header {
                                    bold_styled_text(&cell)
                                } else {
                                    styled_text(&cell)
                                },
                                segment: segment_index,
                                alignment: match alignments.get(index) {
                                    Some(crate::markdown::Alignment::Left) => "left",
                                    Some(crate::markdown::Alignment::Center) => "center",
                                    Some(crate::markdown::Alignment::Right) => "right",
                                    _ => "left",
                                }
                                .into(),
                                min_width: metrics
                                    .min_widths
                                    .get(index)
                                    .copied()
                                    .unwrap_or(TABLE_MIN_WIDTH_FLOOR),
                                min_width_share: metrics
                                    .min_width_shares
                                    .get(index)
                                    .copied()
                                    .unwrap_or(0.0),
                                stretch: metrics.stretches.get(index).copied().unwrap_or(1.0),
                            }
                        })
                        .collect::<Vec<_>>();
                    MarkdownRow {
                        cells: ModelRc::new(VecModel::from(cells)),
                        header: row.header,
                    }
                })
                .collect::<Vec<_>>();
            MarkdownBlock {
                kind: "table".into(),
                rows: ModelRc::new(VecModel::from(rows)),
                columns: metrics.min_widths.len() as i32,
                segment: *segment,
                ..Default::default()
            }
        }
        crate::markdown::Block::Rule => MarkdownBlock {
            kind: "rule".into(),
            segment: *segment,
            ..Default::default()
        },
    }
}

pub(super) fn markdown_blocks(markdown: &str) -> ModelRc<MarkdownBlock> {
    let mut segment = 0;
    ModelRc::new(VecModel::from(
        crate::markdown::parse(markdown)
            .into_iter()
            .map(|block| markdown_block(block, &mut segment))
            .collect::<Vec<_>>(),
    ))
}

fn reuse_markdown_blocks(item: &mut ChatItem, previous: ChatItem) {
    let Some(blocks) = previous
        .blocks
        .as_any()
        .downcast_ref::<VecModel<MarkdownBlock>>()
    else {
        return;
    };
    // Keep existing delegates alive as a streamed reply adds or extends blocks.
    while blocks.row_count() > item.blocks.row_count() {
        blocks.remove(blocks.row_count() - 1);
    }
    for (index, row) in item.blocks.iter().enumerate() {
        match blocks.row_data(index) {
            None => blocks.push(row),
            Some(old) if old != row => blocks.set_row_data(index, row),
            _ => {}
        }
    }
    item.blocks = previous.blocks;
}

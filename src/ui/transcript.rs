use super::{ChatItem, ItemKind, MarkdownBlock, MarkdownCell, MarkdownRow, Shared, screenshots};
use crate::app::Controller;
use crate::domain::{Message, MessageId, MessageKind, ThreadId, ToolStatus};
use slint::{Model, ModelNotify, ModelRc, ModelTracker, VecModel};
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

pub(super) fn chat_item(message: &Message) -> ChatItem {
    let (kind, title, status) = match message.kind {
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
    ChatItem {
        id: message.id.to_string().into(),
        kind,
        text: message.text.clone().into(),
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
        tool_command: tool_command.into(),
        tool_details: tool_details.into(),
        title: title.into(),
        status: status.into(),
        meta: "".into(),
        thinking_expanded: false,
        thinking_overridden: false,
        tool_expanded: false,
        tool_overridden: false,
    }
}

pub(super) const TRANSCRIPT_CACHE_LIMIT: usize = 256;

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
    entries: HashMap<MessageId, (u64, ChatItem)>,
    order: VecDeque<MessageId>,
}

impl TranscriptCache {
    fn get(&mut self, id: MessageId) -> Option<(u64, ChatItem)> {
        let item = self.entries.get(&id)?.clone();
        self.touch(id);
        Some(item)
    }

    fn insert(&mut self, row: TranscriptRow, item: ChatItem) {
        let id = row.id;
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
        }
    }

    fn remove(&mut self, id: MessageId) {
        if self.entries.remove(&id).is_some() {
            self.order.retain(|candidate| *candidate != id);
        }
    }

    fn touch(&mut self, id: MessageId) {
        if let Some(index) = self.order.iter().position(|candidate| *candidate == id) {
            self.order.remove(index);
        }
        self.order.push_back(id);
    }

    fn clear(&mut self) {
        self.entries.clear();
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
    expansions: RefCell<HashMap<MessageId, TranscriptExpansion>>,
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

    /// Reconciles the lightweight index with the selected thread. A thread
    /// switch resets the model once; same-thread updates emit exact row
    /// notifications without rebuilding offscreen content.
    pub(super) fn reconcile(&self, controller: &Controller, thread: Option<ThreadId>) {
        if *self.thread.borrow() != thread {
            *self.thread.borrow_mut() = thread;
            self.cache.borrow_mut().clear();
            let rows = thread.map_or_else(Vec::new, |id| Self::indexed_rows(controller, id));
            *self.rows.borrow_mut() = rows;
            self.notify.reset();
            return;
        }
        let Some(thread) = thread else {
            return;
        };
        let next = Self::indexed_rows(controller, thread);
        self.reconcile_rows(next);
    }

    fn reconcile_rows(&self, next: Vec<TranscriptRow>) {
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
                self.cache.borrow_mut().remove(row.id);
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

    /// Records a per-message expansion choice and refreshes that row. Without
    /// an override the delegate keeps following the global setting.
    pub(super) fn toggle_expansion(&self, row: usize, kind: &str, expanded: bool) -> bool {
        let Some(id) = self.rows.borrow().get(row).map(|row| row.id) else {
            return false;
        };
        let mut expansions = self.expansions.borrow_mut();
        let expansion = expansions.entry(id).or_default();
        match kind {
            "thinking" => expansion.thinking = Some(!expanded),
            "tool" => expansion.tool = Some(!expanded),
            _ => return false,
        }
        drop(expansions);
        self.cache.borrow_mut().remove(id);
        self.notify.row_changed(row);
        true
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
        let cached = self.cache.borrow_mut().get(entry.id);
        if let Some((revision, item)) = &cached
            && *revision == entry.revision
        {
            return Some(item.clone());
        }
        let controller = self.controller.upgrade()?;
        let controller = controller.try_borrow().ok()?;
        let thread = (*self.thread.borrow())?;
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
        if let Some(expansion) = self.expansions.borrow().get(&entry.id).copied() {
            if let Some(value) = expansion.thinking {
                item.thinking_expanded = value;
                item.thinking_overridden = true;
            }
            if let Some(value) = expansion.tool {
                item.tool_expanded = value;
                item.tool_overridden = true;
            }
        }
        self.cache.borrow_mut().insert(entry, item.clone());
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

fn bold_styled_text(markdown: &str) -> slint::StyledText {
    if markdown.is_empty() {
        return slint::StyledText::default();
    }
    styled_text(&format!("**{markdown}**"))
}

fn markdown_block(block: crate::markdown::Block) -> MarkdownBlock {
    match block {
        crate::markdown::Block::Text(text) => MarkdownBlock {
            kind: "paragraph".into(),
            rich_text: styled_text(&text),
            ..Default::default()
        },
        crate::markdown::Block::ListItem(text) => MarkdownBlock {
            kind: "list-item".into(),
            rich_text: styled_text(&text),
            ..Default::default()
        },
        crate::markdown::Block::Heading { level, text } => MarkdownBlock {
            kind: "heading".into(),
            rich_text: bold_styled_text(&text),
            level: i32::from(level),
            ..Default::default()
        },
        crate::markdown::Block::Quote(text) => MarkdownBlock {
            kind: "quote".into(),
            rich_text: styled_text(&text),
            ..Default::default()
        },
        crate::markdown::Block::Code { language, text } => MarkdownBlock {
            kind: "code".into(),
            rich_text: slint::StyledText::from_plain_text(&text),
            text: text.into(),
            language: language.into(),
            ..Default::default()
        },
        crate::markdown::Block::Table { alignments, rows } => {
            let rows = rows
                .into_iter()
                .map(|row| {
                    let cells = row
                        .cells
                        .into_iter()
                        .enumerate()
                        .map(|(index, cell)| MarkdownCell {
                            rich_text: if row.header {
                                bold_styled_text(&cell)
                            } else {
                                styled_text(&cell)
                            },
                            alignment: match alignments.get(index) {
                                Some(crate::markdown::Alignment::Left) => "left",
                                Some(crate::markdown::Alignment::Center) => "center",
                                Some(crate::markdown::Alignment::Right) => "right",
                                _ => "left",
                            }
                            .into(),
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
                ..Default::default()
            }
        }
        crate::markdown::Block::Rule => MarkdownBlock {
            kind: "rule".into(),
            ..Default::default()
        },
    }
}

pub(super) fn markdown_blocks(markdown: &str) -> ModelRc<MarkdownBlock> {
    ModelRc::new(VecModel::from(
        crate::markdown::parse(markdown)
            .into_iter()
            .map(markdown_block)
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

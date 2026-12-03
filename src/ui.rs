use crate::agents::{self, AgentId};
#[cfg(unix)]
use crate::api::HostStartError;
use crate::api::{ApiServer, Profile};
use crate::app::{
    ConfigControl, ConfigSelection, Controller, DiffSnapshot, PermissionId, SessionConfigState,
    login_hint,
};
use crate::domain::{Message, MessageId, MessageKind, ThreadId, ToolStatus, TurnId};
use crate::managed::{self, ManagedStatus};
use crate::store::{
    AgentSetting, Store, ThreadGroupBy, ThreadListSettings, ThreadSortBy, UiSettings,
};
use slint::{
    ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString, Timer, TimerMode,
    VecModel,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    rc::{Rc, Weak},
    sync::{Arc, Mutex},
    time::Duration,
};

slint::include_modules!();

mod git_panel;
mod markdown_selection;
pub(crate) mod shortcuts;
mod thread_list;

pub struct ViewState {
    ids: Vec<ThreadId>,
    current: Option<ThreadId>,
    permission: Option<PermissionId>,
    // Last permission model contents, so a poll that changes nothing visible
    // does not replace the option delegates under the pointer.
    shown_permission: Option<PermissionId>,
    permission_title: String,
    permission_options: Vec<String>,
    shown_thread: Option<ThreadId>,
    config_thread: Option<ThreadId>,
    config: SessionConfigState,
    workspace: Option<(ThreadId, std::path::PathBuf)>,
    import_open: bool,
    import_agent: Option<AgentId>,
    edit_target: Option<ThreadId>,
    edit_desired_agent: Option<AgentId>,
    fork_parent: Option<ThreadId>,
    fork_anchor_ids: Vec<TurnId>,
    diff_key: Option<(ThreadId, u64)>,
    diff_files: Rc<VecModel<DiffFile>>,
    git: git_panel::GitPanel,
    threads: Rc<VecModel<Thread>>,
    thread_list: thread_list::ThreadList,
    transcript: Rc<TranscriptModel>,
    queue: Rc<VecModel<Queued>>,
    import_rows: Rc<VecModel<ImportRow>>,
    plugin_rows: Rc<VecModel<PluginRow>>,
    plugin_views: Rc<VecModel<PluginViewRow>>,
    plugin_commands: Rc<VecModel<PluginCommandRow>>,
    plugin_pending: Option<PluginAction>,
    plugin_confirm: Option<PluginConfirm>,
    plugin_busy: bool,
    plugin_notice: String,
    plugin_error: String,
    plugin_view_id: Option<String>,
    plugin_view_open: bool,
    plugin_view_kind: String,
    plugin_view_url: String,
    plugin_view_title: String,
    plugin_view_content: String,
    plugin_view_schema: String,
    plugin_view_error: String,
    plugin_view_event_seq: u64,
    terminal_revision: u64,
    terminal_synced: bool,
    terminal_expanded: HashSet<String>,
    terminal_error: String,
}

enum PluginAction {
    Install(String),
    InspectSource(String),
    Configure(String, String),
    Enable(String),
    Disable(String),
    Update {
        id: String,
        source: String,
        accept: bool,
    },
    Uninstall(String),
    InvokeCommand {
        plugin: String,
        contribution: String,
    },
    OpenView(String),
    SendView {
        view: String,
        message: String,
    },
    Refresh,
}

enum PluginConfirm {
    Uninstall(String),
    Update {
        id: String,
        source: String,
        accept: bool,
    },
}

impl ViewState {
    fn new(controller: &Shared<Controller>) -> Self {
        Self {
            ids: Vec::new(),
            current: None,
            permission: None,
            shown_permission: None,
            permission_title: String::new(),
            permission_options: Vec::new(),
            shown_thread: None,
            config_thread: None,
            config: SessionConfigState::default(),
            workspace: None,
            import_open: false,
            import_agent: None,
            edit_target: None,
            edit_desired_agent: None,
            fork_parent: None,
            fork_anchor_ids: Vec::new(),
            diff_key: None,
            diff_files: Rc::new(VecModel::default()),
            git: git_panel::GitPanel::default(),
            threads: Rc::new(VecModel::default()),
            thread_list: thread_list::ThreadList::default(),
            transcript: Rc::new(TranscriptModel::new(controller)),
            queue: Rc::new(VecModel::default()),
            import_rows: Rc::new(VecModel::default()),
            plugin_rows: Rc::new(VecModel::default()),
            plugin_views: Rc::new(VecModel::default()),
            plugin_commands: Rc::new(VecModel::default()),
            plugin_pending: None,
            plugin_confirm: None,
            plugin_busy: false,
            plugin_notice: String::new(),
            plugin_error: String::new(),
            plugin_view_id: None,
            plugin_view_open: false,
            plugin_view_kind: String::new(),
            plugin_view_url: String::new(),
            plugin_view_title: String::new(),
            plugin_view_content: String::new(),
            plugin_view_schema: String::new(),
            plugin_view_error: String::new(),
            plugin_view_event_seq: 0,
            terminal_revision: 0,
            terminal_synced: false,
            terminal_expanded: HashSet::new(),
            terminal_error: String::new(),
        }
    }
}

struct AgentCheckOutcome {
    row: usize,
    revision: u64,
    result: Result<agents::AgentCheck, agents::CheckError>,
}

pub type Shared<T> = Rc<RefCell<T>>;

fn thread_row(thread: &crate::domain::Thread, state: &str) -> Thread {
    Thread {
        id: thread.id.to_string().into(),
        title: thread.title.clone().into(),
        agent: thread.agent.display_name().into(),
        time: "".into(),
        running: matches!(state, "running" | "cancelling"),
        workspace_editable: thread.active_segment.is_none(),
        state: state.into(),
    }
}

fn tool_details(message: &Message) -> String {
    let mut sections = Vec::new();
    if let Some(tool) = &message.tool {
        if let Some(input) = tool.raw_input.as_ref().filter(|input| !input.is_empty()) {
            sections.push(format!("Input\n{input}"));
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
    sections.join("\n\n")
}

fn chat_item(message: &Message) -> ChatItem {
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
    ChatItem {
        id: message.id.to_string().into(),
        kind,
        text: message.text.clone().into(),
        blocks: if message.kind == MessageKind::Agent {
            markdown_blocks(&message.text)
        } else {
            ModelRc::new(VecModel::default())
        },
        tool_details: if message.kind == MessageKind::Tool {
            tool_details(message).into()
        } else {
            "".into()
        },
        title: title.into(),
        status: status.into(),
        meta: "".into(),
        thinking_expanded: false,
        thinking_overridden: false,
        tool_expanded: false,
        tool_overridden: false,
    }
}

const TRANSCRIPT_CACHE_LIMIT: usize = 256;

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
    fn new(controller: &Shared<Controller>) -> Self {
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
    fn reconcile(&self, controller: &Controller, thread: Option<ThreadId>) {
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
            let rows = self.rows.borrow();
            if *rows == next {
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
        if current.len() == next.len()
            && current
                .iter()
                .zip(&next)
                .all(|(left, right)| left.id == right.id)
        {
            for (index, (left, right)) in current.iter().zip(&next).enumerate() {
                if left.revision == right.revision {
                    continue;
                }
                self.rows.borrow_mut()[index] = *right;
                self.notify.row_changed(index);
            }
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
    fn toggle_expansion(&self, row: usize, kind: &str, expanded: bool) -> bool {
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
    fn cached_len(&self) -> usize {
        self.cache.borrow().len()
    }

    #[cfg(test)]
    fn materializations(&self) -> u64 {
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

fn workspace_file(file: &crate::git_diff::DiffFile) -> DiffFile {
    let lines = file
        .lines
        .iter()
        .map(|line| DiffLine {
            kind: match line.kind {
                crate::git_diff::LineKind::Context => 0,
                crate::git_diff::LineKind::Added => 1,
                crate::git_diff::LineKind::Removed => 2,
                crate::git_diff::LineKind::Hunk => 3,
            },
            old_no: line
                .old_no
                .map(|number| number.to_string())
                .unwrap_or_default()
                .into(),
            new_no: line
                .new_no
                .map(|number| number.to_string())
                .unwrap_or_default()
                .into(),
            text: line.text.clone().into(),
        })
        .collect::<Vec<_>>();
    DiffFile {
        path: file.path.clone().into(),
        added: file.added as i32,
        removed: file.removed as i32,
        body: file.body.clone().into(),
        lines: ModelRc::new(VecModel::from(lines)),
        collapsed: false,
    }
}

fn diff_status(snapshot: Option<&DiffSnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "Select a thread to see changes".to_owned();
    };
    if let Some(error) = &snapshot.error {
        return error.clone();
    }
    if snapshot.loading && snapshot.revision == 0 {
        return "Loading changes…".to_owned();
    }
    if snapshot.files.is_empty() {
        return if snapshot.truncated {
            "Changes truncated"
        } else {
            "Working tree clean"
        }
        .to_owned();
    }
    if snapshot.truncated {
        "Changes truncated".to_owned()
    } else {
        String::new()
    }
}

fn import_row(session: &crate::app::ImportSession) -> ImportRow {
    ImportRow {
        id: session.session_id.clone().into(),
        title: session.display_title().into(),
        workspace: session.workspace.display().to_string().into(),
        updated: session.updated_at.clone().unwrap_or_default().into(),
        agent: session.agent.display_name().into(),
    }
}

fn strings(values: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

fn styled_text(markdown: &str) -> slint::StyledText {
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

fn markdown_blocks(markdown: &str) -> ModelRc<MarkdownBlock> {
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

fn config_option(option: &crate::app::ConfigOption) -> ConfigOption {
    let (kind, value, value_label, checked, current_index, values, labels, groups, group_count) =
        match &option.control {
            ConfigControl::Select { current, choices } => {
                let index = choices
                    .iter()
                    .position(|choice| choice.value == *current)
                    .map_or(-1, |index| index as i32);
                let label = if index >= 0 {
                    choices[index as usize].label.clone()
                } else {
                    current.clone()
                };
                let mut groups = Vec::with_capacity(choices.len());
                let mut last = "";
                let mut group_count = 0;
                for choice in choices {
                    if !choice.group.is_empty() && choice.group != last {
                        group_count += 1;
                        last = choice.group.as_str();
                    }
                    groups.push(choice.group.clone());
                }
                (
                    "select",
                    current.clone(),
                    label,
                    false,
                    index,
                    choices.iter().map(|choice| choice.value.clone()).collect(),
                    choices.iter().map(|choice| choice.label.clone()).collect(),
                    groups,
                    group_count,
                )
            }
            ConfigControl::Boolean { current } => (
                "boolean",
                current.to_string(),
                if *current { "On" } else { "Off" }.into(),
                *current,
                0,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                0,
            ),
        };
    ConfigOption {
        id: option.id.clone().into(),
        label: option.label.clone().into(),
        category: option.category.clone().into(),
        description: option.description.clone().unwrap_or_default().into(),
        kind: kind.into(),
        value: value.into(),
        value_label: value_label.into(),
        checked,
        current_index,
        values: strings(values),
        labels: strings(labels),
        groups: strings(groups),
        group_count,
    }
}

fn usage_text(usage: Option<crate::app::ContextUsage>) -> String {
    usage.map_or_else(String::new, |usage| {
        format!("{} / {} tokens", usage.used, usage.size)
    })
}

fn queue_matches(model: &VecModel<Queued>, rows: &[Queued]) -> bool {
    model.row_count() == rows.len()
        && rows
            .iter()
            .enumerate()
            .all(|(index, row)| model.row_data(index).is_some_and(|current| &current == row))
}

/// Updates only changed sidebar rows, so an unrelated poll cannot reset the
/// inline rename state. A row-count change still needs a full reset.
fn sync_rows<T>(model: &VecModel<T>, rows: Vec<T>)
where
    T: Clone + PartialEq + 'static,
{
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}

fn plugin_row(plugin: &crate::extensions::PluginSummary) -> PluginRow {
    let review = plugin.capabilities.iter().any(|capability| {
        !plugin
            .granted_capabilities
            .iter()
            .any(|grant| grant == capability)
    });
    PluginRow {
        id: plugin.id.clone().into(),
        name: plugin.name.clone().into(),
        version: plugin.version.clone().into(),
        state: plugin.state.into(),
        enabled: plugin.enabled,
        capabilities: plugin.capabilities.join(", ").into(),
        granted: plugin.granted_capabilities.join(", ").into(),
        review,
        settings: serde_json::to_string(&plugin.settings)
            .unwrap_or_else(|_| "{}".into())
            .into(),
        error: plugin.last_error.clone().unwrap_or_default().into(),
        source: plugin.source.path.clone().unwrap_or_default().into(),
    }
}

fn refresh_plugins(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let plugins = controller.plugin_list().unwrap_or_default();
    let rows = plugins.iter().map(plugin_row).collect::<Vec<_>>();
    sync_rows(&view.plugin_rows, rows);
    let views = controller.plugin_views().unwrap_or_default();
    sync_rows(
        &view.plugin_views,
        views
            .iter()
            .map(|surface| PluginViewRow {
                id: surface.view_id.clone().into(),
                plugin: surface.plugin.clone().into(),
                title: surface.title.clone().into(),
                kind: surface.kind.clone().into(),
                description: surface.description.clone().into(),
                url: surface.url.clone().unwrap_or_default().into(),
            })
            .collect::<Vec<_>>(),
    );
    let mut commands = Vec::new();
    for plugin in &plugins {
        if plugin.state != "running" {
            continue;
        }
        for contribution in &plugin.contributions {
            if contribution.kind == "command" {
                commands.push(PluginCommandRow {
                    plugin: plugin.id.clone().into(),
                    id: contribution.id.clone().into(),
                    title: contribution.title.clone().into(),
                });
            }
        }
    }
    sync_rows(&view.plugin_commands, commands);

    if let Some(open) = view.plugin_view_id.clone()
        && !views.iter().any(|surface| surface.view_id == open)
    {
        view.plugin_view_id = None;
        view.plugin_view_open = false;
        view.plugin_view_error = "The plugin view was removed because its plugin stopped.".into();
    }
    if view.plugin_view_open
        && let Some(open_id) = view.plugin_view_id.clone()
        && let Some(host) = controller.extensions()
    {
        let mut latest = view.plugin_view_event_seq;
        for event in host.view_events_after(view.plugin_view_event_seq) {
            latest = latest.max(event.seq);
            if event.data.get("view").and_then(serde_json::Value::as_str) == Some(open_id.as_str())
                && let Some(message) = event.data.get("message")
            {
                view.plugin_view_content = pretty_json(message);
            }
        }
        view.plugin_view_event_seq = latest;
    }
    ui.set_plugin_notice(view.plugin_notice.clone().into());
    ui.set_plugin_error(view.plugin_error.clone().into());
    ui.set_plugin_busy(view.plugin_busy);
    let (title, detail) = match &view.plugin_confirm {
        Some(PluginConfirm::Uninstall(id)) => (
            format!("Uninstall {id}?"),
            "The plugin process stops, live commands and views are removed, and its package and data are deleted.".to_owned(),
        ),
        Some(PluginConfirm::Update {
            id,
            source,
            accept,
        }) => (
            format!("Update {id}?"),
            if *accept {
                format!("The update from {source} adds capabilities. Confirm again to accept them.")
            } else {
                format!("Stage the package from {source} and restart the plugin. Added capabilities need a second confirmation.")
            },
        ),
        None => (String::new(), String::new()),
    };
    ui.set_plugin_confirm_open(view.plugin_confirm.is_some());
    ui.set_plugin_confirm_title(title.into());
    ui.set_plugin_confirm_detail(detail.into());
    ui.set_plugin_view_open(view.plugin_view_open);
    ui.set_plugin_view_title(view.plugin_view_title.clone().into());
    ui.set_plugin_view_kind(view.plugin_view_kind.clone().into());
    ui.set_plugin_view_url(view.plugin_view_url.clone().into());
    ui.set_plugin_view_content(view.plugin_view_content.clone().into());
    ui.set_plugin_view_schema(view.plugin_view_schema.clone().into());
    ui.set_plugin_view_busy(view.plugin_busy);
    ui.set_plugin_view_error(view.plugin_view_error.clone().into());
    ui.set_plugin_view_can_message(view.plugin_view_kind != "url" && view.plugin_view_id.is_some());
}

fn terminal_group_rows(server: &ApiServer, expanded: &HashSet<String>) -> Vec<TerminalGroupRow> {
    let allow = server.terminal_policy_allow();
    crate::api::catalog::grantable_groups()
        .into_iter()
        .map(|group| {
            let operations = crate::api::catalog::grantable_group_operations(group);
            let total = operations.len();
            let mut allowed = 0;
            let actions = operations
                .into_iter()
                .map(|operation| {
                    let checked = allow.iter().any(|id| id == operation.id);
                    if checked {
                        allowed += 1;
                    }
                    TerminalActionRow {
                        id: operation.id.into(),
                        summary: operation.summary.into(),
                        checked,
                    }
                })
                .collect::<Vec<_>>();
            TerminalGroupRow {
                id: group.into(),
                label: crate::api::catalog::group_label(group).into(),
                checked: allowed == total,
                mixed: allowed > 0 && allowed < total,
                allowed: allowed as i32,
                total: total as i32,
                expanded: expanded.contains(group),
                actions: ModelRc::new(VecModel::from(actions)),
            }
        })
        .collect()
}

fn rebuild_terminal_policy(ui: &AppWindow, api: Option<&ApiServer>, view: &mut ViewState) {
    let rows = api.map_or_else(Vec::new, |server| {
        terminal_group_rows(server, &view.terminal_expanded)
    });
    ui.set_terminal_groups(ModelRc::new(VecModel::from(rows)));
    view.terminal_revision = api.map_or(0, ApiServer::terminal_policy_revision);
    view.terminal_synced = true;
}

fn sync_terminal_policy(ui: &AppWindow, api: Option<&ApiServer>, view: &mut ViewState) {
    let error = view.terminal_error.clone();
    if ui.get_terminal_policy_error().as_str() != error {
        ui.set_terminal_policy_error(error.into());
    }
    let revision = api.map_or(0, ApiServer::terminal_policy_revision);
    if view.terminal_synced && view.terminal_revision == revision {
        return;
    }
    rebuild_terminal_policy(ui, api, view);
}

fn execute_plugin_action(
    action: PluginAction,
    controller: &Shared<Controller>,
    view: &mut ViewState,
) -> Result<Option<String>, String> {
    match action {
        PluginAction::Install(source) => {
            let summary = controller
                .borrow_mut()
                .plugin_install(std::path::Path::new(&source), None)?;
            Ok(Some(format!(
                "Installed {} {}. Enable it to load contributions.",
                summary.id, summary.version
            )))
        }
        PluginAction::InspectSource(source) => {
            let inspection = controller
                .borrow_mut()
                .plugin_inspect_source(std::path::Path::new(&source), None)?;
            let capabilities = inspection.manifest.capability_strings().join(", ");
            Ok(Some(format!(
                "{} {} for {} · digest {} · capabilities: {}",
                inspection.manifest.id,
                inspection.manifest.version,
                inspection.platform,
                inspection.digest,
                if capabilities.is_empty() {
                    "none"
                } else {
                    capabilities.as_str()
                }
            )))
        }
        PluginAction::Configure(id, settings) => {
            let value: serde_json::Value = serde_json::from_str(&settings)
                .map_err(|error| format!("settings must be valid JSON: {error}"))?;
            let object = value
                .as_object()
                .ok_or_else(|| "settings must be a JSON object".to_owned())?;
            let settings = object
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<std::collections::BTreeMap<_, _>>();
            controller.borrow_mut().plugin_configure(&id, &settings)?;
            Ok(Some(format!("Configuration saved for {id}.")))
        }
        PluginAction::Enable(id) => {
            let summary = controller.borrow_mut().plugin_enable(&id)?;
            Ok(Some(format!("{} is now {}.", summary.id, summary.state)))
        }
        PluginAction::Disable(id) => {
            let summary = controller.borrow_mut().plugin_disable(&id)?;
            Ok(Some(format!("{} is now {}.", summary.id, summary.state)))
        }
        PluginAction::Update { id, source, accept } => match controller.borrow_mut().plugin_update(
            &id,
            std::path::Path::new(&source),
            None,
            accept,
        ) {
            Ok(summary) => Ok(Some(format!(
                "{} is now version {} ({}).",
                summary.id, summary.version, summary.state
            ))),
            Err(error)
                if !accept
                    && (error.contains("capabilit") || error.contains("accept_capabilities"))
                    && source_has_package(&source) =>
            {
                view.plugin_confirm = Some(PluginConfirm::Update {
                    id,
                    source,
                    accept: true,
                });
                Ok(Some(
                    "The update adds capabilities; review and confirm again to accept them.".into(),
                ))
            }
            Err(error) => Err(error),
        },
        PluginAction::Uninstall(id) => {
            controller.borrow_mut().plugin_uninstall(&id)?;
            if view
                .plugin_view_id
                .as_deref()
                .is_some_and(|open| open.starts_with(&format!("{id}/")))
            {
                view.plugin_view_id = None;
                ui_close_plugin_view(view);
            }
            Ok(Some(format!("{id} was uninstalled.")))
        }
        PluginAction::InvokeCommand {
            plugin,
            contribution,
        } => {
            let output = controller.borrow_mut().plugin_invoke(
                &plugin,
                crate::extensions::ContributionKind::Command,
                &contribution,
                serde_json::Value::Null,
                None,
            )?;
            let text = serde_json::to_string(&output).unwrap_or_default();
            let text = text.chars().take(2_000).collect::<String>();
            Ok(Some(format!("{plugin}/{contribution}: {text}")))
        }
        PluginAction::OpenView(view_id) => {
            view.plugin_view_event_seq = controller
                .borrow()
                .extensions()
                .map_or(0, crate::extensions::ExtensionHost::latest_event_seq);
            let opened = controller.borrow_mut().plugin_open_view(&view_id)?;
            view.plugin_view_id = Some(opened.view_id);
            view.plugin_view_open = true;
            view.plugin_view_kind = opened.kind;
            view.plugin_view_title = opened.title;
            view.plugin_view_url = opened.url.unwrap_or_default();
            view.plugin_view_content = pretty_json(&opened.content);
            view.plugin_view_schema = opened
                .schema
                .map(|schema| pretty_json(&schema))
                .unwrap_or_default();
            view.plugin_view_error.clear();
            Ok(None)
        }
        PluginAction::SendView {
            view: view_id,
            message,
        } => {
            let updated = controller
                .borrow_mut()
                .plugin_view_message(&view_id, serde_json::Value::String(message))?;
            view.plugin_view_content = pretty_json(&updated.content);
            view.plugin_view_schema = updated
                .schema
                .map(|schema| pretty_json(&schema))
                .unwrap_or_default();
            view.plugin_view_error.clear();
            view.plugin_notice = "View message delivered.".into();
            Ok(None)
        }
        PluginAction::Refresh => {
            controller.borrow_mut().plugin_refresh();
            Ok(Some("Plugin state refreshed.".into()))
        }
    }
}

fn source_has_package(source: &str) -> bool {
    !source.trim().is_empty() && std::path::Path::new(source).exists()
}

fn pretty_json(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn ui_close_plugin_view(view: &mut ViewState) {
    view.plugin_view_open = false;
    view.plugin_view_kind.clear();
    view.plugin_view_url.clear();
    view.plugin_view_title.clear();
    view.plugin_view_content.clear();
    view.plugin_view_schema.clear();
    view.plugin_view_error.clear();
}

fn enqueue_plugin_action(ui: &AppWindow, view: &Shared<ViewState>, action: PluginAction) {
    let mut view = view.borrow_mut();
    view.plugin_pending = Some(action);
    view.plugin_busy = true;
    view.plugin_error.clear();
    view.plugin_notice.clear();
    ui.set_plugin_busy(true);
    ui.set_plugin_error("".into());
    ui.set_plugin_notice("".into());
}

fn run_pending_plugin_action(controller: &Shared<Controller>, view: &Shared<ViewState>) -> bool {
    let action = view.borrow_mut().plugin_pending.take();
    let Some(action) = action else {
        return false;
    };
    let result = {
        let mut view = view.borrow_mut();
        view.plugin_busy = true;
        let result = execute_plugin_action(action, controller, &mut view);
        view.plugin_busy = false;
        result
    };
    let mut view = view.borrow_mut();
    match result {
        Ok(Some(notice)) => {
            view.plugin_notice = notice;
            view.plugin_error.clear();
        }
        Ok(None) => {}
        Err(error) => {
            view.plugin_error = error;
            view.plugin_notice.clear();
        }
    }
    true
}

/// Saves only when a command changed the controller. The dirty check must drop
/// its immutable borrow before `save` takes the mutable one.
fn save_if_dirty(controller: &Shared<Controller>) -> Result<bool, crate::store::StoreError> {
    let dirty = controller.borrow().dirty();
    if dirty {
        controller.borrow_mut().save()
    } else {
        Ok(false)
    }
}

fn refresh(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    view.git.sync(ui, controller);
    let rows: Vec<Thread> = controller
        .threads()
        .iter()
        .map(|thread| thread_row(thread, controller.thread_state(thread.id)))
        .collect();
    view.ids = controller
        .threads()
        .iter()
        .map(|thread| thread.id)
        .collect();
    sync_rows(&view.threads, rows);
    view.thread_list
        .sync(ui, controller.threads(), controller.ui_settings());
    refresh_plugins(ui, controller, view);
    let selected = controller.selection();
    ui.set_chat_activity(
        selected
            .map_or("", |id| controller.chat_activity(id))
            .into(),
    );
    if view.current != selected {
        ui.set_editing_queue("".into());
        ui.set_workspace_error("".into());
    }
    view.current = selected;
    refresh_import(ui, controller, view);

    let Some(id) = view.current else {
        refresh_edit_dialog(ui, controller, view);
        view.shown_thread = None;
        view.transcript.reconcile(controller, None);
        if view.queue.row_count() > 0 {
            view.queue.set_vec(Vec::new());
        }
        view.permission = None;
        ui.set_current_thread(-1);
        ui.set_permission_open(false);
        view.config_thread = None;
        view.config = SessionConfigState::default();
        view.workspace = None;
        ui.set_config_options(ModelRc::new(VecModel::<ConfigOption>::default()));
        ui.set_context_usage("".into());
        ui.set_workspace("".into());
        ui.set_branch("".into());
        ui.set_diff_status("Select a thread to see changes".into());
        ui.set_can_compact(false);
        if view.diff_key.is_some() {
            view.diff_key = None;
            view.diff_files.set_vec(Vec::new());
        }
        if view.shown_permission.take().is_some() || !view.permission_options.is_empty() {
            view.permission_options.clear();
            ui.set_permission_options(ModelRc::new(VecModel::<SharedString>::default()));
        }
        if !view.permission_title.is_empty() {
            view.permission_title.clear();
            ui.set_permission_title("".into());
        }
        return;
    };
    if let Some(index) = view.ids.iter().position(|candidate| *candidate == id) {
        ui.set_current_thread(index as i32);
    }
    let Some(thread) = controller.thread(id) else {
        return;
    };
    let switched = view.shown_thread != Some(id);
    view.transcript.reconcile(controller, Some(id));
    let queue = thread
        .queue
        .iter()
        .map(|entry| Queued {
            id: entry.id.to_string().into(),
            text: entry.text.clone().into(),
        })
        .collect::<Vec<_>>();
    if switched || !queue_matches(&view.queue, &queue) {
        view.queue.set_vec(queue);
    }
    let workspace_changed = view
        .workspace
        .as_ref()
        .is_none_or(|(thread_id, path)| *thread_id != id || *path != thread.workspace);
    if workspace_changed {
        view.workspace = Some((id, thread.workspace.clone()));
        ui.set_workspace(thread.workspace.display().to_string().into());
    }
    let diff = controller.diff_snapshot(id);
    let diff_key = (id, diff.map_or(0, |snapshot| snapshot.revision));
    if workspace_changed || view.diff_key != Some(diff_key) {
        let collapsed: HashSet<_> = if workspace_changed {
            HashSet::new()
        } else {
            view.diff_files
                .iter()
                .filter(|file| file.collapsed)
                .map(|file| file.path)
                .collect()
        };
        let files: Vec<DiffFile> = diff
            .map(|snapshot| {
                snapshot
                    .files
                    .iter()
                    .map(|file| {
                        let mut row = workspace_file(file);
                        row.collapsed = collapsed.contains(&row.path);
                        row
                    })
                    .collect()
            })
            .unwrap_or_default();
        view.diff_files.set_vec(files);
        view.diff_key = Some(diff_key);
    }
    ui.set_branch(
        diff.map(|snapshot| snapshot.branch.clone())
            .unwrap_or_default()
            .into(),
    );
    ui.set_diff_status(diff_status(diff).into());
    ui.set_can_compact(controller.can_compact(id));
    let config = controller.session_config(id);
    if view.config_thread != Some(id) || view.config != config {
        view.config_thread = Some(id);
        view.config = config;
        ui.set_config_options(ModelRc::new(VecModel::from(
            view.config
                .options
                .iter()
                .map(config_option)
                .collect::<Vec<_>>(),
        )));
        ui.set_context_usage(usage_text(view.config.usage).into());
    }
    view.shown_thread = Some(id);
    let permission = controller.permission_for(id);
    view.permission = permission.as_ref().map(|permission| permission.id);
    let title = permission
        .as_ref()
        .map_or_else(String::new, |permission| permission.title.clone());
    if view.permission_title != title {
        view.permission_title = title;
        ui.set_permission_title(view.permission_title.clone().into());
    }
    let options = permission
        .as_ref()
        .map(|permission| permission.options.clone())
        .unwrap_or_default();
    if view.shown_permission != view.permission || view.permission_options != options {
        view.shown_permission = view.permission;
        view.permission_options = options;
        ui.set_permission_options(ModelRc::new(VecModel::from(
            view.permission_options
                .iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        )));
    }
    ui.set_permission_open(permission.is_some());
    refresh_edit_dialog(ui, controller, view);
}

fn refresh_import(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let state = controller.import_state();
    ui.set_import_open(view.import_open);
    ui.set_import_agent(
        view.import_agent
            .or(state.agent)
            .map(|agent| agent.display_name())
            .unwrap_or("")
            .into(),
    );
    ui.set_import_status(
        if ui.get_import_scope() == 1 && ui.get_import_folder().is_empty() {
            "choose-folder".into()
        } else {
            state.status().into()
        },
    );
    ui.set_import_error(state.error.clone().unwrap_or_default().into());
    ui.set_import_can_more(state.can_load_more());
    let rows = state.sessions.iter().map(import_row).collect::<Vec<_>>();
    sync_rows(&view.import_rows, rows);
}

fn agent_from_config(config: &AgentConfig) -> Option<AgentId> {
    match config.id.as_str() {
        "opencode" => Some(AgentId::OpenCode),
        "codex" => Some(AgentId::Codex),
        "claude-code" => Some(AgentId::ClaudeCode),
        _ => None,
    }
}

fn agent_from_name(name: &str) -> Option<AgentId> {
    [AgentId::ClaudeCode, AgentId::Codex, AgentId::OpenCode]
        .into_iter()
        .find(|agent| agent.display_name() == name)
}

fn new_thread_agent(controller: &Controller, cfgs: &VecModel<AgentConfig>) -> Option<AgentId> {
    let enabled = |id: AgentId| {
        cfgs.iter()
            .any(|config| config.enabled && agent_from_config(&config) == Some(id))
    };
    if let Some(agent) = controller.ui_settings().default_agent
        && enabled(agent)
    {
        return Some(agent);
    }
    if let Some(agent) = controller
        .selection()
        .and_then(|id| controller.thread(id))
        .map(|thread| thread.agent)
        && enabled(agent)
    {
        return Some(agent);
    }
    cfgs.iter()
        .find(|config| config.enabled)
        .and_then(|config| agent_from_config(&config))
}

fn new_thread_workspace(controller: &Controller) -> std::path::PathBuf {
    controller
        .selection()
        .and_then(|id| controller.thread(id))
        .map(|thread| thread.workspace.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("/"))
}

fn restart_import(ui: &AppWindow, controller: &mut Controller, agent: AgentId) {
    let workspace = match ui.get_import_scope() {
        0 => Some(ui.get_import_current_folder()),
        1 => Some(ui.get_import_folder()),
        _ => None,
    };
    if workspace.as_ref().is_some_and(|path| path.is_empty()) {
        controller.close_import();
    } else {
        controller.start_import_in(
            agent,
            workspace.map(|path| std::path::PathBuf::from(path.as_str())),
        );
    }
}

fn pick_native_path(ui: &AppWindow, initial: &str, archive: bool) -> SharedString {
    let path = std::path::Path::new(initial);
    let mut dialog = rfd::FileDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title(if archive {
            "Select a package archive"
        } else {
            "Select a folder"
        });
    if let Some(directory) = if path.is_dir() {
        Some(path)
    } else {
        path.parent().filter(|parent| parent.is_dir())
    } {
        dialog = dialog.set_directory(directory);
    }
    let result = if archive {
        dialog
            .add_filter("Package archives", &["gz", "tgz"])
            .pick_file()
    } else {
        dialog.pick_folder()
    };
    result
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_default()
        .into()
}

/// `path:a-b` for the lines touched by byte range `from..to` of the file body
/// (the whole file when the range is empty). New line numbers win over old ones.
fn diff_reference(file: Option<&DiffFile>, from: i32, to: i32) -> String {
    let Some(f) = file else {
        return String::new();
    };
    let lines: Vec<DiffLine> = f.lines.iter().collect();
    let row_at = |offset: i32| {
        let end = (offset.max(0) as usize).min(f.body.len());
        f.body.as_bytes()[..end]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
    };
    let rows = if from == to {
        0..lines.len()
    } else {
        row_at(from)..row_at(to) + 1
    };
    let numbers: Vec<u32> = lines[rows.start.min(lines.len())..rows.end.min(lines.len())]
        .iter()
        .filter_map(|l| {
            if l.new_no.is_empty() {
                &l.old_no
            } else {
                &l.new_no
            }
            .parse()
            .ok()
        })
        .collect();
    match (numbers.iter().min(), numbers.iter().max()) {
        (Some(a), Some(b)) if a == b => format!("{}:{a}", f.path),
        (Some(a), Some(b)) => format!("{}:{a}-{b}", f.path),
        _ => f.path.to_string(),
    }
}

/// Sidebar footer and import menu list the enabled, named agents.
fn sync_enabled_agents(ui: &AppWindow, cfgs: &VecModel<AgentConfig>) {
    let names: Vec<SharedString> = cfgs
        .iter()
        .filter(|a| a.enabled && !a.name.is_empty())
        .map(|a| a.name)
        .collect();
    ui.set_agents(ModelRc::new(VecModel::from(names)));
}

/// Resolves the import-menu row back to a stable agent ID using the same
/// enabled-and-named filter the sidebar uses.
fn enabled_agent_at(cfgs: &VecModel<AgentConfig>, row: usize) -> Option<AgentId> {
    cfgs.iter()
        .filter(|config| config.enabled && !config.name.is_empty())
        .nth(row)
        .and_then(|config| agent_from_config(&config))
}

fn enabled_agent_names(cfgs: &VecModel<AgentConfig>) -> Vec<SharedString> {
    cfgs.iter()
        .filter(|config| config.enabled && !config.name.is_empty())
        .map(|config| config.name)
        .collect()
}

/// The edit dialog keeps the current CLI selectable even when it was disabled
/// later, so renaming alone cannot silently retarget the thread.
fn edit_agent_names(cfgs: &VecModel<AgentConfig>, current: AgentId) -> Vec<SharedString> {
    let mut names = enabled_agent_names(cfgs);
    if !names
        .iter()
        .any(|name| name.as_str() == current.display_name())
    {
        names.insert(0, current.display_name().into());
    }
    names
}

fn edit_agent_at(
    names: &[SharedString],
    index: usize,
    current: AgentId,
    cfgs: &VecModel<AgentConfig>,
) -> Option<AgentId> {
    let agent = agent_from_name(names.get(index)?.as_str())?;
    (agent == current
        || cfgs
            .iter()
            .any(|config| config.enabled && agent_from_config(&config) == Some(agent)))
    .then_some(agent)
}

fn enabled_agent_index(cfgs: &VecModel<AgentConfig>, agent: AgentId) -> i32 {
    enabled_agent_names(cfgs)
        .iter()
        .position(|name| name.as_str() == agent.display_name())
        .map_or(0, |index| index as i32)
}

fn close_edit(ui: &AppWindow, view: &mut ViewState) {
    view.edit_target = None;
    view.edit_desired_agent = None;
    ui.set_edit_open(false);
    ui.set_edit_busy(false);
    ui.set_edit_error("".into());
}

/// Keeps the edit dialog open while a target session is prepared, then closes
/// it only after the binding committed. A recoverable error stays visible.
fn refresh_edit_dialog(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    if !ui.get_edit_open() {
        return;
    }
    let Some(id) = view.edit_target else {
        close_edit(ui, view);
        return;
    };
    if controller.cli_change_pending(id) {
        ui.set_edit_busy(true);
        ui.set_edit_error(controller.cli_change_error(id).unwrap_or("").into());
        return;
    }
    ui.set_edit_busy(false);
    if let Some(error) = controller.cli_change_error(id) {
        ui.set_edit_error(error.into());
        return;
    }
    let done = edit_change_committed(controller, id, view.edit_desired_agent);
    if done {
        close_edit(ui, view);
    }
}

/// A rename commits immediately, while a CLI change closes the dialog only
/// after the submitted target agent became the thread's active agent. An
/// unsubmitted dialog (`None`) must stay open.
fn edit_change_committed(
    controller: &Controller,
    id: ThreadId,
    desired_agent: Option<AgentId>,
) -> bool {
    desired_agent.is_some_and(|agent| {
        controller
            .thread(id)
            .is_some_and(|thread| thread.agent == agent)
    })
}

struct EditSubmission {
    result: Result<(), String>,
    pending: bool,
    error: Option<String>,
}

/// Mutates and then reads the shared controller in separate borrows. The
/// mutation result must not be a `match` scrutinee, because its `RefMut`
/// would live through the arms and panic on the next borrow.
fn submit_edit(
    controller: &Shared<Controller>,
    id: ThreadId,
    title: String,
    agent: AgentId,
    carry: bool,
) -> EditSubmission {
    let result = controller.borrow_mut().edit_thread(id, title, agent, carry);
    EditSubmission {
        result,
        pending: controller.borrow().cli_change_pending(id),
        error: controller.borrow().cli_change_error(id).map(str::to_owned),
    }
}

/// Builds the Slint agent rows from the stable provider specs and any saved
/// per-agent launch fields, so tests and chat launches use the same values.
fn agent_defaults(controller: &Controller) -> Vec<AgentConfig> {
    agents::SPECS
        .iter()
        .map(|spec| {
            let mut config = AgentConfig {
                id: spec.id.as_str().into(),
                name: spec.id.display_name().into(),
                cli: spec.cli.into(),
                command: spec.command.into(),
                args: spec.args.into(),
                ..Default::default()
            };
            let saved = controller
                .agent_settings()
                .agents
                .iter()
                .find(|setting| setting.id == spec.id.as_str());
            if let Some(setting) = saved {
                config.command = setting.command.clone().into();
                config.args = setting.args.clone().into();
                config.env = setting.env.clone().into();
                config.enabled = setting.enabled;
            }
            detect_agent(&mut config);
            if saved.is_none() {
                config.enabled = !config.cli_path.is_empty();
            }
            apply_managed_status(&mut config, &controller.managed_status(spec.id));
            config
        })
        .collect()
}

fn apply_managed_status(config: &mut AgentConfig, status: &ManagedStatus) {
    config.managed = status.installed;
    config.managed_version = status.version.clone().unwrap_or_default().into();
    config.install_status = status.state.clone().into();
    config.install_progress = status.progress;
    config.install_detail = status.detail.clone().into();
    config.install_can_cancel = matches!(
        status.state.as_str(),
        "downloading" | "verifying" | "installing" | "checking"
    );
}

fn sync_managed_configs(cfgs: &VecModel<AgentConfig>, controller: &Controller) {
    for index in 0..cfgs.row_count() {
        let Some(mut config) = cfgs.row_data(index) else {
            continue;
        };
        let Some(agent) = agent_from_config(&config) else {
            continue;
        };
        if let Some(setting) = controller
            .agent_settings()
            .agents
            .iter()
            .find(|setting| setting.id == agent.as_str())
            && (config.command.as_str() != setting.command.as_str()
                || config.args.as_str() != setting.args.as_str()
                || config.env.as_str() != setting.env.as_str()
                || config.enabled != setting.enabled)
        {
            config.command = setting.command.clone().into();
            config.args = setting.args.clone().into();
            config.env = setting.env.clone().into();
            config.enabled = setting.enabled;
            detect_agent(&mut config);
        }
        apply_managed_status(&mut config, &controller.managed_status(agent));
        cfgs.set_row_data(index, config);
    }
}

/// Resolves the CLI and ACP command paths and derives actionable status text.
fn detect_agent(config: &mut AgentConfig) {
    config.cli_path = agents::resolve(&config.cli)
        .map(|path| path.display().to_string())
        .unwrap_or_default()
        .into();
    config.command_path = agents::resolve(&config.command)
        .map(|path| path.display().to_string())
        .unwrap_or_default()
        .into();
    let (status, detail) = if !config.command_path.is_empty() {
        (
            "ready",
            "Adapter detected on PATH. Test runs an ACP initialize handshake.",
        )
    } else if !config.cli_path.is_empty() {
        (
            "no-adapter",
            "The agent is installed, but its ACP adapter was not found. Install the adapter or set the command in Settings.",
        )
    } else {
        (
            "missing",
            "Neither the agent nor its ACP adapter was found on PATH. Install one or set its command in Settings.",
        )
    };
    config.status = status.into();
    config.detail = detail.into();
}

fn login_status(config: &AgentConfig, message: &str) -> (String, String) {
    let lower = message.to_ascii_lowercase();
    let login = ["auth", "login", "sign in", "sign-in", "unauthorized"]
        .iter()
        .any(|needle| lower.contains(needle));
    if !login {
        return ("failed".into(), message.into());
    }
    let hint = agent_from_config(config).map_or_else(
        || "Sign in with the adapter's own login flow, then test again.".to_owned(),
        |agent| {
            managed::login_hint_for_command(agent, config.command.as_str())
                .unwrap_or_else(|| login_hint(agent).to_owned())
        },
    );
    ("login-required".into(), format!("{message} {hint}"))
}

fn apply_ui_settings(ui: &AppWindow, settings: &UiSettings) {
    ui.set_new_thread_default_agent(
        settings
            .default_agent
            .map(|agent| agent.as_str())
            .unwrap_or("")
            .into(),
    );
    ui.global::<Theme>().set_index(settings.theme_index());
    let ui_settings = ui.global::<Settings>();
    ui_settings.set_scale_percent(settings.scale_percent);
    ui_settings.set_git_manager_enabled(settings.git_manager_enabled);
    ui_settings.set_thread_group_by(settings.thread_list.group_by as i32);
    ui_settings.set_thread_sort_by(settings.thread_list.sort_by as i32);
    ui_settings.set_thread_sort_ascending(settings.thread_list.ascending);
    ui_settings.set_chat_font(settings.chat_font_size);
    ui_settings.set_input_font(settings.input_font_size);
    ui_settings.set_agent_font(settings.agent_font_size);
    ui_settings.set_user_font(settings.user_font_size);
    ui_settings.set_text_spacing_percent(settings.text_spacing_percent);
    ui_settings.set_thinking_expanded(settings.thinking_expanded);
    ui_settings.set_thinking_lines(settings.thinking_lines as i32);
    ui_settings.set_tool_expanded(settings.tool_expanded);
    ui_settings.set_tool_lines(settings.tool_lines as i32);
    ui.set_sidebar_width(settings.sidebar_width);
    ui.set_right_visible(settings.right_visible);
    ui.set_right_tab(settings.right_tab);
    ui.set_right_width(settings.right_width);
}

fn current_ui_settings(ui: &AppWindow, previous: &UiSettings) -> UiSettings {
    let theme = ui.global::<Theme>().get_index();
    let settings = ui.global::<Settings>();
    UiSettings {
        default_agent: AgentId::parse(ui.get_new_thread_default_agent().as_str()),
        scale_percent: settings.get_scale_percent(),
        theme: UiSettings::theme_name(theme).into(),
        sidebar_width: ui.get_sidebar_width(),
        collapsed_thread_groups: previous.collapsed_thread_groups.clone(),
        thread_list: ThreadListSettings {
            group_by: match settings.get_thread_group_by() {
                1 => ThreadGroupBy::Folder,
                2 => ThreadGroupBy::Date,
                3 => ThreadGroupBy::Harness,
                _ => ThreadGroupBy::None,
            },
            sort_by: if settings.get_thread_sort_by() == 0 {
                ThreadSortBy::ChatName
            } else {
                ThreadSortBy::Date
            },
            ascending: settings.get_thread_sort_ascending(),
        },
        right_visible: ui.get_right_visible(),
        right_tab: ui.get_right_tab(),
        right_width: ui.get_right_width(),
        git_manager_enabled: settings.get_git_manager_enabled(),
        chat_font_size: settings.get_chat_font(),
        input_font_size: settings.get_input_font(),
        agent_font_size: settings.get_agent_font(),
        user_font_size: settings.get_user_font(),
        text_spacing_percent: settings.get_text_spacing_percent(),
        thinking_expanded: settings.get_thinking_expanded(),
        thinking_lines: settings.get_thinking_lines().max(1) as usize,
        tool_expanded: settings.get_tool_expanded(),
        tool_lines: settings.get_tool_lines().max(1) as usize,
    }
}

fn current_thread(ui: &AppWindow, view: &ViewState) -> Option<ThreadId> {
    view.ids
        .get(ui.get_current_thread().max(0) as usize)
        .copied()
}

fn queue_entry(
    controller: &Controller,
    thread: ThreadId,
    row: i32,
) -> Option<crate::domain::QueueEntryId> {
    controller
        .thread(thread)?
        .queue
        .get(row.max(0) as usize)
        .map(|entry| entry.id)
}

/// Runs the desktop application with the production store and agent discovery.
pub fn run() -> Result<(), slint::PlatformError> {
    let profile = match Profile::from_env() {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("[host] {error}");
            return Ok(());
        }
    };
    #[cfg(unix)]
    let api = match ApiServer::start(&profile) {
        Ok(server) => Some(server),
        Err(HostStartError::AlreadyRunning { endpoint }) => {
            eprintln!("[host] another Akerflux host is already running at {endpoint}");
            return Ok(());
        }
        Err(error) => {
            eprintln!("[host] could not start the local application API for this profile: {error}");
            return Ok(());
        }
    };
    #[cfg(not(unix))]
    let api: Option<ApiServer> = None;
    let ui = AppWindow::new()?;
    #[cfg(target_os = "linux")]
    i_slint_core::api::set_xdg_app_id("akerflux")?;
    let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::production(Some(
        Store::new(profile.store_path()),
    ))));
    if let Some(server) = api.as_ref() {
        server.apply_launch_environment(&mut controller.borrow_mut());
    }
    controller
        .borrow_mut()
        .set_mcp_servers(crate::mcp::acp_servers(&profile));
    controller.borrow_mut().refresh_selected_diff();
    let initial_ui = controller.borrow().ui_settings().clone();
    apply_ui_settings(&ui, &initial_ui);
    crate::ui_scale::init(&ui, initial_ui.scale_percent);
    let agent_configs = Rc::new(VecModel::from(agent_defaults(&controller.borrow())));
    ui.set_agent_configs(ModelRc::from(agent_configs.clone()));
    sync_enabled_agents(&ui, &agent_configs);
    let bridge = AppBridge::attach_with_api(&ui, controller.clone(), agent_configs, api);
    let result = ui.run();
    if let Err(error) = controller.borrow_mut().save() {
        eprintln!("[store] {error}");
    }
    controller.borrow_mut().shutdown();
    // The API host holds the profile lock until here so no other host can load
    // the profile between the final save and the controller shutdown.
    drop(bridge);
    result
}

/// The UI handlers and shared controller state owned by one window.
pub struct AppBridge {
    pub controller: Shared<Controller>,
    pub view: Shared<ViewState>,
    agent_configs: Rc<VecModel<AgentConfig>>,
    api: Shared<Option<ApiServer>>,
    _check_timer: Timer,
    _plugin_timer: Timer,
    _poll_timer: Timer,
    _save_timer: Timer,
}

impl AppBridge {
    /// Wires the Slint callbacks to the controller and returns the shared state.
    pub fn attach(
        ui: &AppWindow,
        controller: Shared<Controller>,
        agent_configs: Rc<VecModel<AgentConfig>>,
    ) -> Self {
        Self::attach_inner(ui, controller, agent_configs, None)
    }

    /// Wires the window and serves the local application API on the UI thread.
    pub fn attach_with_api(
        ui: &AppWindow,
        controller: Shared<Controller>,
        agent_configs: Rc<VecModel<AgentConfig>>,
        api: Option<ApiServer>,
    ) -> Self {
        Self::attach_inner(ui, controller, agent_configs, api)
    }

    fn attach_inner(
        ui: &AppWindow,
        controller: Shared<Controller>,
        agent_configs: Rc<VecModel<AgentConfig>>,
        api: Option<ApiServer>,
    ) -> Self {
        markdown_selection::attach(ui);
        for archive in [false, true] {
            let weak = ui.as_weak();
            let pick = move |initial: SharedString| {
                weak.upgrade().map_or_else(SharedString::default, |ui| {
                    pick_native_path(&ui, initial.as_str(), archive)
                })
            };
            if archive {
                ui.global::<NativePicker>().on_archive(pick);
            } else {
                ui.global::<NativePicker>().on_folder(pick);
            }
        }
        let api: Shared<Option<ApiServer>> = Rc::new(RefCell::new(api));
        let logic = ui.global::<Logic>();
        logic.on_head_lines(|text, n| {
            text.lines()
                .take(n.max(0) as usize)
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        });
        logic.on_line_count(|text| text.lines().count() as i32);
        logic.on_initial(|text| {
            text.chars()
                .next()
                .map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default()
                .into()
        });

        let agent_checks = Rc::new(RefCell::new(HashMap::<usize, u64>::new()));
        let agent_check_result: Arc<Mutex<Vec<AgentCheckOutcome>>> =
            Arc::new(Mutex::new(Vec::new()));
        let check_timer = Timer::default();
        {
            let cfgs = agent_configs.clone();
            let checks = agent_checks.clone();
            let results = agent_check_result.clone();
            check_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                let outcomes = results
                    .lock()
                    .map(|mut pending| std::mem::take(&mut *pending))
                    .unwrap_or_default();
                for outcome in outcomes {
                    if checks.borrow().get(&outcome.row).copied() != Some(outcome.revision) {
                        continue;
                    }
                    let Some(mut config) = cfgs.row_data(outcome.row) else {
                        continue;
                    };
                    match outcome.result {
                        Ok(check) => {
                            config.status = "connected".into();
                            let agent = check
                                .agent_info
                                .as_ref()
                                .map(|info| info.name.as_str())
                                .unwrap_or("unknown");
                            let methods = check
                                .auth_methods
                                .iter()
                                .map(crate::acp::AuthMethod::name)
                                .collect::<Vec<_>>();
                            config.detail = if methods.is_empty() {
                                format!(
                                    "Initialize succeeded: protocol v{}, {agent}.",
                                    check.protocol_version
                                )
                                .into()
                            } else {
                                format!(
                                    "Initialize succeeded with {agent}. Sign-in methods: {}.",
                                    methods.join(", ")
                                )
                                .into()
                            };
                            println!(
                                "[acp] {}: protocol v{}, adapter {agent}, loadSession={}, {} auth method(s)",
                                config.name,
                                check.protocol_version,
                                check.capabilities.load_session,
                                check.auth_methods.len()
                            );
                        }
                        Err(error) => {
                            let (status, detail) = login_status(&config, &error.to_string());
                            config.status = status.into();
                            config.detail = detail.into();
                            println!("[acp] {}: {error}", config.name);
                        }
                    }
                    cfgs.set_row_data(outcome.row, config);
                }
            },
        );
        }

        let selected = controller.borrow().selection();
        let connect_error = selected.and_then(|id| controller.borrow_mut().connect(id).err());
        let view: Shared<ViewState> = Rc::new(RefCell::new(ViewState::new(&controller)));
        git_panel::attach(ui, &controller, &view);
        {
            ui.set_threads(ModelRc::from(view.borrow().threads.clone()));
            ui.set_items(ModelRc::from(view.borrow().transcript.clone()));
            ui.set_queue(ModelRc::from(view.borrow().queue.clone()));
            ui.set_import_sessions(ModelRc::from(view.borrow().import_rows.clone()));
            ui.set_plugins(ModelRc::from(view.borrow().plugin_rows.clone()));
            ui.set_plugin_views(ModelRc::from(view.borrow().plugin_views.clone()));
            ui.set_plugin_commands(ModelRc::from(view.borrow().plugin_commands.clone()));
            let diff_files = view.borrow().diff_files.clone();
            ui.set_diff_files(ModelRc::from(diff_files.clone()));
            ui.on_diff_set_collapsed({
                let diff_files = diff_files.clone();
                move |index, collapsed| {
                    if let Some(mut file) = diff_files.row_data(index as usize) {
                        file.collapsed = collapsed;
                        diff_files.set_row_data(index as usize, file);
                    }
                }
            });
            ui.on_diff_reference(move |file, from, to| {
                diff_reference(diff_files.row_data(file as usize).as_ref(), from, to).into()
            });
            let controller = controller.borrow();
            let mut view = view.borrow_mut();
            refresh(ui, &controller, &mut view);
            sync_terminal_policy(ui, api.borrow().as_ref(), &mut view);
            if let Some(error) = controller.startup_error() {
                eprintln!("[store] {error}");
                ui.set_startup_notice(error.into());
            }
        }
        if let Some(error) = connect_error {
            ui.set_startup_notice(error.into());
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_select_thread(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = {
                    let view = view.borrow();
                    view.ids.get(row.max(0) as usize).copied()
                };
                let Some(id) = id else { return };
                let connected = {
                    let mut controller = controller.borrow_mut();
                    controller.select(id);
                    controller.connect(id)
                };
                if let Err(error) = connected {
                    ui.set_startup_notice(error.into());
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            ui.on_edit_thread(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = {
                    let view = view.borrow();
                    view.ids.get(row.max(0) as usize).copied()
                };
                let Some(id) = id else { return };
                let (title, agent, carry_available) = {
                    let controller = controller.borrow();
                    let Some(thread) = controller.thread(id) else {
                        return;
                    };
                    (
                        thread.title.clone(),
                        thread.agent,
                        thread.messages.iter().any(|message| {
                            matches!(message.kind, MessageKind::User | MessageKind::Agent)
                                && !message.text.trim().is_empty()
                        }),
                    )
                };
                let agent_names = edit_agent_names(&cfgs, agent);
                {
                    let mut view = view.borrow_mut();
                    view.edit_target = Some(id);
                    view.edit_desired_agent = None;
                }
                ui.set_edit_title(title.into());
                ui.set_edit_agents(ModelRc::new(VecModel::from(agent_names.clone())));
                ui.set_edit_agent_index(
                    agent_names
                        .iter()
                        .position(|name| name.as_str() == agent.display_name())
                        .map_or(-1, |index| index as i32),
                );
                ui.set_edit_carry_available(carry_available);
                ui.set_edit_carry(carry_available);
                ui.set_edit_busy(false);
                ui.set_edit_error("".into());
                ui.set_edit_hint(
                    "The current CLI stays active until the target session is ready.".into(),
                );
                ui.set_edit_open(true);
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_edit_close(move || {
                let Some(ui) = weak.upgrade() else { return };
                let target = view.borrow().edit_target;
                if target.is_some_and(|id| controller.borrow().cli_change_pending(id)) {
                    return;
                }
                if let Some(id) = target {
                    controller.borrow_mut().clear_cli_change_error(id);
                }
                close_edit(&ui, &mut view.borrow_mut());
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            ui.on_edit_submit(move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(id) = view.borrow().edit_target else {
                    return;
                };
                let title = ui.get_edit_title().to_string();
                if title.trim().is_empty() {
                    ui.set_edit_error("Enter a thread title.".into());
                    return;
                }
                let index = ui.get_edit_agent_index().max(0) as usize;
                let names = edit_agent_names(
                    &cfgs,
                    controller
                        .borrow()
                        .thread(id)
                        .map_or(AgentId::OpenCode, |thread| thread.agent),
                );
                let Some(agent) = edit_agent_at(
                    &names,
                    index,
                    controller
                        .borrow()
                        .thread(id)
                        .map_or(AgentId::OpenCode, |thread| thread.agent),
                    &cfgs,
                ) else {
                    ui.set_edit_error("Enable an agent in Settings before switching.".into());
                    return;
                };
                let carry = ui.get_edit_carry();
                view.borrow_mut().edit_desired_agent = Some(agent);
                let submission = submit_edit(&controller, id, title, agent, carry);
                match submission.result {
                    Ok(()) => {
                        ui.set_edit_busy(submission.pending);
                        ui.set_edit_error(submission.error.unwrap_or_default().into());
                        refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                    }
                    Err(error) => {
                        ui.set_edit_busy(false);
                        ui.set_edit_error(error.into());
                    }
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_delete_thread(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = {
                    let view = view.borrow();
                    view.ids.get(row.max(0) as usize).copied()
                };
                if let Some(id) = id {
                    controller.borrow_mut().delete(id);
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, cfgs) =
                (ui.as_weak(), controller.clone(), agent_configs.clone());
            ui.on_new_thread(move || {
                let Some(ui) = weak.upgrade() else { return };
                let (agent, default_agent, workspace) = {
                    let controller = controller.borrow();
                    (
                        new_thread_agent(&controller, &cfgs),
                        controller.ui_settings().default_agent,
                        new_thread_workspace(&controller),
                    )
                };
                let Some(agent) = agent else {
                    ui.set_new_thread_open(false);
                    ui.set_startup_notice(
                        "Enable an agent in Settings before creating a chat.".into(),
                    );
                    return;
                };
                let names = enabled_agent_names(&cfgs);
                ui.set_new_thread_agent_index(
                    names
                        .iter()
                        .position(|name| name.as_str() == agent.display_name())
                        .map_or(0, |index| index as i32),
                );
                ui.set_new_thread_default_index(
                    default_agent
                        .and_then(|default| {
                            names
                                .iter()
                                .position(|name| name.as_str() == default.display_name())
                        })
                        .map_or(-1, |index| index as i32),
                );
                ui.set_new_thread_default_agent(
                    default_agent
                        .map(|agent| agent.as_str())
                        .unwrap_or("")
                        .into(),
                );
                ui.set_new_thread_workspace(workspace.display().to_string().into());
                ui.set_new_thread_error("".into());
                ui.set_startup_notice("".into());
                ui.set_new_thread_open(true);
            });
        }

        {
            let weak = ui.as_weak();
            ui.on_new_thread_close(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_new_thread_open(false);
                }
            });
        }

        {
            let (weak, controller, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            ui.on_new_thread_submit(move || {
                let Some(ui) = weak.upgrade() else { return };
                let agent =
                    enabled_agent_at(&cfgs, ui.get_new_thread_agent_index().max(0) as usize);
                let Some(agent) = agent else {
                    ui.set_new_thread_open(false);
                    ui.set_startup_notice(
                        "Enable an agent in Settings before creating a chat.".into(),
                    );
                    return;
                };
                let workspace = ui.get_new_thread_workspace();
                if workspace.is_empty() {
                    ui.set_new_thread_error("Choose a workspace folder.".into());
                    return;
                }
                let path = std::path::Path::new(workspace.as_str());
                if !path.is_absolute() || !path.is_dir() {
                    ui.set_new_thread_error(
                        "Workspace must be an existing absolute directory.".into(),
                    );
                    return;
                }
                ui.set_new_thread_open(false);
                ui.set_new_thread_error("".into());
                let connected = {
                    let mut controller = controller.borrow_mut();
                    let id = controller.create_thread(agent, path.to_path_buf());
                    controller.connect(id)
                };
                if let Err(error) = connected {
                    ui.set_startup_notice(error.into());
                } else {
                    ui.set_startup_notice("".into());
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, cfgs) =
                (ui.as_weak(), controller.clone(), agent_configs.clone());
            ui.on_new_thread_set_default(move || {
                let Some(ui) = weak.upgrade() else { return };
                let index = ui.get_new_thread_agent_index().max(0) as usize;
                let Some(agent) = enabled_agent_at(&cfgs, index) else {
                    return;
                };
                let mut settings = controller.borrow().ui_settings().clone();
                settings.default_agent = Some(agent);
                controller.borrow_mut().set_ui_settings(settings);
                ui.set_new_thread_default_agent(agent.as_str().into());
                ui.set_new_thread_default_index(index as i32);
            });
        }

        {
            let (weak, controller, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            ui.on_import_from(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let Some(agent) = enabled_agent_at(&cfgs, row.max(0) as usize) else {
                    ui.set_startup_notice("Enable an agent in Settings before importing.".into());
                    return;
                };
                ui.set_import_scope(2);
                ui.set_import_folder("".into());
                let workspace = new_thread_workspace(&controller.borrow());
                ui.set_import_current_folder(workspace.to_string_lossy().as_ref().into());
                {
                    let mut view = view.borrow_mut();
                    view.import_open = true;
                    view.import_agent = Some(agent);
                }
                restart_import(&ui, &mut controller.borrow_mut(), agent);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_import_close(move || {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut view = view.borrow_mut();
                    view.import_open = false;
                    view.import_agent = None;
                }
                controller.borrow_mut().close_import();
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_import_more(move || {
                let Some(ui) = weak.upgrade() else { return };
                controller.borrow_mut().import_more();
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_import_select(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let result = controller.borrow_mut().select_import(row.max(0) as usize);
                match result {
                    Ok(_) => {
                        let mut view = view.borrow_mut();
                        view.import_open = false;
                        view.import_agent = None;
                    }
                    Err(error) => ui.set_startup_notice(error.into()),
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            let reload = move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(agent) = view.borrow().import_agent else {
                    return;
                };
                restart_import(&ui, &mut controller.borrow_mut(), agent);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            };
            ui.on_import_retry(reload.clone());
            ui.on_import_scope_changed(reload);
        }

        {
            let (weak, controller, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            ui.on_fork(move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(id) = current_thread(&ui, &view.borrow()) else {
                    return;
                };
                let anchors = controller.borrow().fork_anchors(id);
                if anchors.is_empty() {
                    ui.set_startup_notice("Finish a turn with this chat before forking it.".into());
                    return;
                }
                let (title, agent) = {
                    let controller = controller.borrow();
                    let Some(thread) = controller.thread(id) else {
                        return;
                    };
                    (thread.title.clone(), thread.agent)
                };
                ui.set_startup_notice("".into());
                ui.set_fork_title(format!("{title} (fork)").into());
                ui.set_fork_agents(ModelRc::new(VecModel::from(enabled_agent_names(&cfgs))));
                ui.set_fork_agent_index(enabled_agent_index(&cfgs, agent));
                ui.set_fork_anchors(ModelRc::new(VecModel::from(
                    anchors
                        .iter()
                        .map(|anchor| SharedString::from(anchor.label.clone()))
                        .collect::<Vec<_>>(),
                )));
                ui.set_fork_anchor_index(anchors.len() as i32 - 1);
                ui.set_fork_busy(false);
                ui.set_fork_error("".into());
                {
                    let mut view = view.borrow_mut();
                    view.fork_parent = Some(id);
                    view.fork_anchor_ids = anchors.iter().map(|anchor| anchor.id).collect();
                }
                ui.set_fork_open(true);
            });
        }

        {
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_fork_close(move || {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut view = view.borrow_mut();
                    view.fork_parent = None;
                    view.fork_anchor_ids.clear();
                }
                ui.set_fork_open(false);
                ui.set_fork_error("".into());
                ui.set_fork_busy(false);
            });
        }

        {
            let (weak, controller, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            ui.on_fork_submit(move || {
                let Some(ui) = weak.upgrade() else { return };
                let (parent, anchor) = {
                    let view = view.borrow();
                    let Some(parent) = view.fork_parent else {
                        return;
                    };
                    let index = ui.get_fork_anchor_index().max(0) as usize;
                    let Some(anchor) = view.fork_anchor_ids.get(index).copied() else {
                        ui.set_fork_error("Choose a completed turn to fork from.".into());
                        return;
                    };
                    (parent, anchor)
                };
                let Some(agent) =
                    enabled_agent_at(&cfgs, ui.get_fork_agent_index().max(0) as usize)
                else {
                    ui.set_fork_error("Enable an agent in Settings before forking.".into());
                    return;
                };
                let title = ui.get_fork_title().to_string();
                // Keep the mutable borrow out of the match scrutinee; `refresh`
                // borrows the controller again in the success arm.
                let result = controller.borrow_mut().fork(parent, title, agent, anchor);
                match result {
                    Ok(_) => {
                        {
                            let mut view = view.borrow_mut();
                            view.fork_parent = None;
                            view.fork_anchor_ids.clear();
                        }
                        ui.set_fork_open(false);
                        ui.set_fork_error("".into());
                        refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                    }
                    Err(error) => {
                        ui.set_fork_busy(false);
                        ui.set_fork_error(error.into());
                    }
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_compact(move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(id) = current_thread(&ui, &view.borrow()) else {
                    return;
                };
                let result = controller.borrow_mut().compact(id);
                if let Err(error) = result {
                    ui.set_startup_notice(error.into());
                } else {
                    ui.set_startup_notice("".into());
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_send(move |text| -> bool {
                let Some(ui) = weak.upgrade() else {
                    return false;
                };
                let Some(id) = current_thread(&ui, &view.borrow()) else {
                    return false;
                };
                let result = controller.borrow_mut().send_checked(id, text.to_string());
                match result {
                    Ok(true) => {
                        ui.set_startup_notice("".into());
                    }
                    Ok(false) => return false,
                    Err(error) => {
                        ui.set_startup_notice(error.to_string().into());
                        refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                        return false;
                    }
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                true
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_stop(move || {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                if let Some(id) = id {
                    controller.borrow_mut().stop(id);
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_queue_send_now(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
                if let (Some(id), Some(entry)) = (id, entry) {
                    controller.borrow_mut().send_now(id, entry);
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_queue_cancel(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
                if let (Some(id), Some(entry)) = (id, entry) {
                    controller.borrow_mut().remove_queue(id, entry);
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_queue_edit(move |row, text| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
                if let (Some(id), Some(entry)) = (id, entry) {
                    controller
                        .borrow_mut()
                        .edit_queue(id, entry, text.to_string());
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_permission_choice(move |index| {
                let Some(ui) = weak.upgrade() else { return };
                let permission = view.borrow().permission;
                if let Some(permission) = permission {
                    controller
                        .borrow_mut()
                        .resolve_permission(permission, Some(index.max(0) as usize));
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_permission_cancel(move || {
                let Some(ui) = weak.upgrade() else { return };
                let permission = view.borrow().permission;
                if let Some(permission) = permission {
                    controller.borrow_mut().resolve_permission(permission, None);
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_config_select(move |option, value| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let Some(id) = id else { return };
                if controller.borrow_mut().configure(
                    id,
                    option.as_str(),
                    ConfigSelection::Value(value.to_string()),
                ) {
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_config_toggle(move |option, on| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let Some(id) = id else { return };
                if controller.borrow_mut().configure(
                    id,
                    option.as_str(),
                    ConfigSelection::Boolean(on),
                ) {
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let view = view.clone();
            ui.on_transcript_toggle_expanded(move |row, kind, expanded| {
                view.borrow().transcript.toggle_expansion(
                    row.max(0) as usize,
                    kind.as_str(),
                    expanded,
                );
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_workspace_updated(move |path| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let Some(id) = id else { return };
                let path = std::path::Path::new(path.as_str());
                if !path.is_dir() {
                    ui.set_workspace_error("Choose an existing workspace folder.".into());
                    return;
                }
                let result = controller.borrow_mut().set_workspace(id, path.to_owned());
                // See `fork`: the refresh below must not run under the mutation borrow.
                match result {
                    Ok(()) => {
                        ui.set_workspace_error("".into());
                        refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                    }
                    Err(error) => ui.set_workspace_error(error.into()),
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_refresh_diff(move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(id) = current_thread(&ui, &view.borrow()) else {
                    return;
                };
                controller.borrow_mut().refresh_diff(id);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.global::<Settings>().on_settings_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                let mut controller = controller.borrow_mut();
                let settings = current_ui_settings(&ui, controller.ui_settings());
                controller.set_ui_settings(settings);
                view.borrow_mut().thread_list.sync(
                    &ui,
                    controller.threads(),
                    controller.ui_settings(),
                );
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_thread_search_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                let controller = controller.borrow();
                view.borrow_mut().thread_list.sync(
                    &ui,
                    controller.threads(),
                    controller.ui_settings(),
                );
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_thread_group_collapsed(move |key, collapsed| {
                let Some(ui) = weak.upgrade() else { return };
                let mut controller = controller.borrow_mut();
                let mut settings = controller.ui_settings().clone();
                if collapsed {
                    settings.collapsed_thread_groups.insert(key.to_string());
                } else {
                    settings.collapsed_thread_groups.remove(key.as_str());
                }
                controller.set_ui_settings(settings);
                view.borrow_mut().thread_list.sync(
                    &ui,
                    controller.threads(),
                    controller.ui_settings(),
                );
            });
        }
        {
            let (weak, controller) = (ui.as_weak(), controller.clone());
            ui.on_layout_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                let mut controller = controller.borrow_mut();
                let settings = current_ui_settings(&ui, controller.ui_settings());
                controller.set_ui_settings(settings);
            });
        }
        {
            let (weak, controller) = (ui.as_weak(), controller.clone());
            ui.global::<Theme>().on_theme_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                let mut controller = controller.borrow_mut();
                let settings = current_ui_settings(&ui, controller.ui_settings());
                controller.set_ui_settings(settings);
            });
        }

        {
            let (weak, cfgs, controller) =
                (ui.as_weak(), agent_configs.clone(), controller.clone());
            let checks = agent_checks.clone();
            ui.on_agent_edited(move |i, field, value| {
                let i = i as usize;
                let Some(mut a) = cfgs.row_data(i) else {
                    return;
                };
                match field.as_str() {
                    "enabled" => a.enabled = value == "1",
                    "command" => a.command = value,
                    "args" => a.args = value,
                    "env" => a.env = value,
                    _ => return,
                }
                *checks.borrow_mut().entry(i).or_insert(0) += 1;
                detect_agent(&mut a);
                controller.borrow_mut().upsert_agent_setting(AgentSetting {
                    id: a.id.to_string(),
                    enabled: a.enabled,
                    command: a.command.to_string(),
                    args: a.args.to_string(),
                    env: a.env.to_string(),
                });
                cfgs.set_row_data(i, a);
                if let Some(ui) = weak.upgrade() {
                    sync_enabled_agents(&ui, &cfgs);
                }
            });
        }

        {
            let cfgs = agent_configs.clone();
            let checks = agent_checks.clone();
            let results = agent_check_result.clone();
            ui.on_agent_test(move |i| {
                let i = i as usize;
                let Some(mut config) = cfgs.row_data(i) else {
                    return;
                };
                let revision = {
                    let mut checks = checks.borrow_mut();
                    let revision = checks.entry(i).or_insert(0);
                    *revision += 1;
                    *revision
                };
                config.status = "checking".into();
                config.detail = "Running the ACP initialize handshake...".into();
                cfgs.set_row_data(i, config.clone());
                let command = config.command.to_string();
                let args = config.args.to_string();
                let env = config.env.to_string();
                let slot = results.clone();
                std::thread::spawn(move || {
                    let result =
                        agents::check_fields(&command, &args, &env, Duration::from_secs(8));
                    if let Ok(mut pending) = slot.lock() {
                        pending.push(AgentCheckOutcome {
                            row: i,
                            revision,
                            result,
                        });
                    }
                });
            });
        }

        {
            let cfgs = agent_configs.clone();
            let controller = controller.clone();
            ui.on_agent_install(move |i| {
                let i = i as usize;
                let Some(mut config) = cfgs.row_data(i) else {
                    return;
                };
                let Some(agent) = agent_from_config(&config) else {
                    config.install_status = "failed".into();
                    config.install_detail = "This agent has no managed package.".into();
                    cfgs.set_row_data(i, config);
                    return;
                };
                let result = {
                    let mut controller = controller.borrow_mut();
                    if matches!(
                        config.install_status.as_str(),
                        "downloading" | "verifying" | "installing" | "checking"
                    ) {
                        controller.cancel_managed_install(agent)
                    } else {
                        controller.start_managed_install(agent)
                    }
                };
                match result {
                    Ok(status) => apply_managed_status(&mut config, &status),
                    Err(error) => {
                        config.install_status = "failed".into();
                        config.install_detail = error.into();
                    }
                }
                cfgs.set_row_data(i, config);
            });
        }

        {
            let cfgs = agent_configs.clone();
            ui.on_agents_rescan(move || {
                for i in 0..cfgs.row_count() {
                    if let Some(mut a) = cfgs.row_data(i) {
                        detect_agent(&mut a);
                        cfgs.set_row_data(i, a);
                    }
                }
            });
        }

        {
            let (weak, controller, view, api) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                Rc::downgrade(&api),
            );
            ui.on_terminal_group_toggled(move |group, enabled| {
                let Some(api) = api.upgrade() else { return };
                let result = {
                    let controller = controller.borrow();
                    let mut api = api.borrow_mut();
                    api.as_mut().map_or_else(
                        || Err("The local host is not running.".to_owned()),
                        |server| server.set_terminal_group(&controller, group.as_str(), enabled),
                    )
                };
                let Some(ui) = weak.upgrade() else { return };
                let mut view = view.borrow_mut();
                match result {
                    Ok(()) => view.terminal_error.clear(),
                    Err(error) => view.terminal_error = error,
                }
                sync_terminal_policy(&ui, api.borrow().as_ref(), &mut view);
            });
        }

        {
            let (weak, controller, view, api) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                Rc::downgrade(&api),
            );
            ui.on_terminal_action_toggled(move |action, enabled| {
                let Some(api) = api.upgrade() else { return };
                let result = {
                    let controller = controller.borrow();
                    let mut api = api.borrow_mut();
                    api.as_mut().map_or_else(
                        || Err("The local host is not running.".to_owned()),
                        |server| server.set_terminal_action(&controller, action.as_str(), enabled),
                    )
                };
                let Some(ui) = weak.upgrade() else { return };
                let mut view = view.borrow_mut();
                match result {
                    Ok(()) => view.terminal_error.clear(),
                    Err(error) => view.terminal_error = error,
                }
                sync_terminal_policy(&ui, api.borrow().as_ref(), &mut view);
            });
        }

        {
            let (weak, view, api) = (ui.as_weak(), view.clone(), Rc::downgrade(&api));
            ui.on_terminal_group_expanded(move |group, expanded| {
                let Some(ui) = weak.upgrade() else { return };
                let Some(api) = api.upgrade() else { return };
                let mut view = view.borrow_mut();
                if expanded {
                    view.terminal_expanded.insert(group.to_string());
                } else {
                    view.terminal_expanded.remove(group.as_str());
                }
                rebuild_terminal_policy(&ui, api.borrow().as_ref(), &mut view);
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_install(move |source| {
                let Some(ui) = weak.upgrade() else { return };
                if source.trim().is_empty() {
                    let mut view = view.borrow_mut();
                    view.plugin_error = "Choose a package folder or archive first.".into();
                    refresh(&ui, &controller.borrow(), &mut view);
                    return;
                }
                enqueue_plugin_action(&ui, &view, PluginAction::Install(source.to_string()));
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_inspect_source(move |source| {
                let Some(ui) = weak.upgrade() else { return };
                if source.trim().is_empty() {
                    let mut view = view.borrow_mut();
                    view.plugin_error = "Choose a package folder or archive first.".into();
                    refresh(&ui, &controller.borrow(), &mut view);
                    return;
                }
                enqueue_plugin_action(&ui, &view, PluginAction::InspectSource(source.to_string()));
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_refresh(move || {
                let Some(ui) = weak.upgrade() else { return };
                enqueue_plugin_action(&ui, &view, PluginAction::Refresh);
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_enable(move |id| {
                let Some(ui) = weak.upgrade() else { return };
                enqueue_plugin_action(&ui, &view, PluginAction::Enable(id.to_string()));
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_disable(move |id| {
                let Some(ui) = weak.upgrade() else { return };
                enqueue_plugin_action(&ui, &view, PluginAction::Disable(id.to_string()));
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_configure(move |id, settings| {
                let Some(ui) = weak.upgrade() else { return };
                enqueue_plugin_action(
                    &ui,
                    &view,
                    PluginAction::Configure(id.to_string(), settings.to_string()),
                );
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_request_update(move |id, source| {
                let Some(ui) = weak.upgrade() else { return };
                if source.trim().is_empty() {
                    let mut view = view.borrow_mut();
                    view.plugin_error = "Choose a folder or archive for the update.".into();
                    refresh(&ui, &controller.borrow(), &mut view);
                    return;
                }
                {
                    let mut view = view.borrow_mut();
                    view.plugin_confirm = Some(PluginConfirm::Update {
                        id: id.to_string(),
                        source: source.to_string(),
                        accept: false,
                    });
                    view.plugin_error.clear();
                    view.plugin_notice.clear();
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_request_uninstall(move |id| {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut view = view.borrow_mut();
                    view.plugin_confirm = Some(PluginConfirm::Uninstall(id.to_string()));
                    view.plugin_error.clear();
                    view.plugin_notice.clear();
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_confirm(move || {
                let Some(ui) = weak.upgrade() else { return };
                let action = {
                    let mut view = view.borrow_mut();
                    match view.plugin_confirm.take() {
                        Some(PluginConfirm::Uninstall(id)) => Some(PluginAction::Uninstall(id)),
                        Some(PluginConfirm::Update { id, source, accept }) => {
                            Some(PluginAction::Update { id, source, accept })
                        }
                        None => None,
                    }
                };
                if let Some(action) = action {
                    enqueue_plugin_action(&ui, &view, action);
                }
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_cancel_confirm(move || {
                let Some(ui) = weak.upgrade() else { return };
                view.borrow_mut().plugin_confirm = None;
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_open_view(move |id| {
                let Some(ui) = weak.upgrade() else { return };
                enqueue_plugin_action(&ui, &view, PluginAction::OpenView(id.to_string()));
            });
        }
        {
            let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_run_command(move |plugin, contribution| {
                let Some(ui) = weak.upgrade() else { return };
                enqueue_plugin_action(
                    &ui,
                    &view,
                    PluginAction::InvokeCommand {
                        plugin: plugin.to_string(),
                        contribution: contribution.to_string(),
                    },
                );
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_view_close(move || {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut view = view.borrow_mut();
                    view.plugin_view_open = false;
                    view.plugin_view_id = None;
                    ui_close_plugin_view(&mut view);
                    ui.set_plugin_view_open(false);
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_view_send(move |message| {
                let Some(ui) = weak.upgrade() else { return };
                let view_id = view.borrow().plugin_view_id.clone();
                let Some(view_id) = view_id else {
                    let mut view = view.borrow_mut();
                    view.plugin_view_error = "No plugin view is open.".into();
                    refresh(&ui, &controller.borrow(), &mut view);
                    return;
                };
                enqueue_plugin_action(
                    &ui,
                    &view,
                    PluginAction::SendView {
                        view: view_id,
                        message: message.to_string(),
                    },
                );
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_plugin_view_browse(move || {
                let Some(ui) = weak.upgrade() else { return };
                let result = {
                    let url = view.borrow().plugin_view_url.clone();
                    if url.is_empty() {
                        Err("This view has no external browser URL.".to_owned())
                    } else {
                        crate::browser::open_external_url(&url)
                    }
                };
                let mut view = view.borrow_mut();
                match result {
                    Ok(()) => view.plugin_view_error.clear(),
                    Err(error) => view.plugin_view_error = error,
                }
                refresh(&ui, &controller.borrow(), &mut view);
            });
        }

        let plugin_timer = Timer::default();
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            plugin_timer.start(TimerMode::Repeated, Duration::from_millis(25), move || {
                if !run_pending_plugin_action(&controller, &view) {
                    return;
                }
                if let Some(ui) = weak.upgrade() {
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        let poll_timer = Timer::default();
        {
            let (weak, controller, view, api) =
                (ui.as_weak(), controller.clone(), view.clone(), api.clone());
            let cfgs = agent_configs.clone();
            poll_timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
                let mut changed = {
                    let mut controller = controller.borrow_mut();
                    view.borrow_mut().git.refresh_workspace(&mut controller) | controller.poll()
                };
                changed |= run_pending_plugin_action(&controller, &view);
                let (api_changed, stopped) = service_api(&api, &controller);
                changed |= api_changed;
                if stopped {
                    let _ = slint::quit_event_loop();
                    return;
                }
                if changed {
                    sync_managed_configs(&cfgs, &controller.borrow());
                }
                if let Some(ui) = weak.upgrade() {
                    let controller = controller.borrow();
                    let mut view = view.borrow_mut();
                    if changed {
                        refresh(&ui, &controller, &mut view);
                    } else {
                        view.git.sync(&ui, &controller);
                    }
                    sync_terminal_policy(&ui, api.borrow().as_ref(), &mut view);
                }
            });
        }

        let save_timer = Timer::default();
        {
            let controller = controller.clone();
            save_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
                if let Err(error) = save_if_dirty(&controller) {
                    eprintln!("[store] {error}");
                }
            });
        }

        Self {
            controller,
            view,
            agent_configs,
            api,
            _check_timer: check_timer,
            _plugin_timer: plugin_timer,
            _poll_timer: poll_timer,
            _save_timer: save_timer,
        }
    }

    /// Applies pending controller events and refreshes the window models.
    pub fn pump(&self, ui: &AppWindow) -> bool {
        let mut changed = {
            let mut controller = self.controller.borrow_mut();
            self.view
                .borrow_mut()
                .git
                .refresh_workspace(&mut controller)
                | controller.poll()
        };
        changed |= run_pending_plugin_action(&self.controller, &self.view);
        let (api_changed, stopped) = service_api(&self.api, &self.controller);
        changed |= api_changed;
        if stopped {
            let _ = slint::quit_event_loop();
        }
        let controller = self.controller.borrow();
        if changed {
            sync_managed_configs(&self.agent_configs, &controller);
        }
        let mut view = self.view.borrow_mut();
        if changed {
            refresh(ui, &controller, &mut view);
        } else {
            view.git.sync(ui, &controller);
        }
        sync_terminal_policy(ui, self.api.borrow().as_ref(), &mut view);
        changed
    }

    /// Refreshes the window models from the current controller state.
    pub fn refresh(&self, ui: &AppWindow) {
        let controller = self.controller.borrow();
        let mut view = self.view.borrow_mut();
        refresh(ui, &controller, &mut view);
        sync_terminal_policy(ui, self.api.borrow().as_ref(), &mut view);
    }

    /// Saves controller changes when there are any.
    pub fn save(&self) -> Result<bool, crate::store::StoreError> {
        save_if_dirty(&self.controller)
    }

    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.api
            .borrow()
            .as_ref()
            .is_some_and(ApiServer::shutdown_requested)
    }
}

/// Serves one API poll. After a shutdown request it stops servicing requests
/// but keeps the host object, profile lock and owner token alive until the
/// state owner has saved and shut down.
fn service_api(api: &Shared<Option<ApiServer>>, controller: &Shared<Controller>) -> (bool, bool) {
    let mut api = api.borrow_mut();
    let Some(server) = api.as_mut() else {
        return (false, false);
    };
    if server.shutdown_requested() {
        return (false, true);
    }
    let mut controller = controller.borrow_mut();
    let changed = server.poll(&mut controller);
    // Publishing is revision-gated, so this also forwards changes applied by
    // controller polls and by the desktop itself, not only API requests.
    server.publish(&controller);
    let stopped = server.shutdown_requested();
    drop(controller);
    (changed, stopped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_snapshots_compare_stable_ids_and_text() {
        let queue = Queued {
            id: "queue-1".into(),
            text: "one".into(),
        };
        let other = Queued {
            id: "queue-2".into(),
            text: "two".into(),
        };
        let model = VecModel::default();
        assert!(queue_matches(&model, &[]));
        model.set_vec(vec![queue.clone(), other.clone()]);
        assert!(queue_matches(&model, &[queue.clone(), other.clone()]));
        assert!(!queue_matches(&model, &[other.clone(), queue.clone()]));
        assert!(!queue_matches(
            &model,
            &[
                queue,
                Queued {
                    id: "queue-2".into(),
                    text: "edited".into(),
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
            slint::StyledText::from_markdown("**Текст**: текст.")
                .expect("supported inline Markdown")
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
    fn tool_details_include_complete_raw_input_output_and_content() {
        let mut message = Message::new(
            crate::domain::MessageId::new(2),
            None,
            MessageKind::Tool,
            "first line\nsecond line".into(),
        );
        message.tool = Some(crate::domain::ToolState {
            title: "Run a command".into(),
            status: ToolStatus::Completed,
            raw_input: Some("{\"command\":\"printf hello\"}".into()),
            raw_output: Some("raw output\nwithout truncation".into()),
        });
        let item = chat_item(&message);
        assert_eq!(
            item.tool_details,
            "Input\n{\"command\":\"printf hello\"}\n\nRaw output\nraw output\nwithout truncation\n\nContent\nfirst line\nsecond line"
        );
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
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/03-live-chat");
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

        controller.borrow_mut().test_edit_transcript(
            thread,
            MessageId::new(2),
            "**second streamed**",
        );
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
                        format!(
                            "**block {index}**\n\n- wrapped content that is long enough to parse"
                        ),
                    ),
                    1 => transcript_message(
                        id,
                        MessageKind::Thinking,
                        format!("reasoning {index}\nwith a second line"),
                    ),
                    _ => {
                        let mut message = transcript_message(
                            id,
                            MessageKind::Tool,
                            format!("tool output {index}"),
                        );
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
}

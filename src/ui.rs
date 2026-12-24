use crate::agents::AgentId;
#[cfg(unix)]
use crate::api::HostStartError;
use crate::api::{ApiServer, Profile};
use crate::app::{
    ConfigControl, ConfigSelection, Controller, DiffSnapshot, ImportRowMark, PermissionId,
    SessionConfigState, WorkspaceTarget,
};
use crate::domain::{MessageKind, MessageOrigin, QueueEntry, QueuedPeerMetadata, ThreadId, TurnId};
use crate::store::{
    MAX_MAX_SUBAGENTS, MIN_MAX_SUBAGENTS, ThreadListSettings, ThreadSortBy,
    UiSettings,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

slint::include_modules!();

mod adapter_updates;
mod approvals;
mod attachment_preview;
mod chat_permissions;
mod connectors;
use connectors::{
    agent_defaults, choice_names, choices, enabled_agent_at, sync_configs, sync_enabled_agents,
};
mod draft;
mod diff_browser;
mod diff_actions;
mod diff_syntax;
mod project_settings;
mod fonts;
mod git_panel;
mod markdown_selection;
mod mcp_connections;
mod message_select;
mod screenshots;
mod search;
mod scripts;
pub(crate) mod shortcuts;
mod skills;
mod terminal;
mod thread_list;
mod transcript;
mod transcript_scroll;
pub use transcript::TranscriptModel;
mod voice;
pub(crate) mod wheel;

const CHAT_CONNECTION_DELAY: Duration = Duration::from_millis(120);
/// Leaves time to paint the new selection and the loader before a slow layout.
const TRANSCRIPT_LOAD_DELAY: Duration = Duration::from_millis(50);

pub struct ViewState {
    ids: Vec<ThreadId>,
    current: Option<ThreadId>,
    pending_connection: Option<(ThreadId, Instant)>,
    /// When to lay out the messages of a just selected chat that opens slowly.
    pending_transcript: Option<Instant>,
    child_confirm: Option<PendingChildSend>,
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
    workspace_problem: Option<(WorkspaceTarget, std::path::PathBuf)>,
    import_open: bool,
    import_agent: Option<AgentId>,
    edit_target: Option<ThreadId>,
    edit_desired_agent: Option<AgentId>,
    edit_connectors: Vec<AgentId>,
    fork_parent: Option<ThreadId>,
    fork_anchor_ids: Vec<TurnId>,
    fork_connectors: Vec<AgentId>,
    diff_key: Option<(std::path::PathBuf, u64)>,
    diff_files: Rc<VecModel<DiffFile>>,
    diff_syntax: Option<diff_syntax::Job>,
    diff_browser: diff_browser::DiffBrowser,
    mcp_connections: mcp_connections::View,
    git: git_panel::GitPanel,
    threads: Rc<VecModel<Thread>>,
    thread_list: thread_list::ThreadList,
    transcript: Rc<TranscriptModel>,
    message_select: Rc<RefCell<message_select::MessageSelect>>,
    queue: Rc<VecModel<Queued>>,
    drafts: HashMap<ThreadId, draft::Draft>,
    paste_dir: Option<std::path::PathBuf>,
    draft_attachments: Rc<VecModel<DraftAttachment>>,
    import_rows: Rc<VecModel<ImportRow>>,
    terminal: terminal::TerminalUi,
    approvals: approvals::ApprovalUi,
    scripts: scripts::ScriptUi,
    voice: voice::VoiceUi,
    skill_ui: skills::SkillsUi,
}

pub(super) struct PendingChildSend {
    pub thread: ThreadId,
    pub text: String,
}

impl ViewState {
    fn connect_selected(&mut self, controller: &mut Controller) -> bool {
        let Some((id, due)) = self.pending_connection else {
            return false;
        };
        if Instant::now() < due {
            return false;
        }
        self.pending_connection = None;
        if controller.selection() != Some(id) {
            return false;
        }
        if let Err(error) = controller.connect(id) {
            controller.report_connect_error(id, &error);
        }
        true
    }

    /// A diff is not reused when the user left the window or has a shell open,
    /// because files may change there without a turn or a Git action.
    fn watch_outside_changes(&self, controller: &mut Controller, window_active: bool) {
        if !window_active
            || self.terminal.open_folders().any(|folder| controller.selected_diff_covers(folder))
        {
            controller.expect_outside_changes();
        }
    }

    fn transcript_due(&self) -> bool {
        self.pending_transcript.is_some_and(|due| Instant::now() >= due)
    }

    pub(super) fn sync_diff_browser(&mut self, ui: &AppWindow) {
        if let Some(job) = &mut self.diff_syntax {
            job.apply();
        }
        let revision = self.diff_key.as_ref().map_or(0, |(_, revision)| *revision);
        let workspace = self.workspace.as_ref().map(|(_, path)| path.as_path());
        self.diff_browser.sync(ui, workspace, revision);
    }

    fn new(controller: &Shared<Controller>) -> Self {
        Self {
            ids: Vec::new(),
            current: None,
            pending_connection: None,
            pending_transcript: None,
            child_confirm: None,
            permission: None,
            shown_permission: None,
            permission_title: String::new(),
            permission_options: Vec::new(),
            shown_thread: None,
            config_thread: None,
            config: SessionConfigState::default(),
            workspace: None,
            workspace_problem: None,
            import_open: false,
            import_agent: None,
            edit_target: None,
            edit_desired_agent: None,
            edit_connectors: Vec::new(),
            fork_parent: None,
            fork_anchor_ids: Vec::new(),
            fork_connectors: Vec::new(),
            diff_key: None,
            diff_files: Rc::new(VecModel::default()),
            diff_syntax: None,
            diff_browser: diff_browser::DiffBrowser::default(),
            mcp_connections: mcp_connections::View::default(),
            git: git_panel::GitPanel::default(),
            threads: Rc::new(VecModel::default()),
            thread_list: thread_list::ThreadList::default(),
            transcript: Rc::new(TranscriptModel::new(controller)),
            message_select: Rc::new(RefCell::new(message_select::MessageSelect::default())),
            queue: Rc::new(VecModel::default()),
            drafts: HashMap::new(),
            paste_dir: None,
            draft_attachments: Rc::new(VecModel::default()),
            import_rows: Rc::new(VecModel::default()),
            terminal: terminal::TerminalUi::new(),
            approvals: approvals::ApprovalUi::default(),
            scripts: scripts::ScriptUi::default(),
            voice: voice::VoiceUi::new(),
            skill_ui: skills::SkillsUi::new(),
        }
    }
}

pub type Shared<T> = Rc<RefCell<T>>;

fn thread_row(
    thread: &crate::domain::Thread,
    state: &str,
    agent_name: &str,
    needs_approval: bool,
) -> Thread {
    Thread {
        id: thread.id.to_string().into(),
        title: thread.title.clone().into(),
        agent: agent_name.into(),
        agent_id: thread.agent.as_str().as_ref().into(),
        agent_template: thread.agent.display_name().into(),
        time: "".into(),
        running: matches!(state, "running" | "cancelling"),
        subagent: thread.subagent.is_some(),
        has_active_subagents: false,
        subagents_running: false,
        direct_child_count: 0,
        running_direct_child_count: 0,
        stopped_by: thread
            .subagent
            .as_ref()
            .and_then(|subagent| subagent.stopped_by)
            .map(|by| match by {
                crate::domain::StoppedBy::User => "user",
                crate::domain::StoppedBy::Agent => "agent",
            })
            .unwrap_or_default()
            .into(),
        workspace_editable: thread.subagent.is_none() && thread.active_segment.is_none(),
        state: state.into(),
        needs_approval,
    }
}

fn workspace_file(file: &crate::git_diff::DiffFile) -> DiffFile {
    diff_file(file, diff_syntax::highlight(file))
}

fn diff_file(file: &crate::git_diff::DiffFile, syntax: Vec<Vec<DiffToken>>) -> DiffFile {
    let mut syntax = syntax.into_iter();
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
            tokens: ModelRc::new(VecModel::from(syntax.next().unwrap_or_default())),
        })
        .collect::<Vec<_>>();
    DiffFile {
        path: file.path.clone().into(),
        added: file.added as i32,
        removed: file.removed as i32,
        body: file.body.clone().into(),
        lines: ModelRc::new(VecModel::from(lines)),
        collapsed: false,
        ..Default::default()
    }
}

fn update_diff_files(model: &VecModel<DiffFile>, files: Vec<DiffFile>) {
    let file_count = files.len();
    // Resetting the model discards the sections while the scroll extent is live.
    for (index, mut file) in files.into_iter().enumerate() {
        if let Some(previous) = model.row_data(index) {
            if file.path == previous.path && same_lines(&file.lines, &previous.lines) {
                file.lines = previous.lines.clone();
            }
            if file != previous {
                model.set_row_data(index, file);
            }
        } else {
            model.push(file);
        }
    }
    while model.row_count() > file_count {
        model.remove(model.row_count() - 1);
    }
}

/// Compares the diff itself. Token models differ by identity, so equal lines
/// keep the colors they already have.
fn same_lines(left: &ModelRc<DiffLine>, right: &ModelRc<DiffLine>) -> bool {
    left.row_count() == right.row_count()
        && left.iter().zip(right.iter()).all(|(left, right)| {
            left.kind == right.kind
                && left.old_no == right.old_no
                && left.new_no == right.new_no
                && left.text == right.text
        })
}

fn diff_status(snapshot: Option<&DiffSnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "Select a thread to see changes".to_owned();
    };
    if let Some(error) = &snapshot.error {
        return error.clone();
    }
    if snapshot.loading && snapshot.read_at.is_none() {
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

/// How old the shown diff is, so a reused one never passes for a new one.
fn diff_age(snapshot: Option<&DiffSnapshot>, now: chrono::DateTime<chrono::Local>) -> String {
    match snapshot.and_then(|snapshot| snapshot.read_at.map(|at| (at, snapshot.loading))) {
        Some((_, true)) => "updating…".to_owned(),
        Some((at, false)) => checked_at(at, now),
        None => String::new(),
    }
}

fn checked_at(at: chrono::DateTime<chrono::Local>, now: chrono::DateTime<chrono::Local>) -> String {
    let format = if at.date_naive() == now.date_naive() { "checked %H:%M" } else { "checked %b %-d %H:%M" };
    at.format(format).to_string()
}

fn import_age(
    timestamp: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> (String, Option<chrono::DateTime<chrono::FixedOffset>>) {
    let Ok(updated) = chrono::DateTime::parse_from_rfc3339(timestamp) else {
        return (timestamp.to_owned(), None);
    };
    let elapsed = now.signed_duration_since(updated);
    let (count, unit) = if elapsed.num_minutes() < 1 {
        return ("just now".to_owned(), Some(updated));
    } else if elapsed.num_hours() < 1 {
        (elapsed.num_minutes(), "minute")
    } else if elapsed.num_days() < 1 {
        (elapsed.num_hours(), "hour")
    } else {
        (elapsed.num_days(), "day")
    };
    let suffix = if count == 1 { "" } else { "s" };
    (format!("{count} {unit}{suffix} ago"), Some(updated))
}

fn import_row(
    session: &crate::app::ImportSession,
    agent_name: &str,
    now: chrono::DateTime<chrono::Utc>,
    mark: &ImportRowMark,
) -> ImportRow {
    let (age, updated) = import_age(session.updated_at.as_deref().unwrap_or_default(), now);
    ImportRow {
        id: session.session_id.clone().into(),
        title: session.display_title().into(),
        workspace: session.workspace.display().to_string().into(),
        updated: age.into(),
        updated_local: updated
            .map(|date| {
                date.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S%.f %:z")
                    .to_string()
            })
            .unwrap_or_default()
            .into(),
        agent: agent_name.into(),
        selected: mark.selected,
        imported: mark.imported,
        opening: mark.opening,
        error: mark.error.clone().unwrap_or_default().into(),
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

fn set_text_clipboard(ui: &AppWindow, text: &str, clipboard: i_slint_core::platform::Clipboard) {
    use i_slint_core::window::WindowInner;
    #[cfg(target_os = "linux")]
    use slint::winit_030::WinitWindowAccessor;

    if text.is_empty() {
        return;
    }
    let window = WindowInner::from_pub(ui.window());
    #[cfg(target_os = "linux")]
    if matches!(
        clipboard,
        i_slint_core::platform::Clipboard::DefaultClipboard
    ) && std::env::var_os("WAYLAND_DISPLAY").is_some()
        && ui.window().has_winit_window()
        && let Ok(mut native) = arboard::Clipboard::new()
        && native.set_text(text).is_ok()
    {
        // Use the same selection provider that reads file and image offers.
        return;
    }
    window
        .context()
        .platform()
        .set_clipboard_text(text, clipboard);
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
            .all(|(index, row)| model.row_data(index).is_some_and(|current| current == *row))
}

fn queue_row(entry: &QueueEntry, metadata: Option<&QueuedPeerMetadata>, can_steer: bool) -> Queued {
    let agent_origin = metadata.and_then(|metadata| match metadata.origin.as_ref() {
        Some(MessageOrigin::Agent {
            thread,
            title,
            role,
            agent,
        }) => Some((
            title.clone(),
            format!("#{}", thread.get()),
            transcript::sender_role(title, role.as_deref()),
            transcript::sender_agent(agent),
        )),
        _ => None,
    });
    let (peer_title, peer_thread, peer_role, peer_agent) = agent_origin.unwrap_or_default();
    Queued {
        id: entry.id.to_string().into(),
        text: entry.text.clone().into(),
        preview: queue_preview(&entry.text, entry.screenshots.len()),
        screenshot_count: entry.screenshots.len() as i32,
        host: entry.host,
        peer: metadata.is_some_and(|metadata| metadata.peer.is_some()),
        peer_title: peer_title.into(),
        peer_thread: peer_thread.into(),
        peer_role: peer_role.into(),
        peer_agent: peer_agent.into(),
        can_steer,
        steering: entry.steer.is_some(),
        steer_error: entry.steer_error.clone().unwrap_or_default().into(),
    }
}

fn queue_preview(text: &str, screenshots: usize) -> SharedString {
    let mut chars = text.trim().chars();
    let prefix: String = chars.by_ref().take(160).collect();
    let mut preview = prefix.split_whitespace().collect::<Vec<_>>().join(" ");
    if chars.next().is_some() {
        preview.push('…');
    }
    if screenshots > 0 {
        let label = if screenshots == 1 {
            "1 screenshot".to_owned()
        } else {
            format!("{screenshots} screenshots")
        };
        preview = if preview.is_empty() {
            label
        } else {
            format!("{label} · {preview}")
        };
    }
    preview.into()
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

fn sync_child_confirm(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let valid = view.child_confirm.as_ref().is_some_and(|pending| {
        controller.selection() == Some(pending.thread)
            && controller
                .thread(pending.thread)
                .is_some_and(|thread| thread.subagent.is_some())
    });
    if !valid {
        view.child_confirm = None;
    }
    let open = view.child_confirm.is_some();
    if ui.get_child_confirm_open() != open {
        ui.set_child_confirm_open(open);
    }
    let parent_title = view
        .child_confirm
        .as_ref()
        .and_then(|pending| {
            controller.thread(pending.thread).and_then(|thread| {
                thread
                    .subagent
                    .as_ref()
                    .and_then(|subagent| controller.thread(subagent.parent))
                    .map(|parent| parent.title.clone())
            })
        })
        .unwrap_or_default();
    if ui.get_child_confirm_parent_title().as_str() != parent_title {
        ui.set_child_confirm_parent_title(parent_title.into());
    }
}

fn refresh(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let mut child_counts = HashMap::<ThreadId, (i32, i32)>::new();
    for child in controller.threads() {
        if let Some(subagent) = child.subagent.as_ref() {
            let counts = child_counts.entry(subagent.parent).or_default();
            counts.0 += 1;
            if controller.thread_state(child.id) == "running" {
                counts.1 += 1;
            }
        }
    }
    let running_parents = controller
        .threads()
        .iter()
        .filter_map(|thread| {
            thread
                .subagent
                .as_ref()
                .filter(|_| matches!(controller.thread_state(thread.id), "running" | "cancelling"))
                .map(|child| child.parent)
        })
        .collect::<HashSet<_>>();
    let approval_threads = view.approvals.bound_threads().clone();
    let rows: Vec<Thread> = controller
        .threads()
        .iter()
        .map(|thread| {
            let mut row = thread_row(
                thread,
                controller.thread_state(thread.id),
                controller.agent_settings().name(thread.agent),
                approval_threads.contains(&thread.id),
            );
            row.has_active_subagents = running_parents.contains(&thread.id);
            row.subagents_running = running_parents.contains(&thread.id);
            let (direct_children, running_direct_children) =
                child_counts.get(&thread.id).copied().unwrap_or_default();
            row.direct_child_count = direct_children;
            row.running_direct_child_count = running_direct_children;
            row
        })
        .collect();
    view.ids = controller
        .threads()
        .iter()
        .map(|thread| thread.id)
        .collect();
    sync_rows(&view.threads, rows);
    view.thread_list.sync(ui, controller);
    refresh_selected_chat(ui, controller, view);
    view.git.sync(ui, controller);
    refresh_diff_view(ui, controller, view);
    view.sync_diff_browser(ui);
    skills::refresh_skills(ui, controller, view);
    scripts::refresh(ui, controller, &mut view.scripts);
    refresh_import(ui, controller, view);
    refresh_workspace_problem(ui, controller, view);
    adapter_updates::refresh(ui, controller);
}

/// Diff contents are loaded when the Diff tab opens. They stay while the right
/// panel shows a chat of that folder, so switching tabs keeps the scroll position.
fn sync_diff_contents(ui: &AppWindow, controller: &mut Controller) -> bool {
    let shown = controller.selection().filter(|id| {
        ui.get_right_visible()
            && (ui.get_right_tab() == 2
                || controller.shown_diff().is_some_and(|shown| {
                    controller.diff_folder(shown) == controller.diff_folder(*id)
                }))
    });
    controller.show_diff(shown)
}

fn refresh_diff_view(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let Some(id) = controller.selection() else { return };
    let diff = controller.diff_snapshot(id);
    let diff_key = controller.diff_folder(id).map(|folder| {
        (folder.to_owned(), diff.map_or(0, |snapshot| snapshot.revision))
    });
    if diff_key.is_none() || view.diff_key != diff_key {
        let collapsed: HashSet<_> = view.diff_files.iter().filter(|file| file.collapsed)
            .map(|file| file.path).collect();
        let files: Vec<DiffFile> = diff
            .map(|snapshot| {
                snapshot
                    .files
                    .iter()
                    .map(|file| {
                        let mut row = diff_file(file, Vec::new());
                        row.collapsed = collapsed.contains(&row.path);
                        row.pending = snapshot.summary_only;
                        row
                    })
                    .collect()
            })
            .unwrap_or_default();
        let shown = view.diff_files.iter().map(|file| file.lines).collect::<Vec<_>>();
        update_diff_files(&view.diff_files, files);
        let uncolored = diff.into_iter().flat_map(|snapshot| &snapshot.files)
            .zip(view.diff_files.iter())
            .filter(|(file, row)| {
                !file.lines.is_empty()
                    && (!shown.contains(&row.lines)
                        || view.diff_syntax.as_ref().is_some_and(|job| job.waits_for(&row.lines)))
            })
            .map(|(file, row)| (file.clone(), row.lines))
            .collect();
        view.diff_syntax = diff_syntax::Job::start(uncolored);
        view.diff_key = diff_key;
    }
    ui.set_branch(
        diff.map(|snapshot| snapshot.branch.clone())
            .unwrap_or_default()
            .into(),
    );
    ui.set_diff_status(diff_status(diff).into());
    ui.global::<GitPanelModel>().set_diff_checked(diff_age(diff, chrono::Local::now()).into());
}

fn refresh_selected_chat(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    mcp_connections::sync(ui, controller, &mut view.mcp_connections);
    chat_permissions::sync_selection(ui, controller);
    approvals::sync_chat(ui, controller, &mut view.approvals);
    sync_child_confirm(ui, controller, view);
    let selected = controller.selection();
    if view.shown_thread != selected {
        view.pending_transcript = selected
            .and_then(|id| controller.thread(id))
            .filter(|thread| view.transcript.opens_slowly(thread, transcript::SegmentOptions {
                thinking_expanded: ui.global::<Settings>().get_thinking_expanded(),
                tool_expanded: ui.global::<Settings>().get_tool_expanded(),
            }))
            .map(|_| Instant::now() + TRANSCRIPT_LOAD_DELAY);
    }
    let transcript_loaded = view.transcript_due();
    if transcript_loaded {
        view.pending_transcript = None;
    }
    ui.set_transcript_loading(view.pending_transcript.is_some() || selected.is_some_and(|id| {
        controller.transcript_loading(id)
            || (view.pending_connection.is_some_and(|(pending, _)| pending == id)
                && controller.transcript_needs_history(id))
    }));
    ui.set_connection_notice(
        selected
            .and_then(|id| controller.connection_notice(id))
            .unwrap_or_default()
            .into(),
    );
    ui.set_chat_activity(
        selected
            .map_or("", |id| controller.chat_activity(id))
            .into(),
    );
    if view.current != selected {
        message_select::reset(ui, &view.message_select);
        ui.set_editing_queue("".into());
        ui.set_workspace_error("".into());
        if let Some(previous) = view.current
            && controller.thread(previous).is_some()
        {
            let text = ui.get_draft_text();
            if text.is_empty() {
                draft::discard(view, previous);
            } else {
                view.drafts.entry(previous).or_default().text = text;
            }
        }
        let stale = view
            .drafts
            .keys()
            .filter(|id| controller.thread(**id).is_none())
            .copied()
            .collect::<Vec<_>>();
        for id in stale {
            draft::discard(view, id);
        }
        ui.set_draft_text(
            selected
                .and_then(|id| view.drafts.get(&id))
                .map(|draft| draft.text.clone())
                .unwrap_or_default(),
        );
        draft::refresh_attachments(ui, view, selected);
    }
    view.current = selected;
    let Some(id) = view.current else {
        refresh_edit_dialog(ui, controller, view);
        view.transcript.reconcile(controller, None);
        if view.shown_thread.take().is_some() {
            ui.invoke_open_transcript_tail();
        }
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
        ui.set_queue_paused(false);
        ui.set_compact_disabled_reason("".into());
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
        view.sync_diff_browser(ui);
        return;
    };
    if let Some(index) = view.ids.iter().position(|candidate| *candidate == id) {
        ui.set_current_thread(index as i32);
    }
    let Some(thread) = controller.thread(id) else {
        return;
    };
    let switched = view.shown_thread != Some(id);
    view.transcript.reconcile(controller, view.pending_transcript.is_none().then_some(id));
    ui.set_queue_paused(thread.dispatch_paused);
    let queue_rows = thread
        .queue
        .iter()
        .map(|entry| queue_row(
            entry,
            thread.queued_peer.get(&entry.id),
            controller.can_steer(id, entry.id),
        ))
        .collect::<Vec<_>>();
    if switched || !queue_matches(&view.queue, &queue_rows) {
        view.queue.set_vec(queue_rows);
    }
    // Chats of one folder share its diff, so it stays on screen between them.
    let workspace_changed = view
        .workspace
        .as_ref()
        .is_none_or(|(_, path)| *path != thread.workspace);
    view.workspace = Some((id, thread.workspace.clone()));
    if workspace_changed {
        ui.set_workspace(thread.workspace.display().to_string().into());
        view.diff_key = None;
        view.diff_syntax = None;
        view.diff_files.set_vec(Vec::new());
        ui.set_branch("".into());
        ui.set_diff_status("Loading changes…".into());
    }
    let compact_error = controller.compact_error(id);
    ui.set_can_compact(compact_error.is_none());
    ui.set_compact_disabled_reason(compact_error.unwrap_or_default().into());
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
    if switched || transcript_loaded {
        ui.invoke_open_transcript_tail();
    }
}

fn refresh_workspace_problem(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    match controller.workspace_problem() {
        Some(problem) => {
            let key = (problem.target, problem.path.clone());
            if view.workspace_problem.as_ref() != Some(&key) {
                ui.set_workspace_relocate_message(problem.message.clone().into());
                ui.set_workspace_relocate_path(problem.path.display().to_string().into());
                ui.set_workspace_relocate_open(true);
                view.workspace_problem = Some(key);
            }
        }
        None => {
            if view.workspace_problem.take().is_some() {
                ui.set_workspace_relocate_open(false);
            }
        }
    }
}

fn refresh_import(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    if controller.import_batch_complete() {
        view.import_open = false;
        view.import_agent = None;
    }
    let state = controller.import_state();
    ui.set_import_open(view.import_open);
    ui.set_import_agent(
        view.import_agent
            .or(state.agent)
            .map(|agent| controller.agent_settings().name(agent))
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
    let marks = controller.import_marks();
    ui.set_import_selected_count(marks.iter().filter(|mark| mark.selected).count() as i32);
    ui.set_import_eligible_count(
        marks.iter().filter(|mark| !mark.imported && !mark.opening).count() as i32,
    );
    ui.set_import_busy(marks.iter().any(|mark| mark.opening));
    let now = chrono::Utc::now();
    let rows = state
        .sessions
        .iter()
        .zip(&marks)
        .map(|(session, mark)| {
            import_row(
                session,
                controller.agent_settings().name(session.agent),
                now,
                mark,
            )
        })
        .collect::<Vec<_>>();
    sync_rows(&view.import_rows, rows);
}

fn new_thread_agent(controller: &Controller, configs: &VecModel<AgentConfig>) -> Option<AgentId> {
    let options = choices(configs, None);
    let selected = controller
        .selection()
        .and_then(|id| controller.thread(id))
        .map(|thread| thread.agent);
    controller
        .ui_settings()
        .default_agent
        .into_iter()
        .chain(selected)
        .find(|id| options.iter().any(|(agent, _)| id == agent))
        .or_else(|| options.first().map(|(agent, _)| *agent))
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

/// File picker for an operator-supplied GGML whisper model.
fn pick_model_file(ui: &AppWindow, initial: &str) -> SharedString {
    let path = std::path::Path::new(initial);
    let mut dialog = rfd::FileDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title("Select a GGML whisper model")
        .add_filter("GGML models", &["bin", "ggml"]);
    if let Some(directory) = path.parent().filter(|parent| parent.is_dir()) {
        dialog = dialog.set_directory(directory);
    }
    dialog
        .pick_file()
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_default()
        .into()
}

fn pick_permission_presets(ui: &AppWindow, initial: &str, export: bool) -> SharedString {
    let mut dialog = rfd::FileDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title(if export { "Export permission presets" } else { "Import permission presets" })
        .add_filter("JSON", &["json"]);
    let directory = Path::new(initial);
    if directory.is_dir() {
        dialog = dialog.set_directory(directory);
    }
    let result = if export {
        dialog.set_file_name(crate::store::PERMISSION_PRESETS_FILE).save_file()
    } else {
        dialog.pick_file()
    };
    result.and_then(|path| path.into_os_string().into_string().ok()).unwrap_or_default().into()
}

fn open_configuration_folder(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    let program = if cfg!(target_os = "windows") {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program).arg(path).spawn().map(|_| ())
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
fn reference_lines(
    path: &str,
    body: &str,
    line_numbers: &[Option<u32>],
    from: i32,
    to: i32,
) -> String {
    let row_at = |offset: i32| {
        let end = (offset.max(0) as usize).min(body.len());
        body.as_bytes()[..end]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
    };
    let rows = if from == to {
        0..line_numbers.len()
    } else {
        row_at(from)..row_at(to) + 1
    };
    let numbers: Vec<u32> = line_numbers[rows.start.min(line_numbers.len())
        ..rows.end.min(line_numbers.len())]
        .iter()
        .filter_map(|number| *number)
        .collect();
    match (numbers.iter().min(), numbers.iter().max()) {
        (Some(a), Some(b)) if a == b => format!("{path}:{a}"),
        (Some(a), Some(b)) => format!("{path}:{a}-{b}"),
        _ => path.to_string(),
    }
}

fn diff_reference(file: Option<&DiffFile>, from: i32, to: i32) -> String {
    let Some(file) = file else {
        return String::new();
    };
    annotate_reference(diff_reference_base(file, from, to), "uncommitted changes")
}

fn diff_reference_base(file: &DiffFile, from: i32, to: i32) -> String {
    let numbers = file
        .lines
        .iter()
        .map(|line| {
            let text = if line.new_no.is_empty() {
                &line.old_no
            } else {
                &line.new_no
            };
            text.parse().ok()
        })
        .collect::<Vec<Option<u32>>>();
    reference_lines(&file.path, &file.body, &numbers, from, to)
}

pub(super) fn diff_reference_raw_base(
    file: &crate::git_diff::DiffFile,
    from: i32,
    to: i32,
) -> String {
    let numbers = file
        .lines
        .iter()
        .map(|line| line.new_no.or(line.old_no))
        .collect::<Vec<_>>();
    reference_lines(&file.path, &file.body, &numbers, from, to)
}

pub(super) fn annotate_reference(reference: String, note: &str) -> String {
    if reference.is_empty() || note.is_empty() {
        reference
    } else {
        format!("{reference} ({note})")
    }
}

fn close_edit(ui: &AppWindow, view: &mut ViewState) {
    view.edit_target = None;
    view.edit_desired_agent = None;
    view.edit_connectors.clear();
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

/// Inserts `insertion` between the byte offsets `anchor` and `cursor`,
/// collapsing the selection after the inserted text. Offsets are clamped to
/// UTF-8 boundaries so dictation can never split a character.
fn insert_at_selection(text: &str, anchor: i32, cursor: i32, insertion: &str) -> TextInsertion {
    let mut start = anchor.min(cursor).max(0) as usize;
    let mut end = anchor.max(cursor).max(0) as usize;
    start = start.min(text.len());
    end = end.min(text.len());
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    if end < start {
        end = start;
    }
    let mut result = String::with_capacity(text.len() + insertion.len());
    result.push_str(&text[..start]);
    result.push_str(insertion);
    result.push_str(&text[end..]);
    let caret = start + insertion.len();
    TextInsertion {
        text: result.into(),
        anchor: caret as i32,
        cursor: caret as i32,
    }
}

fn apply_ui_settings(ui: &AppWindow, settings: &UiSettings, max_subagents: usize) {
    ui.set_new_thread_default_agent(
        settings
            .default_agent
            .map(AgentId::as_str)
            .unwrap_or_default()
            .as_ref()
            .into(),
    );
    ui.global::<Theme>().set_index(settings.theme_index());
    let ui_settings = ui.global::<Settings>();
    ui_settings.set_scale_percent(settings.scale_percent);
    ui_settings.set_thread_sort_by(settings.thread_list.sort_by as i32);
    ui_settings.set_thread_sort_ascending(settings.thread_list.ascending);
    ui_settings.set_chat_font(settings.chat_font_size);
    ui_settings.set_input_font(settings.input_font_size);
    ui_settings.set_agent_font(settings.agent_font_size);
    ui_settings.set_user_font(settings.user_font_size);
    ui_settings.set_text_spacing_percent(settings.text_spacing_percent);
    ui_settings.set_thinking_expanded(settings.thinking_expanded);
    ui_settings.set_tool_expanded(settings.tool_expanded);
    ui_settings.set_tool_lines(settings.tool_lines as i32);
    ui_settings.set_max_subagents(max_subagents as i32);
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
            sort_by: if settings.get_thread_sort_by() == 0 {
                ThreadSortBy::ChatName
            } else {
                ThreadSortBy::Date
            },
            ascending: settings.get_thread_sort_ascending(),
        },
        right_visible: ui.get_right_visible(),
        right_tab: ui.get_right_tab(),
        right_tab_version: UiSettings::CURRENT_RIGHT_TAB_VERSION,
        right_width: ui.get_right_width(),
        git_manager_enabled: previous.git_manager_enabled,
        chat_font_size: settings.get_chat_font(),
        input_font_size: settings.get_input_font(),
        agent_font_size: settings.get_agent_font(),
        user_font_size: settings.get_user_font(),
        text_spacing_percent: settings.get_text_spacing_percent(),
        thinking_expanded: settings.get_thinking_expanded(),
        thinking_lines: previous.thinking_lines,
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
    crate::shell_env::import_login_shell_path();
    crate::ui_scale::enable_skia_partial_rendering();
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
    let api = match ApiServer::offline_profile(&profile) {
        Ok(profile) => Some(profile),
        Err(error) => {
            eprintln!("[store] could not load permissions for the profile: {error}");
            None
        }
    };
    let qt = crate::ui_scale::select_desktop_backend()?;
    let ui = AppWindow::new()?;
    let configuration = profile.configuration_dir();
    ui.set_configuration_folder(configuration.display().to_string().into());
    ui.on_open_configuration_folder({
        let weak = ui.as_weak();
        move || {
            if let Err(error) = open_configuration_folder(&configuration)
                && let Some(ui) = weak.upgrade()
            {
                ui.set_startup_notice(format!("Could not open the configuration folder: {error}").into());
            }
        }
    });
    fonts::prefer_color_emoji();
    #[cfg(target_os = "linux")]
    i_slint_core::api::set_xdg_app_id("akerflux")?;
    let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::production(Some(
        profile.store(),
    ))));
    if let Some(server) = api.as_ref() {
        server.apply_launch_environment(&mut controller.borrow_mut());
    }
    controller
        .borrow_mut()
        .set_mcp_servers(crate::mcp::acp_servers(&profile));
    controller.borrow_mut().refresh_selected_diff();
    controller
        .borrow_mut()
        .enable_adapter_updates(crate::managed::releases::http_fetch());
    let initial_ui = controller.borrow().ui_settings().clone();
    let max_subagents = controller.borrow().max_subagents();
    apply_ui_settings(&ui, &initial_ui, max_subagents);
    crate::ui_scale::init(&ui, initial_ui.scale_percent, qt);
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

/// Starts the terminal paint/pty pump only while the terminal tab is visible.
fn start_terminal_timer(
    ui: &AppWindow,
    timer: &Timer,
    controller: &Shared<Controller>,
    view: &Shared<ViewState>,
) {
    let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
    timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else { return };
        view.borrow_mut().terminal.tick(&ui, &controller.borrow());
    });
}

/// Starts the shared low-rate animation tick only while an indicator is
/// visible, so an idle window has no periodic animation repaints.
fn sync_motion(ui: &AppWindow, timer: &Timer, active: &Cell<bool>, view: &ViewState) {
    let needed = view
        .threads
        .iter()
        .any(|thread| thread.running || thread.subagents_running || thread.needs_approval)
        || view.voice.animating()
        || ui.get_transcript_loading();
    if active.get() == needed {
        return;
    }
    active.set(needed);
    if needed {
        let weak = ui.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_millis(90), move || {
            if let Some(ui) = weak.upgrade() {
                let motion = ui.global::<Motion>();
                motion.set_phase(motion.get_phase().wrapping_add(1));
            }
        });
    } else {
        timer.stop();
        ui.global::<Motion>().set_phase(0);
    }
}

/// The UI handlers and shared controller state owned by one window.
pub struct AppBridge {
    pub controller: Shared<Controller>,
    pub view: Shared<ViewState>,
    agent_configs: Rc<VecModel<AgentConfig>>,
    api: Shared<Option<ApiServer>>,
    _check_timer: Timer,
    _poll_timer: Timer,
    _save_timer: Timer,
    _terminal_timer: Rc<Timer>,
    _motion_timer: Rc<Timer>,
    _motion_active: Rc<Cell<bool>>,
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
        {
            let weak = ui.as_weak();
            ui.global::<NativePicker>().on_file(move |initial| {
                weak.upgrade().map_or_else(SharedString::default, |ui| {
                    pick_model_file(&ui, initial.as_str())
                })
            });
        }
        for export in [false, true] {
            let weak = ui.as_weak();
            let pick = move |initial: SharedString| {
                weak.upgrade().map_or_else(SharedString::default, |ui| {
                    pick_permission_presets(&ui, initial.as_str(), export)
                })
            };
            if export {
                ui.global::<NativePicker>().on_export_permission_presets(pick);
            } else {
                ui.global::<NativePicker>().on_import_permission_presets(pick);
            }
        }
        let api: Shared<Option<ApiServer>> = Rc::new(RefCell::new(api));
        let logic = ui.global::<Logic>();
        logic.on_first_line(|text| transcript::first_line(&text).into());
        logic.on_search_rows(|query, groups, labels, ids| {
            let projection = search::project(&query, &groups, &labels, &ids);
            SearchRows {
                rows: ModelRc::new(VecModel::from(
                    projection
                        .rows
                        .into_iter()
                        .map(|row| SearchRow {
                            index: row.index,
                            group: row.group.into(),
                        })
                        .collect::<Vec<_>>(),
                )),
                items: projection.items as i32,
                headers: projection.headers as i32,
            }
        });
        logic.on_search_step(|rows, from, step| {
            let visible: Vec<i32> = rows
                .iter()
                .map(|row| row.index)
                .filter(|&index| index >= 0)
                .collect();
            search::step(&visible, from, step)
        });
        logic.on_line_count(|text| text.lines().count() as i32);
        logic.on_initial(|text| {
            text.chars()
                .next()
                .map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default()
                .into()
        });
        logic.on_insert_text(|text, anchor, cursor, insertion| {
            insert_at_selection(text.as_str(), anchor, cursor, insertion.as_str())
        });

        let selected = {
            let controller = controller.borrow();
            controller.selection().filter(|id| {
                controller
                    .thread(*id)
                    .is_some_and(|thread| thread.subagent.is_none())
            })
        };
        if let Some(id) = selected {
            let connected = controller.borrow_mut().connect(id);
            if let Err(error) = connected {
                controller.borrow_mut().report_connect_error(id, &error);
            }
        }
        let view: Shared<ViewState> = Rc::new(RefCell::new(ViewState::new(&controller)));
        if let Ok(profile) = Profile::from_env() {
            view.borrow_mut().paste_dir = profile.pasted_text_dir().parent().map(Path::to_path_buf);
        }
        {
            let weak = ui.as_weak();
            let view = Rc::downgrade(&view);
            let controller_ref = Rc::downgrade(&controller);
            controller.borrow_mut().set_script_terminal_runner(Some(Box::new(
                move |workspace: &std::path::Path, command: &str| {
                    let (Some(ui), Some(view)) = (weak.upgrade(), view.upgrade()) else {
                        return Err(crate::scripts::TerminalRunError::Unavailable);
                    };
                    view.borrow_mut()
                        .terminal
                        .run_script_command(&ui, workspace, command)?;
                    let weak = weak.clone();
                    let controller = controller_ref.clone();
                    let workspace = workspace.to_path_buf();
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        let (Some(ui), Some(controller)) = (weak.upgrade(), controller.upgrade()) else {
                            return;
                        };
                        let is_selected = {
                            let controller = controller.borrow();
                            controller.selection().and_then(|id| controller.thread(id))
                                .is_some_and(|thread| thread.workspace == workspace)
                        };
                        if is_selected {
                            scripts::focus_terminal(&ui);
                        }
                    });
                    Ok(())
                },
            )));
        }
        message_select::attach(ui, &view.borrow().message_select);
        attachment_preview::bind(ui, &controller, &view);
        git_panel::attach(ui, &controller, &view);
        diff_browser::bind(ui, &view);
        let check_timer = connectors::bind(ui, controller.clone(), agent_configs.clone(), &view);
        approvals::bind(ui, controller.clone(), view.clone(), Rc::downgrade(&api));
        chat_permissions::bind(ui, &controller, &api);
        mcp_connections::bind(ui, &controller, &view);
        project_settings::bind(ui, &controller);

        {
            ui.set_threads(ModelRc::from(view.borrow().threads.clone()));
            ui.set_items(ModelRc::from(view.borrow().transcript.clone()));
            ui.set_queue(ModelRc::from(view.borrow().queue.clone()));
            ui.set_draft_attachments(ModelRc::from(view.borrow().draft_attachments.clone()));
            ui.set_import_sessions(ModelRc::from(view.borrow().import_rows.clone()));
            ui.set_skills(ModelRc::from(view.borrow().skill_ui.model()));
            let diff_files = view.borrow().diff_files.clone();
            ui.set_diff_files(ModelRc::from(diff_files.clone()));
            ui.on_diff_set_collapsed({
                let weak = ui.as_weak();
                move |index, collapsed| {
                    let Some(ui) = weak.upgrade() else { return };
                    let git = ui.global::<GitPanelModel>();
                    let files = if git.get_diff_source() {
                        git.get_diff_source_files()
                    } else if git.get_diff_history() {
                        git.get_diff_history_files()
                    } else {
                        ui.get_diff_files()
                    };
                    if let Some(mut file) = files.row_data(index as usize) {
                        file.collapsed = collapsed;
                        files.set_row_data(index as usize, file);
                    }
                }
            });
            let reference_view = view.clone();
            let reference_ui = ui.as_weak();
            ui.on_diff_reference(move |file, from, to| {
                let view = reference_view.borrow();
                let workspace = reference_ui.upgrade().and_then(|ui| {
                    let git = ui.global::<GitPanelModel>();
                    if git.get_diff_source() {
                        git.get_diff_source_files().row_data(file as usize)
                    } else {
                        diff_files.row_data(file as usize)
                    }
                });
                view.git
                    .reference(workspace.as_ref(), file, from, to)
                    .into()
            });
            let annotate_view = view.clone();
            ui.on_diff_annotate_reference(move |reference| {
                annotate_view
                    .borrow()
                    .git
                    .annotate_reference(reference.as_str())
                    .into()
            });
            {
                let mut controller_guard = controller.borrow_mut();
                let mut api_guard = api.borrow_mut();
                let mut view_guard = view.borrow_mut();
                approvals::sync(
                    ui,
                    api_guard.as_mut(),
                    &mut controller_guard,
                    &mut view_guard,
                );
            }
            let controller = controller.borrow();
            let mut view = view.borrow_mut();
            refresh(ui, &controller, &mut view);
            if let Some(error) = controller.startup_error() {
                eprintln!("[store] {error}");
                ui.set_startup_notice(error.into());
            }
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_dismiss_connection_notice(move || {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut controller = controller.borrow_mut();
                    if let Some(id) = controller.selection() {
                        controller.dismiss_connection_notice(id);
                    }
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller_ref, view, cfgs) = (
                ui.as_weak(),
                controller.clone(),
                view.clone(),
                agent_configs.clone(),
            );
            adapter_updates::bind(ui, &controller, move || {
                let Some(ui) = weak.upgrade() else { return };
                let controller = controller_ref.borrow();
                sync_configs(&ui, &cfgs, &controller);
                refresh(&ui, &controller, &mut view.borrow_mut());
            });
        }

        let motion_timer = Rc::new(Timer::default());
        let motion_active = Rc::new(Cell::new(false));
        sync_motion(ui, &motion_timer, &motion_active, &view.borrow());

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_select_thread(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = {
                    let view = view.borrow();
                    view.ids.get(row.max(0) as usize).copied()
                };
                let Some(id) = id else { return };
                let mut controller = controller.borrow_mut();
                let mut view = view.borrow_mut();
                controller.select(id);
                view.pending_connection = controller.thread(id)
                    .filter(|thread| thread.subagent.is_none())
                    .map(|_| (id, Instant::now() + CHAT_CONNECTION_DELAY));
                refresh_selected_chat(&ui, &controller, &mut view);
                scripts::select_chat(&ui, &controller, &mut view.scripts);
                view.git.sync(&ui, &controller);
                refresh_diff_view(&ui, &controller, &mut view);
                view.sync_diff_browser(&ui);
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
                                && message.has_content()
                        }),
                    )
                };
                let options = choices(&cfgs, Some(agent));
                {
                    let mut view = view.borrow_mut();
                    view.edit_target = Some(id);
                    view.edit_desired_agent = None;
                    view.edit_connectors = options.iter().map(|(id, _)| *id).collect();
                }
                ui.set_edit_title(title.into());
                ui.set_edit_agents(choice_names(&options));
                ui.set_edit_agent_index(
                    options
                        .iter()
                        .position(|(id, _)| *id == agent)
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
                let current = controller.borrow().thread(id).map(|thread| thread.agent);
                let agent = view.borrow().edit_connectors.get(index).copied();
                let Some(agent) = agent.filter(|agent| {
                    Some(*agent) == current
                        || choices(&cfgs, None).iter().any(|(id, _)| id == agent)
                }) else {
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
            let delete_notice: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
            ui.on_delete_thread(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = {
                    let view = view.borrow();
                    view.ids.get(row.max(0) as usize).copied()
                };
                if let Some(id) = id {
                    let result = controller.borrow_mut().delete_checked(id);
                    match result {
                        Ok(_) => {
                            let previous = delete_notice.borrow_mut().take();
                            if previous
                                .is_some_and(|message| ui.get_startup_notice().as_str() == message)
                            {
                                ui.set_startup_notice("".into());
                            }
                        }
                        Err(error) => {
                            let remaining = controller.borrow().thread(id).is_some();
                            let message = if remaining {
                                format!("Could not delete chat. {error}")
                            } else {
                                format!(
                                    "Chat was deleted, but permission cleanup is pending: {error}"
                                )
                            };
                            ui.set_startup_notice(message.clone().into());
                            *delete_notice.borrow_mut() = Some(message);
                        }
                    }
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, cfgs) =
                (ui.as_weak(), controller.clone(), agent_configs.clone());
            ui.on_new_thread(move || {
                let Some(ui) = weak.upgrade() else { return };
                let options = choices(&cfgs, None);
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
                ui.set_new_thread_agent_index(
                    options
                        .iter()
                        .position(|(id, _)| *id == agent)
                        .map_or(0, |index| index as i32),
                );
                ui.set_new_thread_default_index(
                    default_agent
                        .and_then(|default| options.iter().position(|(id, _)| *id == default))
                        .map_or(-1, |index| index as i32),
                );
                ui.set_new_thread_default_agent(
                    default_agent
                        .map(AgentId::as_str)
                        .unwrap_or_default()
                        .as_ref()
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
                let configuring = ui.get_configure_new_thread();
                ui.set_configure_new_thread(false);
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
                    if configuring { Ok(()) } else { controller.connect(id).map_err(|error| (id, error)) }
                };
                if let Err((id, error)) = connected {
                    controller.borrow_mut().report_connect_error(id, &error);
                } else {
                    ui.set_startup_notice("".into());
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                if configuring { ui.global::<ProjectSettingsModel>().invoke_open_scope("new-agent".into()); }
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
                ui.set_new_thread_default_agent(agent.as_str().as_ref().into());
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
            ui.on_import_toggle(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                controller
                    .borrow_mut()
                    .toggle_import_selection(row.max(0) as usize);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_import_toggle_all(move || {
                let Some(ui) = weak.upgrade() else { return };
                controller.borrow_mut().toggle_all_import_selection();
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_import_selected(move || {
                let Some(ui) = weak.upgrade() else { return };
                controller.borrow_mut().import_selected();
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
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_workspace_relocate_choose(move || {
                let Some(ui) = weak.upgrade() else { return };
                let initial = ui.get_workspace_relocate_path();
                let path = pick_native_path(&ui, initial.as_str(), false);
                if path.is_empty() {
                    return;
                }
                let result = controller.borrow_mut().relocate_workspace(path.to_string());
                match result {
                    Ok(()) => {
                        ui.set_startup_notice("".into());
                        if controller.borrow().import_state().agent.is_none() {
                            let mut view = view.borrow_mut();
                            view.import_open = false;
                            view.import_agent = None;
                        }
                    }
                    Err(error) => ui.set_startup_notice(error.into()),
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_workspace_relocate_cancel(move || {
                let Some(ui) = weak.upgrade() else { return };
                controller.borrow_mut().dismiss_workspace_problem();
                ui.set_workspace_relocate_open(false);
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
                let options = choices(&cfgs, Some(agent));
                ui.set_fork_agents(choice_names(&options));
                ui.set_fork_agent_index(
                    options
                        .iter()
                        .position(|(id, _)| *id == agent)
                        .map_or(0, |index| index as i32),
                );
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
                    view.fork_connectors = options.iter().map(|(id, _)| *id).collect();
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
                    view.fork_connectors.clear();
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
                let current = controller
                    .borrow()
                    .thread(parent)
                    .map(|thread| thread.agent);
                let agent = view
                    .borrow()
                    .fork_connectors
                    .get(ui.get_fork_agent_index().max(0) as usize)
                    .copied();
                let Some(agent) = agent.filter(|agent| {
                    Some(*agent) == current
                        || choices(&cfgs, None).iter().any(|(id, _)| id == agent)
                }) else {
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
                            view.fork_connectors.clear();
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

        draft::bind(ui, &controller, &view);

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            let stop_notice: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
            ui.on_stop(move || {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                if let Some(id) = id {
                    let result = controller.borrow_mut().stop_checked(id);
                    match result {
                        Ok(_) => {
                            let previous = stop_notice.borrow_mut().take();
                            if previous
                                .is_some_and(|message| ui.get_startup_notice().as_str() == message)
                            {
                                ui.set_startup_notice("".into());
                            }
                        }
                        Err(error) => {
                            let message = format!("Could not stop chat. {error}");
                            ui.set_startup_notice(message.clone().into());
                            *stop_notice.borrow_mut() = Some(message);
                        }
                    }
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            let stop_all_notice: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
            ui.on_stop_all(move || {
                let Some(ui) = weak.upgrade() else { return };
                let Some(parent) = current_thread(&ui, &view.borrow()) else {
                    return;
                };
                let children = {
                    let controller = controller.borrow();
                    if controller
                        .thread(parent)
                        .is_none_or(|thread| thread.subagent.is_some())
                    {
                        return;
                    }
                    controller
                        .threads()
                        .iter()
                        .filter(|thread| {
                            thread.status == crate::domain::ThreadStatus::Running
                                && thread
                                    .subagent
                                    .as_ref()
                                    .is_some_and(|child| child.parent == parent)
                        })
                        .map(|thread| thread.id)
                        .collect::<Vec<_>>()
                };
                let mut failures = Vec::new();
                for child in children {
                    let title = controller
                        .borrow()
                        .thread(child)
                        .map_or_else(|| child.to_string(), |thread| thread.title.clone());
                    if let Err(error) = controller.borrow_mut().stop_checked(child) {
                        failures.push(format!("{title}: {error}"));
                    }
                }
                if failures.is_empty() {
                    let previous = stop_all_notice.borrow_mut().take();
                    if previous.is_some_and(|message| ui.get_startup_notice().as_str() == message) {
                        ui.set_startup_notice("".into());
                    }
                } else {
                    let message = format!("Could not stop all chats. {}", failures.join("; "));
                    ui.set_startup_notice(message.clone().into());
                    *stop_all_notice.borrow_mut() = Some(message);
                }
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_queue_steer(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
                if let (Some(id), Some(entry)) = (id, entry) {
                    controller.borrow_mut().steer(id, entry);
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
                let Ok(index) = usize::try_from(index) else { return };
                approvals::resolve_adapter_choice(
                    &ui, &mut controller.borrow_mut(), &mut view.borrow_mut(), Some(index),
                );
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_permission_cancel(move || {
                let Some(ui) = weak.upgrade() else { return };
                approvals::resolve_adapter_choice(
                    &ui, &mut controller.borrow_mut(), &mut view.borrow_mut(), None,
                );
            });
        }

        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_config_select(move |option, value| {
                let Some(ui) = weak.upgrade() else { return };
                let id = current_thread(&ui, &view.borrow());
                let Some(id) = id else { return };
                if controller.borrow_mut().configure_from_user(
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
                if controller.borrow_mut().configure_from_user(
                    id,
                    option.as_str(),
                    ConfigSelection::Boolean(on),
                ) {
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            });
        }

        transcript_scroll::attach(ui, view.borrow().transcript.clone());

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
                let limit = ui
                    .global::<Settings>()
                    .get_max_subagents()
                    .clamp(MIN_MAX_SUBAGENTS as i32, MAX_MAX_SUBAGENTS as i32)
                    as usize;
                let _ = controller.set_max_subagents(limit);
                let settings = current_ui_settings(&ui, controller.ui_settings());
                controller.set_ui_settings(settings);
                view.borrow_mut().thread_list.sync(&ui, &controller);
            });
        }
        {
            let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
            ui.on_thread_search_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                let controller = controller.borrow();
                view.borrow_mut().thread_list.sync(&ui, &controller);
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
                view.borrow_mut().thread_list.sync(&ui, &controller);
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
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_terminal_key(move |text, control, shift, alt, meta| {
                let Some(ui) = weak.upgrade() else {
                    return false;
                };
                let modifiers = terminal::KeyModifiers {
                    control,
                    shift,
                    alt,
                    meta,
                };
                view.borrow_mut()
                    .terminal
                    .key(&ui, text.as_str(), modifiers)
            });
        }
        {
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_terminal_mouse_pressed(move |button, x, y, shift, control, alt| {
                let Some(ui) = weak.upgrade() else {
                    return false;
                };
                let modifiers = terminal::KeyModifiers {
                    control,
                    shift,
                    alt,
                    meta: false,
                };
                let button = u8::try_from(button).unwrap_or(0);
                view.borrow_mut()
                    .terminal
                    .mouse_pressed(&ui, button, x, y, modifiers)
            });
        }
        {
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_terminal_mouse_moved(move |x, y, shift, control, alt| {
                if weak.upgrade().is_some() {
                    let modifiers = terminal::KeyModifiers {
                        control,
                        shift,
                        alt,
                        meta: false,
                    };
                    view.borrow_mut().terminal.mouse_moved(x, y, modifiers);
                }
            });
        }
        {
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_terminal_mouse_released(move |x, y, shift, control, alt| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let modifiers = terminal::KeyModifiers {
                    control,
                    shift,
                    alt,
                    meta: false,
                };
                view.borrow_mut().terminal.mouse_released(&ui, x, y, modifiers);
            });
        }
        {
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_terminal_mouse_cancelled(move || {
                if weak.upgrade().is_some() {
                    view.borrow_mut().terminal.mouse_cancelled();
                }
            });
        }
        {
            let (weak, view) = (ui.as_weak(), view.clone());
            ui.on_terminal_wheel(move |x, y, delta, shift, control, alt| {
                if weak.upgrade().is_some() {
                    let modifiers = terminal::KeyModifiers {
                        control,
                        shift,
                        alt,
                        meta: false,
                    };
                    view.borrow_mut().terminal.wheel(x, y, delta, modifiers);
                }
            });
        }

        skills::bind(ui, &controller, &view);
        scripts::bind(ui, &controller, &view);
        voice::bind(ui, controller.clone(), &view);

        let poll_timer = Timer::default();
        let terminal_timer = Rc::new(Timer::default());
        let terminal_active = Rc::new(Cell::new(false));
        {
            let (weak, controller, view, api) =
                (ui.as_weak(), controller.clone(), view.clone(), api.clone());
            let cfgs = agent_configs.clone();
            let motion_timer = motion_timer.clone();
            let motion_active = motion_active.clone();
            let terminal_timer = terminal_timer.clone();
            let terminal_active = terminal_active.clone();
            poll_timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
                if let Some(ui) = weak.upgrade() {
                    let focused = i_slint_core::window::WindowInner::from_pub(ui.window()).active()
                        && ui.get_thread_notice_visible();
                    let mut controller = controller.borrow_mut();
                    let selected = controller.selection();
                    controller.set_notice_view(selected, focused, std::time::Instant::now());
                    let active = i_slint_core::window::WindowInner::from_pub(ui.window()).active();
                    view.borrow().watch_outside_changes(&mut controller, active);
                }
                let mut changed = {
                    let mut controller = controller.borrow_mut();
                    let mut view = view.borrow_mut();
                    weak.upgrade().is_some_and(|ui| sync_diff_contents(&ui, &mut controller))
                        | view.connect_selected(&mut controller)
                        | view.transcript_due()
                        | view.git.refresh_workspace(&mut controller)
                        | controller.poll()
                };
                let (api_changed, stopped) = service_api(&api, &controller);
                changed |= api_changed;
                if stopped {
                    let _ = slint::quit_event_loop();
                    return;
                }
                if let Some(ui) = weak.upgrade() {
                    {
                        let mut controller_guard = controller.borrow_mut();
                        let mut api_guard = api.borrow_mut();
                        let mut state = view.borrow_mut();
                        approvals::sync(
                            &ui,
                            api_guard.as_mut(),
                            &mut controller_guard,
                            &mut state,
                        );
                    }
                    let controller_guard = controller.borrow();
                    let mut state = view.borrow_mut();
                    if changed {
                        sync_configs(&ui, &cfgs, &controller_guard);
                        refresh(&ui, &controller_guard, &mut state);
                    } else {
                        mcp_connections::sync(&ui, &controller_guard, &mut state.mcp_connections);
                        state.git.sync(&ui, &controller_guard);
                        state.sync_diff_browser(&ui);
                    }
                    let pending_tab = state.git.take_pending_tab();
                    drop(state);
                    voice::tick(&ui, &controller_guard, &view);
                    drop(controller_guard);
                    if let Some(tab) = pending_tab {
                        ui.set_right_tab(tab);
                    }
                    let terminal_needed = ui.get_right_visible() && ui.get_right_tab() == 3;
                    if terminal_needed != terminal_active.get() {
                        terminal_active.set(terminal_needed);
                        if terminal_needed {
                            start_terminal_timer(&ui, &terminal_timer, &controller, &view);
                        } else {
                            terminal_timer.stop();
                        }
                    }
                    if terminal_needed {
                        view.borrow_mut().terminal.tick(&ui, &controller.borrow());
                    } else {
                        view.borrow_mut().terminal.prune(&controller.borrow());
                    }
                    sync_motion(&ui, &motion_timer, &motion_active, &view.borrow());
                }
            });
        }

        let save_timer = Timer::default();
        {
            let controller = controller.clone();
            save_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
                if let Err(error) = controller.borrow_mut().autosave() {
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
            _poll_timer: poll_timer,
            _save_timer: save_timer,
            _terminal_timer: terminal_timer,
            _motion_timer: motion_timer,
            _motion_active: motion_active,
        }
    }

    /// Applies pending controller events and refreshes the window models.
    pub fn pump(&self, ui: &AppWindow) -> bool {
        let mut changed = {
            let mut controller = self.controller.borrow_mut();
            let mut view = self.view.borrow_mut();
            sync_diff_contents(ui, &mut controller)
                | view.connect_selected(&mut controller)
                | view.transcript_due()
                | view.git.refresh_workspace(&mut controller)
                | controller.poll()
        };
        let (api_changed, stopped) = service_api(&self.api, &self.controller);
        changed |= api_changed;
        if stopped {
            let _ = slint::quit_event_loop();
        }
        {
            let mut controller_guard = self.controller.borrow_mut();
            let mut api_guard = self.api.borrow_mut();
            let mut view_guard = self.view.borrow_mut();
            approvals::sync(
                ui,
                api_guard.as_mut(),
                &mut controller_guard,
                &mut view_guard,
            );
        }
        let controller = self.controller.borrow();
        if changed {
            sync_configs(ui, &self.agent_configs, &controller);
        }
        let mut view = self.view.borrow_mut();
        if changed {
            refresh(ui, &controller, &mut view);
        } else {
            view.git.sync(ui, &controller);
            view.sync_diff_browser(ui);
        }
        let pending_tab = view.git.take_pending_tab();
        let terminal_needed = ui.get_right_visible() && ui.get_right_tab() == 3;
        if terminal_needed {
            view.terminal.tick(ui, &controller);
        } else {
            view.terminal.prune(&controller);
        }
        drop(view);
        voice::tick(ui, &controller, &self.view);
        drop(controller);
        if let Some(tab) = pending_tab {
            ui.set_right_tab(tab);
        }
        sync_motion(
            ui,
            &self._motion_timer,
            &self._motion_active,
            &self.view.borrow(),
        );
        changed
    }

    /// Refreshes the window models from the current controller state.
    pub fn refresh(&self, ui: &AppWindow) {
        {
            let mut controller_guard = self.controller.borrow_mut();
            let mut api_guard = self.api.borrow_mut();
            let mut view_guard = self.view.borrow_mut();
            approvals::sync(
                ui,
                api_guard.as_mut(),
                &mut controller_guard,
                &mut view_guard,
            );
        }
        let controller = self.controller.borrow();
        let settings = controller.voice_settings().clone();
        let roots = controller.voice_roots().owned();
        let mut view = self.view.borrow_mut();
        refresh(ui, &controller, &mut view);
        view.voice.sync(ui, &settings, roots.borrowed());
        drop(view);
        sync_motion(
            ui,
            &self._motion_timer,
            &self._motion_active,
            &self.view.borrow(),
        );
    }

    /// Test hook: installs deterministic audio and a canned transcript so the
    /// voice pipeline can be exercised without a microphone or a model.
    #[doc(hidden)]
    pub fn set_voice_test_input(
        &self,
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u16,
        transcript: &str,
    ) {
        self.view.borrow_mut().voice.set_test_voice(
            samples,
            sample_rate,
            channels,
            transcript.to_owned(),
        );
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
    server.publish(&mut controller);
    let stopped = server.shutdown_requested();
    drop(controller);
    (changed, stopped)
}

#[cfg(test)]
mod import_batch_tests;
#[cfg(test)]
mod tests;

//! Headless composition of chat state, ACP segment workers and local storage.
//!
//! Commands mutate the domain synchronously and turn [`TurnEffect`] values into
//! work on per-segment worker threads. Worker events are applied on the caller's
//! thread by [`Controller::poll`], so a Slint bridge can refresh its models in
//! one place. Stale workers, stale tickets and mismatched sessions are dropped.

use super::handoff::{self, HandoffPrompt};
use super::opencode_sessions::SessionServer;
use crate::acp::wire::{
    AvailableCommandsUpdate, CompactionStatus, CompactionUpdate, ConfigOptionUpdate,
    CurrentModeUpdate, LegacySessionModelState, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigOptionValue, SessionConfigSelectOptions,
    SessionModeState, UsageUpdate,
};
use crate::acp::{
    self, ClientRequest, CloseReason, Connection, Event, Launch, LoadSessionResponse,
    PermissionOption, RequestId, ResumeSessionResponse, RpcError, SessionId, SessionInfo,
    SessionNotification, SessionUpdate, StopReason,
};
use crate::agents::{self, AgentId, LaunchError};
use crate::domain::{
    ChatState, ContextHandoff, FinishOutcome, HistoryEntry, IdGenerator, MessageKind, QueueEntryId,
    SegmentId, SendNowOutcome, SendOutcome, StopOutcome, Thread, ThreadId, ThreadStatus,
    ToolStatus, ToolUpdate, TurnEffect, TurnOutcome, TurnTicket,
};
use crate::extensions::{
    ContributionKind, ExtensionHost, HookOutcome, PackageInspection, PluginSummary, PluginView,
    SurfaceSummary,
};
use crate::managed::{
    self, InstallError, ManagedCheckStatus, ManagedInstall, ManagedSettings, ManagedStatus, Phase,
    Plan,
};
use crate::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use serde::Serialize;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(30);
const EVENT_POLL: Duration = Duration::from_millis(20);

/// Builds the launch configuration for a stable agent identity. Tests inject a
/// fixture; the application uses the production discovery helpers.
pub type LaunchProvider = Arc<dyn Fn(AgentId) -> Result<Launch, LaunchError> + Send + Sync>;

/// A stable identity for one outstanding permission request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PermissionId(u64);

impl PermissionId {
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The data the owning chat needs to display a permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionView {
    pub id: PermissionId,
    pub thread: ThreadId,
    pub title: String,
    pub options: Vec<String>,
}

/// Why a send was rejected. Hook denials are returned with the plugin and hook
/// identity so both the desktop and the API can report the same reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendRejection {
    HookDenied {
        plugin: String,
        hook: String,
        message: String,
    },
    Rejected,
}

impl std::fmt::Display for SendRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HookDenied {
                plugin,
                hook,
                message,
            } => write!(
                formatter,
                "Plugin {plugin} hook {hook} denied the message: {message}"
            ),
            Self::Rejected => formatter.write_str("The thread cannot accept a prompt now"),
        }
    }
}

/// One selectable value in an adapter-advertised session config option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigChoice {
    pub value: String,
    pub label: String,
    pub group: String,
}

/// The current control shape of a session config option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigControl {
    Select {
        current: String,
        choices: Vec<ConfigChoice>,
    },
    Boolean {
        current: bool,
    },
}

/// A normalized `configOptions` entry, including its stable adapter IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub category: String,
    /// True for the pre-configOptions `modes` field, submitted via `session/set_mode`.
    pub legacy_mode: bool,
    /// True for the pre-configOptions `models` field, submitted via `session/set_model`.
    pub legacy_model: bool,
    pub control: ConfigControl,
}

/// Reported context usage. Absent until the adapter sends `usage_update`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextUsage {
    pub used: u64,
    pub size: u64,
}

/// All live configuration state for one chat, preserved while switching chats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionConfigState {
    pub options: Vec<ConfigOption>,
    pub usage: Option<ContextUsage>,
}

/// One finished turn offered as a fork anchor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkAnchor {
    pub id: crate::domain::TurnId,
    pub label: String,
}

/// One session reported by an adapter for the sidebar import flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSession {
    pub agent: AgentId,
    pub session_id: String,
    pub workspace: PathBuf,
    pub title: Option<String>,
    pub updated_at: Option<String>,
}

fn activity_date(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.to_utc())
}

impl ImportSession {
    /// The adapter title, or a stable fallback that still names the agent.
    #[must_use]
    pub fn display_title(&self) -> String {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map_or_else(
                || format!("{} session", self.agent.display_name()),
                ToOwned::to_owned,
            )
    }
}

/// The import picker's observable state. Listing and pagination run off the UI
/// thread; the controller only exposes the latest generation's results.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportState {
    pub agent: Option<AgentId>,
    pub sessions: Vec<ImportSession>,
    pub next_cursor: Option<String>,
    pub error: Option<String>,
    pub loading: bool,
    pub unsupported: bool,
}

impl ImportState {
    #[must_use]
    pub fn status(&self) -> &'static str {
        if self.unsupported {
            "unsupported"
        } else if self.error.is_some() {
            "error"
        } else if self.loading {
            if self.sessions.is_empty() {
                "loading"
            } else {
                "loading-more"
            }
        } else if self.sessions.is_empty() {
            "empty"
        } else {
            "ready"
        }
    }

    #[must_use]
    pub fn can_load_more(&self) -> bool {
        !self.loading && self.next_cursor.is_some()
    }
}

/// The latest workspace diff and whether a newer request is in flight.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct DiffSnapshot {
    pub branch: String,
    pub files: Vec<crate::git_diff::DiffFile>,
    pub error: Option<String>,
    pub truncated: bool,
    pub loading: bool,
    /// Increments only when a new snapshot is applied, so a view can keep its
    /// expansion state while an explicit refresh is loading.
    pub revision: u64,
}

/// Adapter commands relevant to the chat controls.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionCommands {
    compact: Option<String>,
}

struct CompactRun {
    ticket: TurnTicket,
    confirmed: bool,
    cancelled: bool,
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffRequest {
    generation: u64,
    workspace: PathBuf,
}

struct DiffEvent {
    thread: ThreadId,
    request: DiffRequest,
    result: crate::git_diff::WorkspaceDiff,
}

/// A user choice submitted through [`Controller::configure`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigSelection {
    Value(String),
    Boolean(bool),
}

struct PendingConfigEdit {
    option_id: String,
    submitted: ConfigControl,
    /// Notification epoch at submission time. A later sequence-less legacy
    /// notification answers the request instead of its empty response.
    notification_epoch: u64,
}

struct PendingCliChange {
    segment: SegmentId,
    agent: AgentId,
    carry_context: bool,
    title: Option<String>,
}

/// Per-option reconciliation state. `latest_requested` orders submissions,
/// `latest_applied` orders authoritative responses, `notification_epoch` marks
/// sequence-less notifications that answer a pending request, and
/// `authoritative` is the last adapter-confirmed control used for rollback.
#[derive(Clone, Debug, Default)]
struct ConfigOptionTracking {
    latest_requested: u64,
    latest_applied: u64,
    notification_epoch: u64,
    authoritative: Option<ConfigControl>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PermissionDecision {
    Selected(String),
    Cancelled,
}

enum ImportCommand {
    Next,
    Shutdown,
}

enum ImportEventKind {
    Page {
        sessions: Vec<ImportSession>,
        next_cursor: Option<String>,
    },
    Problem {
        message: String,
        unsupported: bool,
    },
}

struct ImportEvent {
    generation: u64,
    kind: ImportEventKind,
}

struct ImportHandle {
    generation: u64,
    tx: Sender<ImportCommand>,
}

struct ManagedJob {
    job: u64,
    cancel: Arc<AtomicBool>,
    status: ManagedStatus,
    join: Option<JoinHandle<()>>,
}

struct ManagedOutcome {
    install: ManagedInstall,
    check: ManagedCheckStatus,
}

enum ManagedEventKind {
    Progress {
        state: String,
        progress: i32,
        detail: String,
    },
    Finished {
        result: Box<Result<ManagedOutcome, InstallError>>,
    },
}

struct ManagedEvent {
    agent: AgentId,
    job: u64,
    kind: ManagedEventKind,
}

enum WorkerCommand {
    Prompt {
        ticket: TurnTicket,
        text: String,
        handoff: Option<HandoffPrompt>,
    },
    Cancel,
    Permission {
        local_id: u64,
        decision: PermissionDecision,
    },
    SetConfig {
        seq: u64,
        option_id: String,
        value: SessionConfigOptionValue,
    },
    SetMode {
        seq: u64,
        option_id: String,
        mode_id: String,
    },
    SetModel {
        seq: u64,
        option_id: String,
        model_id: String,
    },
    SetTitle {
        title: String,
    },
    Shutdown,
}

enum WorkerEventKind {
    Ready {
        session: SessionId,
        config_options: Vec<SessionConfigOption>,
        modes: Option<SessionModeState>,
        models: Option<LegacySessionModelState>,
    },
    PromptStarted {
        ticket: TurnTicket,
    },
    Update {
        session: SessionId,
        ticket: Option<TurnTicket>,
        update: Box<SessionUpdate>,
    },
    Replay {
        session: SessionId,
        updates: Vec<SessionNotification>,
    },
    Permission {
        session: SessionId,
        ticket: TurnTicket,
        local_id: u64,
        title: String,
        option_ids: Vec<String>,
        labels: Vec<String>,
    },
    PromptFinished {
        ticket: TurnTicket,
        result: Result<StopReason, String>,
    },
    Notice {
        message: String,
    },
    LegacyModelUpdate {
        session: SessionId,
        model_id: String,
    },
    Closed {
        reason: CloseReason,
    },
    ConfigResult {
        seq: u64,
        option_id: String,
        result: Result<Option<Vec<SessionConfigOption>>, String>,
    },
    SetupFailed {
        ticket: Option<TurnTicket>,
        message: String,
    },
}

struct WorkerEvent {
    worker: u64,
    segment: SegmentId,
    generation: u64,
    kind: WorkerEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeState {
    Alive,
    Failed,
    Disconnected,
}

/// Whether a reconnect request reopened a session or found it already live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectOutcome {
    AlreadyConnected,
    Reopening,
}

struct WorkerHandle {
    worker: u64,
    tx: Sender<WorkerCommand>,
    stop: Arc<AtomicBool>,
    state: RuntimeState,
    // A live worker can queue commands before its session is ready.
    setting_up: bool,
    join: Option<JoinHandle<()>>,
}

struct PendingPermission {
    view: PermissionView,
    segment: SegmentId,
    ticket: TurnTicket,
    option_ids: Vec<String>,
    local_id: u64,
    tx: Sender<WorkerCommand>,
}

/// The application-facing chat controller.
pub struct Controller {
    chat: ChatState,
    store: Option<Store>,
    ui: UiSettings,
    agents: AgentSettings,
    launch: LaunchProvider,
    launch_settings: Option<Arc<Mutex<AgentSettings>>>,
    launch_env: HashMap<AgentId, Vec<(OsString, OsString)>>,
    mcp_servers: Vec<crate::acp::wire::McpServer>,
    workers: HashMap<SegmentId, WorkerHandle>,
    events_tx: Sender<WorkerEvent>,
    events_rx: Receiver<WorkerEvent>,
    imports_tx: Sender<ImportEvent>,
    imports_rx: Receiver<ImportEvent>,
    import: ImportState,
    import_worker: Option<ImportHandle>,
    next_import: u64,
    managed: ManagedSettings,
    managed_root: Option<PathBuf>,
    managed_jobs: HashMap<AgentId, ManagedJob>,
    managed_tx: Sender<ManagedEvent>,
    managed_rx: Receiver<ManagedEvent>,
    next_managed: u64,
    permissions: Vec<PendingPermission>,
    pending_cli: HashMap<ThreadId, PendingCliChange>,
    cli_errors: HashMap<ThreadId, String>,
    handoff_dir: Option<PathBuf>,
    configs: HashMap<ThreadId, SessionConfigState>,
    config_seq: HashMap<ThreadId, u64>,
    config_tracking: HashMap<ThreadId, HashMap<String, ConfigOptionTracking>>,
    pending_config: HashMap<(ThreadId, u64), PendingConfigEdit>,
    commands: HashMap<(ThreadId, SegmentId), SessionCommands>,
    compactions: HashMap<ThreadId, CompactRun>,
    diffs: HashMap<ThreadId, DiffSnapshot>,
    diff_requests: HashMap<ThreadId, DiffRequest>,
    transcript_revisions: HashMap<ThreadId, HashMap<crate::domain::MessageId, u64>>,
    transcript_revision_seq: u64,
    diff_tx: Sender<DiffEvent>,
    diff_rx: Receiver<DiffEvent>,
    next_diff: u64,
    next_permission: u64,
    next_worker: u64,
    revision: u64,
    dirty: bool,
    startup_error: Option<String>,
    extensions: Option<ExtensionHost>,
}

impl Controller {
    /// Loads persisted state and starts from an empty store when none exists.
    /// Unreadable data is surfaced without being overwritten by automatic saves.
    #[must_use]
    pub fn load(store: Option<Store>, launch: LaunchProvider) -> Self {
        let (state, error) = Self::load_state(store.as_ref());
        Self::new(store, state, error, launch)
    }

    fn load_state(store: Option<&Store>) -> (PersistedState, Option<String>) {
        match store {
            Some(store) => {
                let (state, error) = store.load_recovering();
                (state, error.map(|error| error.to_string()))
            }
            None => (PersistedState::empty(UiSettings::default()), None),
        }
    }

    /// Builds a controller from already loaded state. `startup_error` disables
    /// automatic saving so an unreadable store is not replaced.
    #[must_use]
    pub fn new(
        store: Option<Store>,
        mut state: PersistedState,
        startup_error: Option<String>,
        launch: LaunchProvider,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        let (imports_tx, imports_rx) = mpsc::channel();
        let (diff_tx, diff_rx) = mpsc::channel();
        let (managed_tx, managed_rx) = mpsc::channel();
        let ui = state.ui.clone();
        let agents = state.agents.clone();
        let managed = state.managed.clone();
        let managed_root = store
            .as_ref()
            .and_then(|store| store.path().parent())
            .map(|directory| directory.join("managed"));
        for thread in &mut state.threads {
            let Some(handoff) = thread.handoff.as_mut() else {
                continue;
            };
            if let Some(file) = handoff.file.take() {
                handoff::remove(&file);
            }
            if !handoff.pending {
                handoff.pending = true;
                handoff.attempted = true;
                handoff.error.get_or_insert_with(|| {
                    "The previous context delivery outcome is unknown; it will be retried."
                        .to_owned()
                });
            }
        }
        Self {
            chat: state.into_chat(),
            store,
            ui,
            agents,
            launch,
            launch_settings: None,
            launch_env: HashMap::new(),
            mcp_servers: Vec::new(),
            workers: HashMap::new(),
            events_tx,
            events_rx,
            imports_tx,
            imports_rx,
            import: ImportState::default(),
            import_worker: None,
            next_import: 1,
            managed,
            managed_root,
            managed_jobs: HashMap::new(),
            managed_tx,
            managed_rx,
            next_managed: 1,
            permissions: Vec::new(),
            pending_cli: HashMap::new(),
            cli_errors: HashMap::new(),
            handoff_dir: None,
            configs: HashMap::new(),
            config_seq: HashMap::new(),
            config_tracking: HashMap::new(),
            pending_config: HashMap::new(),
            commands: HashMap::new(),
            compactions: HashMap::new(),
            diffs: HashMap::new(),
            diff_requests: HashMap::new(),
            transcript_revisions: HashMap::new(),
            transcript_revision_seq: 1,
            diff_tx,
            diff_rx,
            next_diff: 1,
            next_permission: 1,
            next_worker: 1,
            revision: 1,
            dirty: false,
            startup_error,
            extensions: None,
        }
    }

    /// Uses the current per-agent settings for each launch, falling back to
    /// production adapter discovery when an agent has no saved setting.
    #[must_use]
    pub fn production(store: Option<Store>) -> Self {
        let (state, error) = Self::load_state(store.as_ref());
        let settings = Arc::new(Mutex::new(state.agents.clone()));
        let launch_settings = Arc::clone(&settings);
        let launch: LaunchProvider = Arc::new(move |agent| {
            let settings = launch_settings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match settings
                .agents
                .iter()
                .find(|setting| setting.id == agent.as_str())
            {
                Some(setting) if setting.enabled => {
                    crate::agents::launch_from_fields(&setting.command, &setting.args, &setting.env)
                }
                Some(_) => Err(LaunchError::Disabled),
                None => crate::agents::launch_for(agent),
            }
        });
        let mut controller = Self::new(store, state, error, launch);
        controller.launch_settings = Some(settings);
        if let Some(directory) = controller
            .store
            .as_ref()
            .and_then(|store| store.path().parent())
            .map(Path::to_path_buf)
        {
            let mut host = ExtensionHost::open(directory);
            host.start_enabled();
            controller.extensions = Some(host);
        }
        controller
    }

    #[must_use]
    pub fn extensions(&self) -> Option<&ExtensionHost> {
        self.extensions.as_ref()
    }

    fn plugin_host(&self) -> Result<&ExtensionHost, String> {
        self.extensions
            .as_ref()
            .ok_or_else(|| "plugin support is unavailable for this profile".to_owned())
    }

    fn plugin_host_mut(&mut self) -> Result<&mut ExtensionHost, String> {
        self.extensions
            .as_mut()
            .ok_or_else(|| "plugin support is unavailable for this profile".to_owned())
    }

    pub fn plugin_list(&self) -> Result<Vec<PluginSummary>, String> {
        Ok(self.plugin_host()?.list())
    }

    #[must_use]
    pub fn plugin_startup_error(&self) -> Option<&str> {
        self.extensions
            .as_ref()
            .and_then(ExtensionHost::startup_error)
    }

    pub fn plugin_inspect_installed(&self, id: &str) -> Result<PluginSummary, String> {
        self.plugin_host()?
            .summary(id)
            .ok_or_else(|| format!("plugin {id} is not installed"))
    }

    pub fn plugin_inspect_source(
        &mut self,
        source: &Path,
        digest: Option<&str>,
    ) -> Result<PackageInspection, String> {
        let result = self.plugin_host_mut()?.inspect_source(source, digest);
        self.touch();
        result
    }

    pub fn plugin_install(
        &mut self,
        source: &Path,
        digest: Option<&str>,
    ) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.install(source, digest);
        self.touch();
        result
    }

    pub fn plugin_configure(
        &mut self,
        id: &str,
        settings: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.configure(id, settings);
        self.touch();
        result
    }

    pub fn plugin_enable(&mut self, id: &str) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.enable(id);
        self.touch();
        result
    }

    pub fn plugin_disable(&mut self, id: &str) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.disable(id);
        self.touch();
        result
    }

    pub fn plugin_update(
        &mut self,
        id: &str,
        source: &Path,
        digest: Option<&str>,
        accept_capabilities: bool,
    ) -> Result<PluginSummary, String> {
        let result = self
            .plugin_host_mut()?
            .update(id, source, digest, accept_capabilities);
        self.touch();
        result
    }

    pub fn plugin_uninstall(&mut self, id: &str) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.uninstall(id);
        self.touch();
        result
    }

    pub fn plugin_invoke(
        &mut self,
        id: &str,
        kind: ContributionKind,
        contribution: &str,
        input: serde_json::Value,
        timeout_ms: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let result = self
            .plugin_host_mut()?
            .invoke(id, kind, contribution, input, timeout_ms);
        self.touch();
        result
    }

    pub fn plugin_health(&mut self, id: &str) -> Result<serde_json::Value, String> {
        let result = self.plugin_host_mut()?.health(id);
        self.touch();
        result
    }

    pub fn plugin_views(&self) -> Result<Vec<SurfaceSummary>, String> {
        Ok(self.plugin_host()?.surfaces())
    }

    /// Opens a live contributed view. URL surfaces open in the external
    /// browser; panel surfaces return the owner-bound custom content.
    pub fn plugin_open_view(&mut self, view_id: &str) -> Result<PluginView, String> {
        let view = self.plugin_host_mut()?.open_view(view_id);
        if let Ok(view) = &view
            && view.kind == "url"
            && let Some(url) = &view.url
        {
            crate::browser::open_external_url(url)?;
        }
        self.touch();
        view
    }

    pub fn plugin_view_message(
        &mut self,
        view_id: &str,
        message: serde_json::Value,
    ) -> Result<PluginView, String> {
        let result = self.plugin_host_mut()?.send_view_message(view_id, message);
        self.touch();
        result
    }

    /// Re-evaluates supervised runtimes so a lifecycle change or a revoked
    /// grant becomes visible without restarting the desktop.
    pub fn plugin_refresh(&mut self) -> bool {
        self.poll()
    }

    pub fn plugin_pre_action(&mut self, action: &str, input: serde_json::Value) -> HookOutcome {
        let Some(host) = &mut self.extensions else {
            return HookOutcome::Continue;
        };
        let outcome = host.run_pre_action(action, input);
        self.touch();
        outcome
    }

    pub fn plugin_action_post(&mut self, action: &str, result: &serde_json::Value) {
        if let Some(host) = &mut self.extensions {
            host.emit_action_post(action, result);
        }
    }

    #[must_use]
    pub fn threads(&self) -> &[Thread] {
        &self.chat.threads
    }

    #[must_use]
    pub fn selection(&self) -> Option<ThreadId> {
        self.chat.selection
    }

    #[must_use]
    pub fn thread(&self, id: ThreadId) -> Option<&Thread> {
        self.chat.thread(id)
    }

    /// Increments whenever the observable state changes.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// UI-only content revision for one transcript row. Rows start at zero and
    /// advance whenever a streamed, tool or compaction update changes them.
    /// This derived map is never persisted.
    #[must_use]
    pub fn transcript_revision(&self, thread: ThreadId, message: crate::domain::MessageId) -> u64 {
        self.transcript_revisions
            .get(&thread)
            .and_then(|rows| rows.get(&message))
            .copied()
            .unwrap_or(0)
    }

    fn note_transcript_change(&mut self, thread: ThreadId, message: crate::domain::MessageId) {
        self.transcript_revision_seq = self.transcript_revision_seq.wrapping_add(1);
        self.transcript_revisions
            .entry(thread)
            .or_default()
            .insert(message, self.transcript_revision_seq);
    }

    #[cfg(test)]
    pub(crate) fn test_seed_transcript(
        &mut self,
        thread: ThreadId,
        messages: Vec<crate::domain::Message>,
    ) {
        if let Some(thread) = self.chat.thread_mut(thread) {
            thread.messages = messages;
        }
        self.transcript_revisions.remove(&thread);
    }

    #[cfg(test)]
    pub(crate) fn test_insert_transcript(
        &mut self,
        thread: ThreadId,
        index: usize,
        messages: Vec<crate::domain::Message>,
    ) {
        if let Some(thread) = self.chat.thread_mut(thread) {
            let index = index.min(thread.messages.len());
            thread.messages.splice(index..index, messages);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_edit_transcript(
        &mut self,
        thread: ThreadId,
        message: crate::domain::MessageId,
        text: impl Into<String>,
    ) {
        let text = text.into();
        if let Some(thread) = self.chat.thread_mut(thread)
            && let Some(entry) = thread.messages.iter_mut().find(|entry| entry.id == message)
        {
            entry.text = text;
        }
        self.note_transcript_change(thread, message);
    }

    #[cfg(test)]
    pub(crate) fn test_edit_transcript_kind(
        &mut self,
        thread: ThreadId,
        message: crate::domain::MessageId,
        kind: crate::domain::MessageKind,
        text: impl Into<String>,
    ) {
        let text = text.into();
        if let Some(thread) = self.chat.thread_mut(thread)
            && let Some(entry) = thread.messages.iter_mut().find(|entry| entry.id == message)
        {
            entry.kind = kind;
            entry.text = text;
        }
        self.note_transcript_change(thread, message);
    }

    #[must_use]
    pub fn startup_error(&self) -> Option<&str> {
        self.startup_error.as_deref()
    }

    #[must_use]
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    #[must_use]
    pub fn agent_settings(&self) -> &AgentSettings {
        &self.agents
    }

    #[must_use]
    pub fn ui_settings(&self) -> &UiSettings {
        &self.ui
    }

    /// Replaces the persisted interface state. Returns whether anything changed.
    pub fn set_ui_settings(&mut self, settings: UiSettings) -> bool {
        if self.ui == settings {
            return false;
        }
        self.ui = settings;
        self.touch();
        true
    }

    /// The live adapter configuration for one chat. Switching chats only
    /// switches which state is shown; the per-chat selections are retained.
    #[must_use]
    pub fn session_config(&self, id: ThreadId) -> SessionConfigState {
        self.configs.get(&id).cloned().unwrap_or_default()
    }

    /// Whether the current session advertised a compact command and can accept
    /// one without interrupting another turn.
    #[must_use]
    pub fn can_compact(&self, id: ThreadId) -> bool {
        self.compact_error(id).is_none()
    }

    pub(crate) fn chat_activity(&self, id: ThreadId) -> &'static str {
        if self.compactions.contains_key(&id) {
            return "Compacting context…";
        }
        let Some(segment) = self.chat.thread(id).and_then(Thread::current_segment) else {
            return "";
        };
        if !self
            .workers
            .get(&segment.id)
            .is_some_and(|worker| worker.state == RuntimeState::Alive && worker.setting_up)
        {
            return "";
        }
        if segment.session_id.is_none() {
            "Connecting to agent…"
        } else if segment.imported && !segment.history_known {
            "Importing session…"
        } else {
            "Resuming session…"
        }
    }

    /// Runs the explicitly advertised compact command through the ACP prompt
    /// boundary. No slash command is assumed when the adapter did not list one.
    pub fn compact(&mut self, id: ThreadId) -> Result<(), String> {
        if let Some(error) = self.compact_error(id) {
            return Err(error);
        }
        let segment = self
            .chat
            .thread(id)
            .and_then(|thread| thread.active_segment)
            .ok_or_else(|| "Send a message before compacting this chat.".to_owned())?;
        let command = self
            .commands
            .get(&(id, segment))
            .and_then(|commands| commands.compact.clone())
            .ok_or_else(|| "This agent does not advertise a compact command.".to_owned())?;
        let text = if command.starts_with('/') {
            command
        } else {
            format!("/{command}")
        };
        let ChatState { threads, ids, .. } = &mut self.chat;
        let thread = threads
            .iter_mut()
            .find(|thread| thread.id == id)
            .ok_or_else(|| "thread no longer exists".to_owned())?;
        let effect = thread
            .start_compaction(ids, text)
            .ok_or_else(|| "The chat is not ready to compact.".to_owned())?;
        let ticket = effect.ticket();
        self.compactions.insert(
            id,
            CompactRun {
                ticket,
                confirmed: false,
                cancelled: false,
                error: None,
            },
        );
        self.dispatch(effect);
        self.touch();
        Ok(())
    }

    fn compact_error(&self, id: ThreadId) -> Option<String> {
        let Some(thread) = self.chat.thread(id) else {
            return Some("thread no longer exists".to_owned());
        };
        if self.pending_cli.contains_key(&id) {
            return Some("A CLI change is in progress.".to_owned());
        }
        if thread.status != ThreadStatus::Idle || thread.active_turn().is_some() {
            return Some("Stop the active turn before compacting.".to_owned());
        }
        if thread
            .handoff
            .as_ref()
            .is_some_and(|handoff| handoff.pending)
        {
            return Some("Send a message to deliver the pending context first.".to_owned());
        }
        let Some(segment) = thread.active_segment else {
            return Some("Send a message before compacting this chat.".to_owned());
        };
        if thread
            .segment(segment)
            .is_none_or(|segment| segment.session_id.is_none())
        {
            return Some("Send a message before compacting this chat.".to_owned());
        }
        if !self
            .workers
            .get(&segment)
            .is_some_and(|worker| worker.state == RuntimeState::Alive)
        {
            return Some("The agent is not connected.".to_owned());
        }
        if !self
            .commands
            .get(&(id, segment))
            .is_some_and(|commands| commands.compact.is_some())
        {
            return Some("This agent does not advertise a compact command.".to_owned());
        }
        None
    }

    /// Starts a background read of the selected thread's workspace.
    pub fn refresh_diff(&mut self, id: ThreadId) -> bool {
        let Some(workspace) = self.chat.thread(id).map(|thread| thread.workspace.clone()) else {
            return false;
        };
        let request = DiffRequest {
            generation: self.next_diff,
            workspace: workspace.clone(),
        };
        self.next_diff = self.next_diff.wrapping_add(1);
        self.diff_requests.insert(id, request.clone());
        let snapshot = self.diffs.entry(id).or_default();
        snapshot.loading = true;
        let tx = self.diff_tx.clone();
        let spawn = thread::Builder::new()
            .name(format!("akerflux-diff-{}", id.get()))
            .spawn(move || {
                let result = crate::git_diff::read(&workspace);
                let _ = tx.send(DiffEvent {
                    thread: id,
                    request,
                    result,
                });
            });
        if let Err(error) = spawn {
            let snapshot = self.diffs.entry(id).or_default();
            snapshot.loading = false;
            snapshot.error = Some(format!("Could not start the diff job: {error}"));
            return false;
        }
        true
    }

    /// Refreshes the selected thread after startup or an external selection
    /// change.
    pub fn refresh_selected_diff(&mut self) -> bool {
        let Some(id) = self.chat.selection else {
            return false;
        };
        self.refresh_diff(id)
    }

    /// The latest diff for a thread, including whether it is loading.
    #[must_use]
    pub fn diff_snapshot(&self, id: ThreadId) -> Option<&DiffSnapshot> {
        self.diffs.get(&id)
    }

    pub(crate) fn agent_launch_provider(&self) -> LaunchProvider {
        self.launch.clone()
    }

    /// Updates a chat's absolute workspace. Relative paths are rejected because
    /// ACP session creation resolves files against this directory.
    pub fn set_workspace(
        &mut self,
        id: ThreadId,
        workspace: impl Into<PathBuf>,
    ) -> Result<(), String> {
        let workspace = workspace.into();
        if !workspace.is_absolute() {
            return Err("workspace must be an absolute path".into());
        }
        let Some(thread) = self.chat.thread_mut(id) else {
            return Err("thread no longer exists".into());
        };
        if thread.workspace == workspace {
            return Ok(());
        }
        if thread.active_segment.is_some() {
            return Err("workspace can only change before the first message".into());
        }
        thread.set_workspace(workspace)?;
        self.diffs.remove(&id);
        self.diff_requests.remove(&id);
        self.refresh_diff(id);
        self.touch();
        Ok(())
    }

    /// Submits a session configuration change by stable adapter ID. The local
    /// selection is updated immediately and reconciled with the adapter's
    /// authoritative `configOptions` or a failure notice.
    pub fn configure(&mut self, id: ThreadId, option_id: &str, selection: ConfigSelection) -> bool {
        let Some(thread) = self.chat.thread(id) else {
            return false;
        };
        let Some(segment) = thread.active_segment else {
            return false;
        };
        let Some(option) = self
            .configs
            .get(&id)
            .and_then(|state| state.options.iter().find(|option| option.id == option_id))
            .cloned()
        else {
            return false;
        };
        let (value, submitted) = match (&option.control, &selection) {
            (ConfigControl::Select { choices, .. }, ConfigSelection::Value(value)) => {
                if !choices.iter().any(|choice| choice.value == *value) {
                    return false;
                }
                (
                    value.clone(),
                    ConfigControl::Select {
                        current: value.clone(),
                        choices: choices.clone(),
                    },
                )
            }
            (ConfigControl::Boolean { .. }, ConfigSelection::Boolean(value)) => {
                if option.legacy_mode || option.legacy_model {
                    return false;
                }
                (
                    value.to_string(),
                    ConfigControl::Boolean { current: *value },
                )
            }
            _ => return false,
        };
        let Some(worker) = self.workers.get(&segment) else {
            return false;
        };
        if worker.state != RuntimeState::Alive {
            return false;
        }
        let tx = worker.tx.clone();
        let seq = {
            let next = self.config_seq.entry(id).or_insert(0);
            *next = next.wrapping_add(1);
            *next
        };
        let command = if option.legacy_mode {
            WorkerCommand::SetMode {
                seq,
                option_id: option.id.clone(),
                mode_id: value,
            }
        } else if option.legacy_model {
            WorkerCommand::SetModel {
                seq,
                option_id: option.id.clone(),
                model_id: value,
            }
        } else {
            let value = match &selection {
                ConfigSelection::Value(value) => SessionConfigOptionValue::value_id(value.clone()),
                ConfigSelection::Boolean(value) => SessionConfigOptionValue::boolean(*value),
            };
            WorkerCommand::SetConfig {
                seq,
                option_id: option.id.clone(),
                value,
            }
        };
        let tracking = self.config_tracking.entry(id).or_default();
        let entry = tracking
            .entry(option.id.clone())
            .or_insert_with(|| ConfigOptionTracking {
                latest_requested: seq,
                latest_applied: 0,
                notification_epoch: 0,
                authoritative: Some(option.control.clone()),
            });
        entry.latest_requested = seq;
        if entry.authoritative.is_none() {
            entry.authoritative = Some(option.control.clone());
        }
        self.pending_config.insert(
            (id, seq),
            PendingConfigEdit {
                option_id: option.id.clone(),
                submitted: submitted.clone(),
                notification_epoch: entry.notification_epoch,
            },
        );
        if let Some(current) = self.configs.get_mut(&id).and_then(|state| {
            state
                .options
                .iter_mut()
                .find(|option| option.id == option_id)
        }) {
            current.control = submitted;
        }
        if tx.send(command).is_err() {
            self.pending_config.remove(&(id, seq));
            self.restore_authoritative(id, &option.id);
            return false;
        }
        self.touch();
        true
    }

    /// Replaces one agent's launch fields. The production launch provider reads
    /// the same values on the next prompt, so tests and chats agree.
    pub fn upsert_agent_setting(&mut self, setting: AgentSetting) {
        if setting.id.trim().is_empty() {
            return;
        }
        match self
            .agents
            .agents
            .iter_mut()
            .find(|existing| existing.id == setting.id)
        {
            Some(existing) => *existing = setting,
            None => self.agents.agents.push(setting),
        }
        self.sync_launch_settings();
        self.touch();
    }

    #[must_use]
    pub fn managed_settings(&self) -> &ManagedSettings {
        &self.managed
    }

    /// Overrides the app-owned managed installation root. Production derives it
    /// from the selected profile; tests use a disposable directory.
    pub fn set_managed_root(&mut self, root: impl Into<PathBuf>) {
        self.managed_root = Some(root.into());
    }

    #[must_use]
    pub fn managed_status(&self, agent: AgentId) -> ManagedStatus {
        let record = self.managed.get(agent.as_str());
        let selected = record.is_some_and(|record| {
            self.agents.agents.iter().any(|setting| {
                setting.id == agent.as_str()
                    && setting.enabled
                    && setting.command == record.command
                    && setting.args == record.args
            })
        });
        if let Some(job) = self.managed_jobs.get(&agent) {
            let mut status = job.status.clone();
            status.selected = selected;
            status.installed = record.is_some() || status.installed;
            if status.version.is_none() {
                status.version = record.map(|record| record.version.clone());
            }
            return status;
        }
        match record {
            Some(record) => ManagedStatus {
                agent: agent.as_str().to_owned(),
                state: "installed".into(),
                progress: 100,
                detail: if selected {
                    format!(
                        "{} {} is installed by Akerflux. Use Test to check the connection.",
                        agent.display_name(),
                        record.version
                    )
                } else {
                    format!(
                        "{} {} is installed by Akerflux. The previous launch configuration is still selected.",
                        agent.display_name(),
                        record.version
                    )
                },
                version: Some(record.version.clone()),
                installed: true,
                selected,
                check: None,
            },
            None => ManagedStatus::idle(agent),
        }
    }

    #[must_use]
    pub fn managed_statuses(&self) -> Vec<ManagedStatus> {
        crate::agents::SPECS
            .iter()
            .map(|spec| self.managed_status(spec.id))
            .collect()
    }

    /// Starts the catalog installation for one built-in agent on a worker.
    pub fn start_managed_install(&mut self, agent: AgentId) -> Result<ManagedStatus, String> {
        let root = self
            .managed_root
            .as_ref()
            .ok_or_else(|| "managed installation needs an Akerflux profile".to_owned())?
            .join("agents")
            .join(agent.as_str())
            .join(managed::catalog::entry(agent).version);
        let target = crate::managed::Target::current().ok_or_else(|| {
            format!(
                "{} has no managed package for this host ({}).",
                agent.display_name(),
                managed::catalog::host_label()
            )
        })?;
        let plan = Plan::new(agent, target, root).ok_or_else(|| {
            format!(
                "{} has no managed package for {}.",
                agent.display_name(),
                target
            )
        })?;
        self.start_managed_plan(plan)
    }

    /// Starts an explicit plan. Catalog installations use this internally;
    /// disposable tests provide local artifact sources with the same digests.
    #[doc(hidden)]
    pub fn start_managed_plan(&mut self, plan: Plan) -> Result<ManagedStatus, String> {
        if let Some(job) = self.managed_jobs.get(&plan.agent)
            && is_managed_running(&job.status.state)
        {
            return Err(format!(
                "a managed installation for {} is already running",
                plan.agent.display_name()
            ));
        }
        let job = self.next_managed;
        self.next_managed = self.next_managed.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let existing = self.managed.get(plan.agent.as_str()).cloned();
        let extra_env = self
            .launch_env
            .get(&plan.agent)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect::<Vec<_>>();
        let status = ManagedStatus {
            agent: plan.agent.as_str().to_owned(),
            state: "downloading".into(),
            progress: 0,
            detail: format!("Preparing {} {}.", plan.agent.display_name(), plan.version),
            version: Some(plan.version.clone()),
            installed: existing.is_some(),
            selected: false,
            check: None,
        };
        let tx = self.managed_tx.clone();
        let cancel_for_worker = Arc::clone(&cancel);
        let agent = plan.agent;
        let join = match thread::Builder::new()
            .name(format!("akerflux-managed-{}", agent.as_str()))
            .spawn(move || {
                let progress_tx = tx.clone();
                let result = managed::install::install(
                    &plan,
                    existing.as_ref(),
                    &cancel_for_worker,
                    |phase, progress, detail| {
                        let _ = progress_tx.send(ManagedEvent {
                            agent,
                            job,
                            kind: ManagedEventKind::Progress {
                                state: phase.as_str().to_owned(),
                                progress,
                                detail,
                            },
                        });
                    },
                );
                let result = result.map(|install| {
                    let _ = tx.send(ManagedEvent {
                        agent,
                        job,
                        kind: ManagedEventKind::Progress {
                            state: Phase::Checking.as_str().to_owned(),
                            progress: 100,
                            detail: "Running the ACP initialize check.".into(),
                        },
                    });
                    let login_hint = managed::login_hint(agent, &install);
                    let launch =
                        agents::launch_from_fields(&install.command, &install.args, &install.env)
                            .map_err(agents::CheckError::Launch);
                    let check = match launch {
                        Ok(mut launch) => {
                            for (key, value) in &extra_env {
                                launch.env.push((key.into(), value.into()));
                            }
                            managed::check_status_with_login(
                                agents::check_launch(launch, Duration::from_secs(8)),
                                &login_hint,
                            )
                        }
                        Err(error) => managed::check_status_with_login(Err(error), &login_hint),
                    };
                    ManagedOutcome { install, check }
                });
                let _ = tx.send(ManagedEvent {
                    agent,
                    job,
                    kind: ManagedEventKind::Finished {
                        result: Box::new(result),
                    },
                });
            }) {
            Ok(join) => join,
            Err(error) => {
                return Err(format!("could not start the managed installer: {error}"));
            }
        };
        self.managed_jobs.insert(
            agent,
            ManagedJob {
                job,
                cancel,
                status: status.clone(),
                join: Some(join),
            },
        );
        self.touch();
        Ok(status)
    }

    /// Requests cancellation of one running managed installation.
    pub fn cancel_managed_install(&mut self, agent: AgentId) -> Result<ManagedStatus, String> {
        let Some(job) = self.managed_jobs.get_mut(&agent) else {
            return Err(format!(
                "no managed installation for {} is running",
                agent.display_name()
            ));
        };
        if !is_managed_running(&job.status.state) {
            return Err(format!(
                "the managed installation for {} already finished",
                agent.display_name()
            ));
        }
        job.cancel.store(true, Ordering::SeqCst);
        job.status.detail = "Cancelling the managed installation.".into();
        let status = job.status.clone();
        self.touch();
        Ok(status)
    }

    fn apply_managed(&mut self, event: ManagedEvent) -> bool {
        let Some(mut job) = self.managed_jobs.remove(&event.agent) else {
            return false;
        };
        if job.job != event.job {
            self.managed_jobs.insert(event.agent, job);
            return false;
        }
        match event.kind {
            ManagedEventKind::Progress {
                state,
                progress,
                detail,
            } => {
                if is_managed_running(&job.status.state) {
                    job.status.state = state;
                    job.status.progress = progress;
                    job.status.detail = detail;
                }
            }
            ManagedEventKind::Finished { result } => {
                let cancelled = job.cancel.load(Ordering::SeqCst);
                match *result {
                    Err(error) => {
                        let cancelled = cancelled || matches!(error, InstallError::Cancelled);
                        let persisted = self.managed.get(event.agent.as_str());
                        job.status.state = if cancelled {
                            "cancelled".into()
                        } else {
                            "failed".into()
                        };
                        job.status.progress = 0;
                        job.status.installed = persisted.is_some();
                        job.status.version = persisted.map(|record| record.version.clone());
                        job.status.detail = if cancelled {
                            "Installation cancelled. The previous connection and settings were kept."
                                .into()
                        } else {
                            format!(
                                "Installation failed: {error}. The previous connection and settings were kept."
                            )
                        };
                    }
                    Ok(outcome) => {
                        let record = outcome.install;
                        job.status.installed = true;
                        job.status.version = Some(record.version.clone());
                        if cancelled {
                            self.managed.upsert(record);
                            job.status.state = "cancelled".into();
                            job.status.progress = 0;
                            job.status.detail = "Installation completed after cancellation; the previous connection and settings were kept.".into();
                        } else if outcome.check.outcome == "available" {
                            self.managed.upsert(record.clone());
                            self.upsert_agent_setting(AgentSetting {
                                id: record.agent.clone(),
                                enabled: true,
                                command: record.command.clone(),
                                args: record.args.clone(),
                                env: record.env.clone(),
                            });
                            job.status.state = "installed".into();
                            job.status.progress = 100;
                            job.status.detail = format!(
                                "Installed {} {}. {}",
                                event.agent.display_name(),
                                record.version,
                                outcome.check.detail
                            );
                            job.status.selected = true;
                        } else {
                            self.managed.upsert(record);
                            job.status.state = outcome.check.outcome.clone();
                            job.status.progress = 100;
                            job.status.detail = format!(
                                "Installed, but the ACP check did not pass. {}",
                                outcome.check.detail
                            );
                        }
                        job.status.check = Some(outcome.check);
                    }
                }
                if let Some(join) = job.join.take() {
                    let _ = join.join();
                }
            }
        }
        self.managed_jobs.insert(event.agent, job);
        self.touch();
        true
    }

    /// A display state that combines the turn status with the live connection.
    #[must_use]
    pub fn thread_state(&self, id: ThreadId) -> &'static str {
        let Some(thread) = self.chat.thread(id) else {
            return "idle";
        };
        match thread.status {
            ThreadStatus::Running => "running",
            ThreadStatus::Cancelling => "cancelling",
            ThreadStatus::Idle => {
                if let Some(segment) = thread.active_segment
                    && let Some(worker) = self.workers.get(&segment)
                {
                    match worker.state {
                        RuntimeState::Disconnected => return "disconnected",
                        RuntimeState::Failed => return "failed",
                        RuntimeState::Alive => {}
                    }
                }
                if thread
                    .completed_turns
                    .last()
                    .is_some_and(|turn| turn.outcome == TurnOutcome::Failed)
                {
                    "failed"
                } else {
                    "idle"
                }
            }
        }
    }

    pub fn create_thread(&mut self, agent: AgentId, workspace: impl Into<PathBuf>) -> ThreadId {
        let id = self.chat.create_thread("New thread", workspace, agent);
        self.chat.select(id);
        self.refresh_diff(id);
        self.touch();
        id
    }

    pub fn select(&mut self, id: ThreadId) -> bool {
        if self.chat.select(id) {
            self.refresh_diff(id);
            self.touch();
            true
        } else {
            false
        }
    }

    pub fn rename(&mut self, id: ThreadId, title: impl Into<String>) -> bool {
        let title = title.into();
        if title.trim().is_empty() {
            return false;
        }
        let Some(thread) = self.chat.thread_mut(id) else {
            return false;
        };
        let changed_title = thread.title != title;
        let changed_flag = !thread.title_edited;
        thread.title_edited = true;
        if changed_title {
            thread.title = title.clone();
        }
        if changed_title {
            self.sync_title_to_worker(id, &title);
        }
        let changed = changed_title || changed_flag;
        if changed {
            self.touch();
        }
        changed
    }

    fn sync_title_to_worker(&mut self, id: ThreadId, title: &str) {
        let segment = self
            .chat
            .thread(id)
            .and_then(|thread| thread.active_segment);
        let Some(segment) = segment else {
            return;
        };
        let Some(worker) = self.workers.get(&segment) else {
            return;
        };
        if worker.state == RuntimeState::Alive {
            let _ = worker.tx.send(WorkerCommand::SetTitle {
                title: title.to_owned(),
            });
        }
    }

    /// Applies a local title and, when the destination CLI differs, starts a
    /// prepared binding. A same-CLI rename applies immediately; a CLI change
    /// applies the title with the new binding so setup failures leave the
    /// thread exactly as it was.
    pub fn edit_thread(
        &mut self,
        id: ThreadId,
        title: impl Into<String>,
        agent: AgentId,
        carry_context: bool,
    ) -> Result<(), String> {
        let title = title.into();
        let Some(thread) = self.chat.thread(id) else {
            return Err("thread no longer exists".into());
        };
        if self.pending_cli.contains_key(&id) {
            return Err("A CLI change is already in progress.".into());
        }
        if thread.agent == agent {
            if !title.trim().is_empty() {
                self.rename(id, title);
            }
            self.cli_errors.remove(&id);
            return Ok(());
        }
        self.change_cli_with_title(id, agent, carry_context, Some(title))
    }

    /// Prepares a new segment for another CLI without moving any work to it.
    /// Active turns and queued prompts are rejected explicitly.
    pub fn change_cli(
        &mut self,
        id: ThreadId,
        agent: AgentId,
        carry_context: bool,
    ) -> Result<(), String> {
        self.change_cli_with_title(id, agent, carry_context, None)
    }

    fn change_cli_with_title(
        &mut self,
        id: ThreadId,
        agent: AgentId,
        carry_context: bool,
        title: Option<String>,
    ) -> Result<(), String> {
        let Some(thread) = self.chat.thread(id) else {
            return Err("thread no longer exists".into());
        };
        if self.pending_cli.contains_key(&id) {
            return Err("A CLI change is already in progress.".into());
        }
        if thread.agent == agent {
            self.cli_errors.remove(&id);
            return Ok(());
        }
        if thread.status != ThreadStatus::Idle || thread.active_turn().is_some() {
            return Err("Stop the active turn before changing the CLI.".into());
        }
        if !thread.queue.is_empty() {
            return Err("Send or remove queued prompts before changing the CLI.".into());
        }
        let workspace = thread.workspace.clone();
        if !workspace.is_absolute() {
            return Err("workspace must be an absolute path".into());
        }
        let segment = {
            let ChatState { threads, ids, .. } = &mut self.chat;
            let thread = threads
                .iter_mut()
                .find(|thread| thread.id == id)
                .expect("the thread was checked above");
            thread.prepare_segment(ids, agent)
        };
        let generation = self
            .chat
            .thread(id)
            .and_then(|thread| thread.segment(segment))
            .map_or(1, |segment| segment.generation);
        self.cli_errors.remove(&id);
        self.pending_cli.insert(
            id,
            PendingCliChange {
                segment,
                agent,
                carry_context,
                title,
            },
        );
        if let Err(error) = self.launch_worker(segment, agent, workspace, generation, None, None) {
            if let Some(thread) = self.chat.thread_mut(id) {
                thread.discard_segment(segment);
            }
            self.stop_worker(segment);
            self.pending_cli.remove(&id);
            self.cli_errors.insert(id, error.clone());
            self.touch();
            return Err(error);
        }
        self.touch();
        Ok(())
    }

    /// True while a prepared CLI binding is waiting for its target session.
    #[must_use]
    pub fn cli_change_pending(&self, id: ThreadId) -> bool {
        self.pending_cli.contains_key(&id)
    }

    /// The recoverable error from the latest prepared CLI binding.
    #[must_use]
    pub fn cli_change_error(&self, id: ThreadId) -> Option<&str> {
        self.cli_errors.get(&id).map(String::as_str)
    }

    pub fn clear_cli_change_error(&mut self, id: ThreadId) {
        if self.cli_errors.remove(&id).is_some() {
            self.touch();
        }
    }

    /// Opens the chat's ACP session before the first prompt so adapter
    /// controls (model, reasoning, mode) are available in the composer.
    /// Bound sessions are reopened; brand-new chats create one lazily in a
    /// worker without sending a prompt.
    pub fn connect(&mut self, id: ThreadId) -> Result<(), String> {
        let Some(thread) = self.chat.thread(id) else {
            return Err("thread no longer exists".into());
        };
        if thread.status != ThreadStatus::Idle || thread.active_turn().is_some() {
            return Ok(());
        }
        if self.pending_cli.contains_key(&id) {
            return Ok(());
        }
        let agent = thread.agent;
        let workspace = thread.workspace.clone();
        let active = thread.active_segment;
        let segment = if let Some(segment) = active {
            if self
                .workers
                .get(&segment)
                .is_some_and(|worker| worker.state == RuntimeState::Alive)
            {
                return Ok(());
            }
            if thread.should_reopen_session(segment) {
                self.reconnect(id)?;
                return Ok(());
            }
            if let Some(thread) = self.chat.thread_mut(id) {
                thread.unbind_session(segment);
            }
            segment
        } else {
            let ChatState { threads, ids, .. } = &mut self.chat;
            let thread = threads
                .iter_mut()
                .find(|thread| thread.id == id)
                .expect("the thread was checked above");
            thread.add_segment(ids, agent)
        };
        if !workspace.is_absolute() {
            return Err("workspace must be absolute".into());
        }
        let generation = self
            .chat
            .thread(id)
            .and_then(|thread| thread.segment(segment))
            .map_or(1, |segment| segment.generation);
        if let Err(error) = self.launch_worker(segment, agent, workspace, generation, None, None) {
            if let Some(thread) = self.chat.thread_mut(id) {
                if thread.active_segment == Some(segment) {
                    thread.active_segment = None;
                }
                thread.discard_segment(segment);
            }
            self.stop_worker(segment);
            return Err(error);
        }
        self.touch();
        Ok(())
    }

    /// Reopens the thread's bound ACP session without sending a prompt. The
    /// worker setup is asynchronous; a live worker is reported as already
    /// connected and left untouched.
    pub fn reconnect(&mut self, id: ThreadId) -> Result<ReconnectOutcome, String> {
        let (agent, workspace, segment, session_id, transcript_known, active) = {
            let thread = self
                .chat
                .thread(id)
                .ok_or_else(|| "thread no longer exists".to_owned())?;
            if self.pending_cli.contains_key(&id) {
                return Err("A CLI change is in progress.".into());
            }
            if thread.status != ThreadStatus::Idle || thread.active_turn().is_some() {
                return Err("Stop the active turn before reconnecting.".into());
            }
            let segment = thread
                .active_segment
                .ok_or_else(|| "This chat has no session to reconnect.".to_owned())?;
            let segment_state = thread
                .segment(segment)
                .ok_or_else(|| "This chat has no session to reconnect.".to_owned())?;
            let session_id = segment_state
                .session_id
                .clone()
                .ok_or_else(|| "This chat has no session to reconnect.".to_owned())?;
            (
                segment_state.agent,
                thread.workspace.clone(),
                segment,
                session_id,
                segment_state.history_known,
                self.workers
                    .get(&segment)
                    .is_some_and(|worker| worker.state == RuntimeState::Alive),
            )
        };
        if active {
            return Ok(ReconnectOutcome::AlreadyConnected);
        }
        if !workspace.is_absolute() {
            return Err("workspace must be an absolute path".into());
        }
        let generation = self
            .chat
            .thread(id)
            .and_then(|thread| thread.segment(segment))
            .map_or(1, |segment| segment.generation);
        self.launch_worker(
            segment,
            agent,
            workspace,
            generation,
            None,
            Some(ExistingSession {
                session_id,
                transcript_known,
            }),
        )?;
        self.touch();
        Ok(ReconnectOutcome::Reopening)
    }

    /// Overrides where private handoff files are written. Tests and disposable
    /// runs point this at their scratch directory.
    pub fn set_handoff_directory(&mut self, directory: impl Into<PathBuf>) {
        self.handoff_dir = Some(directory.into());
    }

    /// Adds environment values for adapter launches of one stable agent ID.
    /// The local API host uses this to attach revocable terminal grants.
    pub fn set_agent_launch_env(&mut self, agent: AgentId, env: Vec<(String, String)>) {
        self.launch_env.insert(
            agent,
            env.into_iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value)))
                .collect(),
        );
    }

    pub fn clear_agent_launch_env(&mut self, agent: AgentId) {
        self.launch_env.remove(&agent);
    }

    /// Sets the MCP servers offered to newly created and reopened ACP
    /// sessions. The host registers one scoped stdio bridge per profile.
    pub fn set_mcp_servers(&mut self, servers: Vec<crate::acp::wire::McpServer>) {
        self.mcp_servers = servers;
    }

    /// Finished local and replayed exchanges that can anchor a fork, oldest first.
    #[must_use]
    pub fn fork_anchors(&self, id: ThreadId) -> Vec<ForkAnchor> {
        let Some(thread) = self.chat.thread(id) else {
            return Vec::new();
        };
        let mut points = thread
            .history_fork_points()
            .map(|(id, index, _)| (index, id))
            .collect::<Vec<_>>();
        points.extend(
            thread
                .completed_turns
                .iter()
                .filter(|turn| turn.outcome == TurnOutcome::Completed)
                .filter_map(|turn| {
                    thread
                        .messages
                        .iter()
                        .position(|message| message.id == turn.prompt)
                        .map(|index| (index, turn.id))
                }),
        );
        points.sort_unstable_by_key(|(index, _)| *index);
        points
            .into_iter()
            .enumerate()
            .map(|(index, (prompt_index, id))| {
                let prompt = thread.messages[prompt_index].text.trim();
                let first_line = prompt.lines().next().unwrap_or("").trim();
                let excerpt = if first_line.chars().count() > 64 {
                    format!("{}…", first_line.chars().take(64).collect::<String>())
                } else {
                    first_line.to_owned()
                };
                ForkAnchor {
                    id,
                    label: if excerpt.is_empty() {
                        format!("Turn {}", index + 1)
                    } else {
                        format!("Turn {} · {excerpt}", index + 1)
                    },
                }
            })
            .collect()
    }

    /// Creates an independent local thread at a finished turn. Native
    /// `session/fork` is not used because this ACP build exposes no cursor that
    /// can honor an arbitrary completed turn; the selected prefix travels
    /// through the bounded handoff instead.
    pub fn fork(
        &mut self,
        parent: ThreadId,
        title: impl Into<String>,
        agent: AgentId,
        anchor: crate::domain::TurnId,
    ) -> Result<ThreadId, String> {
        let title = title.into();
        let title = if title.trim().is_empty() {
            "Forked thread".to_owned()
        } else {
            title
        };
        let ChatState { threads, ids, .. } = &mut self.chat;
        let source = threads
            .iter()
            .find(|thread| thread.id == parent)
            .ok_or_else(|| "the source thread no longer exists".to_owned())?;
        let id = ids.thread();
        let thread = Thread::fork_from(ids, id, title, source, anchor, agent)
            .ok_or_else(|| "the selected turn is not available for forking".to_owned())?;
        threads.insert(0, thread);
        self.chat.selection = Some(id);
        self.refresh_diff(id);
        self.touch();
        Ok(id)
    }

    /// Deletes a thread locally, stops its workers and drops its permissions.
    pub fn delete(&mut self, id: ThreadId) -> bool {
        let Some(removed) = self.chat.remove_thread(id) else {
            return false;
        };
        for segment in &removed.segments {
            if let Some(worker) = self.workers.remove(&segment.id) {
                worker.stop.store(true, Ordering::SeqCst);
                let _ = worker.tx.send(WorkerCommand::Shutdown);
            }
        }
        self.permissions.retain(|pending| pending.view.thread != id);
        self.pending_cli.remove(&id);
        self.cli_errors.remove(&id);
        if let Some(file) = removed.handoff.and_then(|handoff| handoff.file) {
            handoff::remove(&file);
        }
        self.configs.remove(&id);
        self.config_seq.remove(&id);
        self.config_tracking.remove(&id);
        self.pending_config.retain(|(thread, _), _| *thread != id);
        self.commands.retain(|(thread, _), _| *thread != id);
        self.compactions.remove(&id);
        self.diffs.remove(&id);
        self.diff_requests.remove(&id);
        self.transcript_revisions.remove(&id);
        if let Some(selected) = self.chat.selection {
            self.refresh_diff(selected);
        }
        self.touch();
        true
    }

    /// The shared send operation used by the desktop and the local API. It runs
    /// the deterministic `threads.send` pre-action hooks before any domain or
    /// worker side effects and reports a typed denial to either caller.
    pub fn send_checked(
        &mut self,
        id: ThreadId,
        text: impl Into<String>,
    ) -> Result<bool, SendRejection> {
        let text = text.into();
        if text.trim().is_empty() || self.pending_cli.contains_key(&id) {
            return Err(SendRejection::Rejected);
        }
        let hook_input = {
            let thread = self.chat.thread(id).ok_or(SendRejection::Rejected)?;
            let preview = text.chars().take(4096).collect::<String>();
            let truncated = preview.chars().count() != text.chars().count();
            serde_json::json!({
                "action": "threads.send",
                "thread": {
                    "id": thread.id.get(),
                    "agent": thread.agent.as_str(),
                    "workspace": thread.workspace,
                    "status": thread.status,
                    "queued": thread.queue.len()
                },
                "text": preview,
                "text_truncated": truncated
            })
        };
        if let HookOutcome::Deny {
            plugin,
            hook,
            message,
        } = self.plugin_pre_action("threads.send", hook_input)
        {
            return Err(SendRejection::HookDenied {
                plugin,
                hook,
                message,
            });
        }
        let Some(outcome) = self.chat.send(id, text) else {
            return Err(SendRejection::Rejected);
        };
        if let SendOutcome::Started(effect) = outcome {
            self.dispatch(effect);
        }
        self.touch();
        Ok(true)
    }

    pub fn send(&mut self, id: ThreadId, text: impl Into<String>) -> bool {
        self.send_checked(id, text).unwrap_or(false)
    }

    pub fn stop(&mut self, id: ThreadId) -> bool {
        let Some(StopOutcome::Cancel(effect)) = self.chat.stop(id) else {
            return false;
        };
        self.dispatch(effect);
        self.touch();
        true
    }

    pub fn send_now(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        let Some(outcome) = self.chat.send_now(id, entry) else {
            return false;
        };
        match outcome {
            SendNowOutcome::Started(effect) | SendNowOutcome::Cancelling(effect) => {
                self.dispatch(effect);
            }
            SendNowOutcome::Deferred | SendNowOutcome::NotFound => {}
        }
        self.touch();
        true
    }

    pub fn edit_queue(
        &mut self,
        id: ThreadId,
        entry: QueueEntryId,
        text: impl Into<String>,
    ) -> bool {
        let text = text.into();
        if text.trim().is_empty() {
            return false;
        }
        if !self.chat.edit_queue(id, entry, text) {
            return false;
        }
        self.touch();
        true
    }

    pub fn remove_queue(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        if self.chat.remove_queue(id, entry).is_none() {
            return false;
        }
        self.touch();
        true
    }

    /// The latest import picker state.
    #[must_use]
    pub fn import_state(&self) -> &ImportState {
        &self.import
    }

    /// Starts listing sessions from an enabled adapter. The previous listing
    /// generation is stopped, and late results are fenced by generation.
    pub fn start_import(&mut self, agent: AgentId) -> bool {
        self.start_import_in(agent, None)
    }

    pub fn start_import_in(&mut self, agent: AgentId, workspace: Option<PathBuf>) -> bool {
        self.stop_import_worker();
        if self
            .agents
            .agents
            .iter()
            .any(|setting| setting.id == agent.as_str() && !setting.enabled)
        {
            self.import = ImportState {
                agent: Some(agent),
                error: Some(format!(
                    "Enable {} in Settings before importing its sessions.",
                    agent.display_name()
                )),
                ..ImportState::default()
            };
            return false;
        }
        let generation = self.next_import;
        self.next_import = self.next_import.wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        let events = self.imports_tx.clone();
        let launch = self.launch.clone();
        let join = thread::Builder::new()
            .name(format!("akerflux-import-{}", agent.as_str()))
            .spawn(move || import_main(agent, workspace, generation, launch, rx, events));
        match join {
            Ok(join) => {
                self.import_worker = Some(ImportHandle { generation, tx });
                drop(join);
                self.import = ImportState {
                    agent: Some(agent),
                    loading: true,
                    ..ImportState::default()
                };
                true
            }
            Err(error) => {
                self.import = ImportState {
                    agent: Some(agent),
                    error: Some(format!("Could not start the import job: {error}")),
                    ..ImportState::default()
                };
                false
            }
        }
    }

    /// Requests the next listing page from the current import generation.
    pub fn import_more(&mut self) -> bool {
        if !self.import.can_load_more() {
            return false;
        }
        let Some(worker) = &self.import_worker else {
            return false;
        };
        if worker.tx.send(ImportCommand::Next).is_err() {
            self.import.error = Some("The import connection stopped.".into());
            return false;
        }
        self.import.loading = true;
        true
    }

    /// Materializes one listed session. A session is identified by agent,
    /// opaque session ID and workspace; repeated imports select the existing
    /// chat and refresh its adapter metadata while keeping local edits and history.
    pub fn import_session(&mut self, index: usize) -> Result<ThreadId, String> {
        let session = self
            .import
            .sessions
            .get(index)
            .cloned()
            .ok_or_else(|| "the selected session is no longer listed".to_owned())?;
        self.materialize_import(session)
    }

    /// Materializes the picker's selected session and closes the picker on
    /// success. UI actions call this once so the controller is not borrowed
    /// again while the first borrow is still alive.
    pub fn select_import(&mut self, index: usize) -> Result<ThreadId, String> {
        let id = self.import_session(index)?;
        self.connect(id)?;
        self.close_import();
        Ok(id)
    }

    fn materialize_import(&mut self, session: ImportSession) -> Result<ThreadId, String> {
        if !session.workspace.is_absolute() {
            return Err(format!(
                "{} reported a relative workspace for this session.",
                session.agent.display_name()
            ));
        }
        let updated_at = session.updated_at.as_deref().and_then(activity_date);
        if let Some(existing) = self.chat.threads.iter_mut().find(|thread| {
            thread.workspace == session.workspace
                && thread.segments.iter().any(|segment| {
                    segment.agent == session.agent
                        && segment.session_id.as_deref() == Some(session.session_id.as_str())
                })
        }) {
            let id = existing.id;
            if existing.current_segment().is_some_and(|segment| {
                segment.agent == session.agent
                    && segment.session_id.as_deref() == Some(&session.session_id)
            }) {
                existing.updated_at = existing.updated_at.max(updated_at);
                if let Some(title) = &session.title {
                    existing.apply_adapter_title(title);
                }
            }
            self.chat.select(id);
            self.refresh_diff(id);
            self.touch();
            return Ok(id);
        }
        let ChatState { threads, ids, .. } = &mut self.chat;
        let id = ids.thread();
        let mut thread = Thread::new(
            id,
            session.display_title(),
            &session.workspace,
            session.agent,
        );
        thread.updated_at = updated_at;
        let segment = thread.add_segment(ids, session.agent);
        thread.bind_imported_session(segment, session.session_id);
        threads.insert(0, thread);
        self.chat.selection = Some(id);
        self.refresh_diff(id);
        self.touch();
        Ok(id)
    }

    /// Stops listing and clears the picker's transient state.
    pub fn close_import(&mut self) {
        self.stop_import_worker();
        self.import = ImportState::default();
    }

    fn stop_import_worker(&mut self) {
        if let Some(worker) = self.import_worker.take() {
            let _ = worker.tx.send(ImportCommand::Shutdown);
        }
    }

    /// The first queued permission for a thread, if any.
    #[must_use]
    pub fn permission_for(&self, thread: ThreadId) -> Option<PermissionView> {
        self.permissions
            .iter()
            .find(|pending| pending.view.thread == thread)
            .map(|pending| pending.view.clone())
    }

    /// Resolves exactly one offered option, or cancels with `None`. The choice
    /// is always an explicit user action; nothing is approved automatically.
    pub fn resolve_permission(&mut self, id: PermissionId, choice: Option<usize>) -> bool {
        let Some(index) = self
            .permissions
            .iter()
            .position(|pending| pending.view.id == id)
        else {
            return false;
        };
        let decision = match choice {
            Some(choice) => {
                let Some(option) = self.permissions[index].option_ids.get(choice) else {
                    return false;
                };
                PermissionDecision::Selected(option.clone())
            }
            None => PermissionDecision::Cancelled,
        };
        let pending = self.permissions.remove(index);
        let current = self
            .chat
            .thread(pending.view.thread)
            .is_some_and(|thread| thread.is_current(pending.ticket));
        if current {
            let _ = pending.tx.send(WorkerCommand::Permission {
                local_id: pending.local_id,
                decision,
            });
        }
        self.touch();
        true
    }

    /// Applies every queued worker event. Returns whether the UI should refresh.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(host) = &mut self.extensions {
            changed |= host.poll();
        }
        while let Ok(event) = self.events_rx.try_recv() {
            changed |= self.apply(event);
        }
        while let Ok(event) = self.imports_rx.try_recv() {
            changed |= self.apply_import(event);
        }
        while let Ok(event) = self.diff_rx.try_recv() {
            changed |= self.apply_diff(event);
        }
        while let Ok(event) = self.managed_rx.try_recv() {
            changed |= self.apply_managed(event);
        }
        if changed {
            self.touch();
        }
        changed
    }

    /// Saves a snapshot with the latest persisted settings. Returns `Ok(false)`
    /// when saving is disabled or there is nothing to save.
    pub fn save(&mut self) -> Result<bool, crate::store::StoreError> {
        if self.startup_error.is_some() {
            return Ok(false);
        }
        let Some(store) = &self.store else {
            self.dirty = false;
            return Ok(false);
        };
        if !self.dirty {
            return Ok(false);
        }
        store.save(&self.persisted())?;
        self.dirty = false;
        Ok(true)
    }

    /// A snapshot for the store. Prepared CLI segments stay in memory until
    /// their target session is ready, so they never leak into the saved state.
    #[must_use]
    pub fn persisted(&self) -> PersistedState {
        let mut state = PersistedState::from_chat_with_managed(
            &self.chat,
            self.agents.clone(),
            self.managed.clone(),
            self.ui.clone(),
        );
        for thread in &mut state.threads {
            let Some(pending) = self.pending_cli.get(&thread.id) else {
                continue;
            };
            thread
                .segments
                .retain(|segment| segment.id != pending.segment);
            if thread.active_segment == Some(pending.segment) {
                thread.active_segment = None;
            }
        }
        state
    }

    /// Stops every worker and drops outstanding permissions.
    pub fn shutdown(&mut self) {
        if let Some(host) = &mut self.extensions {
            host.shutdown();
        }
        self.close_import();
        for (_, job) in self.managed_jobs.drain() {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(join) = job.join {
                let _ = join.join();
            }
        }
        for (_, mut worker) in self.workers.drain() {
            worker.stop.store(true, Ordering::SeqCst);
            let _ = worker.tx.send(WorkerCommand::Shutdown);
            if let Some(join) = worker.join.take() {
                let _ = join.join();
            }
        }
        for thread in &self.chat.threads {
            if let Some(file) = thread
                .handoff
                .as_ref()
                .and_then(|handoff| handoff.file.as_ref())
            {
                handoff::remove(file);
            }
        }
        self.permissions.clear();
        self.pending_cli.clear();
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.dirty = true;
    }

    fn sync_launch_settings(&self) {
        if let Some(settings) = &self.launch_settings {
            *settings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = self.agents.clone();
        }
    }

    fn dispatch(&mut self, effect: TurnEffect) {
        match effect {
            TurnEffect::Start { ticket, text } => self.start_prompt(ticket, text),
            TurnEffect::Cancel { ticket } => {
                self.permissions
                    .retain(|pending| pending.segment != ticket.segment);
                if let Some(worker) = self.workers.get(&ticket.segment) {
                    let _ = worker.tx.send(WorkerCommand::Cancel);
                }
            }
        }
    }

    fn start_prompt(&mut self, ticket: TurnTicket, text: String) {
        let Some(thread_id) = self.thread_for_segment(ticket.segment) else {
            return;
        };
        let Some((agent, workspace, session_id, transcript_known)) =
            self.chat.thread(thread_id).and_then(|thread| {
                thread.segment(ticket.segment).map(|segment| {
                    (
                        segment.agent,
                        thread.workspace.clone(),
                        segment.session_id.clone(),
                        segment.history_known,
                    )
                })
            })
        else {
            return;
        };

        let handoff = match self.handoff_prompt(thread_id, ticket) {
            Ok(handoff) => handoff,
            Err(error) => {
                self.fail_turn(thread_id, ticket, error);
                return;
            }
        };

        if let Some(worker) = self.workers.get(&ticket.segment)
            && worker.state == RuntimeState::Alive
            && worker
                .tx
                .send(WorkerCommand::Prompt {
                    ticket,
                    text: text.clone(),
                    handoff: handoff.clone(),
                })
                .is_ok()
        {
            return;
        }

        let keep_binding = self
            .chat
            .thread(thread_id)
            .is_some_and(|thread| thread.should_reopen_session(ticket.segment));
        if !keep_binding && let Some(thread) = self.chat.thread_mut(thread_id) {
            thread.unbind_session(ticket.segment);
        }
        let existing = session_id
            .filter(|_| keep_binding)
            .map(|session_id| ExistingSession {
                session_id,
                transcript_known,
            });
        if existing.is_none() {
            self.commands.remove(&(thread_id, ticket.segment));
        }
        let worker_ticket = if existing.is_some() {
            self.chat
                .thread_mut(thread_id)
                .and_then(|thread| thread.reconnect_active_turn(ticket.segment))
                .unwrap_or(ticket)
        } else {
            ticket
        };

        if let Err(error) = self.launch_worker(
            ticket.segment,
            agent,
            workspace,
            worker_ticket.generation,
            Some((worker_ticket, text, handoff)),
            existing,
        ) {
            self.fail_turn(thread_id, worker_ticket, error);
        }
    }

    /// Materializes the pending handoff for the first target prompt. The source
    /// transcript is rebuilt from local state so a restart can retry.
    fn handoff_prompt(
        &mut self,
        thread_id: ThreadId,
        ticket: TurnTicket,
    ) -> Result<Option<HandoffPrompt>, String> {
        let Some((source_id, anchor)) = self
            .chat
            .thread(thread_id)
            .and_then(|thread| thread.handoff.as_ref())
            .filter(|handoff| handoff.pending)
            .map(|handoff| (handoff.source, handoff.anchor))
        else {
            return Ok(None);
        };
        if self
            .chat
            .thread(thread_id)
            .and_then(|thread| thread.active_segment)
            != Some(ticket.segment)
        {
            return Ok(None);
        }
        let messages = self
            .chat
            .thread(source_id)
            .or_else(|| self.chat.thread(thread_id))
            .map(|thread| thread.transcript_through(anchor).to_vec())
            .unwrap_or_default();
        let messages = messages
            .into_iter()
            .filter(|message| source_id != thread_id || message.turn != Some(ticket.turn))
            .collect::<Vec<_>>();
        let Some(text) = handoff::context_text(&messages) else {
            if let Some(file) = self
                .chat
                .thread_mut(thread_id)
                .and_then(Thread::clear_handoff)
            {
                handoff::remove(&file);
            }
            return Ok(None);
        };
        let prompt = handoff::write_private(self.handoff_dir.as_deref(), &text)
            .map_err(|error| format!("Could not write the context handoff: {error}"))?;
        if let Some(previous) = self
            .chat
            .thread_mut(thread_id)
            .and_then(|thread| thread.materialize_handoff(prompt.path.clone()))
        {
            handoff::remove(&previous);
        }
        Ok(Some(prompt))
    }

    fn launch_worker(
        &mut self,
        segment: SegmentId,
        agent: AgentId,
        workspace: PathBuf,
        generation: u64,
        initial: Option<(TurnTicket, String, Option<HandoffPrompt>)>,
        existing: Option<ExistingSession>,
    ) -> Result<(), String> {
        if let Some(previous) = self.workers.remove(&segment) {
            previous.stop.store(true, Ordering::SeqCst);
            let _ = previous.tx.send(WorkerCommand::Shutdown);
        }
        let worker_id = self.next_worker;
        self.next_worker = self.next_worker.wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        let events = self.events_tx.clone();
        let launch = self.launch.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let setup = WorkerSetup {
            worker: worker_id,
            segment,
            agent,
            workspace,
            generation,
            initial,
            existing,
            extra_env: self.launch_env.get(&agent).cloned().unwrap_or_default(),
            mcp_servers: self.mcp_servers.clone(),
            stop: Arc::clone(&stop),
        };
        let join = thread::Builder::new()
            .name(format!("akerflux-segment-{}", segment.get()))
            .spawn(move || worker_main(setup, launch, rx, events));
        match join {
            Ok(join) => {
                self.workers.insert(
                    segment,
                    WorkerHandle {
                        worker: worker_id,
                        tx,
                        stop,
                        state: RuntimeState::Alive,
                        setting_up: true,
                        join: Some(join),
                    },
                );
                Ok(())
            }
            Err(error) => {
                self.workers.insert(
                    segment,
                    WorkerHandle {
                        worker: worker_id,
                        tx,
                        stop,
                        state: RuntimeState::Failed,
                        setting_up: false,
                        join: None,
                    },
                );
                Err(format!("Could not start a worker: {error}"))
            }
        }
    }

    fn apply_import(&mut self, event: ImportEvent) -> bool {
        if self
            .import_worker
            .as_ref()
            .is_none_or(|worker| worker.generation != event.generation)
        {
            return false;
        }
        match event.kind {
            ImportEventKind::Page {
                sessions,
                next_cursor,
            } => {
                for session in sessions {
                    let duplicate = self.import.sessions.iter().any(|existing| {
                        existing.agent == session.agent
                            && existing.session_id == session.session_id
                            && existing.workspace == session.workspace
                    });
                    if !duplicate {
                        self.import.sessions.push(session);
                    }
                }
                self.import.next_cursor = next_cursor;
                self.import.loading = false;
                self.import.error = None;
                self.import.unsupported = false;
                true
            }
            ImportEventKind::Problem {
                message,
                unsupported,
            } => {
                self.import.loading = false;
                self.import.next_cursor = None;
                self.import.error = Some(message);
                self.import.unsupported = unsupported;
                true
            }
        }
    }

    fn apply_diff(&mut self, event: DiffEvent) -> bool {
        if self
            .diff_requests
            .get(&event.thread)
            .is_none_or(|request| request != &event.request)
        {
            return false;
        }
        let workspace_matches = self
            .chat
            .thread(event.thread)
            .is_some_and(|thread| thread.workspace == event.request.workspace);
        if !workspace_matches {
            return false;
        }
        let snapshot = self.diffs.entry(event.thread).or_default();
        snapshot.branch = event.result.branch;
        snapshot.files = event.result.files;
        snapshot.error = event.result.error;
        snapshot.truncated = event.result.truncated;
        snapshot.loading = false;
        snapshot.revision = snapshot.revision.wrapping_add(1);
        true
    }

    fn apply(&mut self, event: WorkerEvent) -> bool {
        if self
            .workers
            .get(&event.segment)
            .is_none_or(|worker| worker.worker != event.worker)
        {
            return false;
        }
        let Some(thread_id) = self.thread_for_segment(event.segment) else {
            return false;
        };
        let generation_matches = self
            .chat
            .thread(thread_id)
            .and_then(|thread| thread.segment(event.segment))
            .is_some_and(|segment| segment.generation == event.generation);
        if !generation_matches {
            return false;
        }
        match event.kind {
            WorkerEventKind::Ready {
                session,
                config_options,
                modes,
                models,
            } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    self.stop_worker(event.segment);
                    return false;
                };
                let Some(thread) = self.chat.thread_mut(thread_id) else {
                    return false;
                };
                if !thread.bind_session(event.segment, session.to_string()) {
                    return false;
                }
                if let Some(worker) = self.workers.get_mut(&event.segment) {
                    worker.state = RuntimeState::Alive;
                    worker.setting_up = false;
                }
                let state = config_state_from(config_options, modes, models);
                let tracking = state
                    .options
                    .iter()
                    .map(|option| {
                        (
                            option.id.clone(),
                            ConfigOptionTracking {
                                latest_requested: 0,
                                latest_applied: 0,
                                notification_epoch: 0,
                                authoritative: Some(option.control.clone()),
                            },
                        )
                    })
                    .collect();
                self.configs.insert(thread_id, state);
                self.config_tracking.insert(thread_id, tracking);
                self.pending_config
                    .retain(|(thread, _), _| *thread != thread_id);
                let pending = self
                    .pending_cli
                    .get(&thread_id)
                    .filter(|pending| pending.segment == event.segment)
                    .map(|pending| (pending.agent, pending.carry_context, pending.title.clone()));
                if let Some((agent, carry_context, title)) = pending {
                    let committed = self.chat.thread_mut(thread_id).is_some_and(|thread| {
                        if !thread.activate_segment(event.segment) {
                            return false;
                        }
                        thread.agent = agent;
                        thread.handoff = carry_context
                            .then(|| {
                                thread
                                    .messages
                                    .iter()
                                    .any(|message| {
                                        matches!(
                                            message.kind,
                                            MessageKind::User | MessageKind::Agent
                                        ) && !message.text.trim().is_empty()
                                    })
                                    .then(|| {
                                        ContextHandoff::pending(thread_id, thread.latest_anchor())
                                    })
                            })
                            .flatten();
                        true
                    });
                    if committed {
                        if let Some(title) = title {
                            self.rename(thread_id, title);
                        }
                        let stale = self
                            .chat
                            .thread(thread_id)
                            .map(|thread| {
                                thread
                                    .segments
                                    .iter()
                                    .filter(|segment| segment.id != event.segment)
                                    .map(|segment| segment.id)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        for segment in stale {
                            self.stop_worker(segment);
                        }
                        self.pending_cli.remove(&thread_id);
                        self.cli_errors.remove(&thread_id);
                    }
                }
                let title = self
                    .chat
                    .thread(thread_id)
                    .filter(|thread| thread.title_edited)
                    .map(|thread| thread.title.clone());
                if let Some(title) = title
                    && let Some(worker) = self.workers.get(&event.segment)
                {
                    let _ = worker.tx.send(WorkerCommand::SetTitle { title });
                }
                true
            }
            WorkerEventKind::PromptStarted { ticket } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                self.chat
                    .thread_mut(thread_id)
                    .is_some_and(|thread| thread.mark_handoff_delivered(ticket))
            }
            WorkerEventKind::Update {
                session,
                ticket,
                update,
            } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                let session_ok = self
                    .chat
                    .thread(thread_id)
                    .is_some_and(|thread| session_matches(thread, event.segment, &session));
                if !session_ok {
                    return false;
                }
                match *update {
                    SessionUpdate::ConfigOptionUpdate(update_update) => {
                        self.apply_config_update(thread_id, update_update)
                    }
                    SessionUpdate::UsageUpdate(usage) => self.apply_usage(thread_id, &usage),
                    SessionUpdate::CurrentModeUpdate(mode) => {
                        self.apply_current_mode(thread_id, &mode)
                    }
                    SessionUpdate::AvailableCommandsUpdate(update) => {
                        self.apply_available_commands(thread_id, event.segment, &update)
                    }
                    SessionUpdate::SessionInfoUpdate(info) => {
                        self.apply_session_info(thread_id, event.segment, &info)
                    }
                    SessionUpdate::CompactionUpdate(update) => ticket.is_some_and(|ticket| {
                        self.apply_compaction_update(thread_id, ticket, &update)
                    }),
                    SessionUpdate::CompactionSummaryChunk(_) => false,
                    update => {
                        let Some(ticket) = ticket else {
                            return false;
                        };
                        let current = self
                            .chat
                            .thread(thread_id)
                            .is_some_and(|thread| thread.is_current(ticket));
                        if !current {
                            return false;
                        }
                        let changed = {
                            let ChatState { threads, ids, .. } = &mut self.chat;
                            let Some(thread) =
                                threads.iter_mut().find(|thread| thread.id == thread_id)
                            else {
                                return false;
                            };
                            apply_update(thread, ids, ticket, update)
                        };
                        if let Some(message) = changed {
                            self.note_transcript_change(thread_id, message);
                        }
                        changed.is_some()
                    }
                }
            }
            WorkerEventKind::Replay { session, updates } => {
                let session_ok = self
                    .chat
                    .thread(thread_id)
                    .is_some_and(|thread| session_matches(thread, event.segment, &session));
                if !session_ok {
                    return false;
                }
                let mut commands_changed = false;
                let mut titles_changed = false;
                for notification in &updates {
                    match &notification.update {
                        SessionUpdate::AvailableCommandsUpdate(update) => {
                            commands_changed |=
                                self.apply_available_commands(thread_id, event.segment, update);
                        }
                        SessionUpdate::SessionInfoUpdate(info) => {
                            titles_changed |=
                                self.apply_session_info(thread_id, event.segment, info);
                        }
                        _ => {}
                    }
                }
                let entries = history_entries(updates);
                let ChatState { threads, ids, .. } = &mut self.chat;
                let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) else {
                    return false;
                };
                let history_changed = thread.insert_history(ids, entries);
                commands_changed || titles_changed || history_changed
            }
            WorkerEventKind::Permission {
                session,
                ticket,
                local_id,
                title,
                option_ids,
                labels,
            } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                let Some(thread) = self.chat.thread(thread_id) else {
                    return false;
                };
                if !session_matches(thread, event.segment, &session)
                    || !thread.is_current(ticket)
                    || option_ids.len() != labels.len()
                {
                    self.cancel_permission(event.segment, local_id);
                    return false;
                }
                if thread.status == ThreadStatus::Cancelling {
                    self.cancel_permission(event.segment, local_id);
                    return true;
                }
                let Some(worker) = self.workers.get(&event.segment) else {
                    return false;
                };
                let id = PermissionId(self.next_permission);
                self.next_permission = self.next_permission.wrapping_add(1);
                self.permissions.push(PendingPermission {
                    view: PermissionView {
                        id,
                        thread: thread_id,
                        title,
                        options: labels,
                    },
                    segment: event.segment,
                    ticket,
                    option_ids,
                    local_id,
                    tx: worker.tx.clone(),
                });
                true
            }
            WorkerEventKind::PromptFinished { ticket, result } => {
                self.finish_prompt(event.segment, ticket, result)
            }
            WorkerEventKind::Notice { message } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                self.push_notice(thread_id, MessageKind::Notice, message);
                true
            }
            WorkerEventKind::LegacyModelUpdate { session, model_id } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                let session_ok = self
                    .chat
                    .thread(thread_id)
                    .is_some_and(|thread| session_matches(thread, event.segment, &session));
                if !session_ok {
                    return false;
                }
                self.apply_current_selection(thread_id, "model", &model_id)
            }
            WorkerEventKind::Closed { reason } => self.handle_closed(event.segment, reason),
            WorkerEventKind::ConfigResult {
                seq,
                option_id,
                result,
            } => self.apply_config_result(event.segment, seq, option_id, result),
            WorkerEventKind::SetupFailed { ticket, message } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                if let Some(worker) = self.workers.get_mut(&event.segment) {
                    worker.state = RuntimeState::Failed;
                }
                let pending = self
                    .pending_cli
                    .get(&thread_id)
                    .filter(|pending| pending.segment == event.segment)
                    .map(|pending| pending.agent);
                if let Some(agent) = pending {
                    self.pending_cli.remove(&thread_id);
                    if let Some(thread) = self.chat.thread_mut(thread_id) {
                        thread.discard_segment(event.segment);
                    }
                    self.stop_worker(event.segment);
                    self.cli_errors.insert(
                        thread_id,
                        format!(
                            "Could not prepare {}; the previous CLI stays active: {message}",
                            agent.display_name()
                        ),
                    );
                    return true;
                }
                let Some(ticket) = ticket.or_else(|| {
                    self.chat
                        .thread(thread_id)
                        .and_then(Thread::active_ticket)
                        .filter(|ticket| ticket.segment == event.segment)
                }) else {
                    self.push_notice(
                        thread_id,
                        MessageKind::Error,
                        format!("Could not start the agent: {message}"),
                    );
                    return true;
                };
                let active = self
                    .chat
                    .thread(thread_id)
                    .and_then(Thread::active_ticket)
                    .is_some_and(|active| active == ticket);
                if !active {
                    self.push_notice(
                        thread_id,
                        MessageKind::Error,
                        format!("Could not start the agent: {message}"),
                    );
                    return true;
                }
                self.fail_turn(
                    thread_id,
                    ticket,
                    format!("Could not start the agent: {message}"),
                )
            }
        }
    }

    fn finish_prompt(
        &mut self,
        segment: SegmentId,
        ticket: TurnTicket,
        result: Result<StopReason, String>,
    ) -> bool {
        let Some(thread_id) = self.thread_for_segment(segment) else {
            return false;
        };
        let Some(thread) = self.chat.thread(thread_id) else {
            return false;
        };
        if !thread.is_current(ticket) {
            return false;
        }
        if self
            .compactions
            .get(&thread_id)
            .is_some_and(|run| run.ticket == ticket)
        {
            let run = self
                .compactions
                .remove(&thread_id)
                .expect("the compaction was checked above");
            return self.finish_compaction(thread_id, ticket, result, run);
        }
        let cancel_requested = thread
            .active_turn()
            .is_some_and(|active| active.cancel_requested);
        let send_now = thread.pending_send_now.is_some();
        let agent = thread
            .segment(segment)
            .map(|segment| segment.agent.display_name())
            .unwrap_or("agent");

        let cancel_notice = if send_now {
            "Interrupted to send a queued message"
        } else if cancel_requested {
            "Stopped by user"
        } else {
            "Turn cancelled by the agent"
        };
        let (outcome, notice) = match &result {
            Ok(StopReason::Cancelled) => (TurnOutcome::Cancelled, Some(cancel_notice)),
            Ok(StopReason::Refusal) => (
                TurnOutcome::Failed,
                Some("The agent refused to continue this turn."),
            ),
            Ok(StopReason::MaxTokens) => (
                TurnOutcome::Completed,
                Some("The agent reached the token limit."),
            ),
            Ok(StopReason::MaxTurnRequests) => (
                TurnOutcome::Completed,
                Some("The agent reached the maximum number of requests."),
            ),
            Ok(_) if cancel_requested => (TurnOutcome::Cancelled, Some(cancel_notice)),
            Ok(_) => (TurnOutcome::Completed, None),
            Err(_) if cancel_requested => (TurnOutcome::Cancelled, Some(cancel_notice)),
            Err(_) => (TurnOutcome::Failed, None),
        };

        self.permissions
            .retain(|pending| pending.segment != segment);
        let handoff_error = match &result {
            Err(error) => error.clone(),
            Ok(_) => notice
                .unwrap_or("The bootstrap prompt was cancelled before using the context.")
                .to_owned(),
        };
        let settled = if outcome == TurnOutcome::Completed {
            self.chat
                .thread_mut(thread_id)
                .and_then(|thread| thread.complete_handoff(ticket))
        } else {
            self.chat
                .thread_mut(thread_id)
                .and_then(|thread| thread.settle_handoff(ticket, handoff_error))
        };
        if let Some(file) = settled {
            handoff::remove(&file);
        }
        if let Err(message) = result {
            self.push_notice(
                thread_id,
                MessageKind::Error,
                format!("{agent} prompt failed: {message}"),
            );
        } else if let Some(notice) = notice {
            let kind = if outcome == TurnOutcome::Failed {
                MessageKind::Error
            } else {
                MessageKind::Notice
            };
            self.push_notice(thread_id, kind, notice);
        }

        match self.chat.finish_turn(thread_id, ticket, outcome) {
            Some(FinishOutcome::Applied(finished)) => {
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
                }
                if self.chat.selection == Some(thread_id) {
                    self.refresh_diff(thread_id);
                }
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    fn finish_compaction(
        &mut self,
        thread_id: ThreadId,
        ticket: TurnTicket,
        result: Result<StopReason, String>,
        run: CompactRun,
    ) -> bool {
        self.permissions
            .retain(|pending| pending.segment != ticket.segment);
        let cancel_requested = self
            .chat
            .thread(thread_id)
            .and_then(Thread::active_turn)
            .is_some_and(|active| active.cancel_requested);
        let (outcome, kind, text) = if let Some(error) = run.error {
            (
                TurnOutcome::Failed,
                MessageKind::Error,
                format!("Compaction failed: {error}"),
            )
        } else if run.cancelled
            || matches!(result, Ok(StopReason::Cancelled))
            || (result.is_err() && cancel_requested)
        {
            (
                TurnOutcome::Cancelled,
                MessageKind::Notice,
                "Compaction cancelled.".to_owned(),
            )
        } else {
            match &result {
                Ok(_) if run.confirmed => (
                    TurnOutcome::Completed,
                    MessageKind::Compacted,
                    "Context compacted.".to_owned(),
                ),
                Ok(StopReason::EndTurn) => (
                    TurnOutcome::Completed,
                    MessageKind::Compacted,
                    "Context compacted.".to_owned(),
                ),
                Ok(stop) => (
                    TurnOutcome::Failed,
                    MessageKind::Error,
                    format!(
                        "Compaction failed: the agent stopped with {}.",
                        stop_reason(stop)
                    ),
                ),
                Err(message) => (
                    TurnOutcome::Failed,
                    MessageKind::Error,
                    format!("Compaction failed: {message}"),
                ),
            }
        };
        let settled = self
            .chat
            .thread_mut(thread_id)
            .and_then(|thread| thread.settle_compaction(kind, text.clone()));
        if let Some(message) = settled {
            self.note_transcript_change(thread_id, message);
        }
        if settled.is_none() {
            self.push_notice(thread_id, kind, text);
        }
        match self.chat.finish_turn(thread_id, ticket, outcome) {
            Some(FinishOutcome::Applied(finished)) => {
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
                }
                if self.chat.selection == Some(thread_id) {
                    self.refresh_diff(thread_id);
                }
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    fn fail_turn(&mut self, thread_id: ThreadId, ticket: TurnTicket, message: String) -> bool {
        let compaction = self
            .compactions
            .remove(&thread_id)
            .is_some_and(|run| run.ticket == ticket);
        if let Some(file) = self
            .chat
            .thread_mut(thread_id)
            .and_then(|thread| thread.settle_handoff(ticket, message.clone()))
        {
            handoff::remove(&file);
        }
        let settled = compaction
            .then(|| {
                self.chat.thread_mut(thread_id).and_then(|thread| {
                    thread.settle_compaction(MessageKind::Error, message.clone())
                })
            })
            .flatten();
        if let Some(message) = settled {
            self.note_transcript_change(thread_id, message);
        }
        if settled.is_none() {
            self.push_notice(thread_id, MessageKind::Error, message);
        }
        match self
            .chat
            .finish_turn(thread_id, ticket, TurnOutcome::Failed)
        {
            Some(FinishOutcome::Applied(finished)) => {
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
                }
                if self.chat.selection == Some(thread_id) {
                    self.refresh_diff(thread_id);
                }
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    fn handle_closed(&mut self, segment: SegmentId, reason: CloseReason) -> bool {
        let was_alive = self
            .workers
            .get(&segment)
            .is_some_and(|worker| worker.state == RuntimeState::Alive);
        let Some(thread_id) = self.thread_for_segment(segment) else {
            return false;
        };
        let pending_agent = self
            .pending_cli
            .get(&thread_id)
            .filter(|pending| pending.segment == segment)
            .map(|pending| pending.agent);
        if let Some(agent) = pending_agent {
            self.pending_cli.remove(&thread_id);
            if let Some(thread) = self.chat.thread_mut(thread_id) {
                thread.discard_segment(segment);
            }
            self.stop_worker(segment);
            self.cli_errors.insert(
                thread_id,
                format!(
                    "Could not prepare {}; the previous CLI stays active: {}",
                    agent.display_name(),
                    close_reason(&reason)
                ),
            );
            return true;
        }
        let agent = self
            .chat
            .thread(thread_id)
            .and_then(|thread| thread.segment(segment))
            .map(|segment| segment.agent.display_name())
            .unwrap_or("agent");
        if let Some(worker) = self.workers.get_mut(&segment) {
            worker.state = RuntimeState::Disconnected;
        }
        self.permissions
            .retain(|pending| pending.segment != segment);
        let compaction = self
            .compactions
            .get(&thread_id)
            .filter(|run| run.ticket.segment == segment)
            .map(|run| run.ticket);
        self.compactions
            .retain(|_, run| run.ticket.segment != segment);
        if was_alive {
            self.push_notice(
                thread_id,
                MessageKind::Error,
                format!("Disconnected from {agent}: {}", close_reason(&reason)),
            );
        }
        let ticket = self
            .chat
            .thread(thread_id)
            .and_then(Thread::active_ticket)
            .filter(|ticket| ticket.segment == segment);
        let Some(ticket) = ticket else {
            return was_alive;
        };
        if compaction == Some(ticket) {
            let settled = self.chat.thread_mut(thread_id).and_then(|thread| {
                thread.settle_compaction(MessageKind::Notice, "Compaction interrupted.")
            });
            if let Some(message) = settled {
                self.note_transcript_change(thread_id, message);
            }
        }
        if let Some(file) = self.chat.thread_mut(thread_id).and_then(|thread| {
            thread.settle_handoff(
                ticket,
                "The connection closed before the context was delivered.",
            )
        }) {
            handoff::remove(&file);
        }
        match self.chat.disconnect(thread_id, ticket) {
            Some(FinishOutcome::Applied(finished)) => {
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
                }
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    fn push_notice(&mut self, thread_id: ThreadId, kind: MessageKind, text: impl Into<String>) {
        let ChatState { threads, ids, .. } = &mut self.chat;
        if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
            thread.push_notice(ids, kind, text);
        }
    }

    fn apply_session_info(
        &mut self,
        thread_id: ThreadId,
        segment: SegmentId,
        info: &acp::wire::SessionInfoUpdate,
    ) -> bool {
        let Some(thread) = self
            .chat
            .thread_mut(thread_id)
            .filter(|thread| thread.active_segment == Some(segment))
        else {
            return false;
        };
        let title_changed = info
            .title
            .value()
            .is_some_and(|title| thread.apply_adapter_title(title));
        let updated_at = info.updated_at.value().and_then(|date| activity_date(date));
        let previous = thread.updated_at;
        thread.updated_at = previous.max(updated_at);
        title_changed || previous != thread.updated_at
    }

    fn apply_available_commands(
        &mut self,
        thread_id: ThreadId,
        segment: SegmentId,
        update: &AvailableCommandsUpdate,
    ) -> bool {
        let compact = update.available_commands.iter().find_map(|command| {
            let name = command.name.trim();
            let name = name.strip_prefix('/').unwrap_or(name);
            name.eq_ignore_ascii_case("compact")
                .then(|| name.to_owned())
        });
        let commands = SessionCommands { compact };
        let key = (thread_id, segment);
        let changed = self.commands.get(&key) != Some(&commands);
        if commands.compact.is_some() {
            self.commands.insert(key, commands);
        } else {
            self.commands.remove(&key);
        }
        changed
    }

    fn apply_compaction_update(
        &mut self,
        thread_id: ThreadId,
        ticket: TurnTicket,
        update: &CompactionUpdate,
    ) -> bool {
        let Some(run) = self.compactions.get_mut(&thread_id) else {
            return false;
        };
        if run.ticket != ticket {
            return false;
        }
        match update.status {
            CompactionStatus::Completed => {
                let changed = !run.confirmed || run.cancelled || run.error.is_some();
                run.confirmed = true;
                run.cancelled = false;
                run.error = None;
                changed
            }
            CompactionStatus::Failed => {
                let message = update
                    .error
                    .clone()
                    .take()
                    .filter(|error| !error.trim().is_empty())
                    .unwrap_or_else(|| "The agent reported a compaction failure.".to_owned());
                let changed = run.error.as_deref() != Some(message.as_str());
                run.confirmed = false;
                run.cancelled = false;
                run.error = Some(message);
                changed
            }
            CompactionStatus::Cancelled => {
                let changed = !run.cancelled || run.confirmed || run.error.is_some();
                run.confirmed = false;
                run.cancelled = true;
                run.error = None;
                changed
            }
            CompactionStatus::InProgress | CompactionStatus::Other(_) => false,
            _ => false,
        }
    }

    fn apply_config_update(&mut self, thread_id: ThreadId, update: ConfigOptionUpdate) -> bool {
        let previous = self.configs.get(&thread_id).cloned().unwrap_or_default();
        let usage = previous.usage;
        let mut state = config_state_from(update.config_options, None, None);
        merge_legacy_options(&mut state, &previous.options);
        let pending = self.pending_options(thread_id);
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            for option in &mut state.options {
                if option.legacy_mode || option.legacy_model {
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                    continue;
                }
                let entry =
                    tracking
                        .entry(option.id.clone())
                        .or_insert_with(|| ConfigOptionTracking {
                            latest_requested: 0,
                            latest_applied: 0,
                            notification_epoch: 0,
                            authoritative: Some(option.control.clone()),
                        });
                if pending.contains(&option.id) {
                    entry.authoritative = Some(option.control.clone());
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                } else {
                    entry.authoritative = Some(option.control.clone());
                    entry.latest_applied = entry.latest_applied.max(entry.latest_requested);
                }
            }
        }
        state.usage = usage;
        let changed = self.configs.get(&thread_id) != Some(&state);
        self.configs.insert(thread_id, state);
        changed
    }

    fn pending_options(&self, thread_id: ThreadId) -> Vec<String> {
        self.pending_config
            .iter()
            .filter(|((thread, _), _)| *thread == thread_id)
            .map(|(_, edit)| edit.option_id.clone())
            .collect()
    }

    fn apply_usage(&mut self, thread_id: ThreadId, usage: &UsageUpdate) -> bool {
        if usage.size == 0 {
            return false;
        }
        let state = self.configs.entry(thread_id).or_default();
        let next = Some(ContextUsage {
            used: usage.used,
            size: usage.size,
        });
        if state.usage == next {
            return false;
        }
        state.usage = next;
        true
    }

    fn apply_current_mode(&mut self, thread_id: ThreadId, update: &CurrentModeUpdate) -> bool {
        self.apply_current_selection(thread_id, "mode", &update.current_mode_id.to_string())
    }

    fn apply_current_selection(
        &mut self,
        thread_id: ThreadId,
        category: &str,
        value: &str,
    ) -> bool {
        let Some(option) = self.configs.get(&thread_id).and_then(|state| {
            state
                .options
                .iter()
                .find(|option| option.category == category)
        }) else {
            return false;
        };
        let ConfigControl::Select { current, choices } = &option.control else {
            return false;
        };
        if !option.legacy_mode
            && !option.legacy_model
            && !choices.iter().any(|choice| choice.value == value)
        {
            return false;
        }
        let option_id = option.id.clone();
        let control = ConfigControl::Select {
            current: value.to_owned(),
            choices: choices.clone(),
        };
        let changed = current != value;
        if let Some(option) = self.configs.get_mut(&thread_id).and_then(|state| {
            state
                .options
                .iter_mut()
                .find(|option| option.id == option_id)
        }) {
            option.control = control.clone();
        }
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            let entry = tracking
                .entry(option_id.clone())
                .or_insert_with(|| ConfigOptionTracking {
                    latest_requested: 0,
                    latest_applied: 0,
                    notification_epoch: 0,
                    authoritative: Some(control.clone()),
                });
            entry.authoritative = Some(control);
            entry.notification_epoch = entry.notification_epoch.wrapping_add(1);
        }
        changed
    }

    fn apply_config_result(
        &mut self,
        segment: SegmentId,
        seq: u64,
        option_id: String,
        result: Result<Option<Vec<SessionConfigOption>>, String>,
    ) -> bool {
        let Some(thread_id) = self.thread_for_segment(segment) else {
            return false;
        };
        match result {
            Ok(Some(options)) => self.apply_config_snapshot(thread_id, seq, &option_id, options),
            Ok(None) => self.apply_config_ack(thread_id, seq),
            Err(message) => self.apply_config_failure(thread_id, seq, message),
        }
    }

    fn apply_config_ack(&mut self, thread_id: ThreadId, seq: u64) -> bool {
        let Some(pending) = self.pending_config.remove(&(thread_id, seq)) else {
            return false;
        };
        let newer_pending = self.pending_config.iter().any(|((thread, other), edit)| {
            *thread == thread_id && *other > seq && edit.option_id == pending.option_id
        });
        let mut authoritative = None;
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            let entry = tracking
                .entry(pending.option_id.clone())
                .or_insert_with(|| ConfigOptionTracking {
                    latest_requested: seq,
                    latest_applied: 0,
                    notification_epoch: 0,
                    authoritative: Some(pending.submitted.clone()),
                });
            let notification_newer = pending.notification_epoch < entry.notification_epoch;
            if !notification_newer && seq > entry.latest_applied {
                entry.authoritative = Some(pending.submitted.clone());
            }
            if seq > entry.latest_applied {
                entry.latest_applied = seq;
            }
            if !newer_pending {
                authoritative = entry.authoritative.clone();
            }
        }
        self.pending_config.retain(|(thread, other), edit| {
            !(*thread == thread_id && *other < seq && edit.option_id == pending.option_id)
        });
        authoritative
            .is_some_and(|control| self.set_config_control(thread_id, &pending.option_id, control))
    }

    fn apply_config_failure(&mut self, thread_id: ThreadId, seq: u64, message: String) -> bool {
        let Some(pending) = self.pending_config.remove(&(thread_id, seq)) else {
            return false;
        };
        let newer_pending = self.pending_config.iter().any(|((thread, other), edit)| {
            *thread == thread_id && *other > seq && edit.option_id == pending.option_id
        });
        self.pending_config.retain(|(thread, other), edit| {
            !(*thread == thread_id && *other < seq && edit.option_id == pending.option_id)
        });
        if newer_pending {
            return false;
        }
        self.restore_authoritative(thread_id, &pending.option_id);
        let label = self
            .configs
            .get(&thread_id)
            .and_then(|state| {
                state
                    .options
                    .iter()
                    .find(|option| option.id == pending.option_id)
                    .map(|option| option.label.clone())
            })
            .unwrap_or(pending.option_id);
        let lower = message.to_ascii_lowercase();
        let notice = if lower.contains("method not found") {
            format!("This adapter does not support changing {label}.")
        } else if lower.contains("auth") || lower.contains("login") {
            format!("{label} needs an authenticated adapter session: {message}")
        } else {
            format!("Could not change {label}: {message}")
        };
        self.push_notice(thread_id, MessageKind::Error, notice);
        true
    }

    /// Merges one authoritative `configOptions` snapshot. A snapshot updates the
    /// option it answers even when that option has a newer outstanding request;
    /// other options only adopt the snapshot's selected value when they have no
    /// outstanding request and it is at least as new as their last submission.
    /// Advertised choices and labels still follow the latest snapshot in arrival
    /// order, so model-dependent groups do not go stale, and the merged control
    /// becomes the rollback authority. The optimistic display survives while any
    /// request for the option is pending.
    fn apply_config_snapshot(
        &mut self,
        thread_id: ThreadId,
        seq: u64,
        target_id: &str,
        options: Vec<SessionConfigOption>,
    ) -> bool {
        let previous = self.configs.get(&thread_id).cloned().unwrap_or_default();
        let usage = previous.usage;
        let mut state = config_state_from(options, None, None);
        merge_legacy_options(&mut state, &previous.options);
        self.pending_config.retain(|(thread, pending_seq), edit| {
            !(*thread == thread_id && *pending_seq <= seq && edit.option_id == target_id)
        });
        let pending = self.pending_options(thread_id);
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            for option in &mut state.options {
                if option.legacy_mode || option.legacy_model {
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                    continue;
                }
                let entry =
                    tracking
                        .entry(option.id.clone())
                        .or_insert_with(|| ConfigOptionTracking {
                            latest_requested: 0,
                            latest_applied: 0,
                            notification_epoch: 0,
                            authoritative: Some(option.control.clone()),
                        });
                let is_target = option.id == target_id;
                let has_pending = pending.contains(&option.id);
                let stale = seq <= entry.latest_applied;
                let apply_value =
                    !stale && (is_target || (!has_pending && seq >= entry.latest_requested));
                if apply_value {
                    entry.authoritative = Some(option.control.clone());
                    entry.latest_applied = seq;
                }
                if has_pending {
                    if let Some(authoritative) = entry.authoritative.clone() {
                        entry.authoritative = Some(merge_snapshot_choices(
                            authoritative,
                            option.control.clone(),
                        ));
                    }
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                } else if !apply_value && let Some(authoritative) = entry.authoritative.clone() {
                    let merged = merge_snapshot_choices(authoritative, option.control.clone());
                    entry.authoritative = Some(merged.clone());
                    option.control = merged;
                }
            }
        }
        state.usage = usage;
        let changed = self.configs.get(&thread_id) != Some(&state);
        self.configs.insert(thread_id, state);
        changed
    }

    fn set_config_control(
        &mut self,
        thread_id: ThreadId,
        option_id: &str,
        control: ConfigControl,
    ) -> bool {
        let Some(option) = self.configs.get_mut(&thread_id).and_then(|state| {
            state
                .options
                .iter_mut()
                .find(|option| option.id == option_id)
        }) else {
            return false;
        };
        if option.control == control {
            return false;
        }
        option.control = control;
        true
    }

    fn restore_authoritative(&mut self, thread_id: ThreadId, option_id: &str) -> bool {
        let Some(control) = self
            .config_tracking
            .get(&thread_id)
            .and_then(|tracking| tracking.get(option_id))
            .and_then(|entry| entry.authoritative.clone())
        else {
            return false;
        };
        self.set_config_control(thread_id, option_id, control)
    }

    fn cancel_permission(&self, segment: SegmentId, local_id: u64) {
        if let Some(worker) = self.workers.get(&segment) {
            let _ = worker.tx.send(WorkerCommand::Permission {
                local_id,
                decision: PermissionDecision::Cancelled,
            });
        }
    }

    fn stop_worker(&mut self, segment: SegmentId) {
        if let Some(worker) = self.workers.remove(&segment) {
            worker.stop.store(true, Ordering::SeqCst);
            let _ = worker.tx.send(WorkerCommand::Shutdown);
        }
    }

    fn thread_for_segment(&self, segment: SegmentId) -> Option<ThreadId> {
        self.chat
            .threads
            .iter()
            .find(|thread| thread.segment(segment).is_some())
            .map(|thread| thread.id)
    }
}

const LEGACY_MODE_ID: &str = "$legacy-mode";
const LEGACY_MODEL_ID: &str = "$legacy-model";

fn config_state_from(
    options: Vec<SessionConfigOption>,
    modes: Option<SessionModeState>,
    models: Option<LegacySessionModelState>,
) -> SessionConfigState {
    let mut options: Vec<ConfigOption> = options.iter().filter_map(config_option_from).collect();
    if !options.iter().any(|option| option.category == "mode")
        && let Some(modes) = modes
    {
        options.insert(0, legacy_mode_from(&modes));
    }
    if !options.iter().any(|option| option.category == "model")
        && let Some(models) = models
    {
        options.push(legacy_model_from(&models));
    }
    SessionConfigState {
        options,
        usage: None,
    }
}

/// Keeps legacy mode and model controls that a typed `configOptions` snapshot
/// cannot carry. Current option categories always win over legacy fields.
fn merge_legacy_options(state: &mut SessionConfigState, previous: &[ConfigOption]) {
    if !state.options.iter().any(|option| option.category == "mode")
        && let Some(mode) = previous.iter().find(|option| option.legacy_mode)
    {
        state.options.insert(0, mode.clone());
    }
    if !state
        .options
        .iter()
        .any(|option| option.category == "model")
        && let Some(model) = previous.iter().find(|option| option.legacy_model)
    {
        state.options.push(model.clone());
    }
}

fn config_option_from(option: &SessionConfigOption) -> Option<ConfigOption> {
    let control = match &option.kind {
        SessionConfigKind::Select(select) => ConfigControl::Select {
            current: select.current_value.to_string(),
            choices: config_choices(&select.options),
        },
        SessionConfigKind::Boolean(boolean) => ConfigControl::Boolean {
            current: boolean.current_value,
        },
        _ => return None,
    };
    Some(ConfigOption {
        id: option.id.to_string(),
        label: option.name.clone(),
        description: option.description.clone(),
        category: config_category(option.category.as_ref()),
        legacy_mode: false,
        legacy_model: false,
        control,
    })
}

fn config_choices(options: &SessionConfigSelectOptions) -> Vec<ConfigChoice> {
    fn choice(option: &crate::acp::wire::SessionConfigSelectOption, group: &str) -> ConfigChoice {
        ConfigChoice {
            value: option.value.to_string(),
            label: option.name.clone(),
            group: group.to_owned(),
        }
    }
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => {
            options.iter().map(|option| choice(option, "")).collect()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| {
                group
                    .options
                    .iter()
                    .map(move |option| choice(option, &group.name))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Keeps an already-applied selection while adopting the newest advertised
/// choices, labels and groups from a snapshot that did not answer this option.
fn merge_snapshot_choices(applied: ConfigControl, snapshot: ConfigControl) -> ConfigControl {
    match (applied, snapshot) {
        (ConfigControl::Select { current, .. }, ConfigControl::Select { choices, .. }) => {
            ConfigControl::Select { current, choices }
        }
        (applied, _) => applied,
    }
}

fn config_category(category: Option<&SessionConfigOptionCategory>) -> String {
    match category {
        Some(SessionConfigOptionCategory::Mode) => "mode",
        Some(SessionConfigOptionCategory::Model) => "model",
        Some(SessionConfigOptionCategory::ModelConfig) => "model_config",
        Some(SessionConfigOptionCategory::ThoughtLevel) => "thought_level",
        Some(SessionConfigOptionCategory::Other(other)) => other.as_str(),
        _ => "",
    }
    .to_owned()
}

fn legacy_mode_from(modes: &SessionModeState) -> ConfigOption {
    ConfigOption {
        id: LEGACY_MODE_ID.to_owned(),
        label: "Mode".into(),
        description: None,
        category: "mode".into(),
        legacy_mode: true,
        legacy_model: false,
        control: ConfigControl::Select {
            current: modes.current_mode_id.to_string(),
            choices: modes
                .available_modes
                .iter()
                .map(|mode| ConfigChoice {
                    value: mode.id.to_string(),
                    label: mode.name.clone(),
                    group: String::new(),
                })
                .collect(),
        },
    }
}

fn legacy_model_from(models: &LegacySessionModelState) -> ConfigOption {
    ConfigOption {
        id: LEGACY_MODEL_ID.to_owned(),
        label: "Model".into(),
        description: None,
        category: "model".into(),
        legacy_mode: false,
        legacy_model: true,
        control: ConfigControl::Select {
            current: models.current_model_id.clone(),
            choices: models
                .available_models
                .iter()
                .map(|model| ConfigChoice {
                    value: model.model_id.clone(),
                    label: model.name.clone(),
                    group: String::new(),
                })
                .collect(),
        },
    }
}

fn session_matches(thread: &Thread, segment: SegmentId, session: &SessionId) -> bool {
    thread
        .segment(segment)
        .and_then(|segment| segment.session_id.as_deref())
        == Some(session.to_string().as_str())
}

fn apply_update(
    thread: &mut Thread,
    ids: &mut IdGenerator,
    ticket: TurnTicket,
    update: SessionUpdate,
) -> Option<crate::domain::MessageId> {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            let text = content_text(&chunk.content)?;
            thread.append_stream(
                ids,
                ticket,
                MessageKind::Agent,
                chunk
                    .message_id
                    .as_ref()
                    .map(ToString::to_string)
                    .as_deref(),
                &text,
            )
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            let text = content_text(&chunk.content)?;
            thread.append_stream(
                ids,
                ticket,
                MessageKind::Thinking,
                chunk
                    .message_id
                    .as_ref()
                    .map(ToString::to_string)
                    .as_deref(),
                &text,
            )
        }
        SessionUpdate::ToolCall(tool) => {
            let text = tool_content_text(&tool.content);
            thread.apply_tool(
                ids,
                ticket,
                &tool.tool_call_id.to_string(),
                ToolUpdate {
                    title: Some(tool.title.clone()),
                    status: Some(tool_status(tool.status)),
                    text: (!text.is_empty()).then_some(text),
                    raw_input: raw_tool_value(tool.raw_input.as_ref()),
                    raw_output: raw_tool_value(tool.raw_output.as_ref()),
                },
            )
        }
        SessionUpdate::ToolCallUpdate(update) => {
            let text = update
                .fields
                .content
                .as_ref()
                .map(|content| tool_content_text(content));
            thread.apply_tool(
                ids,
                ticket,
                &update.tool_call_id.to_string(),
                ToolUpdate {
                    title: update.fields.title.clone(),
                    status: update.fields.status.map(tool_status),
                    text,
                    raw_input: raw_tool_value(update.fields.raw_input.as_ref()),
                    raw_output: raw_tool_value(update.fields.raw_output.as_ref()),
                },
            )
        }
        SessionUpdate::Plan(plan) => thread.set_plan(ids, ticket, plan_text(&plan.entries)),
        SessionUpdate::PlanUpdate(update) => match update.plan {
            acp::wire::PlanUpdateContent::Markdown(markdown) => {
                thread.set_plan(ids, ticket, markdown.content)
            }
            acp::wire::PlanUpdateContent::Items(items) => {
                thread.set_plan(ids, ticket, plan_text(&items.entries))
            }
            _ => None,
        },
        SessionUpdate::UserMessageChunk(_) => None,
        _ => None,
    }
}

fn tool_status(status: acp::wire::ToolCallStatus) -> ToolStatus {
    match status {
        acp::wire::ToolCallStatus::Pending | acp::wire::ToolCallStatus::InProgress => {
            ToolStatus::Running
        }
        acp::wire::ToolCallStatus::Completed => ToolStatus::Completed,
        acp::wire::ToolCallStatus::Failed => ToolStatus::Failed,
        _ => ToolStatus::Running,
    }
}

fn plan_text(entries: &[acp::wire::PlanEntry]) -> String {
    entries
        .iter()
        .map(|entry| {
            let marker = match entry.status {
                acp::wire::PlanEntryStatus::Completed => "[x]",
                acp::wire::PlanEntryStatus::InProgress => "[~]",
                acp::wire::PlanEntryStatus::Pending => "[ ]",
                _ => "[ ]",
            };
            format!("{marker} {}", entry.content)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn content_text(content: &acp::wire::ContentBlock) -> Option<String> {
    match content {
        acp::wire::ContentBlock::Text(text) => Some(text.text.clone()),
        acp::wire::ContentBlock::ResourceLink(link) => Some(link.name.clone()),
        acp::wire::ContentBlock::Resource(resource) => match &resource.resource {
            acp::wire::EmbeddedResourceResource::TextResourceContents(text) => {
                Some(text.text.clone())
            }
            acp::wire::EmbeddedResourceResource::BlobResourceContents(blob) => {
                Some(blob.uri.clone())
            }
            _ => Some("[resource]".into()),
        },
        acp::wire::ContentBlock::Image(_) => Some("[image]".into()),
        acp::wire::ContentBlock::Audio(_) => Some("[audio]".into()),
        _ => None,
    }
}

fn raw_tool_value(value: Option<&serde_json::Value>) -> Option<String> {
    value.map(|value| match value {
        serde_json::Value::String(text) => text.clone(),
        _ => serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
    })
}

fn tool_content_text(content: &[acp::wire::ToolCallContent]) -> String {
    let mut parts = Vec::new();
    for item in content {
        match item {
            acp::wire::ToolCallContent::Content(content) => {
                if let Some(text) = content_text(&content.content) {
                    parts.push(text);
                }
            }
            acp::wire::ToolCallContent::Diff(diff) => {
                parts.push(format!(
                    "{} — {} new line(s)",
                    diff.path.display(),
                    diff.new_text.lines().count()
                ));
            }
            acp::wire::ToolCallContent::Terminal(terminal) => {
                parts.push(format!("terminal {}", terminal.terminal_id));
            }
            acp::wire::ToolCallContent::Session(reference) => {
                parts.push(format!("session {}", reference.session_id));
            }
            _ => {}
        }
    }
    parts.join("\n")
}

fn session_setup_error(
    agent: AgentId,
    error: &acp::Error,
    auth_methods: &[acp::AuthMethod],
    command: Option<&Path>,
) -> String {
    let rpc = match error {
        acp::Error::Rpc { method, error } => Some((method.as_str(), error.as_ref())),
        _ => None,
    };
    if let Some((_, rpc)) = rpc
        && rpc.code == -32000
    {
        let methods = auth_methods
            .iter()
            .map(acp::AuthMethod::name)
            .collect::<Vec<_>>()
            .join(", ");
        let methods = if methods.is_empty() {
            String::new()
        } else {
            format!(" Advertised sign-in methods: {methods}.")
        };
        let hint = command
            .and_then(|command| command.to_str())
            .and_then(|command| managed::login_hint_for_command(agent, command))
            .unwrap_or_else(|| agent.login_hint().to_owned());
        return format!(
            "{} requires sign-in. {}{methods}",
            agent.display_name(),
            hint
        );
    }
    if let Some((method, _)) = rpc
        && rpc_code(error) == Some(-32601)
    {
        return format!(
            "{} does not support {method}; update the adapter or choose another agent.",
            agent.display_name()
        );
    }
    error.to_string()
}

fn rpc_code(error: &acp::Error) -> Option<i32> {
    match error {
        acp::Error::Rpc { error, .. } => Some(error.code),
        _ => None,
    }
}

/// A concrete next step for an adapter that reported an authentication error.
#[must_use]
pub fn login_hint(agent: AgentId) -> &'static str {
    agent.login_hint()
}

fn is_managed_running(state: &str) -> bool {
    matches!(
        state,
        "downloading" | "verifying" | "installing" | "checking"
    )
}

fn stop_reason(reason: &StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurnRequests => "max_turn_requests",
        StopReason::Refusal => "refusal",
        StopReason::Cancelled => "cancelled",
        _ => "unknown",
    }
}

fn close_reason(reason: &CloseReason) -> String {
    match reason {
        CloseReason::Eof => "the adapter exited".into(),
        CloseReason::ReadError(message) => format!("read error: {message}"),
        CloseReason::WriteError(message) => format!("write error: {message}"),
        CloseReason::Shutdown => "the connection was closed".into(),
    }
}

fn send_worker_event(
    events: &Sender<WorkerEvent>,
    worker: u64,
    segment: SegmentId,
    generation: u64,
    kind: WorkerEventKind,
) -> bool {
    events
        .send(WorkerEvent {
            worker,
            segment,
            generation,
            kind,
        })
        .is_ok()
}

fn history_entries(updates: Vec<SessionNotification>) -> Vec<HistoryEntry> {
    let mut entries = Vec::new();
    for notification in updates {
        match notification.update {
            SessionUpdate::UserMessageChunk(chunk) => {
                if let Some(text) = content_text(&chunk.content) {
                    entries.push(HistoryEntry::text(
                        MessageKind::User,
                        chunk.message_id.as_ref().map(ToString::to_string),
                        text,
                    ));
                }
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let Some(text) = content_text(&chunk.content) {
                    entries.push(HistoryEntry::text(
                        MessageKind::Agent,
                        chunk.message_id.as_ref().map(ToString::to_string),
                        text,
                    ));
                }
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                if let Some(text) = content_text(&chunk.content) {
                    entries.push(HistoryEntry::text(
                        MessageKind::Thinking,
                        chunk.message_id.as_ref().map(ToString::to_string),
                        text,
                    ));
                }
            }
            SessionUpdate::ToolCall(tool) => {
                entries.push(HistoryEntry::tool(
                    tool.tool_call_id.to_string(),
                    ToolUpdate {
                        text: Some(tool_content_text(&tool.content)),
                        title: Some(tool.title.clone()),
                        status: Some(tool_status(tool.status)),
                        raw_input: raw_tool_value(tool.raw_input.as_ref()),
                        raw_output: raw_tool_value(tool.raw_output.as_ref()),
                    },
                ));
            }
            SessionUpdate::ToolCallUpdate(update) => {
                entries.push(HistoryEntry::tool(
                    update.tool_call_id.to_string(),
                    ToolUpdate {
                        text: update
                            .fields
                            .content
                            .as_ref()
                            .map(|content| tool_content_text(content)),
                        title: update.fields.title,
                        status: update.fields.status.map(tool_status),
                        raw_input: raw_tool_value(update.fields.raw_input.as_ref()),
                        raw_output: raw_tool_value(update.fields.raw_output.as_ref()),
                    },
                ));
            }
            SessionUpdate::Plan(plan) => entries.push(HistoryEntry::text(
                MessageKind::Plan,
                Some("plan".into()),
                plan_text(&plan.entries),
            )),
            SessionUpdate::PlanUpdate(update) => match update.plan {
                acp::wire::PlanUpdateContent::Markdown(markdown) => entries.push(
                    HistoryEntry::text(MessageKind::Plan, Some("plan".into()), markdown.content),
                ),
                acp::wire::PlanUpdateContent::Items(items) => entries.push(HistoryEntry::text(
                    MessageKind::Plan,
                    Some("plan".into()),
                    plan_text(&items.entries),
                )),
                _ => {}
            },
            _ => {}
        }
    }
    entries
}

struct ImportProblem {
    message: String,
    unsupported: bool,
}

fn import_main(
    agent: AgentId,
    workspace: Option<PathBuf>,
    generation: u64,
    launch: LaunchProvider,
    commands: Receiver<ImportCommand>,
    events: Sender<ImportEvent>,
) {
    let result = (|| -> Result<(), ImportProblem> {
        let launch = launch(agent).map_err(|error| ImportProblem {
            message: error.to_string(),
            unsupported: false,
        })?;
        let launch_command = launch.command.clone();
        let connection = Connection::spawn(launch.clone()).map_err(|error| ImportProblem {
            message: error.to_string(),
            unsupported: false,
        })?;
        let initialized = match connection.initialize(IMPORT_TIMEOUT) {
            Ok(response) => response,
            Err(error) => {
                let _ = connection.shutdown();
                return Err(ImportProblem {
                    message: error.to_string(),
                    unsupported: false,
                });
            }
        };
        // OpenCode 1.x scopes ACP session/list to the process project even without cwd.
        if workspace.is_none()
            && agent == AgentId::OpenCode
            && launch.args.first().is_some_and(|arg| arg == "acp")
            && initialized.agent_info.as_ref().is_some_and(|info| {
                info.name.eq_ignore_ascii_case("opencode")
                    && semver::Version::parse(&info.version).is_ok_and(|version| version.major == 1)
            })
        {
            let _ = connection.shutdown();
            let problem = |message| ImportProblem {
                message: format!("Could not list OpenCode sessions across folders: {message}"),
                unsupported: false,
            };
            let server = SessionServer::start(&launch, IMPORT_TIMEOUT).map_err(problem)?;
            return import_pages(&commands, &events, generation, |cursor| {
                server.page(cursor).map_err(problem)
            });
        }
        if initialized
            .agent_capabilities
            .session_capabilities
            .list
            .is_none()
        {
            let _ = connection.shutdown();
            return Err(ImportProblem {
                message: format!(
                    "{} does not advertise session listing. Update the adapter or start a new chat.",
                    agent.display_name()
                ),
                unsupported: true,
            });
        }
        let result = import_pages(&commands, &events, generation, |cursor| {
            import_page(
                &connection,
                agent,
                &launch_command,
                workspace.as_deref(),
                cursor,
            )
        });
        let _ = connection.shutdown();
        result
    })();
    if let Err(problem) = result {
        let _ = events.send(ImportEvent {
            generation,
            kind: ImportEventKind::Problem {
                message: problem.message,
                unsupported: problem.unsupported,
            },
        });
    }
}

fn import_pages(
    commands: &Receiver<ImportCommand>,
    events: &Sender<ImportEvent>,
    generation: u64,
    mut page: impl FnMut(Option<&str>) -> Result<(Vec<ImportSession>, Option<String>), ImportProblem>,
) -> Result<(), ImportProblem> {
    let mut cursor = None;
    loop {
        let (sessions, next_cursor) = page(cursor.as_deref())?;
        cursor = next_cursor.clone();
        if events
            .send(ImportEvent {
                generation,
                kind: ImportEventKind::Page {
                    sessions,
                    next_cursor,
                },
            })
            .is_err()
            || cursor.is_none()
            || !matches!(commands.recv(), Ok(ImportCommand::Next))
        {
            return Ok(());
        }
    }
}

fn import_page(
    connection: &Connection,
    agent: AgentId,
    command: &Path,
    workspace: Option<&Path>,
    cursor: Option<&str>,
) -> Result<(Vec<ImportSession>, Option<String>), ImportProblem> {
    let response = connection
        .list_sessions(workspace, cursor, IMPORT_TIMEOUT)
        .map_err(|error| {
            let unsupported = rpc_code(&error) == Some(-32601);
            let message = if unsupported {
                format!(
                    "{} does not support session listing. Update the adapter or start a new chat.",
                    agent.display_name()
                )
            } else {
                session_setup_error(agent, &error, &[], Some(command))
            };
            ImportProblem {
                message,
                unsupported,
            }
        })?;
    let canonical_workspace = workspace.and_then(|path| path.canonicalize().ok());
    let sessions = response
        .sessions
        .into_iter()
        .filter(|session| {
            workspace.is_none_or(|path| {
                session.cwd == path
                    || canonical_workspace.as_ref().is_some_and(|canonical| {
                        session
                            .cwd
                            .canonicalize()
                            .is_ok_and(|reported| *canonical == reported)
                    })
            })
        })
        .map(|session| import_session_from(agent, session))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((sessions, response.next_cursor))
}

fn import_session_from(
    agent: AgentId,
    session: SessionInfo,
) -> Result<ImportSession, ImportProblem> {
    if !session.cwd.is_absolute() {
        return Err(ImportProblem {
            message: format!(
                "{} reported a session with a relative workspace.",
                agent.display_name()
            ),
            unsupported: false,
        });
    }
    Ok(ImportSession {
        agent,
        session_id: session.session_id.to_string(),
        workspace: session.cwd,
        title: session.title,
        updated_at: session.updated_at,
    })
}

enum PendingConfigRequest {
    Option { seq: u64, option_id: String },
    Mode { seq: u64, option_id: String },
    Model { seq: u64, option_id: String },
}

struct Worker {
    worker: u64,
    segment: SegmentId,
    generation: u64,
    session: SessionId,
    connection: Connection,
    embedded_context: bool,
    title_supported: bool,
    current: Option<(TurnTicket, RequestId)>,
    permissions: HashMap<u64, ClientRequest>,
    pending_configs: HashMap<RequestId, PendingConfigRequest>,
    next_permission: u64,
    events: Sender<WorkerEvent>,
}

impl Worker {
    fn send(&self, kind: WorkerEventKind) -> bool {
        send_worker_event(
            &self.events,
            self.worker,
            self.segment,
            self.generation,
            kind,
        )
    }

    fn prompt(&mut self, ticket: TurnTicket, text: String, handoff: Option<HandoffPrompt>) {
        if self.current.is_some() {
            self.send(WorkerEventKind::PromptFinished {
                ticket,
                result: Err("the agent is still processing the previous prompt".into()),
            });
            return;
        }
        let blocks = match &handoff {
            Some(handoff) => handoff::prompt_blocks(&text, handoff, self.embedded_context),
            None => vec![crate::acp::wire::ContentBlock::from(text)],
        };
        match self.connection.start_prompt(&self.session, blocks) {
            Ok(id) => {
                self.current = Some((ticket, id));
                self.send(WorkerEventKind::PromptStarted { ticket });
            }
            Err(error) => {
                self.send(WorkerEventKind::PromptFinished {
                    ticket,
                    result: Err(error.to_string()),
                });
            }
        }
    }

    fn cancel(&mut self) {
        if self.current.is_some() {
            let _ = self.connection.cancel(&self.session);
        }
        self.dismiss_permissions();
    }

    fn dismiss_permissions(&mut self) {
        for (_, request) in self.permissions.drain() {
            let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
        }
    }

    fn handle_client_request(&mut self, request: ClientRequest) {
        if request.method() != acp::wire::CLIENT_METHOD_NAMES.session_request_permission {
            let _ = request.respond_method_not_found();
            return;
        }
        if self.current.is_none() {
            let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
            return;
        }
        let Ok(permission) = request.permission_request() else {
            let _ = request.respond_error(RpcError::invalid_params());
            return;
        };
        if permission.session_id != self.session {
            let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
            return;
        }
        let local_id = self.next_permission;
        self.next_permission = self.next_permission.wrapping_add(1);
        let title = permission
            .tool_call
            .fields
            .title
            .clone()
            .unwrap_or_else(|| "Permission requested".into());
        let (option_ids, labels) = permission_options(&permission.options);
        self.permissions.insert(local_id, request);
        self.send(WorkerEventKind::Permission {
            session: permission.session_id.clone(),
            ticket: self
                .current
                .as_ref()
                .map(|(ticket, _)| *ticket)
                .expect("checked above"),
            local_id,
            title,
            option_ids,
            labels,
        });
    }

    fn handle_response(
        &mut self,
        id: RequestId,
        result: Result<serde_json::Value, RpcError>,
    ) -> bool {
        if let Some(pending) = self.pending_configs.remove(&id) {
            self.send_config_result(pending, result);
            return false;
        }
        let Some((ticket, current)) = self.current.take() else {
            return false;
        };
        if current != id {
            self.current = Some((ticket, current));
            return false;
        }
        self.dismiss_permissions();
        let result = match result {
            Ok(value) => match serde_json::from_value::<acp::PromptResponse>(value) {
                Ok(response) => Ok(response.stop_reason),
                Err(_) => Err("invalid session/prompt response".into()),
            },
            Err(error) => Err(error.to_string()),
        };
        self.send(WorkerEventKind::PromptFinished { ticket, result });
        true
    }

    fn send_config_result(
        &self,
        pending: PendingConfigRequest,
        result: Result<serde_json::Value, RpcError>,
    ) {
        let (seq, option_id, options) = match pending {
            PendingConfigRequest::Option { seq, option_id } => (seq, option_id, true),
            PendingConfigRequest::Mode { seq, option_id } => (seq, option_id, false),
            PendingConfigRequest::Model { seq, option_id } => (seq, option_id, false),
        };
        let result = match result {
            Ok(value) if options => {
                serde_json::from_value::<acp::wire::SetSessionConfigOptionResponse>(value)
                    .map(|response| Some(response.config_options))
                    .map_err(|_| "invalid session/set_config_option response".to_owned())
            }
            Ok(_) => Ok(None),
            Err(error) => Err(error.to_string()),
        };
        self.send(WorkerEventKind::ConfigResult {
            seq,
            option_id,
            result,
        });
    }

    fn set_title(&mut self, title: String) {
        if !self.title_supported || title.trim().is_empty() {
            return;
        }
        let _ = self.connection.set_session_title(&self.session, &title);
    }

    fn set_config(&mut self, seq: u64, option_id: String, value: SessionConfigOptionValue) {
        let request = acp::wire::SetSessionConfigOptionRequest::new(
            self.session.clone(),
            option_id.clone(),
            value,
        );
        self.start_config_request(
            seq,
            option_id,
            request,
            acp::wire::AGENT_METHOD_NAMES.session_set_config_option,
        );
    }

    fn set_mode(&mut self, seq: u64, option_id: String, mode_id: String) {
        let request = acp::wire::SetSessionModeRequest::new(self.session.clone(), mode_id);
        self.start_config_request(
            seq,
            option_id,
            request,
            acp::wire::AGENT_METHOD_NAMES.session_set_mode,
        );
    }

    fn set_model(&mut self, seq: u64, option_id: String, model_id: String) {
        let request = serde_json::json!({
            "sessionId": self.session,
            "modelId": model_id,
        });
        self.start_config_request(
            seq,
            option_id,
            request,
            acp::wire::LEGACY_SESSION_SET_MODEL_METHOD,
        );
    }

    fn start_config_request<T: Serialize>(
        &mut self,
        seq: u64,
        option_id: String,
        request: T,
        method: &str,
    ) {
        let params = match serde_json::to_value(request) {
            Ok(params) => params,
            Err(error) => {
                self.send(WorkerEventKind::ConfigResult {
                    seq,
                    option_id,
                    result: Err(format!("could not encode {method} params: {error}")),
                });
                return;
            }
        };
        match self.connection.start_request(method, &params) {
            Ok(id) => {
                let pending = if method == acp::wire::AGENT_METHOD_NAMES.session_set_mode {
                    PendingConfigRequest::Mode { seq, option_id }
                } else if method == acp::wire::LEGACY_SESSION_SET_MODEL_METHOD {
                    PendingConfigRequest::Model { seq, option_id }
                } else {
                    PendingConfigRequest::Option { seq, option_id }
                };
                self.pending_configs.insert(id, pending);
            }
            Err(error) => {
                self.send(WorkerEventKind::ConfigResult {
                    seq,
                    option_id,
                    result: Err(error.to_string()),
                });
            }
        }
    }

    fn handle_permission_decision(&mut self, local_id: u64, decision: PermissionDecision) {
        let Some(request) = self.permissions.remove(&local_id) else {
            return;
        };
        let outcome = match decision {
            PermissionDecision::Selected(option) => {
                acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(option))
            }
            PermissionDecision::Cancelled => acp::RequestPermissionOutcome::Cancelled,
        };
        let _ = request.respond_permission(outcome);
    }
}

fn permission_options(options: &[PermissionOption]) -> (Vec<String>, Vec<String>) {
    options
        .iter()
        .map(|option| (option.option_id.to_string(), option.name.clone()))
        .unzip()
}

#[derive(Clone, Debug)]
struct ExistingSession {
    session_id: String,
    transcript_known: bool,
}

struct WorkerSetup {
    worker: u64,
    segment: SegmentId,
    agent: AgentId,
    workspace: PathBuf,
    generation: u64,
    initial: Option<(TurnTicket, String, Option<HandoffPrompt>)>,
    existing: Option<ExistingSession>,
    extra_env: Vec<(OsString, OsString)>,
    mcp_servers: Vec<crate::acp::wire::McpServer>,
    stop: Arc<AtomicBool>,
}

enum SetupOutcome {
    Ready {
        connection: Connection,
        session: SessionId,
        config_options: Vec<SessionConfigOption>,
        modes: Option<Box<SessionModeState>>,
        models: Option<Box<LegacySessionModelState>>,
        embedded_context: bool,
        title_supported: bool,
        replay: Vec<SessionNotification>,
        pending: Vec<WorkerCommand>,
    },
    Stopped {
        pending: Vec<WorkerCommand>,
    },
}

fn worker_main(
    setup: WorkerSetup,
    launch: LaunchProvider,
    commands: Receiver<WorkerCommand>,
    events: Sender<WorkerEvent>,
) {
    let WorkerSetup {
        worker,
        segment,
        agent,
        workspace,
        generation,
        initial,
        existing,
        extra_env,
        mcp_servers,
        stop,
    } = setup;
    let outcome = match setup_connection(
        agent,
        &workspace,
        existing.as_ref(),
        &launch,
        &extra_env,
        &mcp_servers,
        &stop,
        &commands,
    ) {
        Ok(outcome) => outcome,
        Err(message) => {
            let _ = send_worker_event(
                &events,
                worker,
                segment,
                generation,
                WorkerEventKind::SetupFailed {
                    ticket: initial.as_ref().map(|(ticket, _, _)| *ticket),
                    message,
                },
            );
            return;
        }
    };
    let (
        connection,
        session,
        config_options,
        modes,
        models,
        embedded_context,
        title_supported,
        replay,
        mut pending,
    ) = match outcome {
        SetupOutcome::Ready {
            connection,
            session,
            config_options,
            modes,
            models,
            embedded_context,
            title_supported,
            replay,
            pending,
        } => (
            connection,
            session,
            config_options,
            modes,
            models,
            embedded_context,
            title_supported,
            replay,
            pending,
        ),
        SetupOutcome::Stopped { pending } => {
            if let Some((ticket, _, _)) = initial.as_ref()
                && pending
                    .iter()
                    .any(|command| matches!(command, WorkerCommand::Cancel))
            {
                let _ = send_worker_event(
                    &events,
                    worker,
                    segment,
                    generation,
                    WorkerEventKind::PromptFinished {
                        ticket: *ticket,
                        result: Ok(StopReason::Cancelled),
                    },
                );
            }
            return;
        }
    };
    if !replay.is_empty()
        && !send_worker_event(
            &events,
            worker,
            segment,
            generation,
            WorkerEventKind::Replay {
                session: session.clone(),
                updates: replay,
            },
        )
    {
        let _ = connection.shutdown();
        return;
    }
    let mut worker = Worker {
        worker,
        segment,
        generation,
        session: session.clone(),
        connection,
        embedded_context,
        title_supported,
        current: None,
        permissions: HashMap::new(),
        pending_configs: HashMap::new(),
        next_permission: 1,
        events,
    };
    let mut initial = initial;
    let mut deferred = Vec::new();
    let mut stopped = stop.load(Ordering::SeqCst);
    loop {
        let command = if pending.is_empty() {
            match commands.try_recv() {
                Ok(command) => Some(command),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    stopped = true;
                    None
                }
            }
        } else {
            Some(pending.remove(0))
        };
        let Some(command) = command else {
            break;
        };
        match command {
            WorkerCommand::Shutdown => {
                stopped = true;
                break;
            }
            WorkerCommand::Cancel => {
                if let Some((ticket, _, _)) = initial.take() {
                    worker.cancel();
                    let _ = worker.send(WorkerEventKind::PromptFinished {
                        ticket,
                        result: Ok(StopReason::Cancelled),
                    });
                } else if deferred.is_empty() {
                    worker.cancel();
                } else {
                    // A prompt queued during setup was cancelled before it
                    // reached the adapter. Finish it locally so the queue can
                    // advance instead of losing the cancellation.
                    for (ticket, _, _) in deferred.drain(..) {
                        let _ = worker.send(WorkerEventKind::PromptFinished {
                            ticket,
                            result: Ok(StopReason::Cancelled),
                        });
                    }
                }
            }
            WorkerCommand::Prompt {
                ticket,
                text,
                handoff,
            } => deferred.push((ticket, text, handoff)),
            WorkerCommand::Permission { local_id, decision } => {
                worker.handle_permission_decision(local_id, decision);
            }
            WorkerCommand::SetConfig {
                seq,
                option_id,
                value,
            } => worker.set_config(seq, option_id, value),
            WorkerCommand::SetMode {
                seq,
                option_id,
                mode_id,
            } => worker.set_mode(seq, option_id, mode_id),
            WorkerCommand::SetModel {
                seq,
                option_id,
                model_id,
            } => worker.set_model(seq, option_id, model_id),
            WorkerCommand::SetTitle { title } => worker.set_title(title),
        }
    }
    if stopped || stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    if !worker.send(WorkerEventKind::Ready {
        session,
        config_options,
        modes: modes.map(|modes| *modes),
        models: models.map(|models| *models),
    }) {
        return;
    }
    if stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    for (ticket, text, handoff) in deferred {
        worker.prompt(ticket, text, handoff);
    }
    if let Some((ticket, text, handoff)) = initial {
        worker.prompt(ticket, text, handoff);
    }

    loop {
        loop {
            match commands.try_recv() {
                Ok(WorkerCommand::Prompt {
                    ticket,
                    text,
                    handoff,
                }) => worker.prompt(ticket, text, handoff),
                Ok(WorkerCommand::Cancel) => worker.cancel(),
                Ok(WorkerCommand::Permission { local_id, decision }) => {
                    worker.handle_permission_decision(local_id, decision);
                }
                Ok(WorkerCommand::SetConfig {
                    seq,
                    option_id,
                    value,
                }) => worker.set_config(seq, option_id, value),
                Ok(WorkerCommand::SetMode {
                    seq,
                    option_id,
                    mode_id,
                }) => worker.set_mode(seq, option_id, mode_id),
                Ok(WorkerCommand::SetModel {
                    seq,
                    option_id,
                    model_id,
                }) => worker.set_model(seq, option_id, model_id),
                Ok(WorkerCommand::SetTitle { title }) => worker.set_title(title),
                Ok(WorkerCommand::Shutdown) => {
                    worker.dismiss_permissions();
                    let _ = worker.connection.shutdown();
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    worker.dismiss_permissions();
                    let _ = worker.connection.shutdown();
                    return;
                }
            }
        }

        match worker.connection.recv_event(EVENT_POLL) {
            Ok(Event::SessionUpdate(notification)) => {
                let ticket = worker.current.as_ref().map(|(ticket, _)| *ticket);
                let session = notification.session_id.clone();
                let update = notification.update;
                if !worker.send(WorkerEventKind::Update {
                    session,
                    ticket,
                    update: Box::new(update),
                }) {
                    return;
                }
            }
            Ok(Event::LegacyCurrentModelUpdate(update)) => {
                if !worker.send(WorkerEventKind::LegacyModelUpdate {
                    session: update.session_id.clone(),
                    model_id: update.model_id.clone(),
                }) {
                    return;
                }
            }
            Ok(Event::ClientRequest(request)) => worker.handle_client_request(request),
            Ok(Event::Response(response)) => {
                worker.handle_response(response.id, response.result);
            }
            Ok(Event::ProtocolError(error)) => {
                worker.send(WorkerEventKind::Notice {
                    message: format!("Agent protocol error: {}", error.message),
                });
            }
            Ok(Event::Closed(reason)) => {
                worker.dismiss_permissions();
                worker.send(WorkerEventKind::Closed { reason });
                let _ = worker.connection.shutdown();
                return;
            }
            Err(acp::EventRecvError::Timeout) => {}
            Err(acp::EventRecvError::Closed) => {
                worker.dismiss_permissions();
                worker.send(WorkerEventKind::Closed {
                    reason: CloseReason::Eof,
                });
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn setup_connection(
    agent: AgentId,
    workspace: &Path,
    existing: Option<&ExistingSession>,
    launch: &LaunchProvider,
    extra_env: &[(OsString, OsString)],
    mcp_servers: &[crate::acp::wire::McpServer],
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
) -> Result<SetupOutcome, String> {
    if stop.load(Ordering::SeqCst) {
        return Ok(SetupOutcome::Stopped {
            pending: Vec::new(),
        });
    }
    let launch = launch(agent)
        .map_err(|error| error.to_string())?
        .envs(extra_env.iter().cloned());
    let launch_command = launch.command.clone();
    let connection =
        Connection::spawn(launch.current_dir(workspace)).map_err(|error| error.to_string())?;
    let mut pending = Vec::new();
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    let initialized = match connection.initialize(SETUP_TIMEOUT) {
        Ok(response) => response,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(error.to_string());
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    let embedded_context = initialized
        .agent_capabilities
        .prompt_capabilities
        .embedded_context;
    let title_supported = initialized
        .agent_capabilities
        .session_capabilities
        .title
        .is_some();
    if let Some(existing) = existing {
        let session_id = SessionId::new(existing.session_id.as_str());
        let resume = initialized
            .agent_capabilities
            .session_capabilities
            .resume
            .is_some();
        let load = initialized.agent_capabilities.load_session;
        if resume && existing.transcript_known {
            return resume_existing(
                connection,
                agent,
                &session_id,
                workspace,
                &launch_command,
                &initialized.auth_methods,
                embedded_context,
                title_supported,
                mcp_servers,
                stop,
                commands,
                pending,
            );
        }
        if load {
            return load_existing(
                connection,
                agent,
                &session_id,
                workspace,
                embedded_context,
                title_supported,
                mcp_servers,
                stop,
                commands,
                pending,
            );
        }
        if resume {
            return resume_existing(
                connection,
                agent,
                &session_id,
                workspace,
                &launch_command,
                &initialized.auth_methods,
                embedded_context,
                title_supported,
                mcp_servers,
                stop,
                commands,
                pending,
            );
        }
        let _ = connection.shutdown();
        return Err(format!(
            "{} cannot reopen this session: the adapter advertises neither session/load nor \
             session/resume. The cached chat stays available; start a new chat or update the \
             adapter.",
            agent.display_name()
        ));
    }
    let response = match connection.new_session_with(workspace, mcp_servers.to_vec(), SETUP_TIMEOUT)
    {
        Ok(response) => response,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(session_setup_error(
                agent,
                &error,
                &initialized.auth_methods,
                Some(&launch_command),
            ));
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    Ok(SetupOutcome::Ready {
        connection,
        session: response.session_id,
        config_options: response.config_options.unwrap_or_default(),
        modes: response.modes.map(Box::new),
        models: response.models.map(Box::new),
        embedded_context,
        title_supported,
        replay: Vec::new(),
        pending,
    })
}

#[allow(clippy::too_many_arguments)]
fn resume_existing(
    connection: Connection,
    agent: AgentId,
    session_id: &SessionId,
    workspace: &Path,
    command: &Path,
    auth_methods: &[acp::AuthMethod],
    embedded_context: bool,
    title_supported: bool,
    mcp_servers: &[crate::acp::wire::McpServer],
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
    mut pending: Vec<WorkerCommand>,
) -> Result<SetupOutcome, String> {
    let response: ResumeSessionResponse = match connection.resume_session_with(
        session_id,
        workspace,
        mcp_servers.to_vec(),
        SETUP_TIMEOUT,
    ) {
        Ok(response) => response,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(session_setup_error(
                agent,
                &error,
                auth_methods,
                Some(command),
            ));
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    Ok(SetupOutcome::Ready {
        connection,
        session: session_id.clone(),
        config_options: response.config_options.unwrap_or_default(),
        modes: response.modes.map(Box::new),
        models: None,
        embedded_context,
        title_supported,
        replay: Vec::new(),
        pending,
    })
}

#[allow(clippy::too_many_arguments)]
fn load_existing(
    connection: Connection,
    agent: AgentId,
    session_id: &SessionId,
    workspace: &Path,
    embedded_context: bool,
    title_supported: bool,
    mcp_servers: &[crate::acp::wire::McpServer],
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
    mut pending: Vec<WorkerCommand>,
) -> Result<SetupOutcome, String> {
    let request_id =
        match connection.start_load_session_with(session_id, workspace, mcp_servers.to_vec()) {
            Ok(id) => id,
            Err(error) => {
                let _ = connection.shutdown();
                return Err(format!("session/load could not start: {error}"));
            }
        };
    let deadline = Instant::now() + SETUP_TIMEOUT;
    let mut replay = Vec::new();
    loop {
        if !setup_allows_continue(stop, commands, &mut pending) {
            let _ = connection.shutdown();
            return Ok(SetupOutcome::Stopped { pending });
        }
        if Instant::now() >= deadline {
            let _ = connection.shutdown();
            return Err(format!(
                "session/load timed out after {} s",
                SETUP_TIMEOUT.as_secs()
            ));
        }
        match connection.recv_event(EVENT_POLL) {
            Ok(Event::SessionUpdate(notification)) => {
                if notification.session_id == *session_id {
                    replay.push(*notification);
                }
            }
            Ok(Event::ClientRequest(request)) => {
                if request.method() == acp::wire::CLIENT_METHOD_NAMES.session_request_permission {
                    let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
                } else {
                    let _ = request.respond_method_not_found();
                }
            }
            Ok(Event::Response(response)) if response.id == request_id => match response.result {
                Ok(value) => match serde_json::from_value::<LoadSessionResponse>(value) {
                    Ok(response) => {
                        if !setup_allows_continue(stop, commands, &mut pending) {
                            let _ = connection.shutdown();
                            return Ok(SetupOutcome::Stopped { pending });
                        }
                        return Ok(SetupOutcome::Ready {
                            connection,
                            session: session_id.clone(),
                            config_options: response.config_options.unwrap_or_default(),
                            modes: response.modes.map(Box::new),
                            models: None,
                            embedded_context,
                            title_supported,
                            replay,
                            pending,
                        });
                    }
                    Err(error) => {
                        let _ = connection.shutdown();
                        return Err(format!(
                            "invalid session/load response at line {} column {}",
                            error.line(),
                            error.column()
                        ));
                    }
                },
                Err(error) => {
                    let _ = connection.shutdown();
                    let message = if error.code == -32601 {
                        format!(
                            "{} does not support session/load; update the adapter or start a new chat.",
                            agent.display_name()
                        )
                    } else {
                        format!("session/load failed: {error}")
                    };
                    return Err(message);
                }
            },
            Ok(Event::Response(_))
            | Ok(Event::LegacyCurrentModelUpdate(_))
            | Ok(Event::ProtocolError(_)) => {}
            Ok(Event::Closed(reason)) => {
                let _ = connection.shutdown();
                return Err(format!(
                    "session/load disconnected: {}",
                    close_reason(&reason)
                ));
            }
            Err(acp::EventRecvError::Timeout) => {}
            Err(acp::EventRecvError::Closed) => {
                let _ = connection.shutdown();
                return Err("session/load disconnected: the event stream closed".into());
            }
        }
    }
}

/// Drains commands that arrived while the handshake blocked. Returns `false`
/// when the worker must stop before creating or using a session.
fn setup_allows_continue(
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
    pending: &mut Vec<WorkerCommand>,
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match commands.try_recv() {
            Ok(WorkerCommand::Shutdown) => {
                pending.push(WorkerCommand::Shutdown);
                return false;
            }
            Ok(command) => pending.push(command),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_sign_in_errors_use_the_selected_absolute_command() {
        let error = acp::Error::Rpc {
            method: "session/new".into(),
            error: Box::new(RpcError::new(-32000, "authentication required")),
        };
        let managed = session_setup_error(
            AgentId::Codex,
            &error,
            &[],
            Some(Path::new(
                "/profile/managed/agents/codex/2.12.1/runtime/bin/node",
            )),
        );
        assert!(
            managed.contains(
                "/profile/managed/agents/codex/2.12.1/node_modules/@openai/codex/bin/codex.js login"
            ),
            "{managed}"
        );
        let custom =
            session_setup_error(AgentId::OpenCode, &error, &[], Some(Path::new("opencode")));
        assert!(custom.contains("opencode auth login"), "{custom}");
    }

    #[test]
    fn shutdown_joins_managed_workers() {
        let launch: LaunchProvider = Arc::new(|_| Err(LaunchError::MissingCommand));
        let mut controller = Controller::load(None, launch);
        let (release_tx, release_rx) = mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_for_worker = Arc::clone(&finished);
        let join = thread::spawn(move || {
            let _ = release_rx.recv();
            finished_for_worker.store(true, Ordering::SeqCst);
        });
        controller.managed_jobs.insert(
            AgentId::Codex,
            ManagedJob {
                job: 1,
                cancel: Arc::new(AtomicBool::new(false)),
                status: ManagedStatus::idle(AgentId::Codex),
                join: Some(join),
            },
        );
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            let _ = release_tx.send(());
        });
        let started = Instant::now();
        controller.shutdown();
        let elapsed = started.elapsed();
        releaser.join().expect("release thread");
        assert!(
            elapsed >= Duration::from_millis(200),
            "shutdown returned before the managed worker stopped"
        );
        assert!(finished.load(Ordering::SeqCst));
        assert!(controller.managed_jobs.is_empty());
    }
}

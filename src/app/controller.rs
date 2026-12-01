//! Headless composition of chat state, ACP segment workers and local storage.
//!
//! Commands mutate the domain synchronously and turn [`TurnEffect`] values into
//! work on per-segment worker threads. Worker events are applied on the caller's
//! thread by [`Controller::poll`], so a Slint bridge can refresh its models in
//! one place. Stale workers, stale tickets and mismatched sessions are dropped.

use crate::acp::{
    self, ClientRequest, CloseReason, Connection, Event, Launch, PermissionOption, RequestId,
    RpcError, SessionId, SessionUpdate, StopReason,
};
use crate::agents::{AgentId, LaunchError};
use crate::domain::{
    ChatState, FinishOutcome, IdGenerator, MessageKind, QueueEntryId, SegmentId, SendNowOutcome,
    SendOutcome, StopOutcome, Thread, ThreadId, ThreadStatus, ToolStatus, TurnEffect, TurnOutcome,
    TurnTicket,
};
use crate::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PermissionDecision {
    Selected(String),
    Cancelled,
}

enum WorkerCommand {
    Prompt {
        ticket: TurnTicket,
        text: String,
    },
    Cancel,
    Permission {
        local_id: u64,
        decision: PermissionDecision,
    },
    Shutdown,
}

enum WorkerEventKind {
    Ready {
        session: SessionId,
    },
    PromptStarted,
    Update {
        session: SessionId,
        ticket: Option<TurnTicket>,
        update: Box<SessionUpdate>,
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
    Closed {
        reason: CloseReason,
    },
    SetupFailed {
        ticket: TurnTicket,
        message: String,
    },
}

struct WorkerEvent {
    worker: u64,
    segment: SegmentId,
    kind: WorkerEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeState {
    Alive,
    Failed,
    Disconnected,
}

struct WorkerHandle {
    worker: u64,
    tx: Sender<WorkerCommand>,
    stop: Arc<AtomicBool>,
    state: RuntimeState,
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
    workers: HashMap<SegmentId, WorkerHandle>,
    events_tx: Sender<WorkerEvent>,
    events_rx: Receiver<WorkerEvent>,
    permissions: Vec<PendingPermission>,
    next_permission: u64,
    next_worker: u64,
    revision: u64,
    dirty: bool,
    startup_error: Option<String>,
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
        state: PersistedState,
        startup_error: Option<String>,
        launch: LaunchProvider,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        let ui = state.ui.clone();
        let agents = state.agents.clone();
        Self {
            chat: state.into_chat(),
            store,
            ui,
            agents,
            launch,
            launch_settings: None,
            workers: HashMap::new(),
            events_tx,
            events_rx,
            permissions: Vec::new(),
            next_permission: 1,
            next_worker: 1,
            revision: 1,
            dirty: false,
            startup_error,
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
                Some(setting) => {
                    crate::agents::launch_from_fields(&setting.command, &setting.args, &setting.env)
                }
                None => crate::agents::launch_for(agent),
            }
        });
        let mut controller = Self::new(store, state, error, launch);
        controller.launch_settings = Some(settings);
        controller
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
        self.touch();
        id
    }

    pub fn select(&mut self, id: ThreadId) -> bool {
        if self.chat.select(id) {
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
        if thread.title == title {
            return false;
        }
        thread.title = title;
        self.touch();
        true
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
        self.touch();
        true
    }

    pub fn send(&mut self, id: ThreadId, text: impl Into<String>) -> bool {
        let text = text.into();
        if text.trim().is_empty() {
            return false;
        }
        let Some(outcome) = self.chat.send(id, text) else {
            return false;
        };
        if let SendOutcome::Started(effect) = outcome {
            self.dispatch(effect);
        }
        self.touch();
        true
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
        while let Ok(event) = self.events_rx.try_recv() {
            changed |= self.apply(event);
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

    #[must_use]
    pub fn persisted(&self) -> PersistedState {
        PersistedState::from_chat(&self.chat, self.agents.clone(), self.ui.clone())
    }

    /// Stops every worker and drops outstanding permissions.
    pub fn shutdown(&mut self) {
        for (_, mut worker) in self.workers.drain() {
            worker.stop.store(true, Ordering::SeqCst);
            let _ = worker.tx.send(WorkerCommand::Shutdown);
            if let Some(join) = worker.join.take() {
                let _ = join.join();
            }
        }
        self.permissions.clear();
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
        let Some((agent, workspace)) = self.chat.thread(thread_id).and_then(|thread| {
            thread
                .segment(ticket.segment)
                .map(|segment| (segment.agent, thread.workspace.clone()))
        }) else {
            return;
        };

        if let Some(worker) = self.workers.get(&ticket.segment)
            && worker.state == RuntimeState::Alive
            && worker
                .tx
                .send(WorkerCommand::Prompt {
                    ticket,
                    text: text.clone(),
                })
                .is_ok()
        {
            return;
        }

        if let Some(previous) = self.workers.remove(&ticket.segment) {
            previous.stop.store(true, Ordering::SeqCst);
            let _ = previous.tx.send(WorkerCommand::Shutdown);
        }

        let worker_id = self.next_worker;
        self.next_worker = self.next_worker.wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        let events = self.events_tx.clone();
        let launch = self.launch.clone();
        let segment = ticket.segment;
        let worker_ticket = ticket;
        let stop = Arc::new(AtomicBool::new(false));
        let setup = WorkerSetup {
            worker: worker_id,
            segment,
            agent,
            workspace,
            ticket: worker_ticket,
            text,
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
                        join: Some(join),
                    },
                );
            }
            Err(error) => {
                self.workers.insert(
                    segment,
                    WorkerHandle {
                        worker: worker_id,
                        tx,
                        stop,
                        state: RuntimeState::Failed,
                        join: None,
                    },
                );
                self.fail_turn(
                    thread_id,
                    ticket,
                    format!("Could not start a worker: {error}"),
                );
            }
        }
    }

    fn apply(&mut self, event: WorkerEvent) -> bool {
        if self
            .workers
            .get(&event.segment)
            .is_none_or(|worker| worker.worker != event.worker)
        {
            return false;
        }
        match event.kind {
            WorkerEventKind::Ready { session } => {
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
                }
                true
            }
            WorkerEventKind::PromptStarted => false,
            WorkerEventKind::Update {
                session,
                ticket,
                update,
            } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                let Some(thread) = self.chat.thread(thread_id) else {
                    return false;
                };
                if !session_matches(thread, event.segment, &session) {
                    return false;
                }
                let Some(ticket) = ticket else {
                    return false;
                };
                if !thread.is_current(ticket) {
                    return false;
                }
                let ChatState { threads, ids, .. } = &mut self.chat;
                let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) else {
                    return false;
                };
                apply_update(thread, ids, ticket, *update)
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
            WorkerEventKind::Closed { reason } => self.handle_closed(event.segment, reason),
            WorkerEventKind::SetupFailed { ticket, message } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                if let Some(worker) = self.workers.get_mut(&event.segment) {
                    worker.state = RuntimeState::Failed;
                }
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
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    fn fail_turn(&mut self, thread_id: ThreadId, ticket: TurnTicket, message: String) -> bool {
        self.push_notice(thread_id, MessageKind::Error, message);
        match self
            .chat
            .finish_turn(thread_id, ticket, TurnOutcome::Failed)
        {
            Some(FinishOutcome::Applied(finished)) => {
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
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
) -> bool {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            let Some(text) = content_text(&chunk.content) else {
                return false;
            };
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
            let Some(text) = content_text(&chunk.content) else {
                return false;
            };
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
                Some(&tool.title),
                Some(tool_status(tool.status)),
                (!text.is_empty()).then_some(text),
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
                update.fields.title.as_deref(),
                update.fields.status.map(tool_status),
                text,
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
            _ => false,
        },
        SessionUpdate::UserMessageChunk(_) => false,
        _ => false,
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

fn close_reason(reason: &CloseReason) -> String {
    match reason {
        CloseReason::Eof => "the adapter exited".into(),
        CloseReason::ReadError(message) => format!("read error: {message}"),
        CloseReason::WriteError(message) => format!("write error: {message}"),
        CloseReason::Shutdown => "the connection was closed".into(),
    }
}

struct Worker {
    worker: u64,
    segment: SegmentId,
    session: SessionId,
    connection: Connection,
    current: Option<(TurnTicket, RequestId)>,
    permissions: HashMap<u64, ClientRequest>,
    next_permission: u64,
    events: Sender<WorkerEvent>,
}

impl Worker {
    fn send(&self, kind: WorkerEventKind) -> bool {
        self.events
            .send(WorkerEvent {
                worker: self.worker,
                segment: self.segment,
                kind,
            })
            .is_ok()
    }

    fn prompt(&mut self, ticket: TurnTicket, text: String) {
        if self.current.is_some() {
            self.send(WorkerEventKind::PromptFinished {
                ticket,
                result: Err("the agent is still processing the previous prompt".into()),
            });
            return;
        }
        match self.connection.start_prompt_text(&self.session, text) {
            Ok(id) => {
                self.current = Some((ticket, id));
                self.send(WorkerEventKind::PromptStarted);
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

struct WorkerSetup {
    worker: u64,
    segment: SegmentId,
    agent: AgentId,
    workspace: PathBuf,
    ticket: TurnTicket,
    text: String,
    stop: Arc<AtomicBool>,
}

enum SetupOutcome {
    Ready {
        connection: Connection,
        session: SessionId,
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
        ticket,
        text,
        stop,
    } = setup;
    let outcome = match setup_connection(agent, &workspace, &launch, &stop, &commands) {
        Ok(outcome) => outcome,
        Err(message) => {
            let _ = events.send(WorkerEvent {
                worker,
                segment,
                kind: WorkerEventKind::SetupFailed { ticket, message },
            });
            return;
        }
    };
    let (connection, session, mut pending) = match outcome {
        SetupOutcome::Ready {
            connection,
            session,
            pending,
        } => (connection, session, pending),
        SetupOutcome::Stopped { pending } => {
            if pending
                .iter()
                .any(|command| matches!(command, WorkerCommand::Cancel))
            {
                let _ = events.send(WorkerEvent {
                    worker,
                    segment,
                    kind: WorkerEventKind::PromptFinished {
                        ticket,
                        result: Ok(StopReason::Cancelled),
                    },
                });
            }
            return;
        }
    };
    let mut worker = Worker {
        worker,
        segment,
        session: session.clone(),
        connection,
        current: None,
        permissions: HashMap::new(),
        next_permission: 1,
        events,
    };
    let mut initial = Some((ticket, text));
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
                worker.cancel();
                if let Some((ticket, _)) = initial.take() {
                    let _ = worker.send(WorkerEventKind::PromptFinished {
                        ticket,
                        result: Ok(StopReason::Cancelled),
                    });
                }
            }
            WorkerCommand::Prompt { ticket, text } => deferred.push((ticket, text)),
            WorkerCommand::Permission { local_id, decision } => {
                worker.handle_permission_decision(local_id, decision);
            }
        }
    }
    if stopped || stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    if !worker.send(WorkerEventKind::Ready { session }) {
        return;
    }
    if stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    for (ticket, text) in deferred {
        worker.prompt(ticket, text);
    }
    if let Some((ticket, text)) = initial {
        worker.prompt(ticket, text);
    }

    loop {
        loop {
            match commands.try_recv() {
                Ok(WorkerCommand::Prompt { ticket, text }) => worker.prompt(ticket, text),
                Ok(WorkerCommand::Cancel) => worker.cancel(),
                Ok(WorkerCommand::Permission { local_id, decision }) => {
                    worker.handle_permission_decision(local_id, decision);
                }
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

fn setup_connection(
    agent: AgentId,
    workspace: &Path,
    launch: &LaunchProvider,
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
) -> Result<SetupOutcome, String> {
    if stop.load(Ordering::SeqCst) {
        return Ok(SetupOutcome::Stopped {
            pending: Vec::new(),
        });
    }
    let launch = launch(agent).map_err(|error| error.to_string())?;
    let connection =
        Connection::spawn(launch.current_dir(workspace)).map_err(|error| error.to_string())?;
    if let Err(error) = connection.initialize(SETUP_TIMEOUT) {
        let _ = connection.shutdown();
        return Err(error.to_string());
    }
    let mut pending = Vec::new();
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    let session = match connection.new_session(workspace, SETUP_TIMEOUT) {
        Ok(response) => response.session_id,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(error.to_string());
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    Ok(SetupOutcome::Ready {
        connection,
        session,
        pending,
    })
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

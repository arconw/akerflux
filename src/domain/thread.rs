//! A thread, its session segments, transcript, queue and turn transitions.
//!
//! The domain only returns [`TurnEffect`] values. The controller performs them
//! off the UI thread and must reject results whose [`TurnTicket`] no longer
//! matches [`Thread::active_ticket`], which fences stale ACP events and
//! cancelled prompts.

use super::ids::{IdGenerator, MessageId, QueueEntryId, SegmentId, ThreadId, TurnId};
use super::message::{
    HistoryEntry, Message, MessageKind, Screenshot, ToolState, ToolStatus, ToolUpdate,
};
use super::{Attachment, attachment::expanded_text};
use crate::agents::AgentId;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// The chat state machine from the architecture document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Running,
    Cancelling,
}

/// How a prompt ended. Restored in-flight work becomes [`TurnOutcome::Interrupted`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Cancelled,
    Failed,
    Interrupted,
}

/// One adapter binding. The opaque ACP session ID stays scoped to this segment;
/// `generation` fences events from an earlier binding or reconnection.
/// `history_known` records whether the local transcript reflects the adapter's
/// session history, so a fresh import is loaded instead of resumed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub id: SegmentId,
    pub agent: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub history_known: bool,
    #[serde(default)]
    pub imported: bool,
    pub generation: u64,
}

impl Segment {
    #[must_use]
    pub fn new(id: SegmentId, agent: AgentId) -> Self {
        Self {
            id,
            agent,
            session_id: None,
            history_known: false,
            imported: false,
            generation: 1,
        }
    }

    /// Binds a session whose transcript has been created or reconciled locally.
    pub fn bind_session(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
        self.history_known = true;
    }

    /// Binds a session listed by an adapter whose history is still only remote.
    pub fn bind_imported_session(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
        self.history_known = false;
        self.imported = true;
    }

    /// Invalidates work started against the previous session binding. Callers
    /// use [`Thread::advance_segment_generation`] so the active turn is fenced.
    fn advance_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.generation
    }
}

/// Fork ancestry. `anchor` is the completed turn the new thread branched from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<TurnId>,
}

/// Transcript context carried into another thread or CLI. The first target
/// prompt consumes it. `file` records the materialized private file while a
/// delivery attempt is outstanding; `attempted` and `error` keep an explicit
/// retry path after a failed or ambiguous delivery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextHandoff {
    pub source: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<TurnId>,
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(default)]
    pub attempted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ContextHandoff {
    #[must_use]
    pub fn pending(source: ThreadId, anchor: Option<TurnId>) -> Self {
        Self {
            source,
            anchor,
            pending: true,
            file: None,
            attempted: false,
            error: None,
        }
    }
}

/// A queued prompt. Queue order is dispatch order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: QueueEntryId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<Screenshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTurn {
    pub id: TurnId,
    pub segment: SegmentId,
    pub generation: u64,
    pub prompt: MessageId,
    pub cancel_requested: bool,
    /// True for work the adapter started between prompts. No user prompt was
    /// sent, so the turn is closed by inactivity instead of a prompt response.
    #[serde(default)]
    pub agent_initiated: bool,
}

impl ActiveTurn {
    #[must_use]
    pub fn ticket(&self, thread: ThreadId) -> TurnTicket {
        TurnTicket {
            thread,
            turn: self.id,
            segment: self.segment,
            generation: self.generation,
        }
    }
}

/// A finished turn retained as a branch anchor even after its segment changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedTurn {
    pub id: TurnId,
    pub segment: SegmentId,
    pub generation: u64,
    pub prompt: MessageId,
    pub outcome: TurnOutcome,
}

/// The identity a controller attaches to every asynchronous effect and ACP
/// event. A mismatch means the effect is stale and must be dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnTicket {
    pub thread: ThreadId,
    pub turn: TurnId,
    pub segment: SegmentId,
    pub generation: u64,
}

/// Work the controller has to perform outside the domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnEffect {
    Start { ticket: TurnTicket, text: String },
    Cancel { ticket: TurnTicket },
}

impl TurnEffect {
    #[must_use]
    pub fn ticket(&self) -> TurnTicket {
        match self {
            Self::Start { ticket, .. } | Self::Cancel { ticket } => *ticket,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Started(TurnEffect),
    Queued(QueueEntryId),
}

/// Result of queueing a host-originated notification prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostPromptOutcome {
    Started(TurnEffect),
    Queued(QueueEntryId),
    Appended(QueueEntryId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopOutcome {
    Cancel(TurnEffect),
    AlreadyCancelling,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendNowOutcome {
    Started(TurnEffect),
    Cancelling(TurnEffect),
    Deferred,
    NotFound,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishedTurn {
    pub turn: CompletedTurn,
    pub next: Option<TurnEffect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinishOutcome {
    Applied(FinishedTurn),
    Stale,
}

/// A chat thread with its own local title, workspace, agent binding, transcript,
/// queue and ancestry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub title: String,
    /// A title the user chose locally. Adapter-generated titles do not replace it.
    #[serde(default)]
    pub title_edited: bool,
    pub workspace: PathBuf,
    /// The previous workspace when the user moved a bound session to a new
    /// folder. Cleared after the adapter reopens the session successfully.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relocated_from: Option<PathBuf>,
    pub agent: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_segment: Option<SegmentId>,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub completed_turns: Vec<CompletedTurn>,
    #[serde(default)]
    pub branch: Branch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<Subagent>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<ContextHandoff>,
    #[serde(default)]
    pub queue: Vec<QueueEntry>,
    pub status: ThreadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_turn: Option<ActiveTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_send_now: Option<QueueEntryId>,
    #[serde(default)]
    pub dispatch_paused: bool,
}

impl Thread {
    pub const DEFAULT_TITLE: &str = "New thread";

    #[must_use]
    pub fn new(
        id: ThreadId,
        title: impl Into<String>,
        workspace: impl Into<PathBuf>,
        agent: AgentId,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            title_edited: false,
            workspace: workspace.into(),
            relocated_from: None,
            agent,
            updated_at: Some(chrono::Utc::now()),
            segments: Vec::new(),
            active_segment: None,
            messages: Vec::new(),
            completed_turns: Vec::new(),
            branch: Branch::default(),
            subagent: None,
            agent_created: false,
            handoff: None,
            queue: Vec::new(),
            status: ThreadStatus::Idle,
            active_turn: None,
            pending_send_now: None,
            dispatch_paused: false,
        }
    }

    /// Applies a title reported by the adapter unless the user renamed the
    /// chat locally. Returns whether the visible title changed.
    pub fn apply_adapter_title(&mut self, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() || self.title_edited || self.title == title {
            return false;
        }
        self.title = title.to_owned();
        true
    }

    pub(crate) fn needs_adapter_title(&self) -> bool {
        !self.title_edited && self.title == Self::DEFAULT_TITLE
    }

    /// Updates the workspace a new session will use. The path is explicit and
    /// absolute because ACP resolves session files against it.
    pub fn set_workspace(&mut self, workspace: impl Into<PathBuf>) -> Result<(), String> {
        let workspace = workspace.into();
        if !workspace.is_absolute() {
            return Err("workspace must be an absolute path".into());
        }
        self.workspace = workspace;
        Ok(())
    }

    #[must_use]
    pub fn active_turn(&self) -> Option<&ActiveTurn> {
        self.active_turn.as_ref()
    }

    #[must_use]
    pub fn active_ticket(&self) -> Option<TurnTicket> {
        self.active_turn.as_ref().map(|turn| turn.ticket(self.id))
    }

    #[must_use]
    pub fn is_current(&self, ticket: TurnTicket) -> bool {
        self.active_ticket() == Some(ticket)
    }

    #[must_use]
    pub fn segment(&self, id: SegmentId) -> Option<&Segment> {
        self.segments.iter().find(|segment| segment.id == id)
    }

    pub fn segment_mut(&mut self, id: SegmentId) -> Option<&mut Segment> {
        self.segments.iter_mut().find(|segment| segment.id == id)
    }

    #[must_use]
    pub fn current_segment(&self) -> Option<&Segment> {
        self.active_segment.and_then(|id| self.segment(id))
    }

    /// Adds a segment and makes it active. A CLI switch keeps earlier segments
    /// and their transcript bindings.
    pub fn add_segment(&mut self, ids: &mut IdGenerator, agent: AgentId) -> SegmentId {
        let segment = Segment::new(ids.segment(), agent);
        let id = segment.id;
        self.segments.push(segment);
        self.active_segment = Some(id);
        id
    }

    /// Adds a segment that stays inactive until its target session is ready.
    /// The previous segment remains the routing target while setup is pending.
    pub fn prepare_segment(&mut self, ids: &mut IdGenerator, agent: AgentId) -> SegmentId {
        let segment = Segment::new(ids.segment(), agent);
        let id = segment.id;
        self.segments.push(segment);
        id
    }

    /// Makes an existing segment the active routing target.
    pub fn activate_segment(&mut self, segment: SegmentId) -> bool {
        if self.segment(segment).is_none() {
            return false;
        }
        self.active_segment = Some(segment);
        true
    }

    /// Removes an inactive segment that never became a turn anchor. Used when a
    /// prepared CLI binding fails before it is committed.
    pub fn discard_segment(&mut self, segment: SegmentId) -> bool {
        if self.active_segment == Some(segment)
            || self
                .active_turn
                .as_ref()
                .is_some_and(|active| active.segment == segment)
            || self
                .completed_turns
                .iter()
                .any(|turn| turn.segment == segment)
        {
            return false;
        }
        let before = self.segments.len();
        self.segments.retain(|candidate| candidate.id != segment);
        self.segments.len() != before
    }

    /// The most recent completed turn, used as the default CLI-switch anchor.
    #[must_use]
    pub fn latest_anchor(&self) -> Option<TurnId> {
        self.completed_turns
            .iter()
            .rev()
            .find(|turn| turn.outcome == TurnOutcome::Completed)
            .map(|turn| turn.id)
    }

    /// The local transcript through a finished turn, inclusive. A missing
    /// anchor yields an empty slice instead of silently copying later turns.
    #[must_use]
    pub fn transcript_through(&self, anchor: Option<TurnId>) -> &[Message] {
        let Some(anchor) = anchor else {
            return &self.messages;
        };
        let end = self
            .messages
            .iter()
            .rposition(|message| message.turn == Some(anchor))
            .map(|index| index + 1)
            .or_else(|| {
                self.history_fork_points()
                    .find(|(id, _, _)| *id == anchor)
                    .map(|(_, _, end)| end)
            });
        end.map_or(&[], |end| &self.messages[..end])
    }

    /// ACP history carries messages without local turn IDs. A replayed prompt
    /// followed by an answer can use its message ID as a stable fork anchor;
    /// message and turn IDs come from the same allocator.
    pub(crate) fn history_fork_points(&self) -> impl Iterator<Item = (TurnId, usize, usize)> + '_ {
        self.messages
            .iter()
            .enumerate()
            .filter_map(|(index, prompt)| {
                if prompt.turn.is_some() || prompt.kind != MessageKind::User {
                    return None;
                }
                let start = index + 1;
                let end = start
                    + self.messages[start..]
                        .iter()
                        .take_while(|message| {
                            message.turn.is_none() && message.kind != MessageKind::User
                        })
                        .count();
                self.messages[start..end]
                    .iter()
                    .any(|message| {
                        message.kind == MessageKind::Agent && !message.text.trim().is_empty()
                    })
                    .then_some((TurnId::new(prompt.id.get()), index, end))
            })
    }

    /// Creates an independent thread whose transcript and anchors end at the
    /// selected finished turn. Message identities are freshly allocated while
    /// turn identities stay aligned with the parent's anchors.
    #[must_use]
    pub fn fork_from(
        ids: &mut IdGenerator,
        id: ThreadId,
        title: impl Into<String>,
        source: &Thread,
        anchor: TurnId,
        agent: AgentId,
    ) -> Option<Self> {
        let anchor_turn = source.completed_turns.iter().find(|turn| turn.id == anchor);
        let end = match anchor_turn {
            Some(turn) if turn.outcome == TurnOutcome::Completed => source
                .messages
                .iter()
                .rposition(|message| message.turn == Some(anchor))
                .map(|index| index + 1),
            Some(_) => None,
            None => source
                .history_fork_points()
                .find(|(id, _, _)| *id == anchor)
                .map(|(_, _, end)| end),
        }?;
        let transcript = &source.messages[..end];
        let mut thread = Self::new(id, title, source.workspace.clone(), agent);
        thread.branch = Branch {
            parent: Some(source.id),
            anchor: Some(anchor),
        };
        let mut ids_by_message = HashMap::new();
        for message in transcript {
            let mut copy = message.clone();
            copy.id = ids.message();
            ids_by_message.insert(message.id, copy.id);
            thread.messages.push(copy);
        }
        for turn in &source.completed_turns {
            if turn.outcome != TurnOutcome::Completed {
                continue;
            }
            let Some(prompt) = ids_by_message.get(&turn.prompt).copied() else {
                continue;
            };
            let mut copy = turn.clone();
            copy.prompt = prompt;
            thread.completed_turns.push(copy);
            if turn.id == anchor {
                break;
            }
        }
        if anchor_turn.is_some() && !thread.completed_turns.iter().any(|turn| turn.id == anchor) {
            return None;
        }
        if !transcript.iter().any(|message| {
            matches!(message.kind, MessageKind::User | MessageKind::Agent) && message.has_content()
        }) {
            return Some(thread);
        }
        let (handoff_source, handoff_anchor) = if anchor_turn.is_some() {
            (source.id, anchor)
        } else {
            // Replayed prompts get new message IDs in the child. Keep the
            // handoff tied to its copied prefix even if the parent is deleted.
            let prompt = ids_by_message.get(&MessageId::new(anchor.get()))?;
            (id, TurnId::new(prompt.get()))
        };
        thread.handoff = Some(ContextHandoff::pending(
            handoff_source,
            Some(handoff_anchor),
        ));
        Some(thread)
    }

    /// Records a handoff file for an outstanding delivery attempt.
    pub fn materialize_handoff(&mut self, file: PathBuf) -> Option<PathBuf> {
        let handoff = self.handoff.as_mut()?;
        let previous = handoff.file.replace(file);
        handoff.attempted = true;
        handoff.error = None;
        previous
    }

    /// Marks the bootstrap prompt as delivered to the adapter at the transport
    /// write boundary. The private file stays until the prompt settles.
    pub fn mark_handoff_delivered(&mut self, ticket: TurnTicket) -> bool {
        if !self.is_current(ticket) {
            return false;
        }
        let Some(handoff) = self.handoff.as_mut() else {
            return false;
        };
        if !handoff.pending {
            return false;
        }
        handoff.pending = false;
        handoff.attempted = true;
        handoff.error = None;
        true
    }

    /// Settles an unsuccessful or ambiguous bootstrap attempt. The handoff
    /// stays pending so the next prompt retries it; the private file is
    /// returned for removal because it must not outlive the attempt.
    pub fn settle_handoff(
        &mut self,
        ticket: TurnTicket,
        error: impl Into<String>,
    ) -> Option<PathBuf> {
        if !self.is_current(ticket) {
            return None;
        }
        let handoff = self.handoff.as_mut()?;
        handoff.pending = true;
        handoff.attempted = true;
        handoff.error = Some(error.into());
        handoff.file.take()
    }

    /// Settles a bootstrap attempt whose turn completed. The history was
    /// delivered to the adapter and is no longer retried.
    pub fn complete_handoff(&mut self, ticket: TurnTicket) -> Option<PathBuf> {
        if !self.is_current(ticket) {
            return None;
        }
        self.handoff.take().and_then(|handoff| handoff.file)
    }

    /// Drops pending handoff metadata without delivering it.
    pub fn clear_handoff(&mut self) -> Option<PathBuf> {
        self.handoff.take().and_then(|handoff| handoff.file)
    }

    pub fn bind_session(&mut self, segment: SegmentId, session_id: impl Into<String>) -> bool {
        self.segment_mut(segment).is_some_and(|segment| {
            segment.bind_session(session_id);
            true
        })
    }

    /// Binds a listed session while its transcript is still unknown locally.
    pub fn bind_imported_session(
        &mut self,
        segment: SegmentId,
        session_id: impl Into<String>,
    ) -> bool {
        self.segment_mut(segment).is_some_and(|segment| {
            segment.bind_imported_session(session_id);
            true
        })
    }

    /// Forgets a session binding that the adapter can no longer reopen. The
    /// local transcript stays available; the next setup creates a new session.
    pub fn unbind_session(&mut self, segment: SegmentId) -> bool {
        self.segment_mut(segment).is_some_and(|segment| {
            segment.session_id = None;
            segment.history_known = false;
            segment.imported = false;
            true
        })
    }

    pub(crate) fn should_reopen_session(&self, id: SegmentId) -> bool {
        self.segment(id).is_some_and(|segment| {
            segment.session_id.is_some()
                && (segment.imported
                    || !segment.history_known
                    || self.completed_turns.iter().any(|turn| turn.segment == id))
        })
    }

    /// Advances a segment's lifecycle generation. When that segment owns the
    /// active turn, the turn is settled as an interrupted anchor and its ticket
    /// stops matching, so late events and effects from the previous binding are
    /// dropped. Pending queue work stays available for explicit recovery.
    pub fn advance_segment_generation(&mut self, segment: SegmentId) -> Option<CompletedTurn> {
        let is_active = self
            .active_turn
            .as_ref()
            .is_some_and(|active| active.segment == segment);
        self.segment_mut(segment)?.advance_generation();
        if !is_active {
            return None;
        }
        let active = self
            .active_turn
            .take()
            .expect("the active turn was checked above");
        let active = self.adopt_agent_prompt_from_content(active);
        let completed = CompletedTurn {
            id: active.id,
            segment: active.segment,
            generation: active.generation,
            prompt: active.prompt,
            outcome: TurnOutcome::Interrupted,
        };
        self.completed_turns.push(completed.clone());
        self.status = ThreadStatus::Idle;
        self.dispatch_paused = true;
        self.pending_send_now = None;
        Some(completed)
    }

    /// Advances a segment generation before reconnecting an existing ACP
    /// session and returns the active turn's updated ticket. Late events from
    /// an earlier connection or retry no longer match the generation.
    pub fn reconnect_active_turn(&mut self, segment: SegmentId) -> Option<TurnTicket> {
        let generation = self.segment_mut(segment)?.advance_generation();
        let active = self
            .active_turn
            .as_mut()
            .filter(|active| active.segment == segment)?;
        active.generation = generation;
        Some(active.ticket(self.id))
    }

    /// Inserts replayed adapter history before the active turn's prompt while
    /// preserving local metadata, turn anchors and queued work. Entries that
    /// already exist in the local transcript are skipped, missing entries are
    /// anchored before the next matched local entry, and streamed chunks and
    /// tool updates are merged by their adapter identity.
    pub fn insert_history(&mut self, ids: &mut IdGenerator, entries: Vec<HistoryEntry>) -> bool {
        let merged = merge_history(entries);
        if merged.is_empty() {
            return false;
        }
        let insert_at = self
            .active_turn
            .as_ref()
            .and_then(|active| {
                self.messages
                    .iter()
                    .position(|message| message.turn == Some(active.id))
            })
            .unwrap_or(self.messages.len());
        let reconstructed = {
            let existing = &self.messages[..insert_at];
            let mut cursor = 0;
            let mut rebuilt = Vec::with_capacity(existing.len() + merged.len());
            let mut pending = Vec::new();
            for entry in merged {
                let matched = existing[cursor..]
                    .iter()
                    .enumerate()
                    .find(|(_, message)| history_matches(message, &entry))
                    .map(|(offset, _)| cursor + offset);
                match matched {
                    Some(index) => {
                        rebuilt.extend_from_slice(&existing[cursor..index]);
                        rebuilt.extend(pending.drain(..).map(|entry| history_message(ids, entry)));
                        rebuilt.push(existing[index].clone());
                        cursor = index + 1;
                    }
                    None => pending.push(entry),
                }
            }
            rebuilt.extend_from_slice(&existing[cursor..]);
            rebuilt.extend(pending.drain(..).map(|entry| history_message(ids, entry)));
            rebuilt
        };
        if reconstructed.len() == insert_at {
            return false;
        }
        self.messages.splice(..insert_at, reconstructed);
        true
    }

    /// Starts a prompt or queues it when the thread is busy. The queue accepts
    /// work while cancelling as well, so nothing is lost during send-now.
    pub fn send(&mut self, ids: &mut IdGenerator, text: impl Into<String>) -> SendOutcome {
        self.send_prompt(ids, text.into(), Vec::new(), Vec::new(), true)
    }

    pub(crate) fn send_prompt(
        &mut self,
        ids: &mut IdGenerator,
        text: String,
        screenshots: Vec<Screenshot>,
        attachments: Vec<Attachment>,
        resume_paused_idle_queue: bool,
    ) -> SendOutcome {
        self.updated_at = Some(chrono::Utc::now());
        if self.status == ThreadStatus::Idle && self.queue.is_empty() {
            self.dispatch_paused = false;
            return SendOutcome::Started(self.begin_turn(
                ids,
                text,
                screenshots,
                attachments,
                false,
            ));
        }
        let id = ids.queue_entry();
        self.queue.push(QueueEntry {
            id,
            text,
            screenshots,
            attachments,
            host: false,
        });
        // Only a send to an idle paused thread resumes dispatch. A send while
        // running remains queued and cannot wake work that Stop paused.
        if self.status == ThreadStatus::Idle && (!self.dispatch_paused || resume_paused_idle_queue)
        {
            self.dispatch_paused = false;
            if let Some(effect) = self.take_next_entry(ids) {
                return SendOutcome::Started(effect);
            }
        }
        SendOutcome::Queued(id)
    }

    /// Delivers a host-originated prompt without going through user send
    /// restrictions. A notification that is still queued is extended in place
    /// so several child results share one wake-up; otherwise the prompt starts
    /// immediately when allowed or waits in the normal queue.
    pub(crate) fn deliver_host_prompt(
        &mut self,
        ids: &mut IdGenerator,
        text: String,
        line: &str,
        start_now: bool,
    ) -> HostPromptOutcome {
        self.updated_at = Some(chrono::Utc::now());
        if let Some(queued) = self.queue.iter_mut().find(|queued| queued.host) {
            const FOOTER: &str =
                "\nRead results with `\"$AKERFLUX_CLI\" --json subagents read THREAD_ID`";
            if let Some(index) = queued.text.find(FOOTER) {
                queued.text.insert_str(index, &format!("\n{line}"));
            } else {
                queued.text.push('\n');
                queued.text.push_str(line);
            }
            return HostPromptOutcome::Appended(queued.id);
        }
        if start_now && self.status == ThreadStatus::Idle {
            return HostPromptOutcome::Started(self.begin_turn(
                ids,
                text,
                Vec::new(),
                Vec::new(),
                true,
            ));
        }
        let id = ids.queue_entry();
        self.queue.push(QueueEntry {
            id,
            text,
            screenshots: Vec::new(),
            attachments: Vec::new(),
            host: true,
        });
        HostPromptOutcome::Queued(id)
    }

    /// Starts a queued host notification once its thread is idle and unpaused.
    /// The normal queue is drained by turn completion; this only covers a
    /// notification held while a CLI change was prepared.
    pub(crate) fn take_host_notification(&mut self, ids: &mut IdGenerator) -> Option<TurnEffect> {
        if self.status != ThreadStatus::Idle || self.dispatch_paused {
            return None;
        }
        let index = self.queue.iter().position(|queued| queued.host)?;
        let queued = self.queue.remove(index);
        Some(self.begin_turn(
            ids,
            queued.text,
            queued.screenshots,
            queued.attachments,
            true,
        ))
    }

    /// Starts an adapter command as a turn without adding a user message. The
    /// controller only calls this for an explicitly advertised command, so the
    /// transcript and every existing branch anchor stay unchanged. A reserved
    /// notice keeps the active turn saveable until its outcome is known.
    pub fn start_compaction(
        &mut self,
        ids: &mut IdGenerator,
        text: impl Into<String>,
    ) -> Option<TurnEffect> {
        if self.status != ThreadStatus::Idle || self.active_turn.is_some() {
            return None;
        }
        let segment = self.active_segment?;
        self.segment(segment)?.session_id.as_ref()?;
        let generation = self.segment(segment)?.generation;
        let id = ids.turn();
        let prompt = ids.message();
        self.messages.push(Message::new(
            prompt,
            Some(id),
            MessageKind::Notice,
            "Compacting context…".to_owned(),
        ));
        let active = ActiveTurn {
            id,
            segment,
            generation,
            prompt,
            cancel_requested: false,
            agent_initiated: false,
        };
        let ticket = active.ticket(self.id);
        self.active_turn = Some(active);
        self.status = ThreadStatus::Running;
        Some(TurnEffect::Start {
            ticket,
            text: text.into(),
        })
    }

    /// Opens a turn for adapter-initiated work on an idle, bound session. No
    /// prompt is sent to the adapter and no user message is added; a reserved
    /// empty notice keeps the active turn saveable until its first streamed
    /// entry arrives or the controller closes it by silence.
    pub fn start_agent_turn(
        &mut self,
        ids: &mut IdGenerator,
        segment: SegmentId,
    ) -> Option<TurnTicket> {
        if self.status != ThreadStatus::Idle
            || self.active_turn.is_some()
            || self.active_segment != Some(segment)
        {
            return None;
        }
        self.segment(segment)?.session_id.as_ref()?;
        let generation = self.segment(segment)?.generation;
        let id = ids.turn();
        let prompt = ids.message();
        self.messages.push(Message::new(
            prompt,
            Some(id),
            MessageKind::Notice,
            String::new(),
        ));
        let active = ActiveTurn {
            id,
            segment,
            generation,
            prompt,
            cancel_requested: false,
            agent_initiated: true,
        };
        let ticket = active.ticket(self.id);
        self.active_turn = Some(active);
        self.status = ThreadStatus::Running;
        Some(ticket)
    }

    /// Replaces the reserved notice of a fresh agent-initiated turn with the
    /// first transcript entry produced by the adapter.
    pub fn adopt_agent_turn_prompt(&mut self, ticket: TurnTicket, message: MessageId) -> bool {
        if !self.is_current(ticket) {
            return false;
        }
        let Some(prompt) = self
            .active_turn
            .as_ref()
            .filter(|active| active.agent_initiated)
            .map(|active| active.prompt)
        else {
            return false;
        };
        if prompt == message {
            return true;
        }
        if !self
            .messages
            .iter()
            .any(|entry| entry.id == message && entry.turn == Some(ticket.turn))
        {
            return false;
        }
        let Some(index) = self.messages.iter().position(|entry| {
            entry.id == prompt
                && entry.turn == Some(ticket.turn)
                && entry.kind == MessageKind::Notice
                && entry.text.is_empty()
        }) else {
            return false;
        };
        self.messages.remove(index);
        if let Some(active) = self.active_turn.as_mut() {
            active.prompt = message;
        }
        true
    }

    /// Stops the active prompt. With queued user messages the first one is sent as
    /// soon as the cancel resolves, like interrupting a CLI agent to deliver
    /// typed input; otherwise automatic dispatch pauses. A repeated stop while
    /// cancelling preserves queue steering and never sends another cancel.
    pub fn stop(&mut self) -> StopOutcome {
        // A repeated stop must not overwrite the first stop's queue steering.
        // In particular, a parent can pause dispatch after selecting a queued
        // user prompt to hand off when cancellation settles.
        if self.status == ThreadStatus::Cancelling {
            return StopOutcome::AlreadyCancelling;
        }
        // Only the user's own typed messages are delivered. Host notifications
        // would restart a turn the user just stopped, and a child's queue holds
        // parent prompts that must wait for the user's decision.
        let deliver = (self.status == ThreadStatus::Running && self.subagent.is_none())
            .then(|| {
                self.queue
                    .iter()
                    .find(|queued| !queued.host)
                    .map(|queued| queued.id)
            })
            .flatten();
        self.dispatch_paused = deliver.is_none();
        self.pending_send_now = deliver;
        let Some(active) = self.active_turn.as_mut() else {
            return StopOutcome::Idle;
        };
        self.status = ThreadStatus::Cancelling;
        active.cancel_requested = true;
        StopOutcome::Cancel(TurnEffect::Cancel {
            ticket: active.ticket(self.id),
        })
    }

    /// Moves the selected entry to the front and starts it as soon as the
    /// current prompt resolves or its connection is torn down. Idle threads
    /// start it immediately. Sending now also resumes automatic dispatch.
    pub fn send_now(&mut self, ids: &mut IdGenerator, entry: QueueEntryId) -> SendNowOutcome {
        let Some(index) = self.queue.iter().position(|queued| queued.id == entry) else {
            return SendNowOutcome::NotFound;
        };
        if index > 0 {
            let queued = self.queue.remove(index);
            self.queue.insert(0, queued);
        }
        self.dispatch_paused = false;
        match self.status {
            ThreadStatus::Idle => {
                let queued = self.queue.remove(0);
                SendNowOutcome::Started(self.begin_turn(
                    ids,
                    queued.text,
                    queued.screenshots,
                    queued.attachments,
                    queued.host,
                ))
            }
            ThreadStatus::Running => {
                self.status = ThreadStatus::Cancelling;
                self.pending_send_now = Some(entry);
                let active = self
                    .active_turn
                    .as_mut()
                    .expect("a running thread has an active turn");
                active.cancel_requested = true;
                SendNowOutcome::Cancelling(TurnEffect::Cancel {
                    ticket: active.ticket(self.id),
                })
            }
            ThreadStatus::Cancelling => {
                self.pending_send_now = Some(entry);
                SendNowOutcome::Deferred
            }
        }
    }

    /// Replaces queued text in place. Returns `false` for an unknown entry.
    pub fn edit_queue(&mut self, entry: QueueEntryId, text: impl Into<String>) -> bool {
        let Some(queued) = self.queue.iter_mut().find(|queued| queued.id == entry) else {
            return false;
        };
        queued.text = text.into();
        queued.attachments.retain(|item| item.is_in(&queued.text));
        queued
            .attachments
            .sort_by_key(|item| queued.text.find(&item.marker));
        true
    }

    pub fn remove_queue(&mut self, entry: QueueEntryId) -> Option<QueueEntry> {
        let index = self.queue.iter().position(|queued| queued.id == entry)?;
        let queued = self.queue.remove(index);
        if self.pending_send_now == Some(entry) {
            self.pending_send_now = None;
        }
        Some(queued)
    }

    /// Drops the reserved empty notice when adapter content exists, so a
    /// finished agent-initiated turn anchors on real transcript output.
    fn adopt_agent_prompt_from_content(&mut self, mut active: ActiveTurn) -> ActiveTurn {
        if !active.agent_initiated {
            return active;
        }
        let reserved = self.messages.iter().any(|entry| {
            entry.id == active.prompt
                && entry.turn == Some(active.id)
                && entry.kind == MessageKind::Notice
                && entry.text.is_empty()
        });
        if !reserved {
            return active;
        }
        let replacement = self
            .messages
            .iter()
            .find(|entry| entry.turn == Some(active.id) && entry.id != active.prompt)
            .map(|entry| entry.id);
        let Some(replacement) = replacement else {
            return active;
        };
        self.messages.retain(|entry| entry.id != active.prompt);
        active.prompt = replacement;
        active
    }

    /// Applies a terminal prompt result. Stale tickets are ignored. A pending
    /// send-now wins over the pause; otherwise only an unpaused queue dispatches.
    /// Failed or interrupted turns pause automatic dispatch and keep the queue.
    pub fn finish_turn(
        &mut self,
        ids: &mut IdGenerator,
        ticket: TurnTicket,
        outcome: TurnOutcome,
    ) -> FinishOutcome {
        if !self.is_current(ticket) {
            return FinishOutcome::Stale;
        }
        let active = self
            .active_turn
            .take()
            .expect("a matching ticket has an active turn");
        let active = self.adopt_agent_prompt_from_content(active);
        let completed = CompletedTurn {
            id: active.id,
            segment: active.segment,
            generation: active.generation,
            prompt: active.prompt,
            outcome,
        };
        self.completed_turns.push(completed.clone());
        self.status = ThreadStatus::Idle;
        if matches!(outcome, TurnOutcome::Failed | TurnOutcome::Interrupted) {
            self.dispatch_paused = true;
        }
        let next = self.take_next_entry(ids);
        FinishOutcome::Applied(FinishedTurn {
            turn: completed,
            next,
        })
    }

    /// Settles a turn whose connection went away. A pending send-now entry
    /// still starts; ordinary queued work pauses for explicit recovery.
    pub fn disconnect(&mut self, ids: &mut IdGenerator, ticket: TurnTicket) -> FinishOutcome {
        self.finish_turn(ids, ticket, TurnOutcome::Interrupted)
    }

    /// Appends a streamed agent or thinking chunk to the active turn. Chunks
    /// sharing an adapter `messageId` merge into one entry; without an ID the
    /// latest entry of the same kind in this turn is used. Stale turns are
    /// rejected without touching the transcript.
    pub fn append_stream(
        &mut self,
        ids: &mut IdGenerator,
        ticket: TurnTicket,
        kind: MessageKind,
        stream_id: Option<&str>,
        text: &str,
    ) -> Option<MessageId> {
        if !self.is_current(ticket) || !matches!(kind, MessageKind::Agent | MessageKind::Thinking) {
            return None;
        }
        let existing = self.messages.iter_mut().rev().find(|message| {
            message.turn == Some(ticket.turn)
                && message.kind == kind
                && match (stream_id, message.stream_id.as_deref()) {
                    (Some(expected), Some(actual)) => expected == actual,
                    (Some(_), None) => false,
                    (None, _) => true,
                }
        });
        if let Some(message) = existing {
            message.text.push_str(text);
            return Some(message.id);
        }
        let mut message = Message::new(ids.message(), Some(ticket.turn), kind, text.to_owned());
        message.stream_id = stream_id.map(ToOwned::to_owned);
        let id = message.id;
        self.messages.push(message);
        Some(id)
    }

    /// Replaces the active turn's plan with the adapter's full checklist.
    pub fn set_plan(
        &mut self,
        ids: &mut IdGenerator,
        ticket: TurnTicket,
        text: String,
    ) -> Option<MessageId> {
        if !self.is_current(ticket) {
            return None;
        }
        if let Some(message) =
            self.messages.iter_mut().rev().find(|message| {
                message.turn == Some(ticket.turn) && message.kind == MessageKind::Plan
            })
        {
            message.text = text;
            return Some(message.id);
        }
        let mut message = Message::new(ids.message(), Some(ticket.turn), MessageKind::Plan, text);
        message.stream_id = Some("plan".into());
        let id = message.id;
        self.messages.push(message);
        Some(id)
    }

    /// Creates or updates a tool entry by its adapter tool-call ID. Updates are
    /// merged even when they arrive before the create notification.
    pub fn apply_tool(
        &mut self,
        ids: &mut IdGenerator,
        ticket: TurnTicket,
        tool_call_id: &str,
        update: ToolUpdate,
    ) -> Option<MessageId> {
        let ToolUpdate {
            title,
            status,
            text,
            raw_input,
            raw_output,
        } = update;
        if !self.is_current(ticket) {
            return None;
        }
        if let Some(message) = self.messages.iter_mut().rev().find(|message| {
            message.turn == Some(ticket.turn)
                && message.kind == MessageKind::Tool
                && message.stream_id.as_deref() == Some(tool_call_id)
        }) {
            if let Some(title) = title {
                message
                    .tool
                    .get_or_insert_with(|| ToolState {
                        title: title.clone(),
                        status: ToolStatus::Running,
                        raw_input: None,
                        raw_output: None,
                    })
                    .title = title.clone();
            }
            if let Some(status) = status {
                message
                    .tool
                    .get_or_insert_with(|| ToolState {
                        title: "Tool call".into(),
                        status,
                        raw_input: None,
                        raw_output: None,
                    })
                    .status = status;
            }
            if let Some(raw_input) = raw_input {
                message
                    .tool
                    .get_or_insert_with(|| ToolState {
                        title: "Tool call".into(),
                        status: ToolStatus::Running,
                        raw_input: None,
                        raw_output: None,
                    })
                    .raw_input = Some(raw_input);
            }
            if let Some(raw_output) = raw_output {
                message
                    .tool
                    .get_or_insert_with(|| ToolState {
                        title: "Tool call".into(),
                        status: ToolStatus::Running,
                        raw_input: None,
                        raw_output: None,
                    })
                    .raw_output = Some(raw_output);
            }
            if let Some(text) = text {
                message.text = text;
            }
            return Some(message.id);
        }
        let mut message = Message::new(
            ids.message(),
            Some(ticket.turn),
            MessageKind::Tool,
            text.unwrap_or_default(),
        );
        message.stream_id = Some(tool_call_id.to_owned());
        message.tool = Some(ToolState {
            title: title.unwrap_or_else(|| "Tool call".into()),
            status: status.unwrap_or(ToolStatus::Running),
            raw_input,
            raw_output,
        });
        let id = message.id;
        self.messages.push(message);
        Some(id)
    }

    /// Adds a local error, notice or stop entry. It is attached to the active
    /// turn when there is one so the transcript keeps its chronological order.
    pub fn push_notice(
        &mut self,
        ids: &mut IdGenerator,
        kind: MessageKind,
        text: impl Into<String>,
    ) -> MessageId {
        let id = ids.message();
        let turn = self.active_turn.as_ref().map(|active| active.id);
        self.messages
            .push(Message::new(id, turn, kind, text.into()));
        id
    }

    /// Settles the entry reserved for the active compaction turn. Reusing the
    /// prompt identity keeps the finished turn a stable branch anchor and
    /// leaves the existing transcript untouched.
    pub fn settle_compaction(
        &mut self,
        kind: MessageKind,
        text: impl Into<String>,
    ) -> Option<MessageId> {
        let active = self.active_turn.as_ref()?;
        let id = active.prompt;
        let message = self
            .messages
            .iter_mut()
            .find(|message| message.id == id && message.turn == Some(active.id))?;
        message.kind = kind;
        message.text = text.into();
        Some(id)
    }

    /// Drops session bindings that never produced a turn. Adapters such as
    /// Codex do not persist a thread until its first turn, so such an ID cannot
    /// be resumed and carries no remote context to preserve. Imported sessions
    /// keep their binding even before a local turn.
    pub fn discard_unturned_sessions(&mut self) {
        let turned = self
            .completed_turns
            .iter()
            .map(|turn| turn.segment)
            .collect::<HashSet<_>>();
        // Older stores identify an untouched, already replayed import by its
        // turnless transcript and single session.
        let replayed_import = self.branch.parent.is_none()
            && self.segments.len() == 1
            && turned.is_empty()
            && self.messages.iter().any(|message| {
                message.turn.is_none()
                    && matches!(message.kind, MessageKind::User | MessageKind::Agent)
            });
        for segment in &mut self.segments {
            if replayed_import && segment.session_id.is_some() {
                segment.imported = true;
            }
            if segment.history_known && !segment.imported && !turned.contains(&segment.id) {
                segment.session_id = None;
                segment.history_known = false;
            }
        }
    }

    /// Converts in-flight work into an interrupted anchor, pauses dispatch and
    /// clears transient send-now intent. Pending queue entries stay untouched.
    pub fn restore_interrupted(&mut self) {
        let interrupted = if let Some(active) = self.active_turn.take() {
            let active = self.adopt_agent_prompt_from_content(active);
            self.completed_turns.push(CompletedTurn {
                id: active.id,
                segment: active.segment,
                generation: active.generation,
                prompt: active.prompt,
                outcome: TurnOutcome::Interrupted,
            });
            true
        } else {
            false
        };
        self.status = ThreadStatus::Idle;
        if interrupted || !self.queue.is_empty() {
            self.dispatch_paused = true;
        }
        self.pending_send_now = None;
    }

    fn begin_turn(
        &mut self,
        ids: &mut IdGenerator,
        text: String,
        screenshots: Vec<Screenshot>,
        attachments: Vec<Attachment>,
        host: bool,
    ) -> TurnEffect {
        let segment = match self.active_segment.filter(|id| self.segment(*id).is_some()) {
            Some(id) => id,
            None => self.add_segment(ids, self.agent),
        };
        let generation = self
            .segment(segment)
            .map_or(1, |segment| segment.generation);
        let id = ids.turn();
        let prompt = ids.message();
        let mut message = Message::user(prompt, id, text.clone());
        message.host = host;
        message.screenshots = screenshots;
        message.attachments = attachments;
        self.messages.push(message);
        let active = ActiveTurn {
            id,
            segment,
            generation,
            prompt,
            cancel_requested: false,
            agent_initiated: false,
        };
        let ticket = active.ticket(self.id);
        self.active_turn = Some(active);
        self.status = ThreadStatus::Running;
        TurnEffect::Start { ticket, text }
    }

    fn take_next_entry(&mut self, ids: &mut IdGenerator) -> Option<TurnEffect> {
        let pending = self.pending_send_now.take().and_then(|id| {
            self.queue
                .iter()
                .position(|queued| queued.id == id)
                .map(|index| self.queue.remove(index))
        });
        let next = pending.or_else(|| {
            if !self.dispatch_paused && !self.queue.is_empty() {
                Some(self.queue.remove(0))
            } else {
                None
            }
        });
        next.map(|queued| {
            self.begin_turn(
                ids,
                queued.text,
                queued.screenshots,
                queued.attachments,
                queued.host,
            )
        })
    }

    /// Checks invariants that must hold before saving or after loading. IDs are
    /// unique per kind, the active turn matches its segment generation, and
    /// transient fields point at existing rows.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.get() == 0 {
            return Err("thread id must be positive".into());
        }
        if !self.workspace.is_absolute() {
            return Err(format!("thread {} workspace must be absolute", self.id));
        }
        let mut segments = HashSet::new();
        for segment in &self.segments {
            if segment.id.get() == 0 {
                return Err(format!("thread {} has a zero segment id", self.id));
            }
            if segment.generation == 0 {
                return Err(format!(
                    "thread {} segment {} has generation 0",
                    self.id, segment.id
                ));
            }
            if !segments.insert(segment.id) {
                return Err(format!(
                    "thread {} has duplicate segment {}",
                    self.id, segment.id
                ));
            }
        }
        if let Some(active_segment) = self.active_segment
            && !segments.contains(&active_segment)
        {
            return Err(format!(
                "thread {} active segment {} does not exist",
                self.id, active_segment
            ));
        }
        let mut messages = HashSet::new();
        for message in &self.messages {
            if message.id.get() == 0 {
                return Err(format!("thread {} has a zero message id", self.id));
            }
            if !messages.insert(message.id) {
                return Err(format!(
                    "thread {} has duplicate message {}",
                    self.id, message.id
                ));
            }
            if message.kind == MessageKind::Tool && message.tool.is_none() {
                return Err(format!(
                    "thread {} tool message {} lacks tool state",
                    self.id, message.id
                ));
            }
        }
        let mut turns = HashSet::new();
        for turn in &self.completed_turns {
            if turn.id.get() == 0 {
                return Err(format!("thread {} has a zero turn id", self.id));
            }
            if !turns.insert(turn.id) {
                return Err(format!(
                    "thread {} has duplicate completed turn {}",
                    self.id, turn.id
                ));
            }
            if !messages.contains(&turn.prompt) {
                return Err(format!(
                    "thread {} completed turn {} has no prompt message",
                    self.id, turn.id
                ));
            }
        }
        let mut queue = HashSet::new();
        for queued in &self.queue {
            if queued.id.get() == 0 {
                return Err(format!("thread {} has a zero queue id", self.id));
            }
            if !queue.insert(queued.id) {
                return Err(format!(
                    "thread {} has duplicate queue entry {}",
                    self.id, queued.id
                ));
            }
        }
        if let Some(pending) = self.pending_send_now
            && !queue.contains(&pending)
        {
            return Err(format!(
                "thread {} pending send-now entry {} is not queued",
                self.id, pending
            ));
        }
        if self.pending_send_now.is_some() && self.status != ThreadStatus::Cancelling {
            return Err(format!(
                "thread {} has a pending send-now entry without a cancellation",
                self.id
            ));
        }
        match (self.status, &self.active_turn) {
            (ThreadStatus::Idle, None) => {
                if self.pending_send_now.is_some() {
                    return Err(format!(
                        "thread {} is idle with a pending send-now entry",
                        self.id
                    ));
                }
            }
            (ThreadStatus::Idle, Some(_)) => {
                return Err(format!("thread {} is idle but has an active turn", self.id));
            }
            (_, None) => {
                return Err(format!("thread {} is busy without an active turn", self.id));
            }
            (status, Some(active)) => {
                if active.id.get() == 0 {
                    return Err(format!("thread {} has a zero active turn id", self.id));
                }
                if !turns.insert(active.id) {
                    return Err(format!(
                        "thread {} active turn {} reuses a completed turn id",
                        self.id, active.id
                    ));
                }
                if !messages.contains(&active.prompt) {
                    return Err(format!(
                        "thread {} active turn {} has no prompt message",
                        self.id, active.id
                    ));
                }
                let Some(segment) = self.segment(active.segment) else {
                    return Err(format!(
                        "thread {} active turn {} uses a missing segment",
                        self.id, active.id
                    ));
                };
                if active.generation != segment.generation {
                    return Err(format!(
                        "thread {} active turn {} has a stale segment generation",
                        self.id, active.id
                    ));
                }
                if active.cancel_requested != (status == ThreadStatus::Cancelling) {
                    return Err(format!(
                        "thread {} active turn {} has inconsistent cancel state",
                        self.id, active.id
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagent {
    pub parent: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Who cancelled the last turn. Cleared when the next turn starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<StoppedBy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppedBy {
    #[serde(alias = "parent")]
    Agent,
    User,
}

fn merge_history(entries: Vec<HistoryEntry>) -> Vec<HistoryEntry> {
    let mut merged: Vec<HistoryEntry> = Vec::new();
    let mut tool_positions: HashMap<String, usize> = HashMap::new();
    let mut text_positions: HashMap<(MessageKind, String), usize> = HashMap::new();
    for entry in entries {
        match entry {
            HistoryEntry::Tool {
                stream_id,
                text,
                title,
                status,
                raw_input,
                raw_output,
            } => {
                if let Some(&index) = tool_positions.get(&stream_id) {
                    if let HistoryEntry::Tool {
                        text: merged_text,
                        title: merged_title,
                        status: merged_status,
                        raw_input: merged_input,
                        raw_output: merged_output,
                        ..
                    } = &mut merged[index]
                    {
                        if text.is_some() {
                            *merged_text = text;
                        }
                        if title.is_some() {
                            *merged_title = title;
                        }
                        if status.is_some() {
                            *merged_status = status;
                        }
                        if raw_input.is_some() {
                            *merged_input = raw_input;
                        }
                        if raw_output.is_some() {
                            *merged_output = raw_output;
                        }
                    }
                } else {
                    tool_positions.insert(stream_id.clone(), merged.len());
                    merged.push(HistoryEntry::Tool {
                        stream_id,
                        text,
                        title,
                        status,
                        raw_input,
                        raw_output,
                    });
                }
            }
            HistoryEntry::Text {
                kind,
                stream_id: Some(stream_id),
                text,
                screenshots,
            } if kind != MessageKind::Plan => {
                let key = (kind, stream_id.clone());
                if let Some(&index) = text_positions.get(&key) {
                    if let HistoryEntry::Text {
                        text: merged_text,
                        screenshots: merged_screenshots,
                        ..
                    } = &mut merged[index]
                    {
                        merged_text.push_str(&text);
                        merged_screenshots.extend(screenshots);
                    }
                } else {
                    text_positions.insert(key, merged.len());
                    merged.push(HistoryEntry::Text {
                        kind,
                        stream_id: Some(stream_id),
                        text,
                        screenshots,
                    });
                }
            }
            entry @ HistoryEntry::Text { .. } => {
                let same_as_last = match (merged.last_mut(), &entry) {
                    (
                        Some(HistoryEntry::Text {
                            kind: last_kind,
                            stream_id: last_stream,
                            text: last_text,
                            screenshots: last_screenshots,
                        }),
                        HistoryEntry::Text {
                            kind,
                            stream_id,
                            text,
                            screenshots,
                        },
                    ) => {
                        let same_stream = match (stream_id, last_stream) {
                            (Some(expected), Some(actual)) => expected == actual,
                            (None, None) => true,
                            _ => false,
                        };
                        if *last_kind == *kind && same_stream {
                            if *kind == MessageKind::Plan {
                                *last_text = text.clone();
                            } else {
                                last_text.push_str(text);
                                last_screenshots.extend(screenshots.iter().cloned());
                            }
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if !same_as_last {
                    merged.push(entry);
                }
            }
        }
    }
    merged
}

fn history_matches(message: &Message, entry: &HistoryEntry) -> bool {
    match entry {
        HistoryEntry::Text {
            kind,
            stream_id,
            text,
            screenshots,
        } => {
            if message.kind != *kind {
                return false;
            }
            if let (Some(expected), Some(actual)) = (stream_id, &message.stream_id)
                && expected != actual
            {
                return false;
            }
            if message.attachments.is_empty() {
                return message.text == *text
                    && (screenshots.is_empty() || message.screenshots == *screenshots);
            }
            (message.text == *text
                || expanded_text(&message.text, &message.attachments, false) == *text)
                && (screenshots.is_empty() || message.images().eq(screenshots))
        }
        HistoryEntry::Tool { stream_id, .. } => {
            message.kind == MessageKind::Tool
                && message.stream_id.as_deref() == Some(stream_id.as_str())
        }
    }
}

fn history_message(ids: &mut IdGenerator, entry: HistoryEntry) -> Message {
    match entry {
        HistoryEntry::Text {
            kind,
            stream_id,
            text,
            screenshots,
        } => {
            let mut message = Message::new(ids.message(), None, kind, text);
            message.stream_id = stream_id;
            message.screenshots = screenshots;
            message
        }
        HistoryEntry::Tool {
            stream_id,
            text,
            title,
            status,
            raw_input,
            raw_output,
        } => {
            let mut message = Message::new(
                ids.message(),
                None,
                MessageKind::Tool,
                text.unwrap_or_default(),
            );
            message.stream_id = Some(stream_id);
            message.tool = Some(ToolState {
                title: title.unwrap_or_else(|| "Tool call".into()),
                status: status.unwrap_or(ToolStatus::Running),
                raw_input,
                raw_output,
            });
            message
        }
    }
}

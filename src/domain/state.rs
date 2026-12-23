//! The ordered thread collection and selection, addressed by stable IDs.

use super::ids::{IdGenerator, QueueEntryId, ThreadId};
use super::message::{MessageOrigin, PeerMessage};
use super::thread::{
    FinishOutcome, QueueEntry, SendNowOutcome, SendOutcome, StopOutcome, Thread, TurnEffect,
    TurnOutcome, TurnTicket,
};
use super::{Attachment, Screenshot};
use crate::agents::AgentId;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

/// All threads in sidebar order. The selected row is a stable ID, so inserting
/// or deleting another row never retargets an action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatState {
    pub threads: Vec<Thread>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<ThreadId>,
    pub ids: IdGenerator,
}

impl Default for ChatState {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            threads: Vec::new(),
            selection: None,
            ids: IdGenerator::new(),
        }
    }

    #[must_use]
    pub fn from_parts(threads: Vec<Thread>, selection: Option<ThreadId>, ids: IdGenerator) -> Self {
        Self {
            threads,
            selection,
            ids,
        }
    }

    /// Inserts a new thread at the top, matching the sidebar's newest-first
    /// order, and selects it when nothing was selected yet.
    pub fn create_thread(
        &mut self,
        title: impl Into<String>,
        workspace: impl Into<PathBuf>,
        agent: AgentId,
    ) -> ThreadId {
        let id = self.ids.thread();
        self.threads
            .insert(0, Thread::new(id, title, workspace, agent));
        if self.selection.is_none() {
            self.selection = Some(id);
        }
        id
    }

    pub fn select(&mut self, id: ThreadId) -> bool {
        if self.thread(id).is_none() {
            return false;
        }
        self.selection = Some(id);
        true
    }

    #[must_use]
    pub fn selected(&self) -> Option<&Thread> {
        self.selection.and_then(|id| self.thread(id))
    }

    #[must_use]
    pub fn thread(&self, id: ThreadId) -> Option<&Thread> {
        self.threads.iter().find(|thread| thread.id == id)
    }

    pub fn thread_mut(&mut self, id: ThreadId) -> Option<&mut Thread> {
        self.threads.iter_mut().find(|thread| thread.id == id)
    }

    #[must_use]
    pub fn index_of(&self, id: ThreadId) -> Option<usize> {
        self.threads.iter().position(|thread| thread.id == id)
    }

    /// Removes a thread and moves the selection to the next row, then the
    /// previous one, or clears it.
    pub fn remove_thread(&mut self, id: ThreadId) -> Option<Thread> {
        let index = self.index_of(id)?;
        let removed = self.threads.remove(index);
        if self.selection == Some(id) {
            self.selection = self
                .threads
                .get(index)
                .or_else(|| self.threads.get(index.saturating_sub(1)))
                .map(|thread| thread.id);
        }
        Some(removed)
    }

    pub fn send(&mut self, id: ThreadId, text: impl Into<String>) -> Option<SendOutcome> {
        let index = self.index_of(id)?;
        Some(self.threads[index].send(&mut self.ids, text))
    }

    pub(crate) fn send_prompt_with_provenance(
        &mut self,
        id: ThreadId,
        text: String,
        screenshots: Vec<Screenshot>,
        attachments: Vec<Attachment>,
        origin: Option<MessageOrigin>,
        peer: Option<PeerMessage>,
        peer_hops: Option<u8>,
        peer_chain: Vec<ThreadId>,
        resume_paused_idle_queue: bool,
        urgent: bool,
    ) -> Option<SendOutcome> {
        let index = self.index_of(id)?;
        Some(self.threads[index].send_prompt_with_provenance(
            &mut self.ids,
            text,
            screenshots,
            attachments,
            resume_paused_idle_queue,
            origin,
            peer,
            peer_hops,
            peer_chain,
            urgent,
        ))
    }

    pub(crate) fn add_peer_receipt(
        &mut self,
        id: ThreadId,
        text: String,
        peer: PeerMessage,
    ) -> Option<super::ids::MessageId> {
        let index = self.index_of(id)?;
        Some(self.threads[index].add_peer_receipt(&mut self.ids, text, peer))
    }

    pub(crate) fn drop_peer_queue(&mut self, id: ThreadId) -> Vec<(QueueEntry, PeerMessage)> {
        self.thread_mut(id)
            .map_or_else(Vec::new, Thread::drop_peer_queue)
    }

    pub fn stop(&mut self, id: ThreadId) -> Option<StopOutcome> {
        self.thread_mut(id).map(Thread::stop)
    }

    pub fn send_now(&mut self, id: ThreadId, entry: QueueEntryId) -> Option<SendNowOutcome> {
        let index = self.index_of(id)?;
        Some(self.threads[index].send_now(&mut self.ids, entry))
    }

    pub fn edit_queue(
        &mut self,
        id: ThreadId,
        entry: QueueEntryId,
        text: impl Into<String>,
    ) -> bool {
        self.thread_mut(id)
            .is_some_and(|thread| thread.edit_queue(entry, text))
    }

    pub fn remove_queue(&mut self, id: ThreadId, entry: QueueEntryId) -> Option<QueueEntry> {
        self.thread_mut(id)
            .and_then(|thread| thread.remove_queue(entry))
    }

    pub fn begin_steer(
        &mut self,
        id: ThreadId,
        entry: QueueEntryId,
        session: String,
    ) -> Option<super::SteerRequest> {
        self.thread_mut(id)
            .and_then(|thread| thread.begin_steer(entry, session))
    }

    pub fn dispatch_next(&mut self, id: ThreadId) -> Option<TurnEffect> {
        let index = self.index_of(id)?;
        self.threads[index].dispatch_next(&mut self.ids)
    }

    pub fn finish_turn(
        &mut self,
        id: ThreadId,
        ticket: TurnTicket,
        outcome: TurnOutcome,
    ) -> Option<FinishOutcome> {
        let index = self.index_of(id)?;
        Some(self.threads[index].finish_turn(&mut self.ids, ticket, outcome))
    }

    pub(crate) fn finish_turn_held(
        &mut self,
        id: ThreadId,
        ticket: TurnTicket,
        outcome: TurnOutcome,
    ) -> Option<FinishOutcome> {
        let index = self.index_of(id)?;
        Some(self.threads[index].finish_turn_held(&mut self.ids, ticket, outcome))
    }

    pub fn disconnect(&mut self, id: ThreadId, ticket: TurnTicket) -> Option<FinishOutcome> {
        let index = self.index_of(id)?;
        Some(self.threads[index].disconnect(&mut self.ids, ticket))
    }

    /// Restores loaded state without sending anything: in-flight turns become
    /// interrupted anchors, dispatch pauses and every allocator moves past the
    /// loaded identities.
    pub fn restore_after_load(&mut self) {
        if let Some(selection) = self.selection
            && self.thread(selection).is_none()
        {
            self.selection = None;
        }
        for thread in &mut self.threads {
            thread.restore_interrupted();
            thread.discard_unturned_sessions();
        }
        self.observe_ids();
    }

    pub fn observe_ids(&mut self) {
        for thread in &self.threads {
            self.ids.observe(thread.id.get());
            for segment in &thread.segments {
                self.ids.observe(segment.id.get());
            }
            for message in &thread.messages {
                self.ids.observe(message.id.get());
            }
            for turn in &thread.completed_turns {
                self.ids.observe(turn.id.get());
            }
            if let Some(active) = thread.active_turn() {
                self.ids.observe(active.id.get());
            }
            for queued in &thread.queue {
                self.ids.observe(queued.id.get());
            }
        }
        if let Some(selection) = self.selection {
            self.ids.observe(selection.get());
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        Self::validate_threads(&self.threads, self.selection)
    }

    pub fn validate_threads(threads: &[Thread], selection: Option<ThreadId>) -> Result<(), String> {
        let mut thread_ids = HashSet::new();
        for thread in threads {
            if !thread_ids.insert(thread.id) {
                return Err(format!("duplicate thread id {}", thread.id));
            }
            thread.validate()?;
        }
        for thread in threads {
            if let Some(subagent) = &thread.subagent
                && !threads.iter().any(|candidate| {
                    candidate.id == subagent.parent
                        && candidate.subagent.is_none()
                        && !candidate.agent_created
                })
            {
                return Err(format!(
                    "subagent chat {} has no user-created parent",
                    thread.id
                ));
            }
        }
        if let Some(selection) = selection
            && !thread_ids.contains(&selection)
        {
            return Err(format!("selection {} does not match a thread", selection));
        }
        Ok(())
    }
}

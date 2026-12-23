use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptSource {
    User,
    UserChild,
    Parent,
    Peer,
}

impl Controller {
    /// The shared send operation used by the desktop and the local API. It runs
    /// prompt validation before any domain or
    /// worker side effects and reports a typed denial to either caller.
    pub fn send_checked(
        &mut self,
        id: ThreadId,
        text: impl Into<String>,
    ) -> Result<bool, SendRejection> {
        self.send_with_screenshots(id, text.into(), Vec::new())
    }

    pub fn send_with_screenshots(
        &mut self,
        id: ThreadId,
        text: String,
        screenshots: Vec<Screenshot>,
    ) -> Result<bool, SendRejection> {
        self.send_prompt(id, text, screenshots, Vec::new(), PromptSource::User)
    }

    pub(crate) fn send_with_attachments(
        &mut self,
        id: ThreadId,
        text: String,
        mut attachments: Vec<Attachment>,
    ) -> Result<bool, SendRejection> {
        attachments.retain(|item| item.is_in(&text));
        attachments.sort_by_key(|item| text.find(&item.marker));
        self.send_prompt(id, text, Vec::new(), attachments, PromptSource::User)
    }

    /// Sends a user prompt to a child after desktop confirmation.
    pub fn send_child_from_user(
        &mut self,
        id: ThreadId,
        text: impl Into<String>,
    ) -> Result<bool, SendRejection> {
        self.send_child_from_user_with_attachments(id, text.into(), Vec::new())
    }

    pub(crate) fn send_child_from_user_with_attachments(
        &mut self,
        id: ThreadId,
        text: String,
        mut attachments: Vec<Attachment>,
    ) -> Result<bool, SendRejection> {
        attachments.retain(|item| item.is_in(&text));
        attachments.sort_by_key(|item| text.find(&item.marker));
        self.send_prompt(id, text, Vec::new(), attachments, PromptSource::UserChild)
    }

    /// Sends a prompt on the parent's behalf. Automatic dispatch resumes, so a
    /// prompt sent while the child is stopping runs once that stop resolves.
    pub fn send_subagent(&mut self, id: ThreadId, text: String) -> Result<bool, SendRejection> {
        let sender = self
            .chat
            .thread(id)
            .and_then(|thread| thread.subagent.as_ref().map(|child| child.parent))
            .ok_or(SendRejection::Rejected)?;
        self.send_subagent_from(sender, id, text, None, Vec::new(), ChildSendOptions::default())
            .map(|_| true)
    }

    pub(crate) fn send_subagent_from(
        &mut self,
        sender: ThreadId,
        id: ThreadId,
        text: String,
        peer_hops: Option<u8>,
        peer_chain: Vec<ThreadId>,
        options: ChildSendOptions,
    ) -> Result<ChildSendResult, SendRejection> {
        let origin = self.agent_origin(sender).ok_or(SendRejection::Rejected)?;
        // A send closes an adapter-initiated turn, so only a prompted turn is
        // steered. A failed steer restores the chat as it was.
        let steer = options.urgent
            && self.agent_turn(id).is_none()
            && self
                .chat
                .thread(id)
                .is_some_and(|thread| thread.status == ThreadStatus::Running);
        if steer && let Some(reason) = self.steering_blocker(id) {
            return Err(SendRejection::SteeringUnavailable(reason));
        }
        let saved = steer.then(|| self.chat.clone());
        let newest = |controller: &Self| {
            let queue = controller.chat.thread(id).map(|thread| &thread.queue);
            queue.and_then(|queue| queue.iter().map(|entry| entry.id).max())
        };
        let before = newest(self);
        let replaced = self.send_prompt_with_metadata(
            id,
            text,
            Vec::new(),
            Vec::new(),
            PromptSource::Parent,
            Some(origin),
            None,
            peer_hops,
            peer_chain,
            None,
            options.replace.then_some(sender),
            options.urgent,
        )?;
        let queue_entry = newest(self).filter(|entry| Some(*entry) > before);
        if let Some(saved) = saved
            && !queue_entry.is_some_and(|entry| self.steer(id, entry))
        {
            self.chat = saved;
            self.touch();
            return Err(SendRejection::SteeringUnavailable(
                "the message could not be handed to the agent",
            ));
        }
        Ok(ChildSendResult {
            queue_entry,
            steering: steer,
            replaced,
        })
    }

    pub(crate) fn send_peer_checked(
        &mut self,
        sender: ThreadId,
        recipient: ThreadId,
        text: String,
        peer_message_id: String,
        peer_hops: u8,
        peer_chain: Vec<ThreadId>,
        replace: bool,
    ) -> Result<PeerSendResult, SendRejection> {
        let origin = self.agent_origin(sender).ok_or(SendRejection::Rejected)?;
        let peer = PeerMessage {
            id: peer_message_id.clone(),
            direction: PeerDirection::Incoming,
            recipient_thread: recipient,
            status: PeerStatus::Queued,
            turn: None,
            reason: None,
        };
        let outgoing = PeerMessage {
            id: peer_message_id.clone(),
            direction: PeerDirection::Outgoing,
            recipient_thread: recipient,
            status: PeerStatus::Queued,
            turn: None,
            reason: None,
        };
        let replaced = self.send_prompt_with_metadata(
            recipient,
            text,
            Vec::new(),
            Vec::new(),
            PromptSource::Peer,
            Some(origin),
            Some(peer),
            Some(peer_hops),
            peer_chain,
            Some((sender, outgoing)),
            replace.then_some(sender),
            false,
        )?;
        let queue_entry = self.chat.thread(recipient).and_then(|thread| {
            thread.queue.iter().find_map(|entry| {
                thread
                    .queued_peer
                    .get(&entry.id)
                    .and_then(|metadata| metadata.peer.as_ref())
                    .is_some_and(|peer| peer.id == peer_message_id)
                    .then_some(entry.id)
            })
        });
        let status = if queue_entry.is_some() {
            "queued"
        } else {
            "started"
        };
        Ok(PeerSendResult {
            status,
            queue_entry,
            peer_message_id,
            replaced,
        })
    }

    pub(crate) fn peer_lineage(&self, id: ThreadId) -> Option<(u8, Vec<ThreadId>)> {
        let message = self
            .chat
            .thread(id)
            .and_then(|thread| thread.active_turn())
            .and_then(|active| {
                self.chat
                    .thread(id)
                    .and_then(|thread| thread.messages.iter().find(|row| row.id == active.prompt))
            });
        message
            .filter(|message| message.peer_hops.is_some())
            .map(|message| {
                (
                    message.peer_hops.unwrap_or_default(),
                    message.peer_chain.clone(),
                )
            })
    }

    fn agent_origin(&self, sender: ThreadId) -> Option<MessageOrigin> {
        let thread = self.chat.thread(sender)?;
        Some(MessageOrigin::Agent {
            thread: sender,
            title: thread.title.clone(),
            role: thread.subagent.as_ref().map(|_| thread.title.clone()),
            agent: thread.agent.as_str().into_owned(),
        })
    }

    fn send_prompt(
        &mut self,
        id: ThreadId,
        text: String,
        screenshots: Vec<Screenshot>,
        attachments: Vec<Attachment>,
        source: PromptSource,
    ) -> Result<bool, SendRejection> {
        self.send_prompt_with_metadata(
            id,
            text,
            screenshots,
            attachments,
            source,
            Some(MessageOrigin::User),
            None,
            None,
            Vec::new(),
            None,
            None,
            false,
        )
        .map(|_| true)
    }

    /// Returns the queue entries dropped for `replaces`, the sender whose
    /// waiting messages this prompt supersedes.
    #[allow(clippy::too_many_arguments)]
    fn send_prompt_with_metadata(
        &mut self,
        id: ThreadId,
        text: String,
        screenshots: Vec<Screenshot>,
        attachments: Vec<Attachment>,
        source: PromptSource,
        origin: Option<MessageOrigin>,
        peer: Option<PeerMessage>,
        peer_hops: Option<u8>,
        peer_chain: Vec<ThreadId>,
        outgoing_receipt: Option<(ThreadId, PeerMessage)>,
        replaces: Option<ThreadId>,
        urgent: bool,
    ) -> Result<Vec<QueueEntryId>, SendRejection> {
        let from_parent = source == PromptSource::Parent;
        if (text.trim().is_empty() && screenshots.is_empty()) || self.pending_cli.contains_key(&id)
        {
            return Err(SendRejection::Rejected);
        }
        let images = screenshots
            .iter()
            .chain(attachments.iter().filter_map(Attachment::image));
        let image_count = images.clone().count();
        if image_count > 0 {
            if images.map(|image| image.base64().len()).sum::<usize>()
                > Screenshot::MAX_TOTAL_ENCODED_LEN
            {
                return Err(SendRejection::ScreenshotUnavailable(
                    "These screenshots are too large to send together.",
                ));
            }
            match self.supports_screenshots(id) {
                Some(true) => {}
                Some(false) => {
                    return Err(SendRejection::ScreenshotUnavailable(
                        "This agent does not accept images.",
                    ));
                }
                None => {
                    return Err(SendRejection::ScreenshotUnavailable(
                        "Connect to the agent before sending screenshots.",
                    ));
                }
            }
        }
        {
            let thread = self.chat.thread(id).ok_or(SendRejection::Rejected)?;
            if (thread.subagent.is_some() && source == PromptSource::User)
                || (thread.subagent.is_none() && source == PromptSource::UserChild)
            {
                return Err(SendRejection::Rejected);
            }
            if self.agents.is_missing(thread.agent) {
                return Err(SendRejection::MissingConnector);
            }
        }
        let resume_paused_idle_queue = from_parent
            || peer.is_none()
                && self
                    .chat
                    .thread(id)
                    .is_some_and(|thread| thread.status == ThreadStatus::Idle);
        let admits_peer = outgoing_receipt.is_some();
        // A peer waits behind an adapter-initiated turn, so that turn keeps its
        // ticket and any pending permission. User sends and direct delegations
        // still close it first.
        if !admits_peer {
            self.finish_agent_turn(id);
        }
        let checkpoint = (admits_peer || replaces.is_some() || self.has_queued_peer(id))
            .then(|| self.chat.clone());
        let mut replaced = Vec::new();
        if let Some(sender) = replaces
            && let Some(thread) = self.chat.thread_mut(id)
        {
            for (entry, peer) in thread.drop_queued_from(sender) {
                replaced.push(entry);
                if let Some(peer) = peer {
                    self.settle_peer_receipt(
                        &peer.id,
                        id,
                        PeerStatus::Dropped,
                        None,
                        Some("replaced"),
                    );
                }
            }
        }
        let Some(outcome) = self.chat.send_prompt_with_provenance(
            id,
            text.clone(),
            screenshots,
            attachments,
            origin,
            peer,
            peer_hops,
            peer_chain,
            resume_paused_idle_queue,
            urgent,
        ) else {
            self.restore_checkpoint(checkpoint);
            return Err(SendRejection::Rejected);
        };
        if let Some((sender, receipt)) = outgoing_receipt
            && self.chat.add_peer_receipt(sender, text, receipt).is_none()
        {
            self.restore_checkpoint(checkpoint);
            return Err(SendRejection::Rejected);
        }
        if let Some(thread) = self.chat.thread_mut(id)
            && from_parent
        {
            thread.dispatch_paused = false;
        }
        // A peer admission, or a send that resumes a queued peer, is durable
        // before success and before adapter work. Ordinary prompts skip this.
        let started = match &outcome {
            SendOutcome::Started(effect) => Some(effect.ticket()),
            SendOutcome::Queued(_) => None,
        };
        let starts_peer = started.is_some_and(|ticket| self.is_peer_prompt(ticket));
        if let Some(saved) = checkpoint
            && (admits_peer || starts_peer)
        {
            if let Some(ticket) = started {
                self.commit_peer_delivery(ticket);
            }
            if let Err(error) = self.persist_now() {
                self.chat = saved;
                return Err(SendRejection::StoreFailed(error));
            }
        }
        if let SendOutcome::Started(effect) = &outcome {
            self.dispatch(effect.clone());
        }
        self.touch();
        Ok(replaced)
    }

    fn restore_checkpoint(&mut self, checkpoint: Option<ChatState>) {
        if let Some(saved) = checkpoint {
            self.chat = saved;
        }
    }

    /// Starts the next queued turn after its finished predecessor. A queued peer
    /// prompt is committed with its delivered receipt before adapter work. If
    /// that commit fails, the checkpoint is restored, the predecessor is
    /// finished with the queue held and the peer stays queued for explicit resume.
    pub(super) fn dispatch_queued(
        &mut self,
        checkpoint: Option<ChatState>,
        ticket: TurnTicket,
        outcome: TurnOutcome,
        effect: TurnEffect,
    ) {
        if !self.is_peer_prompt(effect.ticket()) {
            self.dispatch(effect);
            return;
        }
        self.commit_peer_delivery(effect.ticket());
        if self.persist_now().is_ok() {
            self.dispatch(effect);
            return;
        }
        if let Some(saved) = checkpoint {
            self.chat = saved;
            self.chat.finish_turn_held(ticket.thread, ticket, outcome);
            // Autosave retries the held state until the store accepts it.
            self.touch();
        }
    }

    fn is_peer_prompt(&self, ticket: TurnTicket) -> bool {
        self.chat.thread(ticket.thread).is_some_and(|thread| {
            thread.messages.iter().any(|message| {
                message.turn == Some(ticket.turn)
                    && message
                        .peer
                        .as_ref()
                        .is_some_and(|peer| peer.direction == PeerDirection::Incoming)
            })
        })
    }

    pub(super) fn has_queued_peer(&self, thread: ThreadId) -> bool {
        self.chat.thread(thread).is_some_and(|thread| {
            thread
                .queued_peer
                .values()
                .any(|metadata| metadata.peer.is_some())
        })
    }

    /// Clones the chat only when a queued peer could start after this finish.
    pub(super) fn peer_dispatch_checkpoint(&self, thread: ThreadId) -> Option<ChatState> {
        self.has_queued_peer(thread).then(|| self.chat.clone())
    }

    pub(crate) fn supports_screenshots(&self, id: ThreadId) -> Option<bool> {
        let segment = self.chat.thread(id)?.active_segment?;
        let worker = self.workers.get(&segment)?;
        (worker.state == RuntimeState::Alive && !worker.setting_up)
            .then_some(worker.supports_images)
    }

    pub fn send(&mut self, id: ThreadId, text: impl Into<String>) -> bool {
        self.send_checked(id, text).unwrap_or(false)
    }

    /// The user's stop for a chat. On a child it also notifies the parent.
    pub fn stop(&mut self, id: ThreadId) -> bool {
        self.stop_checked(id).unwrap_or(false)
    }

    /// Like `stop`, but a store failure is reported and leaves the turn, queue
    /// and peer receipts unchanged.
    pub(crate) fn stop_checked(&mut self, id: ThreadId) -> Result<bool, String> {
        let stopped = self.stop_turn(id, StoppedBy::User, None)?;
        self.stop_started_processes(id);
        Ok(stopped)
    }

    /// Cancels one child's turn at the parent's request and stops the processes
    /// the child started, also when it is idle. The child stays alive and the
    /// parent is not notified.
    pub(crate) fn stop_subagent(
        &mut self,
        id: ThreadId,
        issuer: ThreadId,
    ) -> Result<(bool, Vec<StartedProcess>), String> {
        let stopped = self.stop_turn(id, StoppedBy::Agent, Some(issuer))?;
        Ok((stopped, self.stop_started_processes(id)))
    }

    /// An agent-issued stop through `threads.stop`. The issuing chat, when the
    /// credential is bound to one, is carried through settlement so the owner
    /// notice names it and the owner's own stop stays silent.
    pub(crate) fn stop_by_agent(
        &mut self,
        id: ThreadId,
        issuer: Option<ThreadId>,
    ) -> Result<bool, String> {
        let stopped = self.stop_turn(id, StoppedBy::Agent, issuer)?;
        self.stop_started_processes(id);
        Ok(stopped)
    }

    fn stop_turn(
        &mut self,
        id: ThreadId,
        by: StoppedBy,
        issuer: Option<ThreadId>,
    ) -> Result<bool, String> {
        if self
            .chat
            .thread(id)
            .is_some_and(|thread| thread.status == ThreadStatus::Cancelling)
        {
            // A Send now cancellation is already pending. An explicit Stop still
            // drops queued peers, and a repeat finds none and does nothing.
            if !self.has_queued_peer(id) {
                return Ok(false);
            }
            let saved = self.chat.clone();
            let dropped = self.drop_undelivered_peer_entries(id, "stopped", true, None);
            self.commit_or_restore(saved)?;
            return Ok(dropped > 0);
        }
        let agent_turn = self.agent_turn(id).is_some();
        let parent_has_children = by == StoppedBy::User
            && self.chat.threads.iter().any(|thread| {
                thread
                    .subagent
                    .as_ref()
                    .is_some_and(|child| child.parent == id)
            });
        let stopping_active = self
            .chat
            .thread(id)
            .is_some_and(|thread| thread.status == ThreadStatus::Running);
        let has_queued_peer = self.has_queued_peer(id);
        // Peer drops and the stop state commit together, before the cancel
        // reaches the adapter, so a failed write leaves the turn and queue
        // unchanged.
        let saved = (stopping_active || agent_turn || has_queued_peer).then(|| self.chat.clone());
        if stopping_active {
            self.drop_undelivered_peer_entries(id, "stopped", true, None);
        }
        let cancel = match self.chat.stop(id) {
            Some(StopOutcome::Cancel(effect)) => {
                if let Some(child) = self
                    .chat
                    .thread_mut(id)
                    .and_then(|thread| thread.subagent.as_mut())
                {
                    child.stopped_by = Some(by);
                }
                if parent_has_children && let Some(thread) = self.chat.thread_mut(id) {
                    // A pending user message may still be steered after Stop,
                    // while child notices remain paused until a later Send.
                    thread.dispatch_paused = true;
                }
                Some(effect)
            }
            _ => None,
        };
        if let Some(saved) = saved {
            self.commit_or_restore(saved)?;
        }
        let stopped = cancel.is_some();
        if let Some(effect) = cancel {
            if let Some(issuer) = issuer {
                self.stop_issuers.insert(id, issuer);
            } else {
                self.stop_issuers.remove(&id);
            }
            self.dispatch(effect);
        }
        if agent_turn {
            self.cancel_agent_turn(id);
        }
        if stopped || agent_turn {
            self.touch();
        }
        Ok(stopped || agent_turn)
    }

    /// Commits the current chat. A failed write restores `saved`, so the caller
    /// starts no adapter work and reports the error instead of success.
    pub(super) fn commit_or_restore(&mut self, saved: ChatState) -> Result<(), String> {
        match self.persist_now() {
            Ok(()) => Ok(()),
            Err(error) => {
                self.chat = saved;
                Err(error)
            }
        }
    }

    pub(crate) fn record_peer_notice(
        &mut self,
        sender: ThreadId,
        recipient: ThreadId,
        reason: &str,
        retry_after_ms: Option<u64>,
        include_recipient: bool,
    ) {
        let now = unix_millis();
        self.add_peer_notice(sender, sender, recipient, reason, retry_after_ms, now);
        if include_recipient && recipient != sender {
            self.add_peer_notice(recipient, sender, recipient, reason, retry_after_ms, now);
        }
        self.touch();
    }

    fn add_peer_notice(
        &mut self,
        destination: ThreadId,
        sender: ThreadId,
        recipient: ThreadId,
        reason: &str,
        retry_after_ms: Option<u64>,
        now: u64,
    ) {
        let Some(index) = self.chat.index_of(destination) else {
            return;
        };
        if let Some(message) = self.chat.threads[index]
            .messages
            .iter_mut()
            .rev()
            .find(|message| {
                message.peer_notice.as_ref().is_some_and(|notice| {
                    notice.sender_thread == sender
                        && notice.recipient_thread == recipient
                        && notice.reason == reason
                        && now.saturating_sub(notice.started_at_ms) <= 60_000
                })
            })
        {
            if let Some(notice) = message.peer_notice.as_mut() {
                notice.count = notice.count.saturating_add(1);
                notice.retry_after_ms = retry_after_ms;
            }
            let id = message.id;
            self.note_transcript_change(destination, id);
            return;
        }
        let id = self.chat.ids.message();
        let mut message = Message::new(id, None, MessageKind::Notice, String::new());
        message.host = true;
        message.origin = Some(MessageOrigin::Host);
        message.peer_notice = Some(PeerNotice {
            sender_thread: sender,
            recipient_thread: recipient,
            reason: reason.to_owned(),
            count: 1,
            retry_after_ms,
            started_at_ms: now,
        });
        self.chat.threads[index].messages.push(message);
        self.note_transcript_change(destination, id);
    }

    pub(super) fn commit_peer_delivery(&mut self, ticket: TurnTicket) {
        let peer_id = self
            .chat
            .thread(ticket.thread)
            .and_then(|thread| {
                thread
                    .messages
                    .iter()
                    .find(|message| message.turn == Some(ticket.turn))
            })
            .and_then(|message| message.peer.as_ref())
            .filter(|peer| peer.direction == PeerDirection::Incoming)
            .map(|peer| peer.id.clone());
        if let Some(peer_id) = peer_id {
            self.settle_peer_receipt(
                &peer_id,
                ticket.thread,
                PeerStatus::Delivered,
                Some(ticket.turn),
                None,
            );
        }
    }

    fn settle_peer_receipt(
        &mut self,
        peer_id: &str,
        recipient: ThreadId,
        status: PeerStatus,
        turn: Option<crate::domain::TurnId>,
        reason: Option<&str>,
    ) {
        let changed = self.chat.threads.iter_mut().find_map(|thread| {
            let message = thread.messages.iter_mut().find(|message| {
                message.peer.as_ref().is_some_and(|peer| {
                    peer.id == peer_id
                        && peer.direction == PeerDirection::Outgoing
                        && peer.status == PeerStatus::Queued
                })
            })?;
            let peer = message.peer.as_mut()?;
            peer.recipient_thread = recipient;
            peer.status = status;
            peer.turn = turn;
            peer.reason = reason.map(ToOwned::to_owned);
            Some((thread.id, message.id))
        });
        if let Some((thread, message)) = changed {
            self.note_transcript_change(thread, message);
            self.touch();
        }
    }

    pub(crate) fn drop_undelivered_peer_entries(
        &mut self,
        recipient: ThreadId,
        reason: &str,
        include_recipient: bool,
        retry_after_ms: Option<u64>,
    ) -> usize {
        let entries = self.chat.drop_peer_queue(recipient);
        let count = entries.len();
        for (_, peer) in entries {
            self.settle_peer_receipt(&peer.id, recipient, PeerStatus::Dropped, None, Some(reason));
            let sender = self
                .chat
                .threads
                .iter()
                .find(|thread| {
                    thread.messages.iter().any(|message| {
                        message.peer.as_ref().is_some_and(|row| {
                            row.id == peer.id && row.direction == PeerDirection::Outgoing
                        })
                    })
                })
                .map_or(recipient, |thread| thread.id);
            self.record_peer_notice(sender, recipient, reason, retry_after_ms, include_recipient);
        }
        if count > 0 {
            self.touch();
        }
        count
    }

    pub fn send_now(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        if self
            .chat
            .thread(id)
            .is_some_and(|thread| self.agents.is_missing(thread.agent))
        {
            return false;
        }
        if self
            .chat
            .thread(id)
            .is_some_and(|thread| queue_entry_has_steer(thread, entry))
        {
            return false;
        }
        let Some(outcome) = self.chat.send_now(id, entry) else {
            return false;
        };
        match outcome {
            SendNowOutcome::Started(effect) => self.dispatch(effect),
            SendNowOutcome::Cancelling(effect) => {
                let agent_turn = self.agent_turn(id).is_some();
                self.dispatch(effect);
                if agent_turn {
                    self.cancel_agent_turn(id);
                }
            }
            SendNowOutcome::Deferred | SendNowOutcome::NotFound | SendNowOutcome::NotAllowed => {
                return false;
            }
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
        if self
            .chat
            .thread(id)
            .is_some_and(|thread| queue_entry_has_steer(thread, entry))
        {
            return false;
        }
        if text.trim().is_empty()
            && self.chat.thread(id).is_none_or(|thread| {
                !thread
                    .queue
                    .iter()
                    .any(|queued| queued.id == entry && !queued.screenshots.is_empty())
            })
        {
            return false;
        }
        if !self.chat.edit_queue(id, entry, text) {
            return false;
        }
        self.touch();
        true
    }

    /// Replaces the text of a queued message that `sender` sent to its child.
    pub(crate) fn edit_child_message(
        &mut self,
        sender: ThreadId,
        child: ThreadId,
        entry: QueueEntryId,
        text: &str,
    ) -> Result<(), &'static str> {
        let thread = self.chat.thread(child).ok_or("the child chat is unavailable")?;
        if !thread.queue.iter().any(|queued| queued.id == entry) {
            return Err("the message is not waiting in the queue; it was already delivered or removed");
        }
        if !thread.queued_from(entry, sender) {
            return Err("only a message this chat sent can be edited");
        }
        if !self.edit_queue(child, entry, text) {
            return Err("the message is being delivered into the running turn");
        }
        Ok(())
    }

    pub fn remove_queue(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        if self
            .chat
            .thread(id)
            .is_some_and(|thread| queue_entry_has_steer(thread, entry))
        {
            return false;
        }
        if self.chat.remove_queue(id, entry).is_none() {
            return false;
        }
        self.touch();
        true
    }

    /// Why the running turn of a chat cannot take a message right now. Requires
    /// connector opt-in, an advertised extension, a live worker, and an active
    /// host-owned turn. OpenCode remains ordinary queue only.
    fn steering_blocker(&self, id: ThreadId) -> Option<&'static str> {
        const NO_TURN: &str = "no prompted turn is running";
        const NOT_READY: &str = "the agent session is still starting";
        let Some(thread) = self.chat.thread(id) else {
            return Some(NO_TURN);
        };
        if self.compactions.contains_key(&id) {
            return Some("the agent is compacting its context");
        }
        let Some(active) = thread.active_turn() else {
            return Some(NO_TURN);
        };
        if thread.status != ThreadStatus::Running
            || active.agent_initiated
            || thread.active_segment != Some(active.segment)
        {
            return Some(NO_TURN);
        }
        if !thread.agent.allows_steering_extension() {
            return Some("this agent does not support steering");
        }
        if !self
            .agents
            .get(thread.agent)
            .is_some_and(|setting| setting.is_enabled() && setting.steering)
        {
            return Some(
                "steering is off for this connector. The user can turn on \"Steer running turns\" in the connector settings",
            );
        }
        if thread
            .segment(active.segment)
            .is_none_or(|segment| segment.session_id.is_none())
        {
            return Some(NOT_READY);
        }
        match self.workers.get(&active.segment) {
            Some(worker) if worker.state != RuntimeState::Alive || worker.setting_up => {
                Some(NOT_READY)
            }
            Some(worker) if !worker.supports_steering => {
                Some("this agent's adapter does not support steering")
            }
            Some(_) => None,
            None => Some(NOT_READY),
        }
    }

    /// Whether a queued row can be steered into the running turn right now.
    #[must_use]
    pub fn can_steer(&self, id: ThreadId, entry: QueueEntryId) -> bool {
        if self.steering_blocker(id).is_some() {
            return false;
        }
        let Some(thread) = self.chat.thread(id) else {
            return false;
        };
        let Some(queued) = thread.queue.iter().find(|queued| queued.id == entry) else {
            return false;
        };
        if queued.host
            || queued.steer.is_some()
            || queued.steer_error.is_some()
            || thread
                .queued_peer
                .get(&entry)
                .is_some_and(|metadata| metadata.peer.is_some())
        {
            return false;
        }
        let has_images = !queued.screenshots.is_empty()
            || queued.attachments.iter().any(|item| item.image().is_some());
        !has_images
            || thread
                .active_segment
                .and_then(|segment| self.workers.get(&segment))
                .is_some_and(|worker| worker.supports_images)
    }

    /// Requests host-owned steering for one queued prompt. The queue entry is
    /// only removed after the adapter acknowledges `injected`.
    pub fn steer(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        if !self.can_steer(id, entry) {
            return false;
        }
        let Some((ticket, session)) = self.chat.thread(id).and_then(|thread| {
            let active = thread.active_turn()?;
            let session = thread.segment(active.segment)?.session_id.clone()?;
            Some((active.ticket(id), session))
        }) else {
            return false;
        };
        let Some(tx) = self
            .workers
            .get(&ticket.segment)
            .map(|worker| worker.tx.clone())
        else {
            return false;
        };
        let Some(request) = self.chat.begin_steer(id, entry, session) else {
            return false;
        };
        if let Err(error) = self.persist_now() {
            if let Some(thread) = self.chat.thread_mut(id) {
                let _ = thread.clear_steer_unconsumed(entry, ticket, &request.session);
            }
            self.push_notice(
                id,
                MessageKind::Error,
                format!("Could not save this steering request: {error}"),
            );
            return false;
        }
        let command = WorkerCommand::Steer(WorkerSteer {
            ticket: request.ticket,
            entry: request.entry,
            text: request.text,
            screenshots: request.screenshots,
            attachments: request.attachments,
        });
        if tx.send(command).is_err() {
            if let Some(thread) = self.chat.thread_mut(id) {
                let _ = thread.clear_steer_unconsumed(entry, ticket, &request.session);
            }
            self.touch();
            return false;
        }
        self.touch();
        true
    }

    pub(super) fn finish_steer(
        &mut self,
        segment: SegmentId,
        ticket: TurnTicket,
        entry: QueueEntryId,
        session: SessionId,
        result: SteerResult,
    ) -> bool {
        let Some(thread_id) = self.thread_for_segment(segment) else {
            return false;
        };
        if ticket.thread != thread_id || ticket.segment != segment {
            return false;
        }
        let session = session.to_string();
        let changed = match result {
            SteerResult::Injected => {
                let message = {
                    let ChatState { threads, ids, .. } = &mut self.chat;
                    threads
                        .iter_mut()
                        .find(|thread| thread.id == thread_id)
                        .and_then(|thread| thread.confirm_steer(ids, entry, ticket, &session))
                };
                if let Some(message) = message {
                    self.note_transcript_change(thread_id, message);
                    true
                } else {
                    false
                }
            }
            SteerResult::PromptRequired | SteerResult::NotSent => self
                .chat
                .thread_mut(thread_id)
                .is_some_and(|thread| thread.clear_steer_unconsumed(entry, ticket, &session)),
            SteerResult::Uncertain(message) => {
                let failed = self
                    .chat
                    .thread_mut(thread_id)
                    .is_some_and(|thread| thread.fail_steer(entry, ticket, &session, message));
                if failed {
                    self.notify_parent_unclear_delivery(thread_id, entry);
                }
                failed
            }
        };
        if changed {
            self.dispatch_next_queued(thread_id);
            self.touch();
        }
        changed
    }

    fn dispatch_next_queued(&mut self, thread_id: ThreadId) {
        let next = self.chat.dispatch_next(thread_id);
        if let Some(effect) = next {
            self.dispatch(effect);
        }
    }

    pub(super) fn start_prompt(&mut self, ticket: TurnTicket, text: String) {
        let Some(thread_id) = self.thread_for_segment(ticket.segment) else {
            return;
        };
        if let Some(child) = self
            .chat
            .thread_mut(thread_id)
            .and_then(|thread| thread.subagent.as_mut())
        {
            child.stopped_by = None;
        }
        self.stopped_processes.remove(&thread_id);
        self.agent_turn_tails.remove(&thread_id);
        let Some((agent, workspace, session_id, transcript_known, (screenshots, attachments))) =
            self.chat.thread(thread_id).and_then(|thread| {
                thread.segment(ticket.segment).map(|segment| {
                    (
                        segment.agent,
                        thread.workspace.clone(),
                        segment.session_id.clone(),
                        segment.history_known,
                        thread
                            .messages
                            .iter()
                            .rev()
                            .find(|message| {
                                message.turn == Some(ticket.turn)
                                    && message.kind == MessageKind::User
                            })
                            .map(|message| {
                                (message.screenshots.clone(), message.attachments.clone())
                            })
                            .unwrap_or_default(),
                    )
                })
            })
        else {
            return;
        };
        if self.agents.is_missing(agent) {
            self.fail_turn(thread_id, ticket, LaunchError::MissingConnector.to_string());
            return;
        }

        let handoff = match self.handoff_prompt(thread_id, ticket) {
            Ok(handoff) => handoff,
            Err(error) => {
                self.fail_turn(thread_id, ticket, error);
                return;
            }
        };

        if self.mcp_connections().is_ok_and(|registry| self.mcp_changes_pending(thread_id, &registry)) {
            self.stop_worker(ticket.segment);
        }
        let mut prompt = WorkerPrompt {
            ticket,
            text,
            screenshots,
            attachments,
            handoff,
            skills_hint: self.skills_for_scope(&super::SettingsScope::Agent(thread_id)).agent_hint(),
            mcp_hint: self.mcp_description_hint(thread_id),
        };
        self.remember_settings(thread_id);
        if let Some(worker) = self.workers.get(&ticket.segment)
            && worker.state == RuntimeState::Alive
            && worker
                .tx
                .send(WorkerCommand::Prompt(prompt.clone()))
                .is_ok()
        {
            return;
        }

        let keep_binding = self
            .chat
            .thread(thread_id)
            .is_some_and(|thread| thread.should_reopen_session(ticket.segment));
        if let Some(thread) = self.chat.thread_mut(thread_id) {
            thread.set_session_replacement(ticket.segment, !keep_binding);
        }
        let existing = session_id
            .filter(|_| keep_binding)
            .map(|session_id| ExistingSession {
                session_id,
                transcript_known,
            });
        let worker_ticket = if existing.is_some() {
            self.chat
                .thread_mut(thread_id)
                .and_then(|thread| thread.reconnect_active_turn(ticket.segment))
                .unwrap_or(ticket)
        } else {
            ticket
        };

        prompt.ticket = worker_ticket;
        if let Err(error) = self.launch_worker(
            ticket.segment,
            agent,
            workspace,
            worker_ticket.generation,
            Some(prompt),
            existing,
        ) {
            self.fail_turn(thread_id, worker_ticket, error);
        }
    }
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn queue_entry_has_steer(thread: &Thread, entry: QueueEntryId) -> bool {
    thread
        .queue
        .iter()
        .find(|queued| queued.id == entry)
        .is_some_and(|queued| queued.steer.is_some())
}

pub(super) fn image_block(image: &Screenshot) -> ContentBlock {
    ContentBlock::Image(ImageContent::new(image.base64(), "image/png"))
}

pub(super) fn attachment_blocks(text: &str, attachments: &[Attachment]) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    let mut pending = String::new();
    for part in prompt_parts(text, attachments) {
        let next = match part {
            PromptPart::Text(text) => {
                pending.push_str(text);
                continue;
            }
            PromptPart::Attachment(item) => match &item.content {
                AttachmentContent::Text(text) => {
                    pending.push_str(text);
                    continue;
                }
                AttachmentContent::Image(image) => {
                    pending.push_str(&item.marker);
                    image_block(image)
                }
                AttachmentContent::File(path) => match url::Url::from_file_path(path) {
                    Ok(uri) => {
                        let mut link = ResourceLink::new(&item.marker, uri.as_str());
                        if let Some(mime) = file_content_type(path) {
                            link = link.mime_type(mime);
                        }
                        ContentBlock::ResourceLink(link)
                    }
                    Err(()) => {
                        pending.push_str(&path.to_string_lossy());
                        continue;
                    }
                },
            },
        };
        if !pending.is_empty() {
            blocks.push(ContentBlock::from(std::mem::take(&mut pending)));
        }
        blocks.push(next);
    }
    if !pending.is_empty() {
        blocks.push(ContentBlock::from(pending));
    }
    blocks
}

fn file_content_type(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settling_peer_receipt_advances_transcript_revision() {
        let directory = tempfile::tempdir().unwrap();
        let mut controller =
            Controller::load(None, Arc::new(|_| Err(agents::LaunchError::MissingCommand)));
        let sender = controller.create_thread(AgentId::OpenCode, directory.path());
        let recipient = controller.create_thread(AgentId::Codex, directory.path());
        controller
            .chat
            .add_peer_receipt(
                sender,
                "queued peer message".into(),
                PeerMessage {
                    id: "peer-event-test".into(),
                    direction: PeerDirection::Outgoing,
                    recipient_thread: recipient,
                    status: PeerStatus::Queued,
                    turn: None,
                    reason: None,
                },
            )
            .unwrap();

        let before = controller.transcript_content_revision(sender);
        controller.settle_peer_receipt(
            "peer-event-test",
            recipient,
            PeerStatus::Delivered,
            Some(crate::domain::TurnId::new(1)),
            None,
        );

        assert!(
            controller.transcript_content_revision(sender) > before,
            "settling the in-place receipt must trigger a transcript refresh"
        );
        controller.shutdown();
    }
}

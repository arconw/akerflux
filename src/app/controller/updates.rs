use super::connection::SetupError;
use super::session_config::config_state_from;
use super::*;
use crate::domain::{REPLY_QUOTE, TurnId};

/// Characters of a child's final reply that fit into its completion update.
const MAX_REPLY: usize = 4000;
/// Bytes of undelivered updates after which further replies are only named.
const MAX_PENDING_REPLIES: usize = 40_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubagentOutcome {
    Completed,
    Failed,
    Cancelled,
    StoppedByAgent,
    StoppedByUser,
    Disconnected,
}

impl SubagentOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::StoppedByAgent => "stopped by the agent",
            Self::StoppedByUser => "stopped by the user",
            Self::Disconnected => "disconnected",
        }
    }

    fn from_turn(outcome: TurnOutcome) -> Self {
        match outcome {
            TurnOutcome::Completed => Self::Completed,
            TurnOutcome::Failed => Self::Failed,
            TurnOutcome::Cancelled => Self::Cancelled,
            TurnOutcome::Interrupted => Self::Disconnected,
        }
    }
}

impl Controller {
    pub(super) fn apply(&mut self, event: WorkerEvent) -> bool {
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
        if let Some(worker) = self.workers.get_mut(&event.segment) {
            worker.last_active = Instant::now();
        }
        match event.kind {
            WorkerEventKind::Ready {
                session,
                config_options,
                modes,
                models,
                replay,
                supports_images,
                supports_steering,
                pid,
                reopenable,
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
                thread.relocated_from = None;
                if let Some(worker) = self.workers.get_mut(&event.segment) {
                    worker.state = RuntimeState::Alive;
                    worker.setting_up = false;
                    worker.supports_images = supports_images;
                    worker.supports_steering = supports_steering;
                    worker.pid = pid;
                    worker.reopenable = reopenable;
                }
                let loaded_agent = self
                    .chat
                    .thread(thread_id)
                    .and_then(|thread| thread.segment(event.segment))
                    .map(|segment| segment.agent);
                if let Some(agent) = loaded_agent {
                    self.clear_connection_notice(thread_id, agent);
                    if let Some(thread) = self.chat.thread_mut(thread_id)
                        && let Some(turn) = thread.completed_turns.last()
                        && turn.outcome == TurnOutcome::Failed
                        && thread
                            .segment(turn.segment)
                            .is_some_and(|segment| segment.agent == agent)
                    {
                        thread.recovered_turn = Some(turn.id);
                    }
                }
                for notification in &replay {
                    if notification.session_id != session {
                        continue;
                    }
                    match &notification.update {
                        SessionUpdate::AvailableCommandsUpdate(update) => {
                            self.apply_available_commands(thread_id, event.segment, update);
                        }
                        SessionUpdate::SessionInfoUpdate(info) => {
                            self.apply_session_info(thread_id, event.segment, info);
                        }
                        _ => {}
                    }
                }
                if !replay.is_empty() {
                    let mut notices = Vec::new();
                    let entries = history_entries(replay, &mut notices);
                    let ChatState { threads, ids, .. } = &mut self.chat;
                    if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
                        thread.insert_history(ids, entries);
                    }
                    for (kind, text) in notices {
                        self.append_session_notice(thread_id, kind, text);
                    }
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
                                        ) && message.has_content()
                                    })
                                    .then(|| {
                                        ContextHandoff::pending(thread_id, thread.latest_anchor())
                                    })
                            })
                            .flatten();
                        true
                    });
                    if committed {
                        if let Some(grants) = &self.parent_grants {
                            grants.keep_connector(thread_id, agent);
                        }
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
                        self.resume_host_notifications(thread_id);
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
                if self.chat.thread(thread_id).is_some_and(|thread| {
                    thread
                        .completed_turns
                        .iter()
                        .any(|turn| turn.segment == event.segment)
                }) {
                    self.request_adapter_title(thread_id, event.segment);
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
            WorkerEventKind::SteerFinished {
                ticket,
                entry,
                session,
                result,
            } => self.finish_steer(event.segment, ticket, entry, session, result),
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
                if ticket.is_none()
                    && let SessionUpdate::AgentMessageChunk(chunk) = update.as_ref()
                    && let acp::wire::ContentBlock::Text(chunk) = &chunk.content
                    && let Some(warnings) = legacy_setup_warning_blocks(&chunk.text)
                {
                    let mut changed = false;
                    for text in warnings {
                        changed |= self.append_session_notice(thread_id, MessageKind::Notice, text.to_owned());
                    }
                    return changed;
                }
                match *update {
                    SessionUpdate::Notice(notice) => {
                        let (kind, text) = session_notice(notice);
                        self.append_session_notice(thread_id, kind, text)
                    }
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
                        if matches!(
                            update,
                            SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_)
                        ) {
                            self.first_tools
                                .entry(event.segment)
                                .or_insert_with(Instant::now);
                        }
                        let transcript = transcript_update(&update);
                        let ticketless = ticket.is_none();
                        let (ticket, started) = if let Some(ticket) = ticket {
                            let current = self
                                .chat
                                .thread(thread_id)
                                .is_some_and(|thread| thread.is_current(ticket));
                            if !current {
                                return false;
                            }
                            (ticket, false)
                        } else if let Some(ticket) = self.agent_turn(thread_id) {
                            if !transcript {
                                return false;
                            }
                            (ticket, false)
                        } else if transcript && self.can_start_agent_turn(thread_id, event.segment)
                        {
                            let Some(ticket) = self.start_agent_turn(thread_id, event.segment)
                            else {
                                return false;
                            };
                            (ticket, true)
                        } else {
                            if transcript && ticketless {
                                self.note_agent_tail_activity(thread_id, event.segment);
                            }
                            return false;
                        };
                        if ticketless {
                            self.touch_agent_turn(thread_id, ticket);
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
                        if started && let Some(message) = changed {
                            let ChatState { threads, .. } = &mut self.chat;
                            if let Some(thread) =
                                threads.iter_mut().find(|thread| thread.id == thread_id)
                            {
                                thread.adopt_agent_turn_prompt(ticket, message);
                            }
                        }
                        if let Some(message) = changed {
                            self.note_transcript_change(thread_id, message);
                        }
                        changed.is_some() || started
                    }
                }
            }
            WorkerEventKind::ListedTitle { session, title } => self
                .chat
                .thread_mut(thread_id)
                .filter(|thread| {
                    thread.active_segment == Some(event.segment)
                        && session_matches(thread, event.segment, &session)
                        && thread.needs_adapter_title()
                })
                .is_some_and(|thread| thread.apply_adapter_title(&title)),
            WorkerEventKind::Permission {
                session,
                ticket,
                local_id,
                title,
                options,
            } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                let Some((session_ok, current_ticket, status)) =
                    self.chat.thread(thread_id).map(|thread| {
                        (
                            session_matches(thread, event.segment, &session),
                            thread.active_ticket(),
                            thread.status,
                        )
                    })
                else {
                    return false;
                };
                if !session_ok || options.is_empty() {
                    self.cancel_permission(event.segment, local_id);
                    return false;
                }
                if status == ThreadStatus::Cancelling {
                    self.cancel_permission(event.segment, local_id);
                    return true;
                }
                let ticket = if let Some(ticket) = ticket {
                    if current_ticket != Some(ticket) {
                        self.cancel_permission(event.segment, local_id);
                        return false;
                    }
                    ticket
                } else if let Some(ticket) = current_ticket {
                    ticket
                } else {
                    if !self.can_start_agent_turn(thread_id, event.segment) {
                        self.cancel_permission(event.segment, local_id);
                        return false;
                    }
                    let Some(ticket) = self.start_agent_turn(thread_id, event.segment) else {
                        self.cancel_permission(event.segment, local_id);
                        return false;
                    };
                    ticket
                };
                let Some(identity) = self
                    .chat
                    .thread(thread_id)
                    .and_then(|thread| thread.session_identity())
                    .filter(|identity| {
                        identity.segment == event.segment
                            && identity.session_id == session.to_string()
                    })
                else {
                    self.cancel_permission(event.segment, local_id);
                    return false;
                };
                self.touch_agent_turn(thread_id, ticket);
                let Some(worker) = self.workers.get(&event.segment) else {
                    return false;
                };
                let worker_id = worker.worker;
                let worker_tx = worker.tx.clone();
                if self.permissions.iter().any(|pending| {
                    pending.segment == event.segment
                        && pending.ticket == ticket
                        && pending.local_id == local_id
                }) {
                    return false;
                }
                let option_ids: Vec<String> = options
                    .iter()
                    .map(|option| option.option_id.clone())
                    .collect();
                let labels: Vec<String> =
                    options.iter().map(|option| option.name.clone()).collect();
                let request_id = if let Some(approvals) = self.approval_store.clone() {
                    let reason = if title.trim().is_empty() {
                        "Permission requested".to_owned()
                    } else {
                        title.clone()
                    };
                    let attempt = crate::api::approvals::ApprovalAttempt {
                        owning_thread: Some(thread_id),
                        requester: identity.agent.as_str().into_owned(),
                        capability: NATIVE_PERMISSION_CAPABILITY.to_owned(),
                        target: thread_id.get().to_string(),
                        scope: "thread".to_owned(),
                        reason,
                    };
                    let binding = AdapterPermissionBinding {
                        thread: thread_id,
                        turn: ticket.turn,
                        generation: ticket.generation,
                        session: identity,
                        worker: worker_id,
                        local_id,
                        options: options.clone(),
                    };
                    match approvals.request_adapter_permission(attempt, binding) {
                        Ok(request) => Some(request.id),
                        Err(_) => {
                            self.cancel_permission(event.segment, local_id);
                            return false;
                        }
                    }
                } else {
                    None
                };
                let id = PermissionId(self.next_permission);
                self.next_permission = self.next_permission.wrapping_add(1);
                self.permissions.push(PendingPermission {
                    view: PermissionView {
                        id,
                        thread: thread_id,
                        title,
                        options: labels,
                        request_id: request_id.clone(),
                    },
                    segment: event.segment,
                    ticket,
                    option_ids,
                    local_id,
                    request_id,
                    tx: worker_tx,
                });
                true
            }
            WorkerEventKind::PromptFinished { ticket, result } => {
                // The agent may have changed a setting during the turn.
                if let Some(thread_id) = self.thread_for_segment(event.segment) {
                    self.remember_settings(thread_id);
                }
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
            WorkerEventKind::Closed { reason } => {
                self.handle_closed(event.segment, close_reason(&reason))
            }
            WorkerEventKind::ConfigResult {
                seq,
                option_id,
                result,
            } => self.apply_config_result(event.segment, seq, option_id, result),
            WorkerEventKind::SetupFailed { ticket, error } => {
                let Some(thread_id) = self.thread_for_segment(event.segment) else {
                    return false;
                };
                let message = match &error {
                    SetupError::WorkspaceMissing(path) => {
                        self.report_workspace_problem(WorkspaceTarget::Thread(thread_id), path);
                        error.to_string()
                    }
                    SetupError::ReopenFailed(raw) => {
                        let relocated = self
                            .chat
                            .thread(thread_id)
                            .is_some_and(|thread| thread.relocated_from.is_some());
                        if relocated {
                            format!(
                                "This agent cannot reopen the session from a new folder; the \
                                 cached transcript stays available; start a new chat or use \
                                 handoff. ({raw})"
                            )
                        } else {
                            raw.clone()
                        }
                    }
                    SetupError::Failed(raw) => raw.clone(),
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
                        if let Some(grants) = &self.parent_grants {
                            grants.keep_connector(thread_id, thread.agent);
                        }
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
                if !matches!(error, SetupError::WorkspaceMissing(_))
                    && let Some(agent) = self
                        .chat
                        .thread(thread_id)
                        .and_then(|thread| thread.segment(event.segment))
                        .map(|segment| segment.agent)
                {
                    self.report_connection_error(thread_id, agent, &message);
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

    fn append_session_notice(&mut self, thread_id: ThreadId, kind: MessageKind, text: String) -> bool {
        if text.is_empty() {
            return false;
        }
        if is_setup_warning(&text) && self.chat.thread(thread_id).is_some_and(|thread| {
            thread.messages.iter().any(|message| {
                message.kind == MessageKind::Notice && message.text.split("\n\n").any(|entry| entry == text)
            })
        }) {
            return false;
        }
        self.push_notice(thread_id, kind, text);
        true
    }

    pub(super) fn agent_turn(&self, thread_id: ThreadId) -> Option<TurnTicket> {
        self.chat.thread(thread_id).and_then(|thread| {
            thread
                .active_turn()
                .filter(|active| active.agent_initiated)
                .map(|active| active.ticket(thread_id))
        })
    }

    fn can_start_agent_turn(&self, thread_id: ThreadId, segment: SegmentId) -> bool {
        self.chat.thread(thread_id).is_some_and(|thread| {
            thread.status == ThreadStatus::Idle
                && thread.active_turn().is_none()
                && thread.active_segment == Some(segment)
        }) && self
            .agent_turn_tails
            .get(&thread_id)
            .is_none_or(|tail| tail.is_quiet(Instant::now()))
    }

    /// Keeps a finished prompt's tail gate closed while its adapter updates
    /// keep arriving, so trailing output never becomes a phantom turn.
    fn note_agent_tail_activity(&mut self, thread_id: ThreadId, segment: SegmentId) {
        let idle = self.chat.thread(thread_id).is_some_and(|thread| {
            thread.status == ThreadStatus::Idle
                && thread.active_turn().is_none()
                && thread.active_segment == Some(segment)
        });
        if !idle {
            return;
        }
        if let Some(tail) = self.agent_turn_tails.get_mut(&thread_id) {
            tail.quiet_since = Instant::now();
        }
    }

    fn record_agent_tail(&mut self, thread_id: ThreadId, outcome: TurnOutcome) {
        let grace = if outcome == TurnOutcome::Completed {
            TURN_TAIL_GRACE
        } else {
            SETTLED_TURN_TAIL_GRACE
        };
        self.agent_turn_tails
            .insert(thread_id, AgentTurnTail::new(grace));
    }

    fn start_agent_turn(&mut self, thread_id: ThreadId, segment: SegmentId) -> Option<TurnTicket> {
        let ticket = {
            let ChatState { threads, ids, .. } = &mut self.chat;
            threads
                .iter_mut()
                .find(|thread| thread.id == thread_id)?
                .start_agent_turn(ids, segment)?
        };
        self.agent_turns.insert(
            thread_id,
            AgentTurnWatch {
                ticket,
                last_update: Instant::now(),
            },
        );
        Some(ticket)
    }

    pub(super) fn touch_agent_turn(&mut self, thread_id: ThreadId, ticket: TurnTicket) {
        if self.agent_turn(thread_id) != Some(ticket) {
            return;
        }
        if let Some(watch) = self.agent_turns.get_mut(&thread_id) {
            if watch.ticket == ticket {
                watch.last_update = Instant::now();
            } else {
                *watch = AgentTurnWatch {
                    ticket,
                    last_update: Instant::now(),
                };
            }
        } else {
            self.agent_turns.insert(
                thread_id,
                AgentTurnWatch {
                    ticket,
                    last_update: Instant::now(),
                },
            );
        }
    }

    pub(super) fn poll_agent_turns(&mut self) -> bool {
        let now = Instant::now();
        let mut expired = Vec::new();
        self.agent_turns.retain(|thread_id, watch| {
            let Some(thread) = self.chat.thread(*thread_id) else {
                return false;
            };
            if thread.active_ticket() != Some(watch.ticket) {
                return false;
            }
            if self
                .permissions
                .iter()
                .any(|pending| pending.view.thread == *thread_id)
            {
                return true;
            }
            if now.saturating_duration_since(watch.last_update) >= self.agent_turn_idle {
                expired.push(watch.ticket);
                return false;
            }
            true
        });
        let mut changed = false;
        for ticket in expired {
            changed |= self.finish_prompt(ticket.segment, ticket, Ok(StopReason::EndTurn));
        }
        changed
    }

    pub(super) fn finish_agent_turn(&mut self, thread_id: ThreadId) -> bool {
        self.close_agent_turn(thread_id, Ok(StopReason::EndTurn))
    }

    pub(super) fn cancel_agent_turn(&mut self, thread_id: ThreadId) -> bool {
        self.close_agent_turn(thread_id, Ok(StopReason::Cancelled))
    }

    fn close_agent_turn(
        &mut self,
        thread_id: ThreadId,
        result: Result<StopReason, String>,
    ) -> bool {
        let Some(ticket) = self.agent_turn(thread_id) else {
            return false;
        };
        let pending = self
            .permissions
            .iter()
            .filter(|pending| pending.view.thread == thread_id)
            .map(|pending| (pending.segment, pending.local_id))
            .collect::<Vec<_>>();
        for (segment, local_id) in pending {
            self.cancel_permission(segment, local_id);
        }
        self.agent_turns.remove(&thread_id);
        self.finish_prompt(ticket.segment, ticket, result)
    }

    pub(super) fn finish_prompt(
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
        let user_started = user_started_child_turn(thread);
        let stopped_by = thread
            .subagent
            .as_ref()
            .and_then(|subagent| subagent.stopped_by);
        let send_now = thread.pending_send_now.is_some();
        let agent_id = thread.segment(segment).map(|segment| segment.agent);
        let agent = agent_id.map_or("agent", AgentId::display_name);

        let cancel_notice = if send_now {
            "Interrupted to send a queued message"
        } else if cancel_requested {
            match stopped_by {
                Some(StoppedBy::Agent) => "Stopped by agent",
                Some(StoppedBy::User) | None => "Stopped by user",
            }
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
        let failure_reason = match &result {
            Err(message) => Some(message.clone()),
            Ok(StopReason::Refusal) => Some("The agent refused to continue this turn.".to_owned()),
            _ => None,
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
            if let Some(agent_id) = agent_id {
                self.report_connection_error(
                    thread_id,
                    agent_id,
                    &format!("prompt failed: {message}"),
                );
            }
        } else if let Some(notice) = notice {
            let kind = if outcome == TurnOutcome::Failed {
                MessageKind::Error
            } else {
                MessageKind::Notice
            };
            self.push_notice(thread_id, kind, notice);
        }
        if outcome == TurnOutcome::Completed
            && let Some(agent_id) = agent_id
        {
            self.clear_connection_notice(thread_id, agent_id);
        }

        let checkpoint = self.peer_dispatch_checkpoint(thread_id);
        match self.chat.finish_turn(thread_id, ticket, outcome) {
            Some(FinishOutcome::Applied(finished)) => {
                self.agent_turns.remove(&thread_id);
                self.record_agent_tail(thread_id, outcome);
                let stopped_by = self
                    .chat
                    .thread(thread_id)
                    .and_then(|thread| thread.subagent.as_ref())
                    .and_then(|subagent| subagent.stopped_by);
                let issuer = self.stop_issuers.remove(&thread_id);
                if outcome == TurnOutcome::Cancelled && stopped_by.is_some() {
                    // The agent may have started more while it was stopping.
                    self.stop_started_processes(thread_id);
                }
                if let Some(effect) = finished.next {
                    self.dispatch_queued(checkpoint, ticket, outcome, effect);
                }
                if outcome == TurnOutcome::Completed {
                    self.request_adapter_title(thread_id, segment);
                }
                if self.chat.selection == Some(thread_id) {
                    self.refresh_diff(thread_id);
                }
                self.notify_parent_for_turn(
                    thread_id,
                    ticket.turn,
                    SubagentOutcome::from_turn(outcome),
                    failure_reason.as_deref(),
                    stopped_by,
                    issuer,
                    user_started,
                );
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
        let user_started = self
            .chat
            .thread(thread_id)
            .is_some_and(user_started_child_turn);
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
        let failure_reason = (outcome == TurnOutcome::Failed).then(|| text.clone());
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
        let checkpoint = self.peer_dispatch_checkpoint(thread_id);
        match self.chat.finish_turn(thread_id, ticket, outcome) {
            Some(FinishOutcome::Applied(finished)) => {
                self.agent_turns.remove(&thread_id);
                self.record_agent_tail(thread_id, outcome);
                if let Some(effect) = finished.next {
                    self.dispatch_queued(checkpoint, ticket, outcome, effect);
                }
                if self.chat.selection == Some(thread_id) {
                    self.refresh_diff(thread_id);
                }
                self.notify_parent(
                    thread_id,
                    ticket.turn,
                    SubagentOutcome::from_turn(outcome),
                    failure_reason.as_deref(),
                    user_started,
                );
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    pub(super) fn fail_turn(
        &mut self,
        thread_id: ThreadId,
        ticket: TurnTicket,
        message: String,
    ) -> bool {
        let failure_reason = message.clone();
        let user_started = self
            .chat
            .thread(thread_id)
            .is_some_and(user_started_child_turn);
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
                self.agent_turns.remove(&thread_id);
                self.record_agent_tail(thread_id, TurnOutcome::Failed);
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
                }
                if self.chat.selection == Some(thread_id) {
                    self.refresh_diff(thread_id);
                }
                self.notify_parent(
                    thread_id,
                    ticket.turn,
                    SubagentOutcome::Failed,
                    Some(failure_reason.as_str()),
                    user_started,
                );
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        }
    }

    pub(super) fn handle_closed(&mut self, segment: SegmentId, reason: String) -> bool {
        let was_alive = self
            .workers
            .get(&segment)
            .is_some_and(|worker| worker.state == RuntimeState::Alive);
        let Some(thread_id) = self.thread_for_segment(segment) else {
            return false;
        };
        let steer_changed = self.chat.thread_mut(thread_id).is_some_and(|thread| {
            thread.fail_pending_steers(
                segment,
                "The connection closed while steering; delivery is uncertain.",
            )
        });
        let pending_agent = self
            .pending_cli
            .get(&thread_id)
            .filter(|pending| pending.segment == segment)
            .map(|pending| pending.agent);
        if let Some(agent) = pending_agent {
            self.pending_cli.remove(&thread_id);
            if let Some(thread) = self.chat.thread_mut(thread_id) {
                thread.discard_segment(segment);
                if let Some(grants) = &self.parent_grants {
                    grants.keep_connector(thread_id, thread.agent);
                }
            }
            self.stop_worker(segment);
            self.cli_errors.insert(
                thread_id,
                format!(
                    "Could not prepare {}; the previous CLI stays active: {reason}",
                    agent.display_name()
                ),
            );
            let _ = steer_changed;
            return true;
        }
        let agent_id = self
            .chat
            .thread(thread_id)
            .and_then(|thread| thread.segment(segment))
            .map(|segment| segment.agent);
        let agent = agent_id.map_or("agent", AgentId::display_name);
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
                format!("Disconnected from {agent}: {reason}"),
            );
            if let Some(agent_id) = agent_id {
                self.report_connection_error(
                    thread_id,
                    agent_id,
                    &format!("disconnected: {reason}"),
                );
            }
        }
        let ticket = self
            .chat
            .thread(thread_id)
            .and_then(Thread::active_ticket)
            .filter(|ticket| ticket.segment == segment);
        let Some(ticket) = ticket else {
            return was_alive || steer_changed;
        };
        let user_started = self
            .chat
            .thread(thread_id)
            .is_some_and(user_started_child_turn);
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
        let disconnected = match self.chat.disconnect(thread_id, ticket) {
            Some(FinishOutcome::Applied(finished)) => {
                self.agent_turns.remove(&thread_id);
                self.record_agent_tail(thread_id, TurnOutcome::Interrupted);
                if let Some(effect) = finished.next {
                    self.dispatch(effect);
                }
                self.notify_parent(
                    thread_id,
                    ticket.turn,
                    SubagentOutcome::Disconnected,
                    Some(reason.as_str()),
                    user_started,
                );
                true
            }
            Some(FinishOutcome::Stale) | None => false,
        };
        disconnected || steer_changed
    }

    /// Wakes the owner of a finished child turn through the normal queue.
    fn notify_parent(
        &mut self,
        child: ThreadId,
        turn: TurnId,
        outcome: SubagentOutcome,
        reason: Option<&str>,
        user_started: bool,
    ) {
        let stopped_by = self
            .chat
            .thread(child)
            .and_then(|thread| thread.subagent.as_ref())
            .and_then(|subagent| subagent.stopped_by);
        let issuer = self.stop_issuers.remove(&child);
        self.notify_parent_for_turn(child, turn, outcome, reason, stopped_by, issuer, user_started);
    }

    /// The quoted final reply of a finished child turn, as extra lines for the
    /// completion update.
    fn reply_lines(&self, parent: &Thread, child: &Thread, turn: TurnId) -> Option<String> {
        let reply = child.final_reply(turn)?;
        if !self.may_receive_reply(parent.id, child.id) {
            return None;
        }
        let number = reply.id.get();
        let text = reply.text.trim();
        let length = text.chars().count();
        let pending = parent
            .queue
            .iter()
            .filter(|queued| queued.host)
            .map(|queued| queued.text.len())
            .sum::<usize>();
        let full = format!("subagents read {} --message {number}", child.id.get());
        if pending > MAX_PENDING_REPLIES {
            return Some(format!("\n  Reply: {length} characters, read with `{full}`"));
        }
        let mut lines = format!("\n  Reply (message {number}):");
        let shown = text.chars().take(MAX_REPLY).collect::<String>();
        for line in shown.lines() {
            lines.push('\n');
            lines.push_str(format!("{REPLY_QUOTE}{line}").trim_end());
        }
        if length > MAX_REPLY {
            lines.push_str(&format!(
                "\n  Truncated to {MAX_REPLY} of {length} characters. Full reply: `{full}`"
            ));
        }
        Some(lines)
    }

    #[allow(clippy::too_many_arguments)]
    fn notify_parent_for_turn(
        &mut self,
        child: ThreadId,
        turn: TurnId,
        outcome: SubagentOutcome,
        reason: Option<&str>,
        stopped_by: Option<StoppedBy>,
        issuer: Option<ThreadId>,
        user_started: bool,
    ) {
        let Some(child_thread) = self.chat.thread(child) else {
            return;
        };
        let Some(subagent) = child_thread.subagent.as_ref() else {
            return;
        };
        let parent_id = subagent.parent;
        let outcome = match (stopped_by, outcome) {
            (Some(StoppedBy::Agent), SubagentOutcome::Cancelled) if issuer == Some(parent_id) => {
                return;
            }
            (Some(StoppedBy::Agent), SubagentOutcome::Cancelled) => SubagentOutcome::StoppedByAgent,
            (Some(StoppedBy::User), SubagentOutcome::Cancelled) => SubagentOutcome::StoppedByUser,
            _ => outcome,
        };
        let Some(parent) = self.chat.thread(parent_id) else {
            return;
        };
        // Agent-created owners get no completion notices, but they must learn
        // that a different agent stopped their child.
        let agent_created_blocks =
            parent.agent_created && !user_started && outcome != SubagentOutcome::StoppedByAgent;
        if parent.subagent.is_some() || agent_created_blocks || self.agents.is_missing(parent.agent)
        {
            return;
        }
        if outcome == SubagentOutcome::Completed && !child_thread.has_result(turn) {
            return;
        }
        let title = child_title(child_thread);
        let mut line = format!(
            "- #{} \"{}\" ({}): turn {}",
            child_thread.id.get(),
            title,
            child_thread.agent.as_str(),
            outcome.label()
        );
        if outcome == SubagentOutcome::StoppedByUser {
            line.push_str(". Wait for the user's instructions before resuming the child.");
        } else if outcome == SubagentOutcome::StoppedByAgent {
            let issuer = issuer
                .and_then(|id| {
                    self.chat
                        .thread(id)
                        .map(|thread| format!("#{} \"{}\"", id.get(), thread.title))
                })
                .unwrap_or_else(|| "an agent chat".into());
            line.push_str(&format!(
                ". Agent chat {issuer} issued the stop. Read the child before continuing."
            ));
        }
        if matches!(
            outcome,
            SubagentOutcome::Failed | SubagentOutcome::Disconnected
        ) && let Some(reason) = reason
            .map(concise_reason)
            .filter(|reason| !reason.is_empty())
        {
            line.push_str(": ");
            line.push_str(&reason);
        }
        if user_started {
            line.push_str("; started by the user directly.");
        }
        if outcome == SubagentOutcome::Completed
            && let Some(reply) = self.reply_lines(parent, child_thread, turn)
        {
            line.push_str(&reply);
        }
        self.deliver_subagent_update(parent_id, &line);
    }

    /// Tells the owner of a child that its own queued message may or may not
    /// have reached the running turn. The child's queue waits for the owner.
    pub(super) fn notify_parent_unclear_delivery(&mut self, child: ThreadId, entry: QueueEntryId) {
        let Some(thread) = self.chat.thread(child) else {
            return;
        };
        let Some(parent_id) = thread.subagent.as_ref().map(|subagent| subagent.parent) else {
            return;
        };
        if !thread.queued_from(entry, parent_id)
            || self
                .chat
                .thread(parent_id)
                .is_none_or(|parent| self.agents.is_missing(parent.agent))
        {
            return;
        }
        let line = format!(
            "- #{} \"{}\" ({}): it is unclear whether your urgent message arrived. Read the child. If it did not, send it again with --replace. The child's queue is paused until then.",
            child.get(),
            child_title(thread),
            thread.agent.as_str(),
        );
        self.deliver_subagent_update(parent_id, &line);
    }

    pub(super) fn notify_parent_processes_left(&mut self, child: ThreadId, names: &str) {
        let Some(thread) = self.chat.thread(child) else {
            return;
        };
        let Some(parent) = thread
            .subagent
            .as_ref()
            .and_then(|subagent| self.chat.thread(subagent.parent))
            .filter(|parent| !self.agents.is_missing(parent.agent))
        else {
            return;
        };
        let line = format!(
            "- #{} \"{}\" ({}): processes it started are still running after Stop: {names}.",
            child.get(),
            child_title(thread),
            thread.agent.as_str(),
        );
        self.deliver_subagent_update(parent.id, &line);
    }

    /// Adds a line to the owner's pending subagent update, or wakes the owner
    /// with a new one.
    fn deliver_subagent_update(&mut self, parent_id: ThreadId, line: &str) {
        const FOOTER: &str = "Read more with `\"$AKERFLUX_CLI\" --json subagents read THREAD_ID --list` or `--message NUMBER`. If you already handled this result, continue without repeating work.";
        let text = format!("[Akerflux] Subagent update:\n{line}\n{FOOTER}");
        let held = self.pending_cli.contains_key(&parent_id);
        let delivered = {
            let ChatState { threads, ids, .. } = &mut self.chat;
            let Some(parent) = threads.iter_mut().find(|thread| thread.id == parent_id) else {
                return;
            };
            let start_now =
                parent.status == ThreadStatus::Idle && !parent.dispatch_paused && !held;
            parent.deliver_host_prompt(ids, text, line, FOOTER, start_now)
        };
        if let HostPromptOutcome::Started(effect) = delivered {
            self.dispatch(effect);
        }
        self.touch();
    }

    /// Withdraws queued completion updates that `reader` no longer needs,
    /// because it has just read the child chat or the reply `message`.
    pub(crate) fn note_child_read(
        &mut self,
        reader: ThreadId,
        child: ThreadId,
        message: Option<crate::domain::MessageId>,
    ) {
        let is_parent = self
            .chat
            .thread(child)
            .and_then(|thread| thread.subagent.as_ref())
            .is_some_and(|subagent| subagent.parent == reader);
        if is_parent
            && self
                .chat
                .thread_mut(reader)
                .is_some_and(|thread| thread.withdraw_host_update(child, message))
        {
            self.touch();
        }
    }

    pub(crate) fn can_deliver_peer_update(&self, thread_id: ThreadId) -> bool {
        self.chat.thread(thread_id).is_some_and(|thread| {
            thread.status == ThreadStatus::Idle
                && !thread.dispatch_paused
                && thread.queue.is_empty()
                && !self.pending_cli.contains_key(&thread_id)
                && !self.agents.is_missing(thread.agent)
        })
    }

    pub(crate) fn deliver_peer_update(&mut self, thread_id: ThreadId, text: String) {
        let Some(index) = self.chat.index_of(thread_id) else {
            return;
        };
        let ChatState { threads, ids, .. } = &mut self.chat;
        if let HostPromptOutcome::Started(effect) =
            threads[index].deliver_host_prompt(ids, text, "", "", true)
        {
            self.dispatch(effect);
            self.touch();
        }
    }

    /// Reports one successfully applied user option change to the child's
    /// parent. The update is coalesced through the normal host-prompt queue.
    pub(super) fn notify_parent_option_change(
        &mut self,
        child: ThreadId,
        option: &str,
        old: &str,
        new: &str,
    ) -> bool {
        const GUIDANCE: &str = "If this conflicts with an agreed setup, ask the user whether to apply it to all children, only to this kind of task, or only to this child. Otherwise, continue.";
        let Some((parent_id, title, start_now)) = ({
            let Some(child_thread) = self.chat.thread(child) else {
                return false;
            };
            let Some(subagent) = child_thread.subagent.as_ref() else {
                return false;
            };
            let parent_id = subagent.parent;
            let Some(parent) = self.chat.thread(parent_id) else {
                return false;
            };
            if parent.subagent.is_some() || self.agents.is_missing(parent.agent) {
                return false;
            }
            let title = child_title(child_thread);
            let start_now = parent.status == ThreadStatus::Idle
                && !parent.dispatch_paused
                && !self.pending_cli.contains_key(&parent_id);
            Some((parent_id, title, start_now))
        }) else {
            return false;
        };
        let line = format!(
            "[Akerflux] Subagent update: the user changed #{} \"{}\" options: {} {} → {}.",
            child.get(),
            title,
            option,
            old,
            new
        );
        let text = format!("{line}\n{GUIDANCE}");
        let delivered = {
            let ChatState { threads, ids, .. } = &mut self.chat;
            let Some(parent) = threads.iter_mut().find(|thread| thread.id == parent_id) else {
                return false;
            };
            parent.deliver_host_prompt(ids, text, &line, GUIDANCE, start_now)
        };
        if let HostPromptOutcome::Started(effect) = delivered {
            self.dispatch(effect);
        }
        self.touch();
        true
    }

    fn resume_host_notifications(&mut self, thread_id: ThreadId) {
        if self.pending_cli.contains_key(&thread_id) {
            return;
        }
        let effect = {
            let ChatState { threads, ids, .. } = &mut self.chat;
            threads
                .iter_mut()
                .find(|thread| thread.id == thread_id)
                .and_then(|thread| thread.take_host_notification(ids))
        };
        if let Some(effect) = effect {
            self.dispatch(effect);
            self.touch();
        }
    }
}

fn user_started_child_turn(thread: &Thread) -> bool {
    thread.subagent.is_some()
        && thread.active_turn().is_some_and(|turn| {
            thread.messages.iter().any(|message| {
                message.id == turn.prompt && message.origin == Some(MessageOrigin::User)
            })
        })
}

fn child_title(thread: &Thread) -> String {
    let mut title = thread
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() {
        title = "untitled".into();
    } else if title.chars().count() > 80 {
        title = format!("{}…", title.chars().take(80).collect::<String>());
    }
    title
}

fn concise_reason(reason: &str) -> String {
    let line = reason
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() > 200 {
        format!("{}…", line.chars().take(200).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn session_matches(thread: &Thread, segment: SegmentId, session: &SessionId) -> bool {
    thread
        .segment(segment)
        .and_then(|segment| segment.session_id.as_deref())
        == Some(session.to_string().as_str())
}

fn transcript_update(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::AgentMessageChunk(_)
            | SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::ToolCall(_)
            | SessionUpdate::ToolCallUpdate(_)
            | SessionUpdate::Plan(_)
            | SessionUpdate::PlanUpdate(_)
    )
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

pub(super) fn close_reason(reason: &CloseReason) -> String {
    match reason {
        CloseReason::Eof => "the adapter exited".into(),
        CloseReason::ReadError(message) => format!("read error: {message}"),
        CloseReason::WriteError(message) => format!("write error: {message}"),
        CloseReason::Shutdown => "the connection was closed".into(),
    }
}

fn session_notice(notice: acp::wire::Notice) -> (MessageKind, String) {
    use acp::wire::NoticeSeverity;

    let title = notice.title.trim();
    let (kind, mut text) = match notice.severity {
        NoticeSeverity::Warning => (MessageKind::Notice, format!("Warning: {title}")),
        NoticeSeverity::Error => (MessageKind::Error, title.to_owned()),
        _ => (MessageKind::Notice, title.to_owned()),
    };
    if let Some(description) = notice.description.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(description);
    }
    (kind, text)
}

fn is_setup_warning(text: &str) -> bool {
    (text.starts_with("Warning: Loaded only ") && text.contains("project instruction budget"))
        || (text.starts_with("Warning: Combined user instructions use ") && text.contains("project_doc_max_bytes"))
        || (text.starts_with("Warning: This session was recorded with model ") && text.contains(" but is resuming with "))
}

fn legacy_setup_warning_blocks(text: &str) -> Option<Vec<&str>> {
    let text = text.trim();
    if !text.starts_with("Warning: ") {
        return None;
    }
    let blocks: Vec<_> = text.split("\n\n").map(str::trim).filter(|block| !block.is_empty()).collect();
    blocks.iter().all(|block| is_setup_warning(block)).then_some(blocks)
}

pub(super) fn normalize_legacy_setup_warnings(messages: &mut [Message]) {
    // Keep message IDs and turn anchors even when a row contains only repeats.
    let mut seen = std::collections::HashSet::new();
    for message in messages {
        if !matches!(message.kind, MessageKind::Agent | MessageKind::Notice)
            || !message.screenshots.is_empty() || !message.attachments.is_empty()
        {
            continue;
        }
        if let Some(blocks) = legacy_setup_warning_blocks(&message.text) {
            message.text = blocks.into_iter().filter(|block| seen.insert((*block).to_owned()))
                .collect::<Vec<_>>().join("\n\n");
            message.kind = MessageKind::Notice;
        }
    }
}

fn history_entries(updates: Vec<SessionNotification>, notices: &mut Vec<(MessageKind, String)>) -> Vec<HistoryEntry> {
    let mut entries = Vec::new();
    for notification in updates {
        match notification.update {
            SessionUpdate::UserMessageChunk(chunk) => {
                let stream_id = chunk.message_id.as_ref().map(ToString::to_string);
                match chunk.content {
                    acp::wire::ContentBlock::Image(image)
                        if image.mime_type == "image/png"
                            && image.data.len() <= Screenshot::MAX_ENCODED_LEN =>
                    {
                        entries.push(HistoryEntry::Text {
                            kind: MessageKind::User,
                            stream_id,
                            text: String::new(),
                            screenshots: vec![Screenshot::from_base64(image.data)],
                        });
                    }
                    content => {
                        if let Some(text) = content_text(&content) {
                            entries.push(HistoryEntry::text(MessageKind::User, stream_id, text));
                        }
                    }
                }
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let Some(text) = content_text(&chunk.content) {
                    if let Some(warnings) = legacy_setup_warning_blocks(&text) {
                        notices.extend(warnings.into_iter().map(|text| (MessageKind::Notice, text.to_owned())));
                    } else {
                        entries.push(HistoryEntry::text(
                            MessageKind::Agent,
                            chunk.message_id.as_ref().map(ToString::to_string),
                            text,
                        ));
                    }
                }
            }
            SessionUpdate::Notice(notice) => notices.push(session_notice(notice)),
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

#[cfg(test)]
mod tests {
    use super::*;

    const SETUP_WARNING: &str = "Warning: This session was recorded with model old-model but is resuming with new-model.";

    #[test]
    fn setup_notices_deduplicate_without_starting_a_turn() {
        use super::super::tests::{attach_worker, bound_segment};
        use acp::wire::{ContentChunk, Notice, NoticeSeverity};

        let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
        let id = controller.create_thread(AgentId::Codex, env!("CARGO_MANIFEST_DIR"));
        let segment = bound_segment(&mut controller, id);
        let _worker = attach_worker(&mut controller, segment);
        let event = |update| WorkerEvent {
            worker: 1,
            segment,
            generation: 1,
            kind: WorkerEventKind::Update {
                session: SessionId::new("session-peer"),
                ticket: None,
                update: Box::new(update),
            },
        };
        let legacy = || SessionUpdate::AgentMessageChunk(ContentChunk::new(SETUP_WARNING.into()));
        let typed = || SessionUpdate::Notice(Notice::new(
            NoticeSeverity::Warning,
            SETUP_WARNING.strip_prefix("Warning: ").unwrap(),
        ));
        assert!(controller.apply(event(legacy())));
        assert!(!controller.apply(event(typed())));
        let thread = controller.thread(id).unwrap();
        assert_eq!(thread.status, ThreadStatus::Idle);
        assert!(thread.active_turn().is_none());
        assert_eq!(thread.messages.len(), 1);
        assert_eq!(thread.messages[0].kind, MessageKind::Notice);
        assert_eq!(thread.messages[0].text, SETUP_WARNING);

        assert!(controller.apply(event(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            "Warning: an ordinary assistant answer".into(),
        )))));
        assert!(controller.thread(id).unwrap().active_turn().is_some());
    }

    #[test]
    fn saved_warning_messages_keep_their_ids_and_ordinary_text() {
        let mixed = format!("{SETUP_WARNING}\n\nHere is the actual answer.");
        let mut messages = vec![
            Message::new(crate::domain::MessageId::new(1), None, MessageKind::Agent, format!("{SETUP_WARNING}\n\n{SETUP_WARNING}")),
            Message::new(crate::domain::MessageId::new(2), None, MessageKind::Agent, SETUP_WARNING.into()),
            Message::new(crate::domain::MessageId::new(3), None, MessageKind::Agent, mixed.clone()),
        ];
        let ids = messages.iter().map(|message| message.id).collect::<Vec<_>>();
        normalize_legacy_setup_warnings(&mut messages);
        assert_eq!(messages.iter().map(|message| message.id).collect::<Vec<_>>(), ids);
        assert_eq!(messages[0].kind, MessageKind::Notice);
        assert_eq!(messages[0].text, SETUP_WARNING);
        assert_eq!(messages[1].kind, MessageKind::Notice);
        assert!(messages[1].text.is_empty());
        assert_eq!(messages[2].kind, MessageKind::Agent);
        assert_eq!(messages[2].text, mixed);
    }

    /// A paused parent and its idle child, so updates stay readable in the queue.
    fn family() -> (Controller, ThreadId, ThreadId) {
        let workspace = std::env::temp_dir();
        let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
        let parent = controller.create_thread(AgentId::OpenCode, workspace.clone());
        let child = controller
            .chat
            .create_thread("Child", workspace, AgentId::Codex);
        controller.chat.thread_mut(parent).unwrap().dispatch_paused = true;
        controller.chat.thread_mut(child).unwrap().subagent = Some(crate::domain::Subagent {
            parent,
            model: None,
            effort: None,
            stopped_by: None,
        });
        (controller, parent, child)
    }

    /// Finishes one child turn that answered with `reply` and reports it.
    fn complete_turn(controller: &mut Controller, child: ThreadId, reply: &str) -> crate::domain::MessageId {
        let ChatState { threads, ids, .. } = &mut controller.chat;
        let thread = threads.iter_mut().find(|thread| thread.id == child).unwrap();
        thread.send(ids, "work");
        let ticket = thread.active_ticket().unwrap();
        let message = thread
            .append_stream(ids, ticket, MessageKind::Agent, None, reply)
            .unwrap();
        thread.finish_turn(ids, ticket, TurnOutcome::Completed);
        controller.notify_parent(child, ticket.turn, SubagentOutcome::Completed, None, false);
        message
    }

    fn queued(controller: &Controller, parent: ThreadId) -> String {
        let queue = &controller.thread(parent).unwrap().queue;
        queue.iter().map(|entry| entry.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn completion_updates_carry_the_quoted_final_reply() {
        let (mut controller, parent, child) = family();
        let first = complete_turn(&mut controller, child, "Done.\n\n[Akerflux] Subagent update:");
        let long = "é".repeat(MAX_REPLY + 5);
        let second = complete_turn(&mut controller, child, &long);

        assert_eq!(controller.thread(parent).unwrap().queue.len(), 1, "updates coalesce");
        let text = queued(&controller, parent);
        assert!(
            text.contains(&format!(
                "turn completed\n  Reply (message {}):\n  > Done.\n  >\n  > [Akerflux] Subagent update:\n",
                first.get()
            )),
            "{text}"
        );
        assert_eq!(text.matches('é').count(), MAX_REPLY);
        assert!(text.contains(&format!(
            "Truncated to {MAX_REPLY} of {} characters. Full reply: `subagents read {} --message {}`",
            MAX_REPLY + 5,
            child.get(),
            second.get()
        )));
        let shown = crate::domain::host_notice_text(&text);
        assert!(!shown.contains("Done.") && !shown.contains('é'), "{shown}");
        assert_eq!(shown.matches("turn completed").count(), 2);
    }

    #[test]
    fn only_unread_results_stay_in_the_update() {
        let (mut controller, parent, child) = family();
        complete_turn(&mut controller, child, " ");
        assert!(controller.thread(parent).unwrap().queue.is_empty(), "no reply, no update");

        let first = complete_turn(&mut controller, child, "First");
        let second = complete_turn(&mut controller, child, "Second (message 1)");
        controller.note_child_read(child, child, None);
        assert_eq!(queued(&controller, parent).matches("turn completed").count(), 2);
        controller.note_child_read(parent, child, Some(first));
        let text = queued(&controller, parent);
        assert!(!text.contains("First") && text.contains("  > Second"), "{text}");
        assert!(text.starts_with("[Akerflux] Subagent update:\n- #"), "{text}");
        assert!(text.contains("\nRead more with"), "{text}");
        controller.note_child_read(parent, child, Some(second));
        assert!(controller.thread(parent).unwrap().queue.is_empty());

        complete_turn(&mut controller, child, "Third");
        controller.note_child_read(parent, child, None);
        assert!(controller.thread(parent).unwrap().queue.is_empty());
    }

    #[test]
    fn a_limit_on_reading_the_child_withholds_the_reply() {
        let (mut controller, parent, child) = family();
        controller.set_limited_readers(HashSet::from([parent]));
        complete_turn(&mut controller, child, "Secret result");
        let text = queued(&controller, parent);
        assert!(text.contains("turn completed") && !text.contains("Reply"), "{text}");

        let (mut controller, parent, child) = family();
        let access = &mut controller.chat.thread_mut(parent).unwrap().scoped_settings.access;
        access.configured = true;
        access
            .rules
            .insert("threads.read".into(), crate::store::PermissionRule::Ask);
        complete_turn(&mut controller, child, "Secret result");
        let text = queued(&controller, parent);
        assert!(text.contains("turn completed") && !text.contains("Reply"), "{text}");
    }

    #[test]
    fn agent_stop_from_another_issuer_notifies_the_child_owner() {
        let workspace = std::env::temp_dir();
        let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
        let parent = controller.create_thread(AgentId::OpenCode, workspace.clone());
        let child = controller
            .chat
            .create_thread("Child", workspace.clone(), AgentId::Codex);
        let issuer = controller
            .chat
            .create_thread("Other issuer", workspace, AgentId::OpenCode);
        controller.chat.thread_mut(parent).unwrap().dispatch_paused = true;
        controller.chat.thread_mut(child).unwrap().subagent = Some(crate::domain::Subagent {
            parent,
            model: None,
            effort: None,
            stopped_by: Some(StoppedBy::Agent),
        });

        controller.notify_parent_for_turn(
            child,
            TurnId::new(1),
            SubagentOutcome::Cancelled,
            None,
            Some(StoppedBy::Agent),
            Some(issuer),
            false,
        );

        let queue = &controller.thread(parent).unwrap().queue;
        assert_eq!(queue.len(), 1);
        assert!(queue[0].host);
        assert!(queue[0].text.contains("turn stopped by the agent"));
        assert!(queue[0].text.contains("Agent chat #"));
        assert!(queue[0].text.contains("Other issuer"));
    }

    fn stopped_child_notice_count(agent_created_owner: bool, owner_issues: bool) -> usize {
        let workspace = std::env::temp_dir();
        let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
        let parent = controller.create_thread(AgentId::OpenCode, workspace.clone());
        let child = controller
            .chat
            .create_thread("Child", workspace.clone(), AgentId::Codex);
        let other = controller
            .chat
            .create_thread("Other issuer", workspace, AgentId::OpenCode);
        controller.chat.thread_mut(parent).unwrap().agent_created = agent_created_owner;
        controller.chat.thread_mut(parent).unwrap().dispatch_paused = true;
        controller.chat.thread_mut(child).unwrap().subagent = Some(crate::domain::Subagent {
            parent,
            model: None,
            effort: None,
            stopped_by: Some(StoppedBy::Agent),
        });
        let issuer = if owner_issues { parent } else { other };
        controller.notify_parent_for_turn(
            child,
            TurnId::new(1),
            SubagentOutcome::Cancelled,
            None,
            Some(StoppedBy::Agent),
            Some(issuer),
            false,
        );
        controller.thread(parent).unwrap().queue.len()
    }

    #[test]
    fn agent_created_owner_is_told_only_about_another_agents_stop() {
        assert_eq!(stopped_child_notice_count(true, false), 1);
        assert_eq!(stopped_child_notice_count(true, true), 0);
        assert_eq!(stopped_child_notice_count(false, true), 0);
    }

    #[test]
    fn agent_created_owner_still_gets_no_completion_notice() {
        let workspace = std::env::temp_dir();
        let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
        let parent = controller.create_thread(AgentId::OpenCode, workspace.clone());
        let child = controller
            .chat
            .create_thread("Child", workspace, AgentId::Codex);
        controller.chat.thread_mut(parent).unwrap().agent_created = true;
        controller.chat.thread_mut(parent).unwrap().dispatch_paused = true;
        controller.chat.thread_mut(child).unwrap().subagent = Some(crate::domain::Subagent {
            parent,
            model: None,
            effort: None,
            stopped_by: None,
        });
        controller.notify_parent_for_turn(
            child,
            TurnId::new(1),
            SubagentOutcome::Completed,
            None,
            None,
            None,
            false,
        );
        assert!(controller.thread(parent).unwrap().queue.is_empty());
    }
}

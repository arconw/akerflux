use super::session_config::config_state_from;
use super::*;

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
        match event.kind {
            WorkerEventKind::Ready {
                session,
                config_options,
                modes,
                models,
                replay,
                supports_images,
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
                    worker.supports_images = supports_images;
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
                    let entries = history_entries(replay);
                    let ChatState { threads, ids, .. } = &mut self.chat;
                    if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
                        thread.insert_history(ids, entries);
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
            WorkerEventKind::Closed { reason } => {
                self.handle_closed(event.segment, close_reason(&reason))
            }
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
                if outcome == TurnOutcome::Completed {
                    self.request_adapter_title(thread_id, segment);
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

    pub(super) fn fail_turn(
        &mut self,
        thread_id: ThreadId,
        ticket: TurnTicket,
        message: String,
    ) -> bool {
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

    pub(super) fn handle_closed(&mut self, segment: SegmentId, reason: String) -> bool {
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
                format!("Disconnected from {agent}: {reason}"),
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

fn history_entries(updates: Vec<SessionNotification>) -> Vec<HistoryEntry> {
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

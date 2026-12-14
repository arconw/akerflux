use super::*;

impl Controller {
    /// The shared send operation used by the desktop and the local API. It runs
    /// the deterministic `threads.send` pre-action hooks before any domain or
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
        self.send_prompt(id, text, screenshots, Vec::new(), false)
    }

    pub(crate) fn send_with_attachments(
        &mut self,
        id: ThreadId,
        text: String,
        mut attachments: Vec<Attachment>,
    ) -> Result<bool, SendRejection> {
        attachments.retain(|item| item.is_in(&text));
        attachments.sort_by_key(|item| text.find(&item.marker));
        self.send_prompt(id, text, Vec::new(), attachments, false)
    }

    /// Sends a prompt on the parent's behalf. Automatic dispatch resumes, so a
    /// prompt sent while the child is stopping runs once that stop resolves.
    pub fn send_subagent(&mut self, id: ThreadId, text: String) -> Result<bool, SendRejection> {
        self.send_prompt(id, text, Vec::new(), Vec::new(), true)
    }

    fn send_prompt(
        &mut self,
        id: ThreadId,
        text: String,
        screenshots: Vec<Screenshot>,
        attachments: Vec<Attachment>,
        from_parent: bool,
    ) -> Result<bool, SendRejection> {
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
        let hook_input = {
            let thread = self.chat.thread(id).ok_or(SendRejection::Rejected)?;
            if thread.subagent.is_some() && !from_parent {
                return Err(SendRejection::Rejected);
            }
            if self.agents.is_missing(thread.agent) {
                return Err(SendRejection::MissingConnector);
            }
            let hook_text = if attachments.is_empty() {
                std::borrow::Cow::Borrowed(text.as_str())
            } else {
                expanded_text(&text, &attachments, false).into()
            };
            let preview = hook_text.chars().take(4096).collect::<String>();
            let truncated = preview.len() < hook_text.len();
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
                "text_truncated": truncated,
                "screenshot_count": image_count,
                "attachment_count": attachments.len()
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
        let resume_paused_idle_queue = self
            .chat
            .thread(id)
            .is_some_and(|thread| thread.status == ThreadStatus::Idle);
        self.finish_agent_turn(id);
        let Some(outcome) =
            self.chat
                .send_prompt(id, text, screenshots, attachments, resume_paused_idle_queue)
        else {
            return Err(SendRejection::Rejected);
        };
        if let Some(thread) = self.chat.thread_mut(id)
            && from_parent
        {
            thread.dispatch_paused = false;
        }
        if let SendOutcome::Started(effect) = outcome {
            self.dispatch(effect);
        }
        self.touch();
        Ok(true)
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
        self.stop_turn(id, StoppedBy::User, None)
    }

    /// Cancels one child's turn at the parent's request. The child stays alive
    /// and the parent is not notified.
    pub(crate) fn stop_subagent(&mut self, id: ThreadId, issuer: ThreadId) -> bool {
        self.stop_turn(id, StoppedBy::Agent, Some(issuer))
    }

    fn stop_turn(&mut self, id: ThreadId, by: StoppedBy, issuer: Option<ThreadId>) -> bool {
        let agent_turn = self.agent_turn(id).is_some();
        let parent_has_children = by == StoppedBy::User
            && self.chat.threads.iter().any(|thread| {
                thread
                    .subagent
                    .as_ref()
                    .is_some_and(|child| child.parent == id)
            });
        let stopped = if let Some(StopOutcome::Cancel(effect)) = self.chat.stop(id) {
            if let Some(child) = self
                .chat
                .thread_mut(id)
                .and_then(|thread| thread.subagent.as_mut())
            {
                child.stopped_by = Some(by);
            }
            if let Some(issuer) = issuer {
                self.stop_issuers.insert(id, issuer);
            } else {
                self.stop_issuers.remove(&id);
            }
            if parent_has_children && let Some(thread) = self.chat.thread_mut(id) {
                // A pending user message may still be steered after Stop,
                // while child notices remain paused until a later Send.
                thread.dispatch_paused = true;
            }
            self.dispatch(effect);
            true
        } else {
            false
        };
        if agent_turn {
            self.cancel_agent_turn(id);
        }
        if stopped || agent_turn {
            self.touch();
        }
        stopped || agent_turn
    }

    pub fn send_now(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        if self
            .chat
            .thread(id)
            .is_some_and(|thread| self.agents.is_missing(thread.agent))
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

    pub fn remove_queue(&mut self, id: ThreadId, entry: QueueEntryId) -> bool {
        if self.chat.remove_queue(id, entry).is_none() {
            return false;
        }
        self.touch();
        true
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

        let mut prompt = WorkerPrompt {
            ticket,
            text,
            screenshots,
            attachments,
            handoff,
        };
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
        if !keep_binding && let Some(thread) = self.chat.thread_mut(thread_id) {
            thread.unbind_session(ticket.segment);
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

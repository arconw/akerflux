//! Thread selection, bindings, titles, and forks.

use super::*;

impl Controller {
    /// A display state that combines the turn status with the live connection.
    #[must_use]
    pub fn thread_state(&self, id: ThreadId) -> &'static str {
        let Some(thread) = self.chat.thread(id) else {
            return "idle";
        };
        if thread.subagent.as_ref().is_some_and(|child| child.stopped) {
            return "stopped";
        }
        match thread.status {
            ThreadStatus::Running => "running",
            ThreadStatus::Cancelling => "cancelling",
            ThreadStatus::Idle => {
                if self.agents.is_missing(thread.agent) {
                    return "disconnected";
                }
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
        let id = self
            .chat
            .create_thread(Thread::DEFAULT_TITLE, workspace, agent);
        self.chat.select(id);
        self.refresh_diff(id);
        self.touch();
        id
    }

    pub(crate) fn set_parent_grants(&mut self, grants: crate::api::grants::ParentGrants) {
        self.parent_grants = Some(grants);
    }

    pub(crate) fn mark_agent_created(&mut self, id: ThreadId) {
        if let Some(thread) = self.chat.thread_mut(id) {
            thread.agent_created = true;
        }
    }

    pub(crate) fn create_subagent(
        &mut self,
        parent: ThreadId,
        agent: AgentId,
        title: &str,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<ThreadId, String> {
        let root = self
            .thread(parent)
            .filter(|thread| {
                !thread.agent_created
                    && thread.subagent.is_none()
                    && thread.status != ThreadStatus::Cancelling
            })
            .ok_or_else(|| "The parent chat is unavailable.".to_owned())?;
        let limit = self.policy.max_subagents;
        let children = self
            .chat
            .threads
            .iter()
            .filter(|thread| {
                thread
                    .subagent
                    .as_ref()
                    .is_some_and(|child| child.parent == parent)
            })
            .count();
        if children >= limit {
            return Err(format!(
                "This chat already has {children} subagents (limit {limit}). Delete finished subagents with `subagents delete` before creating more."
            ));
        }
        if !self.agents.get(agent).is_some_and(AgentSetting::is_enabled) {
            return Err("Choose an enabled connector from the subagent connector list.".into());
        }
        let workspace = root.workspace.clone();
        let id = self.chat.ids.thread();
        let mut thread = Thread::new(id, title, workspace, agent);
        thread.title_edited = true;
        thread.agent_created = true;
        thread.subagent = Some(crate::domain::Subagent {
            parent,
            model,
            effort,
            stopped: false,
        });
        self.chat.threads.insert(0, thread);
        if let Err(error) = self.connect(id) {
            self.delete(id);
            return Err(error);
        }
        self.touch();
        Ok(id)
    }

    pub(super) fn stop_subagents(&mut self, parent: ThreadId) -> bool {
        let mut stopped = Vec::new();
        for thread in &mut self.chat.threads {
            if let Some(child) = thread.subagent.as_mut()
                && child.parent == parent
                && !child.stopped
            {
                child.stopped = true;
                thread.pending_send_now = None;
                thread.dispatch_paused = true;
                stopped.push(thread.active_segment);
            }
        }
        for &segment in stopped.iter().flatten() {
            self.handle_closed(segment, "the parent chat stopped".into());
            self.stop_worker(segment);
        }
        !stopped.is_empty()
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
        let title = (!title.trim().is_empty() && title != thread.title).then_some(title);
        if thread.agent == agent {
            if let Some(title) = title {
                self.rename(id, title);
            }
            self.cli_errors.remove(&id);
            return Ok(());
        }
        self.change_cli_with_title(id, agent, carry_context, title)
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
        if !self.agents.available_for_new(agent) {
            return Err("The ACP connector is unavailable for new sessions.".into());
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
                if let Some(grants) = &self.parent_grants {
                    grants.keep_connector(id, thread.agent);
                }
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
        if thread.subagent.as_ref().is_some_and(|child| child.stopped) {
            return Err("The subagent chat was stopped.".into());
        }
        if self.agents.is_missing(thread.agent) {
            return Err(LaunchError::MissingConnector.to_string());
        }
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
            if self.agents.is_missing(thread.agent) {
                return Err(LaunchError::MissingConnector.to_string());
            }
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

    pub fn set_default_agent_launch_env(&mut self, env: Vec<(String, String)>) {
        self.launch_env_defaults = env
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
    }

    pub(super) fn agent_launch_env(
        &self,
        agent: AgentId,
    ) -> impl Iterator<Item = (OsString, OsString)> + '_ {
        self.launch_env_defaults
            .iter()
            .chain(self.launch_env.get(&agent).into_iter().flatten())
            .cloned()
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
        if self.agents.is_missing(agent)
            || source.agent != agent && !self.agents.available_for_new(agent)
        {
            return Err("The ACP connector is unavailable for new sessions.".into());
        }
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
        let selected = self.chat.selection == Some(id);
        let Some(removed) = self.chat.remove_thread(id) else {
            return false;
        };
        if selected && let Some(child) = &removed.subagent {
            self.chat.select(child.parent);
        }
        if let Some(grants) = &self.parent_grants {
            grants.remove(id);
        }
        let children = self
            .threads()
            .iter()
            .filter(|thread| {
                thread
                    .subagent
                    .as_ref()
                    .is_some_and(|child| child.parent == id)
            })
            .map(|thread| thread.id)
            .collect::<Vec<_>>();
        for child in children {
            self.delete(child);
        }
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
}

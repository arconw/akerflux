//! Thread selection, bindings, titles, and forks.

use super::*;
use crate::api::approvals::{ApprovalGrantStatus, ApprovalStatus, LiveSessionState};
use crate::store::PermissionRule;

/// The operations that let a parent read a child's transcript.
pub(crate) const READ_ACTIONS: [&str; 2] = ["threads.read", "subagents.read"];

impl Controller {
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
                if thread.completed_turns.last().is_some_and(|turn| {
                    turn.outcome == TurnOutcome::Failed && thread.recovered_turn != Some(turn.id)
                }) {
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

    /// Attaches the approval store. A reopened chat first settles deletions
    /// whose chat commit was durable before their grants were invalidated. A
    /// failure stays blocked until the next deletion retries it.
    pub(crate) fn set_approval_store(&mut self, approvals: crate::api::approvals::ApprovalStore) {
        self.approval_store = Some(approvals);
        if self.store.is_some() {
            let _ = self.settle_pending_deletions();
        }
        let _ = self.settle_session_identities();
        self.refresh_approval_pins();
    }

    pub(crate) fn set_limited_readers(&mut self, chats: HashSet<ThreadId>) {
        self.limited_readers = chats;
    }

    /// Whether a completion update may carry the child's reply. It is part of
    /// the delegation, so only an explicit limit on reading withholds it: an
    /// Ask or Block rule of the parent, or a denied or revoked read request.
    pub(super) fn may_receive_reply(&self, parent: ThreadId, child: ThreadId) -> bool {
        let configured = self
            .chat
            .thread(parent)
            .is_some_and(|chat| chat.scoped_settings.access.configured);
        if !configured && self.limited_readers.contains(&parent) {
            return false;
        }
        if READ_ACTIONS.iter().any(|action| {
            matches!(
                self.inherited_access_rule(parent, action),
                PermissionRule::Ask | PermissionRule::Block
            )
        }) {
            return false;
        }
        let target = child.get().to_string();
        !self.approval_store.as_ref().is_some_and(|approvals| {
            approvals
                .requests()
                .iter()
                .rfind(|request| {
                    request.owning_thread == Some(parent)
                        && request.capability == "threads.read"
                        && request.target == target
                })
                .is_some_and(|request| {
                    request.status == ApprovalStatus::Denied
                        || request.grant_status == Some(ApprovalGrantStatus::Revoked)
                })
        })
    }

    /// The chat's effective session for a live-session target.
    pub(crate) fn live_session_state(&self, thread: ThreadId) -> LiveSessionState {
        match self.chat.thread(thread) {
            None => LiveSessionState::Absent,
            Some(thread) => thread
                .session_identity()
                .map_or(LiveSessionState::Unbound, LiveSessionState::Bound),
        }
    }

    /// Ends live-session grants whose captured session the chat no longer
    /// holds. Runs after controller updates and before each API call, so the
    /// owner sees the audit before any retry. A session change is written to
    /// the chat before any grant ends, so a restart never finds an audited
    /// invalidation for a session the chat still holds. If that write fails,
    /// the affected grants are fenced and the next call reports `store_error`.
    pub(crate) fn settle_session_identities(&mut self) -> Result<(), String> {
        let Some(approvals) = self.approval_store.clone() else {
            return Ok(());
        };
        if self.startup_error.is_some() {
            return Ok(());
        }
        if approvals.session_change_pending(|thread| self.live_session_state(thread)) {
            if let Err(error) = self.persist_now() {
                approvals.fence_session_changes(|thread| self.live_session_state(thread));
                return Err(error);
            }
        }
        approvals
            .settle_live_sessions(|thread| self.live_session_state(thread))
            .map_err(|error| error.to_string())
    }

    pub(crate) fn mark_agent_created(&mut self, id: ThreadId) {
        if let Some(thread) = self.chat.thread_mut(id) {
            thread.agent_created = true;
        }
    }

    /// Creates a child chat for `parent`. The API checks the caller first.
    pub fn create_subagent(
        &mut self,
        parent: ThreadId,
        agent: AgentId,
        title: &str,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<ThreadId, String> {
        self.create_configured_subagent(parent, agent, title, model, effort, Default::default())
    }

    pub(crate) fn create_configured_subagent(
        &mut self,
        parent: ThreadId,
        agent: AgentId,
        title: &str,
        model: Option<String>,
        effort: Option<String>,
        settings: crate::store::ScopedSettings,
    ) -> Result<ThreadId, String> {
        let Some(root) = self.thread(parent) else {
            return Err("The parent chat is unavailable.".into());
        };
        if root.subagent.is_some() {
            return Err("A subchat cannot create a subagent.".into());
        }
        if root.status == ThreadStatus::Cancelling {
            return Err("The parent chat is unavailable.".into());
        }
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
        thread.scoped_settings = settings;
        thread.title_edited = true;
        thread.agent_created = true;
        thread.subagent = Some(crate::domain::Subagent {
            parent,
            model,
            effort,
            stopped_by: None,
        });
        self.chat.threads.insert(0, thread);
        if let Err(error) = self.connect(id) {
            self.delete(id);
            return Err(error);
        }
        self.touch();
        Ok(id)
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
        let mut created = false;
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
                thread.set_session_replacement(segment, true);
            }
            segment
        } else {
            created = true;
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
                if created {
                    if thread.active_segment == Some(segment) {
                        thread.active_segment = None;
                    }
                    thread.discard_segment(segment);
                } else {
                    thread.set_session_replacement(segment, false);
                }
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
        if let Some(thread) = self.chat.thread_mut(id) {
            thread.set_session_replacement(segment, false);
        }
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
        self.delete_checked(id).unwrap_or(false)
    }

    /// Deletes a thread and its child chats. Queued peer drops and the removal
    /// are committed before workers stop. A store failure restores the chat and
    /// the grants staged for it.
    pub(crate) fn delete_checked(&mut self, id: ThreadId) -> Result<bool, String> {
        Ok(matches!(
            self.delete_recoverable(id, DeleteCut::Run)?,
            DeleteOutcome::Removed
        ))
    }

    /// Settles chat deletions whose grants are not yet invalidated. The chat is
    /// authoritative only when it was loaded without a startup error.
    pub(super) fn settle_pending_deletions(&self) -> Result<(), String> {
        let Some(approvals) = &self.approval_store else {
            return Ok(());
        };
        if self.startup_error.is_some() {
            return Ok(());
        }
        approvals
            .settle_pending_deletions(|target| {
                self.chat
                    .threads
                    .iter()
                    .any(|thread| thread.id.get().to_string() == target)
            })
            .map_err(|error| error.to_string())
    }

    /// Commit order for a deletion: prepare any approval record, commit the chat
    /// removal before side effects, then settle the grants. A crash after each
    /// step is recovered by `settle_pending_deletions` when the store is reopened.
    pub(super) fn delete_recoverable(
        &mut self,
        id: ThreadId,
        cut: DeleteCut,
    ) -> Result<DeleteOutcome, String> {
        #[cfg(not(test))]
        let _ = cut;
        self.settle_pending_deletions()?;
        if self.chat.thread(id).is_none() {
            return Ok(DeleteOutcome::Absent);
        }
        let subtree = self.deletion_subtree(id);
        let approvals = self.approval_store.clone();
        let grants = approvals
            .as_ref()
            .is_some_and(|approvals| approvals.has_active_target_grants(&subtree));
        let pending = match &approvals {
            Some(approvals) if grants => Some(
                approvals
                    .prepare_target_deletion(&subtree)
                    .map_err(|error| error.to_string())?,
            ),
            _ => None,
        };
        #[cfg(test)]
        if cut == DeleteCut::AfterPrepare {
            return Ok(DeleteOutcome::Interrupted);
        }
        let started = subtree
            .iter()
            .map(|thread| (*thread, self.started_processes(*thread)))
            .collect::<Vec<_>>();
        let saved = self.chat.clone();
        for thread in &subtree {
            self.drop_undelivered_peer_entries(*thread, "deleted", false, None);
        }
        let mut removed = Vec::with_capacity(subtree.len());
        for thread in subtree {
            let selected = self.chat.selection == Some(thread);
            let Some(thread_removed) = self.chat.remove_thread(thread) else {
                continue;
            };
            if selected && let Some(child) = &thread_removed.subagent {
                self.chat.select(child.parent);
            }
            removed.push((thread, thread_removed));
        }
        if let Err(error) = self.commit_or_restore(saved) {
            return Err(cancel_pending_deletion(approvals.as_ref(), pending, error));
        }
        #[cfg(test)]
        if cut == DeleteCut::AfterChatCommit {
            return Ok(DeleteOutcome::Interrupted);
        }
        for (id, removed) in removed {
            self.release_deleted_thread(id, removed);
        }
        for (id, processes) in started {
            self.stop_processes(id, processes);
            self.stopped_processes.remove(&id);
        }
        if let Some(selected) = self.chat.selection {
            self.refresh_diff(selected);
        }
        self.touch();
        self.settle_pending_deletions()?;
        Ok(DeleteOutcome::Removed)
    }

    /// The thread and its child chats, breadth first.
    fn deletion_subtree(&self, id: ThreadId) -> Vec<ThreadId> {
        let mut subtree = vec![id];
        let mut next = 0;
        while next < subtree.len() {
            let parent = subtree[next];
            subtree.extend(
                self.chat
                    .threads
                    .iter()
                    .filter(|thread| {
                        thread
                            .subagent
                            .as_ref()
                            .is_some_and(|child| child.parent == parent)
                    })
                    .map(|thread| thread.id),
            );
            next += 1;
        }
        subtree
    }

    /// Tears down runtime state for a thread already removed from the chat.
    fn release_deleted_thread(&mut self, id: ThreadId, removed: crate::domain::Thread) {
        if let Some(grants) = &self.parent_grants {
            grants.remove(id);
        }
        for segment in &removed.segments {
            if let Some(worker) = self.workers.remove(&segment.id) {
                worker.stop.store(true, Ordering::SeqCst);
                let _ = worker.tx.send(WorkerCommand::Shutdown);
            }
        }
        self.permissions.retain(|pending| pending.view.thread != id);
        self.pending_cli.remove(&id);
        self.stop_issuers.remove(&id);
        self.cli_errors.remove(&id);
        self.connection_notices.remove(&id);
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
    }
}

/// Where a deletion stops. Production always runs to completion. Tests stop at
/// a commit boundary and reopen the persisted files, as a crash would leave them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeleteCut {
    Run,
    #[cfg(test)]
    AfterPrepare,
    #[cfg(test)]
    AfterChatCommit,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeleteOutcome {
    Absent,
    Removed,
    #[cfg(test)]
    Interrupted,
}

/// Removes the record for a deletion whose chat commit failed. A failure here is
/// reported with the chat error, and the record is reconciled on reopen.
fn cancel_pending_deletion(
    approvals: Option<&crate::api::approvals::ApprovalStore>,
    pending: Option<Vec<String>>,
    error: String,
) -> String {
    match (approvals, pending) {
        (Some(approvals), Some(targets)) => match approvals.cancel_target_deletion(&targets) {
            Ok(()) => error,
            Err(restore) => format!("{error}; approval state could not be restored: {restore}"),
        },
        _ => error,
    }
}

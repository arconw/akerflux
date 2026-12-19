use super::*;
use std::collections::HashSet;

impl Controller {
    const BOUNDED_IMPORT_MAX_PAGES: usize = 32;
    const BOUNDED_IMPORT_TIMEOUT: Duration = Duration::from_secs(8);
    const OBSERVED_IMPORT_RECENT_LIMIT: usize = 512;

    /// The owner's manual import picker state.
    #[must_use]
    pub fn import_state(&self) -> &ImportState {
        &self.import
    }

    #[cfg(test)]
    pub(crate) fn set_import_state_for_test(&mut self, state: ImportState) {
        self.import = state;
    }

    pub(crate) fn chat_import_state(&self, key: &ImportCallerKey) -> Option<&ImportState> {
        self.chat_imports.get(key).map(|listing| &listing.state)
    }

    pub(crate) fn chat_import_states(
        &self,
    ) -> impl Iterator<Item = (&ImportCallerKey, &ImportState)> {
        self.chat_imports
            .iter()
            .map(|(key, listing)| (key, &listing.state))
    }

    /// Returns only an exact row retained outside transient picker state.
    pub(crate) fn observed_import_session(
        &self,
        agent: AgentId,
        session_id: &str,
        canonical_workspace: &Path,
    ) -> Option<ImportSession> {
        let key = ImportSessionKey {
            agent,
            session_id: session_id.to_owned(),
            workspace: canonical_workspace.to_path_buf(),
        };
        self.observed_imports.get(&key).cloned()
    }

    /// Picker state is transient; this lookup is for authorized, in-scope
    /// resolution after the decision gate has already completed.
    pub(crate) fn live_import_session(
        &self,
        agent: AgentId,
        session_id: &str,
        canonical_workspace: &Path,
    ) -> Option<ImportSession> {
        let key = ImportSessionKey {
            agent,
            session_id: session_id.to_owned(),
            workspace: canonical_workspace.to_path_buf(),
        };
        std::iter::once(&self.import)
            .chain(self.chat_imports.values().map(|listing| &listing.state))
            .flat_map(|state| state.sessions.iter())
            .find(|session| ImportSessionKey::from(*session) == key)
            .cloned()
    }

    fn compute_approval_pinned_session_keys(&self) -> HashSet<ImportSessionKey> {
        let Some(approvals) = &self.approval_store else {
            return HashSet::new();
        };
        let mut pinned = HashSet::new();
        for request in approvals.requests() {
            if request.capability != "sessions.resolve" {
                continue;
            }
            let Some((connector, session_id)) = request.target.split_once(':') else {
                continue;
            };
            let Some(agent) = AgentId::parse(connector) else {
                continue;
            };
            let Some(workspace) = request
                .scope
                .strip_prefix("workspace:")
                .and_then(|path| canonical_workspace(Path::new(path)))
            else {
                continue;
            };
            let needs_observation = if request.status
                == crate::api::approvals::ApprovalStatus::Pending
            {
                true
            } else if request.status == crate::api::approvals::ApprovalStatus::Approved
                && request.grant_status == Some(crate::api::approvals::ApprovalGrantStatus::Active)
                && approvals.approved_record_is_consistent(&request)
            {
                match approvals.session_binding(&request.id) {
                    Some(crate::api::approvals::SessionApprovalBinding::Unavailable) => true,
                    Some(crate::api::approvals::SessionApprovalBinding::Resolved {
                        canonical_workspace,
                        metadata,
                        ..
                    }) => metadata.is_none() || canonical_workspace != workspace,
                    None => false,
                }
            } else {
                false
            };
            if needs_observation {
                pinned.insert(ImportSessionKey {
                    agent,
                    session_id: session_id.to_owned(),
                    workspace,
                });
            }
        }
        pinned
    }

    /// Record canonical adapter rows from an accepted page; picker state never
    /// calls this path.
    fn record_import_observations(&mut self, sessions: &[ImportSession]) {
        for session in sessions {
            let key = ImportSessionKey::from(session);
            self.observed_imports.insert(key.clone(), session.clone());
            self.observed_import_order.retain(|recent| recent != &key);
            if !self.approval_pinned_imports.contains(&key) {
                self.observed_import_order.push_back(key);
            }
        }
        self.evict_unpinned_import_observations();
    }

    fn evict_unpinned_import_observations(&mut self) {
        while self.observed_import_order.len() > Self::OBSERVED_IMPORT_RECENT_LIMIT {
            let Some(key) = self.observed_import_order.pop_front() else {
                break;
            };
            if !self.approval_pinned_imports.contains(&key) {
                self.observed_imports.remove(&key);
            }
        }
    }

    pub(crate) fn prune_observed_imports(&mut self) {
        self.refresh_approval_pins();
    }

    pub(crate) fn refresh_approval_pins(&mut self) {
        // Re-index only observations already captured by apply_import. This
        // must never copy rows from a live picker into the evidence store.
        let next = self.compute_approval_pinned_session_keys();
        let previous = std::mem::replace(&mut self.approval_pinned_imports, next);
        let newly_unpinned = previous
            .difference(&self.approval_pinned_imports)
            .filter(|key| self.observed_imports.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in newly_unpinned {
            self.observed_import_order.retain(|recent| recent != &key);
            self.observed_import_order.push_back(key);
        }
        self.observed_import_order.retain(|key| {
            !self.approval_pinned_imports.contains(key) && self.observed_imports.contains_key(key)
        });
        self.evict_unpinned_import_observations();
    }

    /// Starts listing sessions from an enabled adapter. The previous listing
    /// generation is stopped, and late results are fenced by generation.
    pub fn start_import(&mut self, agent: AgentId) -> bool {
        self.start_import_in(agent, None)
    }

    pub fn start_import_in(&mut self, agent: AgentId, workspace: Option<PathBuf>) -> bool {
        self.start_import_with_paging(agent, workspace, ImportPaging::Manual)
    }

    /// Starts a complete, bounded session listing on the import worker.
    /// The caller can keep polling the controller while pages arrive.
    pub fn start_import_bounded(&mut self, agent: AgentId) -> bool {
        self.start_import_with_paging(
            agent,
            None,
            ImportPaging::Bounded {
                max_pages: Self::BOUNDED_IMPORT_MAX_PAGES,
                timeout: Self::BOUNDED_IMPORT_TIMEOUT,
            },
        )
    }

    fn start_import_with_paging(
        &mut self,
        agent: AgentId,
        workspace: Option<PathBuf>,
        paging: ImportPaging,
    ) -> bool {
        self.refresh_approval_pins();
        self.stop_import_worker();
        self.import = ImportState::default();
        self.import_view = ImportIndexView::default();
        self.import_batch = Default::default();
        if !self.agents.available_for_new(agent) {
            self.import = ImportState {
                agent: Some(agent),
                error: Some(format!(
                    "Enable {} in Settings before importing its sessions.",
                    self.agents.name(agent)
                )),
                ..ImportState::default()
            };
            return false;
        }
        let listing_id = match Self::new_listing_id() {
            Ok(id) => id,
            Err(error) => {
                self.import = ImportState {
                    agent: Some(agent),
                    error: Some(error),
                    ..ImportState::default()
                };
                return false;
            }
        };
        match self.spawn_import(ImportOwner::Owner, agent, workspace, paging) {
            Ok(worker) => {
                self.import_worker = Some(worker);
                self.import = ImportState {
                    agent: Some(agent),
                    listing_id: Some(listing_id),
                    loading: true,
                    ..ImportState::default()
                };
                true
            }
            Err(error) => {
                self.import = ImportState {
                    agent: Some(agent),
                    error: Some(error),
                    ..ImportState::default()
                };
                false
            }
        }
    }

    /// Starts or joins the bounded listing owned by one authenticated chat
    /// credential. Replacing it leaves every other caller and the owner picker
    /// untouched.
    pub(crate) fn start_chat_import_bounded(
        &mut self,
        key: ImportCallerKey,
        agent: AgentId,
    ) -> bool {
        if self.chat_imports.get(&key).is_some_and(|listing| {
            listing.state.loading
                && listing.state.listing_id.is_some()
                && !listing.view.retired
                && listing.state.agent == Some(agent)
                && listing.worker.as_ref().is_some_and(|worker| {
                    worker.agent == agent && matches!(worker.paging, ImportPaging::Bounded { .. })
                })
        }) {
            return false;
        }
        self.close_chat_import(&key);
        if !self.agents.available_for_new(agent) {
            self.chat_imports.insert(
                key,
                ChatImportListing {
                    state: ImportState {
                        agent: Some(agent),
                        error: Some(format!(
                            "Enable {} in Settings before importing its sessions.",
                            self.agents.name(agent)
                        )),
                        ..ImportState::default()
                    },
                    worker: None,
                    view: ImportIndexView::default(),
                },
            );
            return false;
        }
        let listing_id = match Self::new_listing_id() {
            Ok(id) => id,
            Err(error) => {
                self.chat_imports.insert(
                    key,
                    ChatImportListing {
                        state: ImportState {
                            agent: Some(agent),
                            error: Some(error),
                            ..ImportState::default()
                        },
                        worker: None,
                        view: ImportIndexView::default(),
                    },
                );
                return false;
            }
        };
        let paging = ImportPaging::Bounded {
            max_pages: Self::BOUNDED_IMPORT_MAX_PAGES,
            timeout: Self::BOUNDED_IMPORT_TIMEOUT,
        };
        match self.spawn_import(ImportOwner::Chat(key.clone()), agent, None, paging) {
            Ok(worker) => {
                self.chat_imports.insert(
                    key,
                    ChatImportListing {
                        state: ImportState {
                            agent: Some(agent),
                            listing_id: Some(listing_id),
                            loading: true,
                            ..ImportState::default()
                        },
                        worker: Some(worker),
                        view: ImportIndexView::default(),
                    },
                );
                true
            }
            Err(error) => {
                self.chat_imports.insert(
                    key,
                    ChatImportListing {
                        state: ImportState {
                            agent: Some(agent),
                            error: Some(error),
                            ..ImportState::default()
                        },
                        worker: None,
                        view: ImportIndexView::default(),
                    },
                );
                false
            }
        }
    }

    fn spawn_import(
        &mut self,
        owner: ImportOwner,
        agent: AgentId,
        workspace: Option<PathBuf>,
        paging: ImportPaging,
    ) -> Result<ImportHandle, String> {
        let generation = self.next_import;
        self.next_import = self.next_import.wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        let events = self.imports_tx.clone();
        let launch = self.launch.clone();
        let job = ImportJob {
            owner,
            agent,
            workspace,
            generation,
            launch,
            commands: rx,
            events,
            paging,
        };
        let join = thread::Builder::new()
            .name(format!("akerflux-import-{}", agent.as_str()))
            .spawn(move || import_main(job))
            .map_err(|error| format!("Could not start the import job: {error}"))?;
        drop(join);
        Ok(ImportHandle {
            generation,
            agent,
            paging,
            tx,
        })
    }

    fn new_listing_id() -> Result<String, String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|error| format!("Could not create a session listing ID: {error}"))?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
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

    pub(crate) fn issue_import_listing(
        &mut self,
        owner: &ImportOwner,
        visible: &[ImportSession],
    ) -> Option<String> {
        let (state, view) = self.import_view_mut(owner)?;
        let listing_id = state.listing_id.clone()?;
        let keys = visible
            .iter()
            .map(ImportSessionKey::from)
            .collect::<Vec<_>>();
        if view.issued.len() > keys.len()
            || !view
                .issued
                .iter()
                .zip(&keys)
                .all(|(issued, current)| issued == current)
        {
            state.listing_id = None;
            view.retired = true;
            return None;
        }
        view.issued = keys;
        Some(listing_id)
    }

    pub(crate) fn session_from_listing(
        &mut self,
        owner: &ImportOwner,
        listing_id: &str,
        index: usize,
        visible: &[ImportSession],
    ) -> Result<ImportSession, ImportListingError> {
        let Some((state, view)) = self.import_view_mut(owner) else {
            return Err(ImportListingError::Changed);
        };
        if state.listing_id.as_deref() != Some(listing_id) || view.retired {
            return Err(ImportListingError::Changed);
        }
        let keys = visible
            .iter()
            .map(ImportSessionKey::from)
            .collect::<Vec<_>>();
        if view.issued.len() > keys.len()
            || !view
                .issued
                .iter()
                .zip(&keys)
                .all(|(issued, current)| issued == current)
        {
            state.listing_id = None;
            view.retired = true;
            return Err(ImportListingError::Changed);
        }
        let key = view.issued.get(index).ok_or(ImportListingError::NotFound)?;
        visible
            .iter()
            .find(|session| ImportSessionKey::from(*session) == *key)
            .cloned()
            .ok_or(ImportListingError::NotFound)
    }

    pub(super) fn import_view_mut(
        &mut self,
        owner: &ImportOwner,
    ) -> Option<(&mut ImportState, &mut ImportIndexView)> {
        match owner {
            ImportOwner::Owner => Some((&mut self.import, &mut self.import_view)),
            ImportOwner::Chat(key) => self
                .chat_imports
                .get_mut(key)
                .map(|listing| (&mut listing.state, &mut listing.view)),
        }
    }

    /// Materializes one listed session. A session is identified by agent,
    /// opaque session ID and workspace; repeated imports select the existing
    /// chat and refresh its adapter metadata while keeping local edits and history.
    pub fn import_session(&mut self, index: usize) -> Result<ThreadId, String> {
        self.import_session_with_origin(index, false)
    }

    fn import_session_with_origin(
        &mut self,
        index: usize,
        agent_created: bool,
    ) -> Result<ThreadId, String> {
        let session = self
            .import
            .sessions
            .get(index)
            .cloned()
            .ok_or_else(|| "the selected session is no longer listed".to_owned())?;
        if !session.workspace.is_dir() {
            self.report_workspace_problem(
                WorkspaceTarget::Import {
                    index,
                    agent_created,
                },
                &session.workspace,
            );
            return Err(super::workspace::workspace_missing_message(
                &session.workspace,
            ));
        }
        self.materialize_import(session, agent_created)
    }

    /// Materializes the picker's selected session and closes the picker on
    /// success. UI actions call this once so the controller is not borrowed
    /// again while the first borrow is still alive.
    pub fn select_import(&mut self, index: usize) -> Result<ThreadId, String> {
        self.select_import_with_origin(index, false)
    }

    pub(crate) fn select_import_with_origin(
        &mut self,
        index: usize,
        agent_created: bool,
    ) -> Result<ThreadId, String> {
        let id = self.import_session_with_origin(index, agent_created)?;
        self.connect(id)?;
        self.close_import();
        Ok(id)
    }

    pub(crate) fn select_listing_import(
        &mut self,
        owner: &ImportOwner,
        listing_id: &str,
        index: usize,
        visible: &[ImportSession],
        agent_created: bool,
    ) -> Result<ThreadId, ImportListingError> {
        let session = self.session_from_listing(owner, listing_id, index, visible)?;
        let id = self
            .materialize_import(session, agent_created)
            .map_err(ImportListingError::Failed)?;
        self.connect(id).map_err(ImportListingError::Failed)?;
        match owner {
            ImportOwner::Owner => self.close_import(),
            ImportOwner::Chat(key) => self.close_chat_import(key),
        }
        Ok(id)
    }

    pub(super) fn materialize_import(
        &mut self,
        mut session: ImportSession,
        agent_created: bool,
    ) -> Result<ThreadId, String> {
        if !session.workspace.is_absolute() {
            return Err(format!(
                "{} reported a relative workspace for this session.",
                session.agent.display_name()
            ));
        }
        session.workspace = session
            .workspace
            .canonicalize()
            .map_err(|error| format!("Could not resolve session workspace: {error}"))?;
        if !session.workspace.is_dir() {
            return Err(format!(
                "{} reported a workspace that is not a directory.",
                session.agent.display_name()
            ));
        }
        let updated_at = session.updated_at.as_deref().and_then(activity_date);
        let matching_threads = self
            .chat
            .threads
            .iter()
            .filter(|thread| {
                canonical_workspace(&thread.workspace).as_ref() == Some(&session.workspace)
                    && thread.segments.iter().any(|segment| {
                        segment.agent == session.agent
                            && segment.session_id.as_deref() == Some(session.session_id.as_str())
                    })
            })
            .count();
        if matching_threads > 1 {
            return Err("This ACP session ID matches multiple chats; no chat was selected.".into());
        }
        if let Some(existing) = self.chat.threads.iter_mut().find(|thread| {
            canonical_workspace(&thread.workspace).as_ref() == Some(&session.workspace)
                && thread.segments.iter().any(|segment| {
                    segment.agent == session.agent
                        && segment.session_id.as_deref() == Some(session.session_id.as_str())
                })
        }) {
            if existing.subagent.is_some() {
                return Err("This session belongs to a read-only subagent chat.".into());
            }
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
        thread.agent_created = agent_created;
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
        self.refresh_approval_pins();
        self.stop_import_worker();
        self.import = ImportState::default();
        self.import_view = ImportIndexView::default();
        self.import_batch = Default::default();
    }

    pub(crate) fn close_chat_import(&mut self, key: &ImportCallerKey) {
        self.refresh_approval_pins();
        if let Some(mut listing) = self.chat_imports.remove(key)
            && let Some(worker) = listing.worker.take()
        {
            let _ = worker.tx.send(ImportCommand::Shutdown);
        }
    }

    pub(crate) fn close_all_chat_imports(&mut self) {
        self.refresh_approval_pins();
        let listings = self
            .chat_imports
            .drain()
            .map(|(_, listing)| listing)
            .collect::<Vec<_>>();
        for mut listing in listings {
            if let Some(worker) = listing.worker.take() {
                let _ = worker.tx.send(ImportCommand::Shutdown);
            }
        }
    }

    pub(super) fn stop_import_worker(&mut self) {
        if let Some(worker) = self.import_worker.take() {
            let _ = worker.tx.send(ImportCommand::Shutdown);
        }
    }

    /// The first queued permission for a thread, if any.
    #[must_use]
    pub(super) fn apply_import(&mut self, event: ImportEvent) -> bool {
        let is_current = match &event.owner {
            ImportOwner::Owner => self
                .import_worker
                .as_ref()
                .is_some_and(|worker| worker.generation == event.generation),
            ImportOwner::Chat(key) => self
                .chat_imports
                .get(key)
                .and_then(|listing| listing.worker.as_ref())
                .is_some_and(|worker| worker.generation == event.generation),
        };
        if !is_current {
            return false;
        }
        let owner = event.owner;
        match event.kind {
            ImportEventKind::Page {
                sessions,
                next_cursor,
                loading,
            } => {
                // Refresh once per adapter page so a canonical alias retarget
                // is captured without rescanning approvals for every row.
                self.refresh_approval_pins();
                let mut observations = Vec::new();
                let sessions = sessions
                    .into_iter()
                    .map(|mut session| {
                        if let Some(workspace) = canonical_workspace(&session.workspace)
                            .filter(|workspace| workspace.is_dir())
                        {
                            session.workspace = workspace;
                            observations.push(session.clone());
                        }
                        session
                    })
                    .collect::<Vec<_>>();
                self.record_import_observations(&observations);
                let (state, _) = self
                    .import_view_mut(&owner)
                    .expect("current import owner has a listing");
                for session in sessions {
                    let duplicate = state.sessions.iter().any(|existing| {
                        existing.agent == session.agent
                            && existing.session_id == session.session_id
                            && same_workspace(&existing.workspace, &session.workspace)
                    });
                    if !duplicate {
                        state.sessions.push(session);
                    }
                }
                state.next_cursor = next_cursor;
                state.loading = loading;
                state.error = None;
                state.unsupported = false;
                true
            }
            ImportEventKind::Problem {
                message,
                unsupported,
            } => {
                let (state, _) = self
                    .import_view_mut(&owner)
                    .expect("current import owner has a listing");
                state.loading = false;
                state.next_cursor = None;
                state.error = Some(message);
                state.unsupported = unsupported;
                true
            }
        }
    }
}

#[derive(Debug)]
struct ImportProblem {
    message: String,
    unsupported: bool,
}

struct ImportJob {
    owner: ImportOwner,
    agent: AgentId,
    workspace: Option<PathBuf>,
    generation: u64,
    launch: LaunchProvider,
    commands: Receiver<ImportCommand>,
    events: Sender<ImportEvent>,
    paging: ImportPaging,
}

fn import_main(job: ImportJob) {
    let ImportJob {
        owner,
        agent,
        workspace,
        generation,
        launch,
        commands,
        events,
        paging,
    } = job;
    let started = Instant::now();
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
        let initialized = match connection.initialize(import_timeout(paging, started)?) {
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
            && agent.template_key() == AgentId::OpenCode.template_key()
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
            let server =
                SessionServer::start(&launch, import_timeout(paging, started)?).map_err(problem)?;
            return import_pages(
                &commands,
                &events,
                owner.clone(),
                generation,
                paging,
                started,
                |cursor, timeout| server.page(cursor, timeout).map_err(problem),
            );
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
        let result = import_pages(
            &commands,
            &events,
            owner.clone(),
            generation,
            paging,
            started,
            |cursor, timeout| {
                import_page(
                    &connection,
                    agent,
                    &launch_command,
                    workspace.as_deref(),
                    cursor,
                    timeout,
                )
            },
        );
        let _ = connection.shutdown();
        result
    })();
    if let Err(problem) = result {
        let _ = events.send(ImportEvent {
            owner,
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
    owner: ImportOwner,
    generation: u64,
    paging: ImportPaging,
    started: Instant,
    mut page: impl FnMut(
        Option<&str>,
        Duration,
    ) -> Result<(Vec<ImportSession>, Option<String>), ImportProblem>,
) -> Result<(), ImportProblem> {
    let mut cursor: Option<String> = None;
    let mut seen_cursors = std::collections::HashSet::new();
    let mut pages_fetched = 0;
    loop {
        if let ImportPaging::Bounded { max_pages, .. } = paging
            && pages_fetched >= max_pages
        {
            send_import_problem(events, &owner, generation, "Session listing is incomplete.");
            return Ok(());
        }
        if let Some(cursor) = cursor.as_ref()
            && !seen_cursors.insert(cursor.clone())
        {
            send_import_problem(events, &owner, generation, "Session listing is incomplete.");
            return Ok(());
        }
        let timeout = import_timeout(paging, started)?;
        let page_result = page(cursor.as_deref(), timeout);
        if import_timeout(paging, started).is_err() {
            send_import_problem(events, &owner, generation, "Session listing is incomplete.");
            return Ok(());
        }
        let (sessions, next_cursor) = match page_result {
            Ok(page) => page,
            Err(_problem) if matches!(paging, ImportPaging::Bounded { .. }) => {
                send_import_problem(events, &owner, generation, "Session listing is incomplete.");
                return Ok(());
            }
            Err(problem) => return Err(problem),
        };
        if matches!(paging, ImportPaging::Bounded { .. })
            && next_cursor.as_ref().is_some_and(|next| {
                Some(next.as_str()) == cursor.as_deref() || seen_cursors.contains(next)
            })
        {
            send_import_problem(events, &owner, generation, "Session listing is incomplete.");
            return Ok(());
        }
        pages_fetched += 1;
        if events
            .send(ImportEvent {
                owner: owner.clone(),
                generation,
                kind: ImportEventKind::Page {
                    sessions,
                    next_cursor: match paging {
                        ImportPaging::Manual => next_cursor.clone(),
                        ImportPaging::Bounded { .. } => None,
                    },
                    loading: matches!(paging, ImportPaging::Bounded { .. })
                        && next_cursor.is_some(),
                },
            })
            .is_err()
        {
            return Ok(());
        }
        match paging {
            ImportPaging::Manual => {
                cursor = next_cursor;
                if cursor.is_none() || !matches!(commands.recv(), Ok(ImportCommand::Next)) {
                    return Ok(());
                }
            }
            ImportPaging::Bounded { max_pages, .. } => {
                let Some(next_cursor) = next_cursor else {
                    return Ok(());
                };
                if pages_fetched >= max_pages {
                    send_import_problem(
                        events,
                        &owner,
                        generation,
                        "Session listing is incomplete.",
                    );
                    return Ok(());
                }
                cursor = Some(next_cursor);
            }
        }
    }
}

fn import_timeout(paging: ImportPaging, started: Instant) -> Result<Duration, ImportProblem> {
    match paging {
        ImportPaging::Manual => Ok(IMPORT_TIMEOUT),
        ImportPaging::Bounded { timeout, .. } => {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                Err(ImportProblem {
                    message: "Session listing is incomplete.".into(),
                    unsupported: false,
                })
            } else {
                Ok(remaining.min(IMPORT_TIMEOUT))
            }
        }
    }
}

fn send_import_problem(
    events: &Sender<ImportEvent>,
    owner: &ImportOwner,
    generation: u64,
    message: &str,
) {
    let _ = events.send(ImportEvent {
        owner: owner.clone(),
        generation,
        kind: ImportEventKind::Problem {
            message: message.into(),
            unsupported: false,
        },
    });
}

fn import_page(
    connection: &Connection,
    agent: AgentId,
    command: &Path,
    workspace: Option<&Path>,
    cursor: Option<&str>,
    timeout: Duration,
) -> Result<(Vec<ImportSession>, Option<String>), ImportProblem> {
    let response = connection
        .list_sessions(workspace, cursor, timeout)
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
                match (
                    canonical_workspace.as_ref(),
                    session.cwd.canonicalize().ok(),
                ) {
                    (Some(canonical), Some(reported)) => *canonical == reported,
                    (None, None) => session.cwd == path,
                    _ => false,
                }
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
    let workspace = session.cwd.canonicalize().unwrap_or(session.cwd);
    Ok(ImportSession {
        agent,
        session_id: session.session_id.to_string(),
        workspace,
        title: session.title,
        updated_at: session.updated_at,
    })
}

pub(super) fn canonical_workspace(path: &Path) -> Option<PathBuf> {
    let canonical = path.canonicalize().ok()?;
    canonical.is_absolute().then_some(canonical)
}

fn same_workspace(left: &Path, right: &Path) -> bool {
    match (canonical_workspace(left), canonical_workspace(right)) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("approval-import-cache-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = std::fs::canonicalize(workspace).unwrap();
        let approvals =
            crate::api::approvals::ApprovalStore::load(directory.path().join("approvals.json"))
                .unwrap();
        let (request, created) = approvals
            .request(crate::api::approvals::ApprovalAttempt {
                owning_thread: None,
                requester: "test-credential".into(),
                capability: "sessions.resolve".into(),
                target: "opencode:pinned-session".into(),
                scope: format!("workspace:{}", workspace.display()),
                reason: "Test a pending session resolution.".into(),
            })
            .unwrap();
        assert!(created);

        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand)),
        );
        controller.set_approval_store(approvals);
        for listing in 0..64 {
            let mut sessions = (0..32)
                .map(|row| ImportSession {
                    agent: AgentId::OpenCode,
                    session_id: format!("listing-{listing}-session-{row}"),
                    workspace: workspace.clone(),
                    title: Some(format!("Listing {listing}, row {row}")),
                    updated_at: None,
                })
                .collect::<Vec<_>>();
            if listing == 0 {
                sessions.push(ImportSession {
                    agent: AgentId::OpenCode,
                    session_id: "pinned-session".into(),
                    workspace: workspace.clone(),
                    title: Some("Approval row".into()),
                    updated_at: None,
                });
            }
            let generation = u64::try_from(listing + 1).unwrap();
            let (commands, _receiver) = mpsc::channel();
            controller.import_worker = Some(ImportHandle {
                generation,
                agent: AgentId::OpenCode,
                paging: ImportPaging::Manual,
                tx: commands,
            });
            controller.import = ImportState {
                agent: Some(AgentId::OpenCode),
                listing_id: Some(format!("listing-{listing}")),
                loading: true,
                ..ImportState::default()
            };
            assert!(controller.apply_import(ImportEvent {
                owner: ImportOwner::Owner,
                generation,
                kind: ImportEventKind::Page {
                    sessions,
                    next_cursor: None,
                    loading: false,
                },
            }));
            assert!(
                controller.observed_imports.len() <= Controller::OBSERVED_IMPORT_RECENT_LIMIT + 1,
                "listing {listing} must remain within the recent bound plus the pinned row for request {}",
                request.id
            );
        }
        assert_eq!(
            controller.observed_imports.len(),
            Controller::OBSERVED_IMPORT_RECENT_LIMIT + 1,
            "recent rows stay capped while the exact pending approval row remains pinned"
        );
        assert_eq!(
            controller
                .observed_import_session(AgentId::OpenCode, "pinned-session", &workspace,)
                .and_then(|session| session.title),
            Some("Approval row".into()),
            "a pending approval's positive observation survives listing replacement"
        );
        controller.close_import();
        assert_eq!(
            controller.observed_imports.len(),
            Controller::OBSERVED_IMPORT_RECENT_LIMIT + 1,
            "clearing a picker neither promotes rows nor drops the approval pin"
        );
        controller.shutdown();
    }

    #[test]
    fn colliding_session_binding_never_selects_an_arbitrary_chat() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("session-collision-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        let workspace_alias = directory.path().join("workspace-alias");
        std::fs::create_dir_all(&workspace).unwrap();
        std::os::unix::fs::symlink(&workspace, &workspace_alias).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand)),
        );
        let first = controller.create_thread(AgentId::OpenCode, &workspace);
        let second = controller.create_thread(AgentId::OpenCode, &workspace);
        {
            let crate::domain::ChatState { threads, ids, .. } = &mut controller.chat;
            for id in [first, second] {
                let thread = threads.iter_mut().find(|thread| thread.id == id).unwrap();
                let segment = thread.add_segment(ids, AgentId::OpenCode);
                assert!(thread.bind_session(segment, "colliding-session"));
            }
        }
        assert!(controller.select(first));
        controller.import.sessions.push(ImportSession {
            agent: AgentId::OpenCode,
            session_id: "colliding-session".into(),
            workspace: workspace_alias,
            title: Some("Collision".into()),
            updated_at: None,
        });

        let error = controller.select_import(0).unwrap_err();
        assert!(error.contains("matches multiple chats"));
        assert_eq!(controller.selection(), Some(first));
        controller.shutdown();
    }

    #[test]
    fn bounded_paging_stops_on_repeated_cursor() {
        let (_commands_tx, commands_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        let started = Instant::now();
        let mut calls = 0;
        import_pages(
            &commands_rx,
            &events_tx,
            ImportOwner::Owner,
            1,
            ImportPaging::Bounded {
                max_pages: 8,
                timeout: Duration::from_secs(1),
            },
            started,
            |_, _| {
                calls += 1;
                Ok((Vec::new(), Some("repeat".into())))
            },
        )
        .expect("repeated cursors are finite");

        assert_eq!(calls, 2);
        let events = events_rx.try_iter().collect::<Vec<_>>();
        assert!(matches!(
            events.last().map(|event| &event.kind),
            Some(ImportEventKind::Problem { message, .. })
                if message == "Session listing is incomplete."
        ));
    }

    #[test]
    fn bounded_paging_caps_page_count() {
        let (_commands_tx, commands_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        let started = Instant::now();
        let mut calls = 0;
        import_pages(
            &commands_rx,
            &events_tx,
            ImportOwner::Owner,
            1,
            ImportPaging::Bounded {
                max_pages: 3,
                timeout: Duration::from_secs(1),
            },
            started,
            |_, _| {
                calls += 1;
                Ok((Vec::new(), Some(format!("cursor-{calls}"))))
            },
        )
        .expect("page limits are finite");

        assert_eq!(calls, 3);
        let events = events_rx.try_iter().collect::<Vec<_>>();
        assert!(matches!(
            events.last().map(|event| &event.kind),
            Some(ImportEventKind::Problem { message, .. })
                if message == "Session listing is incomplete."
        ));
    }

    #[test]
    fn bounded_paging_passes_only_the_remaining_time_to_a_page() {
        let (_commands_tx, commands_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        let budget = Duration::from_millis(20);
        let started = Instant::now();
        let result = import_pages(
            &commands_rx,
            &events_tx,
            ImportOwner::Owner,
            1,
            ImportPaging::Bounded {
                max_pages: 8,
                timeout: budget,
            },
            started,
            |_, timeout| {
                assert!(timeout <= budget);
                thread::sleep(timeout);
                Err(ImportProblem {
                    message: "page timed out".into(),
                    unsupported: false,
                })
            },
        );

        assert!(result.is_ok());
        let events = events_rx.try_iter().collect::<Vec<_>>();
        assert!(matches!(
            events.last().map(|event| &event.kind),
            Some(ImportEventKind::Problem { message, .. })
                if message == "Session listing is incomplete."
        ));
        assert!(started.elapsed() < Duration::from_millis(250));
    }
}

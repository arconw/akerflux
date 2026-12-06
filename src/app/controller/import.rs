use super::*;

impl Controller {
    /// The latest import picker state.
    #[must_use]
    pub fn import_state(&self) -> &ImportState {
        &self.import
    }

    /// Starts listing sessions from an enabled adapter. The previous listing
    /// generation is stopped, and late results are fenced by generation.
    pub fn start_import(&mut self, agent: AgentId) -> bool {
        self.start_import_in(agent, None)
    }

    pub fn start_import_in(&mut self, agent: AgentId, workspace: Option<PathBuf>) -> bool {
        self.stop_import_worker();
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
        let generation = self.next_import;
        self.next_import = self.next_import.wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        let events = self.imports_tx.clone();
        let launch = self.launch.clone();
        let join = thread::Builder::new()
            .name(format!("akerflux-import-{}", agent.as_str()))
            .spawn(move || import_main(agent, workspace, generation, launch, rx, events));
        match join {
            Ok(join) => {
                self.import_worker = Some(ImportHandle { generation, tx });
                drop(join);
                self.import = ImportState {
                    agent: Some(agent),
                    loading: true,
                    ..ImportState::default()
                };
                true
            }
            Err(error) => {
                self.import = ImportState {
                    agent: Some(agent),
                    error: Some(format!("Could not start the import job: {error}")),
                    ..ImportState::default()
                };
                false
            }
        }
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

    fn materialize_import(
        &mut self,
        session: ImportSession,
        agent_created: bool,
    ) -> Result<ThreadId, String> {
        if !session.workspace.is_absolute() {
            return Err(format!(
                "{} reported a relative workspace for this session.",
                session.agent.display_name()
            ));
        }
        let updated_at = session.updated_at.as_deref().and_then(activity_date);
        if let Some(existing) = self.chat.threads.iter_mut().find(|thread| {
            thread.workspace == session.workspace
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
        self.stop_import_worker();
        self.import = ImportState::default();
    }

    pub(super) fn stop_import_worker(&mut self) {
        if let Some(worker) = self.import_worker.take() {
            let _ = worker.tx.send(ImportCommand::Shutdown);
        }
    }

    /// The first queued permission for a thread, if any.
    #[must_use]

    pub(super) fn apply_import(&mut self, event: ImportEvent) -> bool {
        if self
            .import_worker
            .as_ref()
            .is_none_or(|worker| worker.generation != event.generation)
        {
            return false;
        }
        match event.kind {
            ImportEventKind::Page {
                sessions,
                next_cursor,
            } => {
                for session in sessions {
                    let duplicate = self.import.sessions.iter().any(|existing| {
                        existing.agent == session.agent
                            && existing.session_id == session.session_id
                            && existing.workspace == session.workspace
                    });
                    if !duplicate {
                        self.import.sessions.push(session);
                    }
                }
                self.import.next_cursor = next_cursor;
                self.import.loading = false;
                self.import.error = None;
                self.import.unsupported = false;
                true
            }
            ImportEventKind::Problem {
                message,
                unsupported,
            } => {
                self.import.loading = false;
                self.import.next_cursor = None;
                self.import.error = Some(message);
                self.import.unsupported = unsupported;
                true
            }
        }
    }
}

struct ImportProblem {
    message: String,
    unsupported: bool,
}

fn import_main(
    agent: AgentId,
    workspace: Option<PathBuf>,
    generation: u64,
    launch: LaunchProvider,
    commands: Receiver<ImportCommand>,
    events: Sender<ImportEvent>,
) {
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
        let initialized = match connection.initialize(IMPORT_TIMEOUT) {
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
            let server = SessionServer::start(&launch, IMPORT_TIMEOUT).map_err(problem)?;
            return import_pages(&commands, &events, generation, |cursor| {
                server.page(cursor).map_err(problem)
            });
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
        let result = import_pages(&commands, &events, generation, |cursor| {
            import_page(
                &connection,
                agent,
                &launch_command,
                workspace.as_deref(),
                cursor,
            )
        });
        let _ = connection.shutdown();
        result
    })();
    if let Err(problem) = result {
        let _ = events.send(ImportEvent {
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
    generation: u64,
    mut page: impl FnMut(Option<&str>) -> Result<(Vec<ImportSession>, Option<String>), ImportProblem>,
) -> Result<(), ImportProblem> {
    let mut cursor = None;
    loop {
        let (sessions, next_cursor) = page(cursor.as_deref())?;
        cursor = next_cursor.clone();
        if events
            .send(ImportEvent {
                generation,
                kind: ImportEventKind::Page {
                    sessions,
                    next_cursor,
                },
            })
            .is_err()
            || cursor.is_none()
            || !matches!(commands.recv(), Ok(ImportCommand::Next))
        {
            return Ok(());
        }
    }
}

fn import_page(
    connection: &Connection,
    agent: AgentId,
    command: &Path,
    workspace: Option<&Path>,
    cursor: Option<&str>,
) -> Result<(Vec<ImportSession>, Option<String>), ImportProblem> {
    let response = connection
        .list_sessions(workspace, cursor, IMPORT_TIMEOUT)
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
                session.cwd == path
                    || canonical_workspace.as_ref().is_some_and(|canonical| {
                        session
                            .cwd
                            .canonicalize()
                            .is_ok_and(|reported| *canonical == reported)
                    })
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
    Ok(ImportSession {
        agent,
        session_id: session.session_id.to_string(),
        workspace: session.cwd,
        title: session.title,
        updated_at: session.updated_at,
    })
}

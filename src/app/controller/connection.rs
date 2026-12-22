use super::updates::close_reason;
use super::*;

#[derive(Clone, Debug)]
pub(super) struct ExistingSession {
    pub(super) session_id: String,
    pub(super) transcript_known: bool,
}

/// A setup failure that callers can act on. A missing workspace is reported
/// before the adapter process is spawned, and a failed reopen is kept separate
/// so the controller can explain the limits of moving a bound session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SetupError {
    WorkspaceMissing(PathBuf),
    ReopenFailed(String),
    Failed(String),
}

impl SetupError {
    fn reopen(message: impl Into<String>) -> Self {
        Self::ReopenFailed(message.into())
    }
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorkspaceMissing(path) => {
                write!(formatter, "Workspace folder not found: {}", path.display())
            }
            Self::ReopenFailed(message) | Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for SetupError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for SetupError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

pub(super) struct WorkerSetup {
    /// Session settings chosen before an idle release.
    pub(super) restore: BTreeMap<String, String>,
    pub(super) worker: u64,
    pub(super) segment: SegmentId,
    pub(super) agent: AgentId,
    pub(super) workspace: PathBuf,
    pub(super) generation: u64,
    pub(super) initial: Option<WorkerPrompt>,
    pub(super) existing: Option<ExistingSession>,
    pub(super) extra_env: Vec<(OsString, OsString)>,
    pub(super) subagent: Option<crate::domain::Subagent>,
    pub(super) mention_subagents: bool,
    pub(super) mcp_servers: Vec<crate::acp::wire::McpServer>,
    pub(super) stop: Arc<AtomicBool>,
}

pub(super) enum SetupOutcome {
    Ready {
        connection: Connection,
        session: SessionId,
        config_options: Vec<SessionConfigOption>,
        modes: Option<Box<SessionModeState>>,
        models: Option<Box<LegacySessionModelState>>,
        prompt_capabilities: acp::wire::PromptCapabilities,
        session_capabilities: acp::wire::SessionCapabilities,
        supports_steering: bool,
        replay: Vec<SessionNotification>,
        /// Whether the adapter advertises `session/load` or `session/resume`.
        reopenable: bool,
        pending: Vec<WorkerCommand>,
    },
    Stopped {
        pending: Vec<WorkerCommand>,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) fn setup_connection(
    agent: AgentId,
    workspace: &Path,
    existing: Option<&ExistingSession>,
    launch: &LaunchProvider,
    extra_env: &[(OsString, OsString)],
    mcp_servers: &[crate::acp::wire::McpServer],
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
) -> Result<SetupOutcome, SetupError> {
    if stop.load(Ordering::SeqCst) {
        return Ok(SetupOutcome::Stopped {
            pending: Vec::new(),
        });
    }
    if !workspace.is_dir() {
        return Err(SetupError::WorkspaceMissing(workspace.to_path_buf()));
    }
    let mut launch = launch(agent).map_err(|error| error.to_string())?;
    launch.env.retain(|(key, _)| key != "AKERFLUX_GRANT");
    let mut launch = launch.envs(extra_env.iter().cloned());
    let mut mcp_servers = mcp_servers.to_vec();
    if agent.template_key() == "codex" {
        crate::mcp::configure_codex_launch(&mut launch, &mut mcp_servers)?;
    }
    let launch_command = launch.command.clone();
    let connection =
        Connection::spawn(launch.current_dir(workspace)).map_err(|error| error.to_string())?;
    let mut pending = Vec::new();
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    let initialized = match connection.initialize(SETUP_TIMEOUT) {
        Ok(response) => response,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(error.to_string().into());
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    let supports_steering = acp::wire::initialize_supports_steering(&initialized);
    let mcp_capabilities = &initialized.agent_capabilities.mcp_capabilities;
    mcp_servers.retain(|server| match server {
        crate::acp::wire::McpServer::Http(_) => mcp_capabilities.http,
        crate::acp::wire::McpServer::Sse(_) => mcp_capabilities.sse,
        _ => true,
    });
    let prompt_capabilities = initialized.agent_capabilities.prompt_capabilities;
    let session_capabilities = initialized.agent_capabilities.session_capabilities;
    if let Some(existing) = existing {
        let session_id = SessionId::new(existing.session_id.as_str());
        let resume = session_capabilities.resume.is_some();
        let load = initialized.agent_capabilities.load_session;
        if resume && existing.transcript_known {
            return resume_existing(
                connection,
                agent,
                &session_id,
                workspace,
                &launch_command,
                &initialized.auth_methods,
                prompt_capabilities,
                session_capabilities,
                supports_steering,
                &mcp_servers,
                stop,
                commands,
                pending,
            );
        }
        if load {
            return load_existing(
                connection,
                agent,
                &session_id,
                workspace,
                prompt_capabilities,
                session_capabilities,
                supports_steering,
                &mcp_servers,
                stop,
                commands,
                pending,
            );
        }
        if resume {
            return resume_existing(
                connection,
                agent,
                &session_id,
                workspace,
                &launch_command,
                &initialized.auth_methods,
                prompt_capabilities,
                session_capabilities,
                supports_steering,
                &mcp_servers,
                stop,
                commands,
                pending,
            );
        }
        let _ = connection.shutdown();
        return Err(SetupError::reopen(format!(
            "{} cannot reopen this session: the adapter advertises neither session/load nor \
             session/resume. The cached chat stays available; start a new chat or update the \
             adapter.",
            agent.display_name()
        )));
    }
    let response = match connection.new_session_with(workspace, mcp_servers, SETUP_TIMEOUT)
    {
        Ok(response) => response,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(SetupError::Failed(session_setup_error(
                agent,
                &error,
                &initialized.auth_methods,
                Some(&launch_command),
            )));
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    Ok(SetupOutcome::Ready {
        reopenable: session_capabilities.resume.is_some() || initialized.agent_capabilities.load_session,
        connection,
        session: response.session_id,
        config_options: response.config_options.unwrap_or_default(),
        modes: response.modes.map(Box::new),
        models: response.models.map(Box::new),
        prompt_capabilities,
        session_capabilities,
        supports_steering,
        replay: Vec::new(),
        pending,
    })
}

#[allow(clippy::too_many_arguments)]
fn resume_existing(
    connection: Connection,
    agent: AgentId,
    session_id: &SessionId,
    workspace: &Path,
    command: &Path,
    auth_methods: &[acp::AuthMethod],
    prompt_capabilities: acp::wire::PromptCapabilities,
    session_capabilities: acp::wire::SessionCapabilities,
    supports_steering: bool,
    mcp_servers: &[crate::acp::wire::McpServer],
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
    mut pending: Vec<WorkerCommand>,
) -> Result<SetupOutcome, SetupError> {
    let response: ResumeSessionResponse = match connection.resume_session_with(
        session_id,
        workspace,
        mcp_servers.to_vec(),
        SETUP_TIMEOUT,
    ) {
        Ok(response) => response,
        Err(error) => {
            let _ = connection.shutdown();
            return Err(SetupError::reopen(session_setup_error(
                agent,
                &error,
                auth_methods,
                Some(command),
            )));
        }
    };
    if !setup_allows_continue(stop, commands, &mut pending) {
        let _ = connection.shutdown();
        return Ok(SetupOutcome::Stopped { pending });
    }
    Ok(SetupOutcome::Ready {
        reopenable: true,
        connection,
        session: session_id.clone(),
        config_options: response.config_options.unwrap_or_default(),
        modes: response.modes.map(Box::new),
        models: None,
        prompt_capabilities,
        session_capabilities,
        supports_steering,
        replay: Vec::new(),
        pending,
    })
}

#[allow(clippy::too_many_arguments)]
fn load_existing(
    connection: Connection,
    agent: AgentId,
    session_id: &SessionId,
    workspace: &Path,
    prompt_capabilities: acp::wire::PromptCapabilities,
    session_capabilities: acp::wire::SessionCapabilities,
    supports_steering: bool,
    mcp_servers: &[crate::acp::wire::McpServer],
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
    mut pending: Vec<WorkerCommand>,
) -> Result<SetupOutcome, SetupError> {
    let request_id =
        match connection.start_load_session_with(session_id, workspace, mcp_servers.to_vec()) {
            Ok(id) => id,
            Err(error) => {
                let _ = connection.shutdown();
                return Err(SetupError::reopen(format!(
                    "session/load could not start: {error}"
                )));
            }
        };
    let deadline = Instant::now() + SETUP_TIMEOUT;
    let mut replay = Vec::new();
    loop {
        if !setup_allows_continue(stop, commands, &mut pending) {
            let _ = connection.shutdown();
            return Ok(SetupOutcome::Stopped { pending });
        }
        if Instant::now() >= deadline {
            let _ = connection.shutdown();
            return Err(SetupError::reopen(format!(
                "session/load timed out after {} s",
                SETUP_TIMEOUT.as_secs()
            )));
        }
        match connection.recv_event(EVENT_POLL) {
            Ok(Event::SessionUpdate(notification)) => {
                if notification.session_id == *session_id {
                    replay.push(*notification);
                }
            }
            Ok(Event::ClientRequest(request)) => {
                if request.method() == acp::wire::CLIENT_METHOD_NAMES.session_request_permission {
                    let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
                } else {
                    let _ = request.respond_method_not_found();
                }
            }
            Ok(Event::Response(response)) if response.id == request_id => match response.result {
                Ok(value) => match serde_json::from_value::<LoadSessionResponse>(value) {
                    Ok(response) => {
                        if !setup_allows_continue(stop, commands, &mut pending) {
                            let _ = connection.shutdown();
                            return Ok(SetupOutcome::Stopped { pending });
                        }
                        return Ok(SetupOutcome::Ready {
        reopenable: true,
                            connection,
                            session: session_id.clone(),
                            config_options: response.config_options.unwrap_or_default(),
                            modes: response.modes.map(Box::new),
                            models: None,
                            prompt_capabilities,
                            session_capabilities,
                            supports_steering,
                            replay,
                            pending,
                        });
                    }
                    Err(error) => {
                        let _ = connection.shutdown();
                        return Err(SetupError::reopen(format!(
                            "invalid session/load response at line {} column {}",
                            error.line(),
                            error.column()
                        )));
                    }
                },
                Err(error) => {
                    let _ = connection.shutdown();
                    let message = if error.code == -32601 {
                        format!(
                            "{} does not support session/load; update the adapter or start a new chat.",
                            agent.display_name()
                        )
                    } else {
                        format!("session/load failed: {error}")
                    };
                    return Err(SetupError::reopen(message));
                }
            },
            Ok(Event::Response(_))
            | Ok(Event::LegacyCurrentModelUpdate(_))
            | Ok(Event::ProtocolError(_)) => {}
            Ok(Event::Closed(reason)) => {
                let _ = connection.shutdown();
                return Err(SetupError::reopen(format!(
                    "session/load disconnected: {}",
                    close_reason(&reason)
                )));
            }
            Err(acp::EventRecvError::Timeout) => {}
            Err(acp::EventRecvError::Closed) => {
                let _ = connection.shutdown();
                return Err(SetupError::reopen(
                    "session/load disconnected: the event stream closed",
                ));
            }
        }
    }
}

/// Drains commands that arrived while the handshake blocked. Returns `false`
/// when the worker must stop before creating or using a session.
fn setup_allows_continue(
    stop: &AtomicBool,
    commands: &Receiver<WorkerCommand>,
    pending: &mut Vec<WorkerCommand>,
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match commands.try_recv() {
            Ok(WorkerCommand::Shutdown) => {
                pending.push(WorkerCommand::Shutdown);
                return false;
            }
            Ok(command) => pending.push(command),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

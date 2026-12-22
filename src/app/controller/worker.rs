use super::connection::{SetupOutcome, setup_connection};
use super::prompt::{attachment_blocks, image_block};
use super::*;

enum PendingConfigRequest {
    Option { seq: u64, option_id: String },
    Mode { seq: u64, option_id: String },
    Model { seq: u64, option_id: String },
}

struct PendingSteer {
    ticket: TurnTicket,
    entry: QueueEntryId,
}

struct Worker {
    worker: u64,
    segment: SegmentId,
    generation: u64,
    session: SessionId,
    connection: Connection,
    prompt_capabilities: acp::wire::PromptCapabilities,
    session_capabilities: acp::wire::SessionCapabilities,
    supports_steering: bool,
    pending_title: Option<RequestId>,
    current: Option<(TurnTicket, RequestId)>,
    pending_steers: HashMap<RequestId, PendingSteer>,
    permissions: HashMap<u64, ClientRequest>,
    pending_configs: HashMap<RequestId, PendingConfigRequest>,
    next_permission: u64,
    mention_subagents: bool,
    mention_file_links: bool,
    workspace_hint: Option<String>,
    events: Sender<WorkerEvent>,
}

impl Worker {
    fn send(&self, kind: WorkerEventKind) -> bool {
        send_worker_event(
            &self.events,
            self.worker,
            self.segment,
            self.generation,
            kind,
        )
    }

    fn prompt(&mut self, prompt: WorkerPrompt) {
        let WorkerPrompt {
            ticket,
            text,
            screenshots,
            attachments,
            handoff,
            skills_hint,
            mcp_hint,
        } = prompt;
        if self.current.is_some() {
            self.send(WorkerEventKind::PromptFinished {
                ticket,
                result: Err("the agent is still processing the previous prompt".into()),
            });
            return;
        }
        if (!screenshots.is_empty() || attachments.iter().any(|item| item.image().is_some()))
            && !self.prompt_capabilities.image
        {
            self.send(WorkerEventKind::PromptFinished {
                ticket,
                result: Err("This agent does not accept images.".into()),
            });
            return;
        }
        let slash_command = text.trim_start().starts_with('/');
        let mut blocks = self.prompt_blocks(&text, &screenshots, &attachments, handoff.as_ref());
        if !slash_command && let Some(hint) = self.workspace_hint.take() {
            blocks.push(ContentBlock::from(hint));
        }
        if let Some(hint) = skills_hint && !slash_command {
            blocks.push(ContentBlock::from(hint));
        }
        if let Some(hint) = mcp_hint && !slash_command {
            blocks.push(ContentBlock::from(hint));
        }
        if self.mention_file_links && !slash_command {
            blocks.push(ContentBlock::from("When referring to code in this workspace, use a Markdown link like [src/main.rs:42](/absolute/workspace/path/src/main.rs:42). Clicking it opens File Diff at that line. Use the actual absolute file path and one-based line number. Wrap destinations that contain spaces in angle brackets.".to_owned()));
            self.mention_file_links = false;
        }
        // Agents only recognize a slash command when it is the whole prompt, so
        // the one-time hint waits for the next regular message.
        if self.mention_subagents && !slash_command {
            blocks.push(ContentBlock::from("Akerflux supports subagents across connectors. Use them when the user asks; for large tasks, suggest them to the user first. Before using them, run `\"$AKERFLUX_CLI\" skill show subagents`.".to_owned()));
            self.mention_subagents = false;
        }
        match self.connection.start_prompt(&self.session, blocks) {
            Ok(id) => {
                self.current = Some((ticket, id));
                self.send(WorkerEventKind::PromptStarted { ticket });
            }
            Err(error) => {
                self.send(WorkerEventKind::PromptFinished {
                    ticket,
                    result: Err(error.to_string()),
                });
            }
        }
    }

    fn prompt_blocks(
        &self,
        text: &str,
        screenshots: &[Screenshot],
        attachments: &[Attachment],
        handoff: Option<&HandoffPrompt>,
    ) -> Vec<ContentBlock> {
        let body = (!attachments.is_empty()).then(|| attachment_blocks(text, attachments));
        let mut blocks = match handoff {
            Some(handoff) => {
                handoff::prompt_blocks(text, handoff, self.prompt_capabilities.embedded_context)
            }
            None if body.is_some() || (text.trim().is_empty() && !screenshots.is_empty()) => {
                Vec::new()
            }
            None => vec![ContentBlock::from(text.to_owned())],
        };
        if let Some(body) = body {
            if handoff.is_some() {
                blocks.splice(1..2, body);
            } else {
                blocks = body;
            }
        }
        blocks.extend(screenshots.iter().map(image_block));
        blocks
    }

    fn steer(&mut self, steer: WorkerSteer) {
        let WorkerSteer {
            ticket,
            entry,
            text,
            screenshots,
            attachments,
        } = steer;
        let current_matches = self
            .current
            .as_ref()
            .is_some_and(|(current, _)| *current == ticket);
        if !self.supports_steering || !current_matches {
            let _ = self.send(WorkerEventKind::SteerFinished {
                ticket,
                entry,
                session: self.session.clone(),
                result: SteerResult::NotSent,
            });
            return;
        }
        let has_images =
            !screenshots.is_empty() || attachments.iter().any(|item| item.image().is_some());
        if has_images && !self.prompt_capabilities.image {
            let _ = self.send(WorkerEventKind::SteerFinished {
                ticket,
                entry,
                session: self.session.clone(),
                result: SteerResult::NotSent,
            });
            return;
        }
        let blocks = self.prompt_blocks(&text, &screenshots, &attachments, None);
        match self.connection.start_steering(&self.session, blocks) {
            Ok(id) => {
                self.pending_steers
                    .insert(id, PendingSteer { ticket, entry });
            }
            Err(error) => {
                let _ = self.send(WorkerEventKind::SteerFinished {
                    ticket,
                    entry,
                    session: self.session.clone(),
                    result: SteerResult::Uncertain(format!("Could not start steering: {error}")),
                });
            }
        }
    }

    fn fail_pending_steers(&mut self, message: &str) {
        let pending_steers = std::mem::take(&mut self.pending_steers);
        for pending in pending_steers.into_values() {
            let _ = self.send(WorkerEventKind::SteerFinished {
                ticket: pending.ticket,
                entry: pending.entry,
                session: self.session.clone(),
                result: SteerResult::Uncertain(message.to_owned()),
            });
        }
    }

    fn cancel(&mut self) {
        let _ = self.connection.cancel(&self.session);
        self.dismiss_permissions();
    }

    fn dismiss_permissions(&mut self) {
        for (_, request) in self.permissions.drain() {
            let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
        }
    }

    fn handle_client_request(&mut self, request: ClientRequest) {
        if request.method() != acp::wire::CLIENT_METHOD_NAMES.session_request_permission {
            let _ = request.respond_method_not_found();
            return;
        }
        let Ok(permission) = request.permission_request() else {
            let _ = request.respond_error(RpcError::invalid_params());
            return;
        };
        if permission.session_id != self.session {
            let _ = request.respond_permission(acp::RequestPermissionOutcome::Cancelled);
            return;
        }
        let local_id = self.next_permission;
        self.next_permission = self.next_permission.wrapping_add(1);
        let title = permission
            .tool_call
            .fields
            .title
            .clone()
            .unwrap_or_else(|| "Permission requested".into());
        let options = permission_choices(&permission.options);
        self.permissions.insert(local_id, request);
        self.send(WorkerEventKind::Permission {
            session: permission.session_id.clone(),
            ticket: self.current.as_ref().map(|(ticket, _)| *ticket),
            local_id,
            title,
            options,
        });
    }

    fn handle_response(
        &mut self,
        id: RequestId,
        result: Result<serde_json::Value, RpcError>,
    ) -> bool {
        if self.pending_title.as_ref() == Some(&id) {
            self.pending_title = None;
            if let Some(title) = result
                .ok()
                .and_then(|value| {
                    serde_json::from_value::<acp::wire::ListSessionsResponse>(value).ok()
                })
                .and_then(|page| {
                    page.sessions
                        .into_iter()
                        .find(|row| row.session_id == self.session)
                })
                .and_then(|row| row.title)
            {
                self.send(WorkerEventKind::ListedTitle {
                    session: self.session.clone(),
                    title,
                });
            }
            return false;
        }
        if let Some(pending) = self.pending_configs.remove(&id) {
            self.send_config_result(pending, result);
            return false;
        }
        if let Some(pending) = self.pending_steers.remove(&id) {
            let result = match acp::wire::decode_steering_response(result) {
                acp::wire::SteeringResponse::Injected => SteerResult::Injected,
                acp::wire::SteeringResponse::PromptRequired => SteerResult::PromptRequired,
                acp::wire::SteeringResponse::StartedNewTurn => SteerResult::Uncertain(
                    "The adapter started a new turn instead of steering the running turn."
                        .to_owned(),
                ),
                acp::wire::SteeringResponse::Failed(message) => SteerResult::Uncertain(format!(
                    "The adapter could not apply the steer: {message}"
                )),
                acp::wire::SteeringResponse::Unknown(message) => {
                    SteerResult::Uncertain(format!("Steering failed: {message}"))
                }
            };
            let _ = self.send(WorkerEventKind::SteerFinished {
                ticket: pending.ticket,
                entry: pending.entry,
                session: self.session.clone(),
                result,
            });
            return false;
        }
        let Some((ticket, current)) = self.current.take() else {
            return false;
        };
        if current != id {
            self.current = Some((ticket, current));
            return false;
        }
        self.dismiss_permissions();
        let result = match result {
            Ok(value) => match serde_json::from_value::<acp::PromptResponse>(value) {
                Ok(response) => Ok(response.stop_reason),
                Err(_) => Err("invalid session/prompt response".into()),
            },
            Err(error) => Err(error.to_string()),
        };
        self.send(WorkerEventKind::PromptFinished { ticket, result });
        true
    }

    fn send_config_result(
        &self,
        pending: PendingConfigRequest,
        result: Result<serde_json::Value, RpcError>,
    ) {
        let (seq, option_id, options) = match pending {
            PendingConfigRequest::Option { seq, option_id } => (seq, option_id, true),
            PendingConfigRequest::Mode { seq, option_id } => (seq, option_id, false),
            PendingConfigRequest::Model { seq, option_id } => (seq, option_id, false),
        };
        let result = match result {
            Ok(value) if options => {
                serde_json::from_value::<acp::wire::SetSessionConfigOptionResponse>(value)
                    .map(|response| Some(response.config_options))
                    .map_err(|_| "invalid session/set_config_option response".to_owned())
            }
            Ok(_) => Ok(None),
            Err(error) => Err(error.to_string()),
        };
        self.send(WorkerEventKind::ConfigResult {
            seq,
            option_id,
            result,
        });
    }

    fn set_title(&mut self, title: String) {
        if self.session_capabilities.title.is_none() || title.trim().is_empty() {
            return;
        }
        let _ = self.connection.set_session_title(&self.session, &title);
    }

    fn read_title(&mut self, workspace: &Path) {
        if self.session_capabilities.list.is_some() && self.pending_title.is_none() {
            self.pending_title = self.connection.start_list_sessions(workspace).ok();
        }
    }

    fn set_config(&mut self, seq: u64, option_id: String, value: SessionConfigOptionValue) {
        let request = acp::wire::SetSessionConfigOptionRequest::new(
            self.session.clone(),
            option_id.clone(),
            value,
        );
        self.start_config_request(
            seq,
            option_id,
            request,
            acp::wire::AGENT_METHOD_NAMES.session_set_config_option,
        );
    }

    fn set_mode(&mut self, seq: u64, option_id: String, mode_id: String) {
        let request = acp::wire::SetSessionModeRequest::new(self.session.clone(), mode_id);
        self.start_config_request(
            seq,
            option_id,
            request,
            acp::wire::AGENT_METHOD_NAMES.session_set_mode,
        );
    }

    fn set_model(&mut self, seq: u64, option_id: String, model_id: String) {
        let request = serde_json::json!({
            "sessionId": self.session,
            "modelId": model_id,
        });
        self.start_config_request(
            seq,
            option_id,
            request,
            acp::wire::LEGACY_SESSION_SET_MODEL_METHOD,
        );
    }

    fn start_config_request<T: Serialize>(
        &mut self,
        seq: u64,
        option_id: String,
        request: T,
        method: &str,
    ) {
        let params = match serde_json::to_value(request) {
            Ok(params) => params,
            Err(error) => {
                self.send(WorkerEventKind::ConfigResult {
                    seq,
                    option_id,
                    result: Err(format!("could not encode {method} params: {error}")),
                });
                return;
            }
        };
        match self.connection.start_request(method, &params) {
            Ok(id) => {
                let pending = if method == acp::wire::AGENT_METHOD_NAMES.session_set_mode {
                    PendingConfigRequest::Mode { seq, option_id }
                } else if method == acp::wire::LEGACY_SESSION_SET_MODEL_METHOD {
                    PendingConfigRequest::Model { seq, option_id }
                } else {
                    PendingConfigRequest::Option { seq, option_id }
                };
                self.pending_configs.insert(id, pending);
            }
            Err(error) => {
                self.send(WorkerEventKind::ConfigResult {
                    seq,
                    option_id,
                    result: Err(error.to_string()),
                });
            }
        }
    }

    fn handle_permission_decision(&mut self, local_id: u64, decision: PermissionDecision) {
        let Some(request) = self.permissions.remove(&local_id) else {
            return;
        };
        let outcome = match decision {
            PermissionDecision::Selected(option) => {
                acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(option))
            }
            PermissionDecision::Cancelled => acp::RequestPermissionOutcome::Cancelled,
        };
        let _ = request.respond_permission(outcome);
    }
}

fn permission_choices(options: &[PermissionOption]) -> Vec<AdapterPermissionChoice> {
    options
        .iter()
        .map(|option| AdapterPermissionChoice {
            option_id: option.option_id.to_string(),
            name: option.name.clone(),
            kind: match option.kind {
                crate::acp::wire::PermissionOptionKind::AllowOnce => {
                    crate::api::approvals::AdapterPermissionKind::AllowOnce
                }
                crate::acp::wire::PermissionOptionKind::AllowAlways => {
                    crate::api::approvals::AdapterPermissionKind::AllowAlways
                }
                crate::acp::wire::PermissionOptionKind::RejectOnce => {
                    crate::api::approvals::AdapterPermissionKind::RejectOnce
                }
                crate::acp::wire::PermissionOptionKind::RejectAlways => {
                    crate::api::approvals::AdapterPermissionKind::RejectAlways
                }
                _ => crate::api::approvals::AdapterPermissionKind::Unknown,
            },
        })
        .collect()
}

fn select_subagent_option(
    connection: &Connection,
    session: &SessionId,
    category: &str,
    value: &str,
    options: &mut Vec<SessionConfigOption>,
    models: &mut Option<Box<LegacySessionModelState>>,
) -> Result<(), String> {
    let config =
        super::session_config::config_state_from(options.clone(), None, models.as_deref().cloned());
    let label = if category == "model" {
        "model"
    } else {
        "reasoning effort"
    };
    let option = config
        .options
        .iter()
        .find(|option| option.category == category)
        .ok_or_else(|| format!("The adapter did not advertise a {label} selector."))?;
    let ConfigControl::Select { current, choices } = &option.control else {
        return Err(format!("The adapter did not advertise {label} choices."));
    };
    if current == value {
        return Ok(());
    }
    if !choices.iter().any(|choice| choice.value == value) {
        return Err(format!(
            "The adapter does not offer {label} {value}. Available IDs: {}",
            choices
                .iter()
                .map(|choice| choice.value.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if option.legacy_model {
        connection
            .set_legacy_session_model(session, value, Duration::from_secs(8))
            .map_err(|error| error.to_string())?;
        if let Some(models) = models {
            models.current_model_id = value.to_owned();
        }
    } else {
        let response = connection
            .set_session_config_option(
                session,
                option.id.clone(),
                SessionConfigOptionValue::value_id(value.to_owned()),
                Duration::from_secs(8),
            )
            .map_err(|error| error.to_string())?;
        *options = response.config_options;
        let updated = super::session_config::config_state_from(options.clone(), None, None);
        if !updated.options.iter().any(|updated| {
            updated.id == option.id && matches!(&updated.control, ConfigControl::Select { current, .. } if current == value)
        }) {
            return Err(format!("The adapter did not confirm {label} {value}."));
        }
    }
    Ok(())
}

/// Puts back the settings a released session had. A reopened adapter session
/// may start from its defaults. A setting the adapter refuses stays as it is.
fn restore_settings(
    connection: &Connection,
    session: &SessionId,
    saved: &BTreeMap<String, String>,
    options: &mut Vec<SessionConfigOption>,
    modes: &mut Option<Box<SessionModeState>>,
    models: &mut Option<Box<LegacySessionModelState>>,
) {
    let timeout = Duration::from_secs(8);
    let state = |options: &[SessionConfigOption],
                 modes: &Option<Box<SessionModeState>>,
                 models: &Option<Box<LegacySessionModelState>>| {
        super::session_config::config_state_from(
            options.to_vec(),
            modes.as_deref().cloned(),
            models.as_deref().cloned(),
        )
    };
    // The model goes first: other choices can depend on it.
    let mut ids = state(options, modes, models).options;
    ids.sort_by_key(|option| option.category != "model");
    for id in ids.into_iter().map(|option| option.id) {
        let Some(wanted) = saved.get(&id) else {
            continue;
        };
        let current = state(options, modes, models);
        let Some(option) = current.options.iter().find(|option| option.id == id) else {
            continue;
        };
        let value = match &option.control {
            ConfigControl::Select { current, choices }
                if current != wanted && choices.iter().any(|choice| choice.value == *wanted) =>
            {
                if option.legacy_mode {
                    if connection.set_session_mode(session, wanted.clone(), timeout).is_ok()
                        && let Some(modes) = modes
                    {
                        modes.current_mode_id = wanted.clone().into();
                    }
                    continue;
                }
                if option.legacy_model {
                    if connection
                        .set_legacy_session_model(session, wanted, timeout)
                        .is_ok()
                        && let Some(models) = models
                    {
                        models.current_model_id = wanted.clone();
                    }
                    continue;
                }
                SessionConfigOptionValue::value_id(wanted.clone())
            }
            ConfigControl::Boolean { current } if current.to_string() != *wanted => {
                SessionConfigOptionValue::boolean(wanted == "true")
            }
            _ => continue,
        };
        if let Ok(response) =
            connection.set_session_config_option(session, option.id.clone(), value, timeout)
        {
            *options = response.config_options;
        }
    }
}

pub(super) fn worker_main(
    setup: WorkerSetup,
    launch: LaunchProvider,
    commands: Receiver<WorkerCommand>,
    events: Sender<WorkerEvent>,
) {
    let WorkerSetup {
        worker,
        segment,
        agent,
        workspace,
        generation,
        initial,
        existing,
        extra_env,
        subagent,
        mention_subagents,
        mcp_servers,
        stop,
        restore,
    } = setup;
    let outcome = match setup_connection(
        agent,
        &workspace,
        existing.as_ref(),
        &launch,
        &extra_env,
        &mcp_servers,
        &stop,
        &commands,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = send_worker_event(
                &events,
                worker,
                segment,
                generation,
                WorkerEventKind::SetupFailed {
                    ticket: initial.as_ref().map(|prompt| prompt.ticket),
                    error,
                },
            );
            return;
        }
    };
    let (
        connection,
        session,
        mut config_options,
        mut modes,
        mut models,
        prompt_capabilities,
        session_capabilities,
        supports_steering,
        replay,
        reopenable,
        mut pending,
    ) = match outcome {
        SetupOutcome::Ready {
            connection,
            session,
            config_options,
            modes,
            models,
            prompt_capabilities,
            session_capabilities,
            supports_steering,
            replay,
            reopenable,
            pending,
        } => (
            connection,
            session,
            config_options,
            modes,
            models,
            prompt_capabilities,
            session_capabilities,
            supports_steering,
            replay,
            reopenable,
            pending,
        ),
        SetupOutcome::Stopped { pending } => {
            if let Some(prompt) = initial.as_ref()
                && pending
                    .iter()
                    .any(|command| matches!(command, WorkerCommand::Cancel))
            {
                let _ = send_worker_event(
                    &events,
                    worker,
                    segment,
                    generation,
                    WorkerEventKind::PromptFinished {
                        ticket: prompt.ticket,
                        result: Ok(StopReason::Cancelled),
                    },
                );
            }
            return;
        }
    };
    if let Some(subagent) = subagent
        && let Err(message) = [
            ("model", subagent.model),
            ("thought_level", subagent.effort),
        ]
        .into_iter()
        .try_for_each(|(category, value)| {
            if let Some(value) = value {
                select_subagent_option(
                    &connection,
                    &session,
                    category,
                    &value,
                    &mut config_options,
                    &mut models,
                )?;
            }
            Ok::<_, String>(())
        })
    {
        let _ = connection.shutdown();
        let _ = send_worker_event(
            &events,
            worker,
            segment,
            generation,
            WorkerEventKind::SetupFailed {
                ticket: initial.as_ref().map(|prompt| prompt.ticket),
                error: message.into(),
            },
        );
        return;
    }
    restore_settings(&connection, &session, &restore, &mut config_options, &mut modes, &mut models);
    let pid = connection.pid();
    let mut worker = Worker {
        worker,
        segment,
        generation,
        session: session.clone(),
        connection,
        prompt_capabilities,
        session_capabilities,
        supports_steering,
        pending_title: None,
        current: None,
        pending_steers: HashMap::new(),
        permissions: HashMap::new(),
        pending_configs: HashMap::new(),
        next_permission: 1,
        mention_subagents,
        mention_file_links: true,
        workspace_hint: crate::app::workspace_context::discover(&workspace, agent).supplement,
        events,
    };
    let mut initial = initial;
    let mut deferred = Vec::<WorkerPrompt>::new();
    let mut stopped = stop.load(Ordering::SeqCst);
    while !stopped {
        match commands.try_recv() {
            Ok(WorkerCommand::Shutdown) => {
                pending.push(WorkerCommand::Shutdown);
                stopped = true;
            }
            Ok(command) => pending.push(command),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => stopped = true,
        }
    }
    if stopped || stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    if !worker.send(WorkerEventKind::Ready {
        session,
        config_options,
        modes: modes.map(|modes| *modes),
        models: models.map(|models| *models),
        replay,
        supports_images: worker.prompt_capabilities.image,
        supports_steering: worker.supports_steering,
        pid,
        reopenable,
    }) {
        return;
    }
    if stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    while !pending.is_empty() && !stopped {
        match pending.remove(0) {
            WorkerCommand::Shutdown => stopped = true,
            WorkerCommand::Cancel => {
                if let Some(prompt) = initial.take() {
                    worker.cancel();
                    let _ = worker.send(WorkerEventKind::PromptFinished {
                        ticket: prompt.ticket,
                        result: Ok(StopReason::Cancelled),
                    });
                } else if deferred.is_empty() {
                    worker.cancel();
                } else {
                    // A prompt queued during setup was cancelled before it
                    // reached the adapter. Finish it locally so the queue can
                    // advance instead of losing the cancellation.
                    for prompt in deferred.drain(..) {
                        let _ = worker.send(WorkerEventKind::PromptFinished {
                            ticket: prompt.ticket,
                            result: Ok(StopReason::Cancelled),
                        });
                    }
                }
            }
            WorkerCommand::Prompt(prompt) => deferred.push(prompt),
            WorkerCommand::Steer(steer) => worker.steer(steer),
            WorkerCommand::Permission { local_id, decision } => {
                worker.handle_permission_decision(local_id, decision);
            }
            WorkerCommand::SetConfig {
                seq,
                option_id,
                value,
            } => worker.set_config(seq, option_id, value),
            WorkerCommand::SetMode {
                seq,
                option_id,
                mode_id,
            } => worker.set_mode(seq, option_id, mode_id),
            WorkerCommand::SetModel {
                seq,
                option_id,
                model_id,
            } => worker.set_model(seq, option_id, model_id),
            WorkerCommand::SetTitle { title } => worker.set_title(title),
            WorkerCommand::ReadTitle { workspace } => worker.read_title(&workspace),
        }
    }
    if stopped || stop.load(Ordering::SeqCst) {
        worker.dismiss_permissions();
        let _ = worker.connection.shutdown();
        return;
    }
    for prompt in deferred {
        worker.prompt(prompt);
    }
    if let Some(prompt) = initial {
        worker.prompt(prompt);
    }

    loop {
        loop {
            match commands.try_recv() {
                Ok(WorkerCommand::Prompt(prompt)) => worker.prompt(prompt),
                Ok(WorkerCommand::Steer(steer)) => worker.steer(steer),
                Ok(WorkerCommand::Cancel) => worker.cancel(),
                Ok(WorkerCommand::Permission { local_id, decision }) => {
                    worker.handle_permission_decision(local_id, decision);
                }
                Ok(WorkerCommand::SetConfig {
                    seq,
                    option_id,
                    value,
                }) => worker.set_config(seq, option_id, value),
                Ok(WorkerCommand::SetMode {
                    seq,
                    option_id,
                    mode_id,
                }) => worker.set_mode(seq, option_id, mode_id),
                Ok(WorkerCommand::SetModel {
                    seq,
                    option_id,
                    model_id,
                }) => worker.set_model(seq, option_id, model_id),
                Ok(WorkerCommand::SetTitle { title }) => worker.set_title(title),
                Ok(WorkerCommand::ReadTitle { workspace }) => worker.read_title(&workspace),
                Ok(WorkerCommand::Shutdown) => {
                    worker.fail_pending_steers(
                        "The connection closed while steering; delivery is uncertain.",
                    );
                    worker.dismiss_permissions();
                    let _ = worker.connection.shutdown();
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    worker.fail_pending_steers(
                        "The connection closed while steering; delivery is uncertain.",
                    );
                    worker.dismiss_permissions();
                    let _ = worker.connection.shutdown();
                    return;
                }
            }
        }

        match worker.connection.recv_event(EVENT_POLL) {
            Ok(Event::SessionUpdate(notification)) => {
                let ticket = worker.current.as_ref().map(|(ticket, _)| *ticket);
                let session = notification.session_id.clone();
                let update = notification.update;
                if !worker.send(WorkerEventKind::Update {
                    session,
                    ticket,
                    update: Box::new(update),
                }) {
                    return;
                }
            }
            Ok(Event::LegacyCurrentModelUpdate(update)) => {
                if !worker.send(WorkerEventKind::LegacyModelUpdate {
                    session: update.session_id.clone(),
                    model_id: update.model_id.clone(),
                }) {
                    return;
                }
            }
            Ok(Event::ClientRequest(request)) => worker.handle_client_request(request),
            Ok(Event::Response(response)) => {
                worker.handle_response(response.id, response.result);
            }
            Ok(Event::ProtocolError(error)) => {
                worker.send(WorkerEventKind::Notice {
                    message: format!("Agent protocol error: {}", error.message),
                });
            }
            Ok(Event::Closed(reason)) => {
                worker.fail_pending_steers(
                    "The connection closed while steering; delivery is uncertain.",
                );
                worker.dismiss_permissions();
                worker.send(WorkerEventKind::Closed { reason });
                let _ = worker.connection.shutdown();
                return;
            }
            Err(acp::EventRecvError::Timeout) => {}
            Err(acp::EventRecvError::Closed) => {
                worker.fail_pending_steers(
                    "The connection closed while steering; delivery is uncertain.",
                );
                worker.dismiss_permissions();
                worker.send(WorkerEventKind::Closed {
                    reason: CloseReason::Eof,
                });
                return;
            }
        }
    }
}

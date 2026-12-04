use super::*;

impl Controller {
    /// Submits a session configuration change by stable adapter ID. The local
    /// selection is updated immediately and reconciled with the adapter's
    /// authoritative `configOptions` or a failure notice.
    pub fn configure(&mut self, id: ThreadId, option_id: &str, selection: ConfigSelection) -> bool {
        let Some(thread) = self.chat.thread(id) else {
            return false;
        };
        let Some(segment) = thread.active_segment else {
            return false;
        };
        let Some(option) = self
            .configs
            .get(&id)
            .and_then(|state| state.options.iter().find(|option| option.id == option_id))
            .cloned()
        else {
            return false;
        };
        let (value, submitted) = match (&option.control, &selection) {
            (ConfigControl::Select { choices, .. }, ConfigSelection::Value(value)) => {
                if !choices.iter().any(|choice| choice.value == *value) {
                    return false;
                }
                (
                    value.clone(),
                    ConfigControl::Select {
                        current: value.clone(),
                        choices: choices.clone(),
                    },
                )
            }
            (ConfigControl::Boolean { .. }, ConfigSelection::Boolean(value)) => {
                if option.legacy_mode || option.legacy_model {
                    return false;
                }
                (
                    value.to_string(),
                    ConfigControl::Boolean { current: *value },
                )
            }
            _ => return false,
        };
        let Some(worker) = self.workers.get(&segment) else {
            return false;
        };
        if worker.state != RuntimeState::Alive {
            return false;
        }
        let tx = worker.tx.clone();
        let seq = {
            let next = self.config_seq.entry(id).or_insert(0);
            *next = next.wrapping_add(1);
            *next
        };
        let command = if option.legacy_mode {
            WorkerCommand::SetMode {
                seq,
                option_id: option.id.clone(),
                mode_id: value,
            }
        } else if option.legacy_model {
            WorkerCommand::SetModel {
                seq,
                option_id: option.id.clone(),
                model_id: value,
            }
        } else {
            let value = match &selection {
                ConfigSelection::Value(value) => SessionConfigOptionValue::value_id(value.clone()),
                ConfigSelection::Boolean(value) => SessionConfigOptionValue::boolean(*value),
            };
            WorkerCommand::SetConfig {
                seq,
                option_id: option.id.clone(),
                value,
            }
        };
        let tracking = self.config_tracking.entry(id).or_default();
        let entry = tracking
            .entry(option.id.clone())
            .or_insert_with(|| ConfigOptionTracking {
                latest_requested: seq,
                latest_applied: 0,
                notification_epoch: 0,
                authoritative: Some(option.control.clone()),
            });
        entry.latest_requested = seq;
        if entry.authoritative.is_none() {
            entry.authoritative = Some(option.control.clone());
        }
        self.pending_config.insert(
            (id, seq),
            PendingConfigEdit {
                option_id: option.id.clone(),
                submitted: submitted.clone(),
                notification_epoch: entry.notification_epoch,
            },
        );
        if let Some(current) = self.configs.get_mut(&id).and_then(|state| {
            state
                .options
                .iter_mut()
                .find(|option| option.id == option_id)
        }) {
            current.control = submitted;
        }
        if tx.send(command).is_err() {
            self.pending_config.remove(&(id, seq));
            self.restore_authoritative(id, &option.id);
            return false;
        }
        self.touch();
        true
    }

    /// Replaces one agent's launch fields. The production launch provider reads
    /// the same values on the next prompt, so tests and chats agree.

    pub(super) fn apply_config_update(
        &mut self,
        thread_id: ThreadId,
        update: ConfigOptionUpdate,
    ) -> bool {
        let previous = self.configs.get(&thread_id).cloned().unwrap_or_default();
        let usage = previous.usage;
        let mut state = config_state_from(update.config_options, None, None);
        merge_legacy_options(&mut state, &previous.options);
        let pending = self.pending_options(thread_id);
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            for option in &mut state.options {
                if option.legacy_mode || option.legacy_model {
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                    continue;
                }
                let entry =
                    tracking
                        .entry(option.id.clone())
                        .or_insert_with(|| ConfigOptionTracking {
                            latest_requested: 0,
                            latest_applied: 0,
                            notification_epoch: 0,
                            authoritative: Some(option.control.clone()),
                        });
                if pending.contains(&option.id) {
                    entry.authoritative = Some(option.control.clone());
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                } else {
                    entry.authoritative = Some(option.control.clone());
                    entry.latest_applied = entry.latest_applied.max(entry.latest_requested);
                }
            }
        }
        state.usage = usage;
        let changed = self.configs.get(&thread_id) != Some(&state);
        self.configs.insert(thread_id, state);
        changed
    }

    pub(super) fn pending_options(&self, thread_id: ThreadId) -> Vec<String> {
        self.pending_config
            .iter()
            .filter(|((thread, _), _)| *thread == thread_id)
            .map(|(_, edit)| edit.option_id.clone())
            .collect()
    }

    pub(super) fn apply_usage(&mut self, thread_id: ThreadId, usage: &UsageUpdate) -> bool {
        if usage.size == 0 {
            return false;
        }
        let state = self.configs.entry(thread_id).or_default();
        let next = Some(ContextUsage {
            used: usage.used,
            size: usage.size,
        });
        if state.usage == next {
            return false;
        }
        state.usage = next;
        true
    }

    pub(super) fn apply_current_mode(
        &mut self,
        thread_id: ThreadId,
        update: &CurrentModeUpdate,
    ) -> bool {
        self.apply_current_selection(thread_id, "mode", &update.current_mode_id.to_string())
    }

    pub(super) fn apply_current_selection(
        &mut self,
        thread_id: ThreadId,
        category: &str,
        value: &str,
    ) -> bool {
        let Some(option) = self.configs.get(&thread_id).and_then(|state| {
            state
                .options
                .iter()
                .find(|option| option.category == category)
        }) else {
            return false;
        };
        let ConfigControl::Select { current, choices } = &option.control else {
            return false;
        };
        if !option.legacy_mode
            && !option.legacy_model
            && !choices.iter().any(|choice| choice.value == value)
        {
            return false;
        }
        let option_id = option.id.clone();
        let control = ConfigControl::Select {
            current: value.to_owned(),
            choices: choices.clone(),
        };
        let changed = current != value;
        if let Some(option) = self.configs.get_mut(&thread_id).and_then(|state| {
            state
                .options
                .iter_mut()
                .find(|option| option.id == option_id)
        }) {
            option.control = control.clone();
        }
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            let entry = tracking
                .entry(option_id.clone())
                .or_insert_with(|| ConfigOptionTracking {
                    latest_requested: 0,
                    latest_applied: 0,
                    notification_epoch: 0,
                    authoritative: Some(control.clone()),
                });
            entry.authoritative = Some(control);
            entry.notification_epoch = entry.notification_epoch.wrapping_add(1);
        }
        changed
    }

    pub(super) fn apply_config_result(
        &mut self,
        segment: SegmentId,
        seq: u64,
        option_id: String,
        result: Result<Option<Vec<SessionConfigOption>>, String>,
    ) -> bool {
        let Some(thread_id) = self.thread_for_segment(segment) else {
            return false;
        };
        match result {
            Ok(Some(options)) => self.apply_config_snapshot(thread_id, seq, &option_id, options),
            Ok(None) => self.apply_config_ack(thread_id, seq),
            Err(message) => self.apply_config_failure(thread_id, seq, message),
        }
    }

    fn apply_config_ack(&mut self, thread_id: ThreadId, seq: u64) -> bool {
        let Some(pending) = self.pending_config.remove(&(thread_id, seq)) else {
            return false;
        };
        let newer_pending = self.pending_config.iter().any(|((thread, other), edit)| {
            *thread == thread_id && *other > seq && edit.option_id == pending.option_id
        });
        let mut authoritative = None;
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            let entry = tracking
                .entry(pending.option_id.clone())
                .or_insert_with(|| ConfigOptionTracking {
                    latest_requested: seq,
                    latest_applied: 0,
                    notification_epoch: 0,
                    authoritative: Some(pending.submitted.clone()),
                });
            let notification_newer = pending.notification_epoch < entry.notification_epoch;
            if !notification_newer && seq > entry.latest_applied {
                entry.authoritative = Some(pending.submitted.clone());
            }
            if seq > entry.latest_applied {
                entry.latest_applied = seq;
            }
            if !newer_pending {
                authoritative = entry.authoritative.clone();
            }
        }
        self.pending_config.retain(|(thread, other), edit| {
            !(*thread == thread_id && *other < seq && edit.option_id == pending.option_id)
        });
        authoritative
            .is_some_and(|control| self.set_config_control(thread_id, &pending.option_id, control))
    }

    fn apply_config_failure(&mut self, thread_id: ThreadId, seq: u64, message: String) -> bool {
        let Some(pending) = self.pending_config.remove(&(thread_id, seq)) else {
            return false;
        };
        let newer_pending = self.pending_config.iter().any(|((thread, other), edit)| {
            *thread == thread_id && *other > seq && edit.option_id == pending.option_id
        });
        self.pending_config.retain(|(thread, other), edit| {
            !(*thread == thread_id && *other < seq && edit.option_id == pending.option_id)
        });
        if newer_pending {
            return false;
        }
        self.restore_authoritative(thread_id, &pending.option_id);
        let label = self
            .configs
            .get(&thread_id)
            .and_then(|state| {
                state
                    .options
                    .iter()
                    .find(|option| option.id == pending.option_id)
                    .map(|option| option.label.clone())
            })
            .unwrap_or(pending.option_id);
        let lower = message.to_ascii_lowercase();
        let notice = if lower.contains("method not found") {
            format!("This adapter does not support changing {label}.")
        } else if lower.contains("auth") || lower.contains("login") {
            format!("{label} needs an authenticated adapter session: {message}")
        } else {
            format!("Could not change {label}: {message}")
        };
        self.push_notice(thread_id, MessageKind::Error, notice);
        true
    }

    /// Merges one authoritative `configOptions` snapshot. A snapshot updates the
    /// option it answers even when that option has a newer outstanding request;
    /// other options only adopt the snapshot's selected value when they have no
    /// outstanding request and it is at least as new as their last submission.
    /// Advertised choices and labels still follow the latest snapshot in arrival
    /// order, so model-dependent groups do not go stale, and the merged control
    /// becomes the rollback authority. The optimistic display survives while any
    /// request for the option is pending.
    pub(super) fn apply_config_snapshot(
        &mut self,
        thread_id: ThreadId,
        seq: u64,
        target_id: &str,
        options: Vec<SessionConfigOption>,
    ) -> bool {
        let previous = self.configs.get(&thread_id).cloned().unwrap_or_default();
        let usage = previous.usage;
        let mut state = config_state_from(options, None, None);
        merge_legacy_options(&mut state, &previous.options);
        self.pending_config.retain(|(thread, pending_seq), edit| {
            !(*thread == thread_id && *pending_seq <= seq && edit.option_id == target_id)
        });
        let pending = self.pending_options(thread_id);
        {
            let tracking = self.config_tracking.entry(thread_id).or_default();
            for option in &mut state.options {
                if option.legacy_mode || option.legacy_model {
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                    continue;
                }
                let entry =
                    tracking
                        .entry(option.id.clone())
                        .or_insert_with(|| ConfigOptionTracking {
                            latest_requested: 0,
                            latest_applied: 0,
                            notification_epoch: 0,
                            authoritative: Some(option.control.clone()),
                        });
                let is_target = option.id == target_id;
                let has_pending = pending.contains(&option.id);
                let stale = seq <= entry.latest_applied;
                let apply_value =
                    !stale && (is_target || (!has_pending && seq >= entry.latest_requested));
                if apply_value {
                    entry.authoritative = Some(option.control.clone());
                    entry.latest_applied = seq;
                }
                if has_pending {
                    if let Some(authoritative) = entry.authoritative.clone() {
                        entry.authoritative = Some(merge_snapshot_choices(
                            authoritative,
                            option.control.clone(),
                        ));
                    }
                    if let Some(previous) = previous
                        .options
                        .iter()
                        .find(|candidate| candidate.id == option.id)
                    {
                        option.control = previous.control.clone();
                    }
                } else if !apply_value && let Some(authoritative) = entry.authoritative.clone() {
                    let merged = merge_snapshot_choices(authoritative, option.control.clone());
                    entry.authoritative = Some(merged.clone());
                    option.control = merged;
                }
            }
        }
        state.usage = usage;
        let changed = self.configs.get(&thread_id) != Some(&state);
        self.configs.insert(thread_id, state);
        changed
    }

    fn set_config_control(
        &mut self,
        thread_id: ThreadId,
        option_id: &str,
        control: ConfigControl,
    ) -> bool {
        let Some(option) = self.configs.get_mut(&thread_id).and_then(|state| {
            state
                .options
                .iter_mut()
                .find(|option| option.id == option_id)
        }) else {
            return false;
        };
        if option.control == control {
            return false;
        }
        option.control = control;
        true
    }

    pub(super) fn restore_authoritative(&mut self, thread_id: ThreadId, option_id: &str) -> bool {
        let Some(control) = self
            .config_tracking
            .get(&thread_id)
            .and_then(|tracking| tracking.get(option_id))
            .and_then(|entry| entry.authoritative.clone())
        else {
            return false;
        };
        self.set_config_control(thread_id, option_id, control)
    }
}

pub(super) fn config_state_from(
    options: Vec<SessionConfigOption>,
    modes: Option<SessionModeState>,
    models: Option<LegacySessionModelState>,
) -> SessionConfigState {
    let mut options: Vec<ConfigOption> = options.iter().filter_map(config_option_from).collect();
    if !options.iter().any(|option| option.category == "mode")
        && let Some(modes) = modes
    {
        options.insert(0, legacy_mode_from(&modes));
    }
    if !options.iter().any(|option| option.category == "model")
        && let Some(models) = models
    {
        options.push(legacy_model_from(&models));
    }
    SessionConfigState {
        options,
        usage: None,
    }
}

/// Keeps legacy mode and model controls that a typed `configOptions` snapshot
/// cannot carry. Current option categories always win over legacy fields.
fn merge_legacy_options(state: &mut SessionConfigState, previous: &[ConfigOption]) {
    if !state.options.iter().any(|option| option.category == "mode")
        && let Some(mode) = previous.iter().find(|option| option.legacy_mode)
    {
        state.options.insert(0, mode.clone());
    }
    if !state
        .options
        .iter()
        .any(|option| option.category == "model")
        && let Some(model) = previous.iter().find(|option| option.legacy_model)
    {
        state.options.push(model.clone());
    }
}

fn config_option_from(option: &SessionConfigOption) -> Option<ConfigOption> {
    let control = match &option.kind {
        SessionConfigKind::Select(select) => ConfigControl::Select {
            current: select.current_value.to_string(),
            choices: config_choices(&select.options),
        },
        SessionConfigKind::Boolean(boolean) => ConfigControl::Boolean {
            current: boolean.current_value,
        },
        _ => return None,
    };
    Some(ConfigOption {
        id: option.id.to_string(),
        label: option.name.clone(),
        description: option.description.clone(),
        category: config_category(option.category.as_ref()),
        legacy_mode: false,
        legacy_model: false,
        control,
    })
}

fn config_choices(options: &SessionConfigSelectOptions) -> Vec<ConfigChoice> {
    fn choice(option: &crate::acp::wire::SessionConfigSelectOption, group: &str) -> ConfigChoice {
        ConfigChoice {
            value: option.value.to_string(),
            label: option.name.clone(),
            group: group.to_owned(),
        }
    }
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => {
            options.iter().map(|option| choice(option, "")).collect()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| {
                group
                    .options
                    .iter()
                    .map(move |option| choice(option, &group.name))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Keeps an already-applied selection while adopting the newest advertised
/// choices, labels and groups from a snapshot that did not answer this option.
fn merge_snapshot_choices(applied: ConfigControl, snapshot: ConfigControl) -> ConfigControl {
    match (applied, snapshot) {
        (ConfigControl::Select { current, .. }, ConfigControl::Select { choices, .. }) => {
            ConfigControl::Select { current, choices }
        }
        (applied, _) => applied,
    }
}

fn config_category(category: Option<&SessionConfigOptionCategory>) -> String {
    match category {
        Some(SessionConfigOptionCategory::Mode) => "mode",
        Some(SessionConfigOptionCategory::Model) => "model",
        Some(SessionConfigOptionCategory::ModelConfig) => "model_config",
        Some(SessionConfigOptionCategory::ThoughtLevel) => "thought_level",
        Some(SessionConfigOptionCategory::Other(other)) => other.as_str(),
        _ => "",
    }
    .to_owned()
}

fn legacy_mode_from(modes: &SessionModeState) -> ConfigOption {
    ConfigOption {
        id: LEGACY_MODE_ID.to_owned(),
        label: "Mode".into(),
        description: None,
        category: "mode".into(),
        legacy_mode: true,
        legacy_model: false,
        control: ConfigControl::Select {
            current: modes.current_mode_id.to_string(),
            choices: modes
                .available_modes
                .iter()
                .map(|mode| ConfigChoice {
                    value: mode.id.to_string(),
                    label: mode.name.clone(),
                    group: String::new(),
                })
                .collect(),
        },
    }
}

fn legacy_model_from(models: &LegacySessionModelState) -> ConfigOption {
    ConfigOption {
        id: LEGACY_MODEL_ID.to_owned(),
        label: "Model".into(),
        description: None,
        category: "model".into(),
        legacy_mode: false,
        legacy_model: true,
        control: ConfigControl::Select {
            current: models.current_model_id.clone(),
            choices: models
                .available_models
                .iter()
                .map(|model| ConfigChoice {
                    value: model.model_id.clone(),
                    label: model.name.clone(),
                    group: String::new(),
                })
                .collect(),
        },
    }
}

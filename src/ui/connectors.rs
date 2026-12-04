use super::{AgentConfig, AppWindow, Shared, ViewState, refresh, sync_rows};
use crate::agents::{self, AgentId, ConnectorTemplate};
use crate::app::{Controller, login_hint};
use crate::managed::{self, ManagedStatus};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

struct AgentCheckOutcome {
    agent: AgentId,
    revision: u64,
    result: Result<agents::AgentCheck, agents::CheckError>,
}

pub(super) fn agent_from_config(config: &AgentConfig) -> Option<AgentId> {
    AgentId::parse(config.id.as_str())
}

fn config_for(controller: &Controller, id: AgentId) -> Option<AgentConfig> {
    let setting = controller.agent_setting(id)?;
    let mut config = AgentConfig {
        id: setting.id.into(),
        name: controller.agent_settings().name(id).into(),
        name_entry: setting.name.into(),
        template: id.display_name().into(),
        custom: id.is_profile(),
        archived: setting.archived,
        removable: controller.can_remove_connector(id),
        cli: id.cli().into(),
        command: setting.command.into(),
        args: setting.args.into(),
        env: setting.env.into(),
        enabled: setting.enabled,
        ..Default::default()
    };
    detect_agent(&mut config);
    if !id.is_profile() {
        apply_managed_status(&mut config, &controller.managed_status(id));
    }
    Some(config)
}

pub(super) fn agent_defaults(controller: &Controller) -> Vec<AgentConfig> {
    controller
        .agent_settings()
        .ids()
        .filter_map(|id| config_for(controller, id))
        .collect()
}

fn selectable(config: &AgentConfig) -> bool {
    config.enabled && !config.archived && !config.name.is_empty()
}

pub(super) fn choices(
    cfgs: &VecModel<AgentConfig>,
    current: Option<AgentId>,
) -> Vec<(AgentId, SharedString)> {
    let mut options = cfgs
        .iter()
        .filter(|config| selectable(config))
        .filter_map(|config| agent_from_config(&config).map(|id| (id, config.name)))
        .collect::<Vec<_>>();
    if let Some(id) = current
        && !options.iter().any(|(agent, _)| *agent == id)
    {
        let name = cfgs
            .iter()
            .find(|config| agent_from_config(config) == Some(id))
            .map_or_else(|| id.display_name().into(), |config| config.name);
        options.insert(0, (id, name));
    }
    options
}

pub(super) fn choice_names(options: &[(AgentId, SharedString)]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        options
            .iter()
            .map(|(_, name)| name.clone())
            .collect::<Vec<_>>(),
    ))
}

pub(super) fn enabled_agent_at(cfgs: &VecModel<AgentConfig>, row: usize) -> Option<AgentId> {
    cfgs.iter()
        .filter(selectable)
        .nth(row)
        .and_then(|config| agent_from_config(&config))
}

pub(super) fn sync_enabled_agents(ui: &AppWindow, cfgs: &VecModel<AgentConfig>) {
    let names = choices(cfgs, None)
        .into_iter()
        .map(|(_, name)| name)
        .collect::<Vec<_>>();
    if !ui.get_agents().iter().eq(names.iter().cloned()) {
        ui.set_agents(ModelRc::new(VecModel::from(names)));
    }
}

fn apply_managed_status(config: &mut AgentConfig, status: &ManagedStatus) {
    config.managed = status.installed;
    config.managed_version = status.version.clone().unwrap_or_default().into();
    config.install_status = status.state.clone().into();
    config.install_progress = status.progress;
    config.install_detail = status.detail.clone().into();
    config.install_can_cancel = matches!(
        status.state.as_str(),
        "downloading" | "verifying" | "installing" | "checking"
    );
}

pub(super) fn sync_configs(ui: &AppWindow, cfgs: &VecModel<AgentConfig>, controller: &Controller) {
    let mut rows = cfgs
        .iter()
        .filter_map(|mut row| {
            let agent = agent_from_config(&row)?;
            if let Some(setting) = controller.agent_settings().get(agent) {
                if row.command.as_str() != setting.command
                    || row.args.as_str() != setting.args
                    || row.env.as_str() != setting.env
                {
                    row.command = setting.command.as_str().into();
                    row.args = setting.args.as_str().into();
                    row.env = setting.env.as_str().into();
                    detect_agent(&mut row);
                }
                row.name = controller.agent_settings().name(agent).into();
                row.name_entry = setting.name.as_str().into();
                row.enabled = setting.enabled;
                row.archived = setting.archived;
            } else if agent.is_profile() {
                return None;
            }
            row.removable = controller.can_remove_connector(agent);
            if !agent.is_profile() {
                apply_managed_status(&mut row, &controller.managed_status(agent));
            }
            Some(row)
        })
        .collect::<Vec<_>>();
    for agent in controller
        .agent_settings()
        .ids()
        .filter(|agent| agent.is_profile())
    {
        if !rows.iter().any(|row| agent_from_config(row) == Some(agent))
            && let Some(row) = config_for(controller, agent)
        {
            rows.push(row);
        }
    }
    sync_rows(cfgs, rows);
    sync_enabled_agents(ui, cfgs);
}

/// Resolves the CLI and ACP command paths and derives actionable status text.
fn detect_agent(config: &mut AgentConfig) {
    config.cli_path = agents::resolve(&config.cli)
        .map(|path| path.display().to_string())
        .unwrap_or_default()
        .into();
    config.command_path = agents::resolve(&config.command)
        .map(|path| path.display().to_string())
        .unwrap_or_default()
        .into();
    let (status, detail) = if !config.command_path.is_empty() {
        (
            "ready",
            "Adapter detected on PATH. Test runs an ACP initialize handshake.",
        )
    } else if !config.cli_path.is_empty() {
        (
            "no-adapter",
            "The agent is installed, but its ACP adapter was not found. Install the adapter or set the command in Settings.",
        )
    } else {
        (
            "missing",
            "Neither the agent nor its ACP adapter was found on PATH. Install one or set its command in Settings.",
        )
    };
    config.status = status.into();
    config.detail = detail.into();
}

pub(super) fn login_status(config: &AgentConfig, message: &str) -> (String, String) {
    let lower = message.to_ascii_lowercase();
    let login = ["auth", "login", "sign in", "sign-in", "unauthorized"]
        .iter()
        .any(|needle| lower.contains(needle));
    if !login {
        return ("failed".into(), message.into());
    }
    let hint = agent_from_config(config).map_or_else(
        || "Sign in with the adapter's own login flow, then test again.".to_owned(),
        |agent| {
            managed::login_hint_for_command(agent, config.command.as_str())
                .unwrap_or_else(|| login_hint(agent).to_owned())
        },
    );
    ("login-required".into(), format!("{message} {hint}"))
}

pub(super) fn bind(
    ui: &AppWindow,
    controller: Shared<Controller>,
    agent_configs: Rc<VecModel<AgentConfig>>,
    view: &Shared<ViewState>,
) -> Timer {
    let agent_checks = Rc::new(RefCell::new(HashMap::<AgentId, u64>::new()));
    let agent_check_result: Arc<Mutex<Vec<AgentCheckOutcome>>> = Arc::new(Mutex::new(Vec::new()));
    let check_timer = Timer::default();
    {
        let cfgs = agent_configs.clone();
        let checks = agent_checks.clone();
        let results = agent_check_result.clone();
        check_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                let outcomes = results
                    .lock()
                    .map(|mut pending| std::mem::take(&mut *pending))
                    .unwrap_or_default();
                for outcome in outcomes {
                    if checks.borrow().get(&outcome.agent).copied() != Some(outcome.revision) {
                        continue;
                    }
                    let Some((row, mut config)) = cfgs.iter().enumerate().find(|(_, config)| agent_from_config(config) == Some(outcome.agent) && config.status == "checking") else {
                        continue;
                    };
                    match outcome.result {
                        Ok(check) => {
                            config.status = "connected".into();
                            let agent = check
                                .agent_info
                                .as_ref()
                                .map(|info| info.name.as_str())
                                .unwrap_or("unknown");
                            let methods = check
                                .auth_methods
                                .iter()
                                .map(crate::acp::AuthMethod::name)
                                .collect::<Vec<_>>();
                            config.detail = if methods.is_empty() {
                                format!(
                                    "Initialize succeeded: protocol v{}, {agent}.",
                                    check.protocol_version
                                )
                                .into()
                            } else {
                                format!(
                                    "Initialize succeeded with {agent}. Sign-in methods: {}.",
                                    methods.join(", ")
                                )
                                .into()
                            };
                            println!(
                                "[acp] {}: protocol v{}, adapter {agent}, loadSession={}, {} auth method(s)",
                                config.name,
                                check.protocol_version,
                                check.capabilities.load_session,
                                check.auth_methods.len()
                            );
                        }
                        Err(error) => {
                            let (status, detail) = login_status(&config, &error.to_string());
                            config.status = status.into();
                            config.detail = detail.into();
                            println!("[acp] {}: {error}", config.name);
                        }
                    }
                    cfgs.set_row_data(row, config);
                }
            },
        );
    }

    {
        let (weak, cfgs, controller) = (ui.as_weak(), agent_configs.clone(), controller.clone());
        let checks = agent_checks.clone();
        let view = view.clone();
        ui.on_agent_edited(move |i, field, value| {
            let i = i as usize;
            let Some(mut a) = cfgs.row_data(i) else {
                return;
            };
            let Some(agent) = agent_from_config(&a) else {
                return;
            };
            let mut controller = controller.borrow_mut();
            let Some(mut setting) = controller.agent_setting(agent) else {
                return;
            };
            match field.as_str() {
                "name" => setting.name = value.to_string(),
                "enabled" => setting.enabled = value == "1",
                "command" => setting.command = value.to_string(),
                "args" => setting.args = value.to_string(),
                "env" => setting.env = value.to_string(),
                _ => return,
            }
            if field != "name" {
                *checks.borrow_mut().entry(agent).or_insert(0) += 1;
                detect_agent(&mut a);
                cfgs.set_row_data(i, a);
            }
            controller.upsert_agent_setting(setting);
            if let Some(ui) = weak.upgrade() {
                sync_configs(&ui, &cfgs, &controller);
                if field == "name" {
                    refresh(&ui, &controller, &mut view.borrow_mut());
                }
            }
        });
    }

    {
        let cfgs = agent_configs.clone();
        let checks = agent_checks.clone();
        let results = agent_check_result.clone();
        ui.on_agent_test(move |i| {
            let i = i as usize;
            let Some(mut config) = cfgs.row_data(i) else {
                return;
            };
            let Some(agent) = agent_from_config(&config) else {
                return;
            };
            let revision = {
                let mut checks = checks.borrow_mut();
                let revision = checks.entry(agent).or_insert(0);
                *revision += 1;
                *revision
            };
            config.status = "checking".into();
            config.detail = "Running the ACP initialize handshake...".into();
            cfgs.set_row_data(i, config.clone());
            let command = config.command.to_string();
            let args = config.args.to_string();
            let env = config.env.to_string();
            let slot = results.clone();
            std::thread::spawn(move || {
                let result = agents::check_fields(&command, &args, &env, Duration::from_secs(8));
                if let Ok(mut pending) = slot.lock() {
                    pending.push(AgentCheckOutcome {
                        agent,
                        revision,
                        result,
                    });
                }
            });
        });
    }

    {
        let cfgs = agent_configs.clone();
        let controller = controller.clone();
        ui.on_agent_install(move |i| {
            let i = i as usize;
            let Some(mut config) = cfgs.row_data(i) else {
                return;
            };
            let Some(agent) = agent_from_config(&config).filter(|agent| !agent.is_profile()) else {
                config.install_status = "failed".into();
                config.install_detail = "This agent has no managed package.".into();
                cfgs.set_row_data(i, config);
                return;
            };
            let result = {
                let mut controller = controller.borrow_mut();
                if matches!(
                    config.install_status.as_str(),
                    "downloading" | "verifying" | "installing" | "checking"
                ) {
                    controller.cancel_managed_install(agent)
                } else {
                    controller.start_managed_install(agent)
                }
            };
            match result {
                Ok(status) => apply_managed_status(&mut config, &status),
                Err(error) => {
                    config.install_status = "failed".into();
                    config.install_detail = error.into();
                }
            }
            cfgs.set_row_data(i, config);
        });
    }

    {
        let cfgs = agent_configs.clone();
        ui.on_agents_rescan(move || {
            for i in 0..cfgs.row_count() {
                if let Some(mut a) = cfgs.row_data(i) {
                    detect_agent(&mut a);
                    cfgs.set_row_data(i, a);
                }
            }
        });
    }

    {
        let (weak, controller, cfgs) = (ui.as_weak(), controller.clone(), agent_configs.clone());
        ui.on_connector_added(move |template, name| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            let Some(template) = ConnectorTemplate::from_key(template.as_str()) else {
                return false;
            };
            let mut controller = controller.borrow_mut();
            if controller
                .create_connector(template, name.to_string())
                .is_err()
            {
                return false;
            }
            sync_configs(&ui, &cfgs, &controller);
            true
        });
    }
    {
        let (weak, controller, cfgs) = (ui.as_weak(), controller.clone(), agent_configs.clone());
        let view = view.clone();
        ui.on_connector_archived(move |row, archived| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(agent) = cfgs
                .row_data(row as usize)
                .and_then(|config| agent_from_config(&config))
            else {
                return;
            };
            let mut controller = controller.borrow_mut();
            if controller.archive_connector(agent, archived) {
                sync_configs(&ui, &cfgs, &controller);
                if archived && view.borrow().import_agent == Some(agent) {
                    view.borrow_mut().import_open = false;
                }
                refresh(&ui, &controller, &mut view.borrow_mut());
            }
        });
    }
    {
        let (weak, controller, cfgs) = (ui.as_weak(), controller, agent_configs);
        ui.on_connector_removed(move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(agent) = cfgs
                .row_data(row as usize)
                .and_then(|config| agent_from_config(&config))
            else {
                return;
            };
            let mut controller = controller.borrow_mut();
            if controller.remove_connector(agent) {
                agent_checks.borrow_mut().remove(&agent);
                let default = controller
                    .ui_settings()
                    .default_agent
                    .map(AgentId::as_str)
                    .unwrap_or_default();
                ui.set_new_thread_default_agent(default.as_ref().into());
                sync_configs(&ui, &cfgs, &controller);
            }
        });
    }
    check_timer
}

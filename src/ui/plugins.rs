//! Settings and views for desktop extensions.

use super::*;

pub(super) enum PluginAction {
    Install(String),
    InspectSource(String),
    Configure(String, String),
    Enable(String),
    Disable(String),
    Update {
        id: String,
        source: String,
        accept: bool,
    },
    Uninstall(String),
    InvokeCommand {
        plugin: String,
        contribution: String,
    },
    OpenView(String),
    SendView {
        view: String,
        message: String,
    },
    Refresh,
}

pub(super) enum PluginConfirm {
    Uninstall(String),
    Update {
        id: String,
        source: String,
        accept: bool,
    },
}

fn plugin_row(plugin: &crate::extensions::PluginSummary) -> PluginRow {
    let review = plugin.capabilities.iter().any(|capability| {
        !plugin
            .granted_capabilities
            .iter()
            .any(|grant| grant == capability)
    });
    PluginRow {
        id: plugin.id.clone().into(),
        name: plugin.name.clone().into(),
        version: plugin.version.clone().into(),
        state: plugin.state.into(),
        enabled: plugin.enabled,
        capabilities: plugin.capabilities.join(", ").into(),
        granted: plugin.granted_capabilities.join(", ").into(),
        review,
        settings: serde_json::to_string(&plugin.settings)
            .unwrap_or_else(|_| "{}".into())
            .into(),
        error: plugin.last_error.clone().unwrap_or_default().into(),
        source: plugin.source.path.clone().unwrap_or_default().into(),
    }
}

pub(super) fn refresh_plugins(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let plugins = controller.plugin_list().unwrap_or_default();
    let rows = plugins.iter().map(plugin_row).collect::<Vec<_>>();
    sync_rows(&view.plugin_rows, rows);
    let views = controller.plugin_views().unwrap_or_default();
    sync_rows(
        &view.plugin_views,
        views
            .iter()
            .map(|surface| PluginViewRow {
                id: surface.view_id.clone().into(),
                plugin: surface.plugin.clone().into(),
                title: surface.title.clone().into(),
                kind: surface.kind.clone().into(),
                description: surface.description.clone().into(),
                url: surface.url.clone().unwrap_or_default().into(),
            })
            .collect::<Vec<_>>(),
    );
    let mut commands = Vec::new();
    for plugin in &plugins {
        if plugin.state != "running" {
            continue;
        }
        for contribution in &plugin.contributions {
            if contribution.kind == "command" {
                commands.push(PluginCommandRow {
                    plugin: plugin.id.clone().into(),
                    id: contribution.id.clone().into(),
                    title: contribution.title.clone().into(),
                });
            }
        }
    }
    sync_rows(&view.plugin_commands, commands);

    if let Some(open) = view.plugin_view_id.clone()
        && !views.iter().any(|surface| surface.view_id == open)
    {
        view.plugin_view_id = None;
        view.plugin_view_open = false;
        view.plugin_view_error = "The plugin view was removed because its plugin stopped.".into();
    }
    if view.plugin_view_open
        && let Some(open_id) = view.plugin_view_id.clone()
        && let Some(host) = controller.extensions()
    {
        let mut latest = view.plugin_view_event_seq;
        for event in host.view_events_after(view.plugin_view_event_seq) {
            latest = latest.max(event.seq);
            if event.data.get("view").and_then(serde_json::Value::as_str) == Some(open_id.as_str())
                && let Some(message) = event.data.get("message")
            {
                view.plugin_view_content = pretty_json(message);
            }
        }
        view.plugin_view_event_seq = latest;
    }
    ui.set_plugin_notice(view.plugin_notice.clone().into());
    ui.set_plugin_error(view.plugin_error.clone().into());
    ui.set_plugin_busy(view.plugin_busy);
    let (title, detail) = match &view.plugin_confirm {
        Some(PluginConfirm::Uninstall(id)) => (
            format!("Uninstall {id}?"),
            "The plugin process stops, live commands and views are removed, and its package and data are deleted.".to_owned(),
        ),
        Some(PluginConfirm::Update {
            id,
            source,
            accept,
        }) => (
            format!("Update {id}?"),
            if *accept {
                format!("The update from {source} adds capabilities. Confirm again to accept them.")
            } else {
                format!("Stage the package from {source} and restart the plugin. Added capabilities need a second confirmation.")
            },
        ),
        None => (String::new(), String::new()),
    };
    ui.set_plugin_confirm_open(view.plugin_confirm.is_some());
    ui.set_plugin_confirm_title(title.into());
    ui.set_plugin_confirm_detail(detail.into());
    ui.set_plugin_view_open(view.plugin_view_open);
    ui.set_plugin_view_title(view.plugin_view_title.clone().into());
    ui.set_plugin_view_kind(view.plugin_view_kind.clone().into());
    ui.set_plugin_view_url(view.plugin_view_url.clone().into());
    ui.set_plugin_view_content(view.plugin_view_content.clone().into());
    ui.set_plugin_view_schema(view.plugin_view_schema.clone().into());
    ui.set_plugin_view_busy(view.plugin_busy);
    ui.set_plugin_view_error(view.plugin_view_error.clone().into());
    ui.set_plugin_view_can_message(view.plugin_view_kind != "url" && view.plugin_view_id.is_some());
}

fn execute_plugin_action(
    action: PluginAction,
    controller: &Shared<Controller>,
    view: &mut ViewState,
) -> Result<Option<String>, String> {
    match action {
        PluginAction::Install(source) => {
            let summary = controller
                .borrow_mut()
                .plugin_install(std::path::Path::new(&source), None)?;
            Ok(Some(format!(
                "Installed {} {}. Enable it to load contributions.",
                summary.id, summary.version
            )))
        }
        PluginAction::InspectSource(source) => {
            let inspection = controller
                .borrow_mut()
                .plugin_inspect_source(std::path::Path::new(&source), None)?;
            let capabilities = inspection.manifest.capability_strings().join(", ");
            Ok(Some(format!(
                "{} {} for {} · digest {} · capabilities: {}",
                inspection.manifest.id,
                inspection.manifest.version,
                inspection.platform,
                inspection.digest,
                if capabilities.is_empty() {
                    "none"
                } else {
                    capabilities.as_str()
                }
            )))
        }
        PluginAction::Configure(id, settings) => {
            let value: serde_json::Value = serde_json::from_str(&settings)
                .map_err(|error| format!("settings must be valid JSON: {error}"))?;
            let object = value
                .as_object()
                .ok_or_else(|| "settings must be a JSON object".to_owned())?;
            let settings = object
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<std::collections::BTreeMap<_, _>>();
            controller.borrow_mut().plugin_configure(&id, &settings)?;
            Ok(Some(format!("Configuration saved for {id}.")))
        }
        PluginAction::Enable(id) => {
            let summary = controller.borrow_mut().plugin_enable(&id)?;
            Ok(Some(format!("{} is now {}.", summary.id, summary.state)))
        }
        PluginAction::Disable(id) => {
            let summary = controller.borrow_mut().plugin_disable(&id)?;
            Ok(Some(format!("{} is now {}.", summary.id, summary.state)))
        }
        PluginAction::Update { id, source, accept } => match controller.borrow_mut().plugin_update(
            &id,
            std::path::Path::new(&source),
            None,
            accept,
        ) {
            Ok(summary) => Ok(Some(format!(
                "{} is now version {} ({}).",
                summary.id, summary.version, summary.state
            ))),
            Err(error)
                if !accept
                    && (error.contains("capabilit") || error.contains("accept_capabilities"))
                    && source_has_package(&source) =>
            {
                view.plugin_confirm = Some(PluginConfirm::Update {
                    id,
                    source,
                    accept: true,
                });
                Ok(Some(
                    "The update adds capabilities; review and confirm again to accept them.".into(),
                ))
            }
            Err(error) => Err(error),
        },
        PluginAction::Uninstall(id) => {
            controller.borrow_mut().plugin_uninstall(&id)?;
            if view
                .plugin_view_id
                .as_deref()
                .is_some_and(|open| open.starts_with(&format!("{id}/")))
            {
                view.plugin_view_id = None;
                ui_close_plugin_view(view);
            }
            Ok(Some(format!("{id} was uninstalled.")))
        }
        PluginAction::InvokeCommand {
            plugin,
            contribution,
        } => {
            let output = controller.borrow_mut().plugin_invoke(
                &plugin,
                crate::extensions::ContributionKind::Command,
                &contribution,
                serde_json::Value::Null,
                None,
            )?;
            let text = serde_json::to_string(&output).unwrap_or_default();
            let text = text.chars().take(2_000).collect::<String>();
            Ok(Some(format!("{plugin}/{contribution}: {text}")))
        }
        PluginAction::OpenView(view_id) => {
            view.plugin_view_event_seq = controller
                .borrow()
                .extensions()
                .map_or(0, crate::extensions::ExtensionHost::latest_event_seq);
            let opened = controller.borrow_mut().plugin_open_view(&view_id)?;
            view.plugin_view_id = Some(opened.view_id);
            view.plugin_view_open = true;
            view.plugin_view_kind = opened.kind;
            view.plugin_view_title = opened.title;
            view.plugin_view_url = opened.url.unwrap_or_default();
            view.plugin_view_content = pretty_json(&opened.content);
            view.plugin_view_schema = opened
                .schema
                .map(|schema| pretty_json(&schema))
                .unwrap_or_default();
            view.plugin_view_error.clear();
            Ok(None)
        }
        PluginAction::SendView {
            view: view_id,
            message,
        } => {
            let updated = controller
                .borrow_mut()
                .plugin_view_message(&view_id, serde_json::Value::String(message))?;
            view.plugin_view_content = pretty_json(&updated.content);
            view.plugin_view_schema = updated
                .schema
                .map(|schema| pretty_json(&schema))
                .unwrap_or_default();
            view.plugin_view_error.clear();
            view.plugin_notice = "View message delivered.".into();
            Ok(None)
        }
        PluginAction::Refresh => {
            controller.borrow_mut().plugin_refresh();
            Ok(Some("Plugin state refreshed.".into()))
        }
    }
}

fn source_has_package(source: &str) -> bool {
    !source.trim().is_empty() && std::path::Path::new(source).exists()
}

fn pretty_json(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn ui_close_plugin_view(view: &mut ViewState) {
    view.plugin_view_open = false;
    view.plugin_view_kind.clear();
    view.plugin_view_url.clear();
    view.plugin_view_title.clear();
    view.plugin_view_content.clear();
    view.plugin_view_schema.clear();
    view.plugin_view_error.clear();
}

fn enqueue_plugin_action(ui: &AppWindow, view: &Shared<ViewState>, action: PluginAction) {
    let mut view = view.borrow_mut();
    view.plugin_pending = Some(action);
    view.plugin_busy = true;
    view.plugin_error.clear();
    view.plugin_notice.clear();
    ui.set_plugin_busy(true);
    ui.set_plugin_error("".into());
    ui.set_plugin_notice("".into());
}

pub(super) fn run_pending_plugin_action(
    controller: &Shared<Controller>,
    view: &Shared<ViewState>,
) -> bool {
    let action = view.borrow_mut().plugin_pending.take();
    let Some(action) = action else {
        return false;
    };
    let result = {
        let mut view = view.borrow_mut();
        view.plugin_busy = true;
        let result = execute_plugin_action(action, controller, &mut view);
        view.plugin_busy = false;
        result
    };
    let mut view = view.borrow_mut();
    match result {
        Ok(Some(notice)) => {
            view.plugin_notice = notice;
            view.plugin_error.clear();
        }
        Ok(None) => {}
        Err(error) => {
            view.plugin_error = error;
            view.plugin_notice.clear();
        }
    }
    true
}

pub(super) fn bind(ui: &AppWindow, controller: &Shared<Controller>, view: &Shared<ViewState>) {
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_install(move |source| {
            let Some(ui) = weak.upgrade() else { return };
            if source.trim().is_empty() {
                let mut view = view.borrow_mut();
                view.plugin_error = "Choose a package folder or archive first.".into();
                refresh(&ui, &controller.borrow(), &mut view);
                return;
            }
            enqueue_plugin_action(&ui, &view, PluginAction::Install(source.to_string()));
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_inspect_source(move |source| {
            let Some(ui) = weak.upgrade() else { return };
            if source.trim().is_empty() {
                let mut view = view.borrow_mut();
                view.plugin_error = "Choose a package folder or archive first.".into();
                refresh(&ui, &controller.borrow(), &mut view);
                return;
            }
            enqueue_plugin_action(&ui, &view, PluginAction::InspectSource(source.to_string()));
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_refresh(move || {
            let Some(ui) = weak.upgrade() else { return };
            enqueue_plugin_action(&ui, &view, PluginAction::Refresh);
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_enable(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            enqueue_plugin_action(&ui, &view, PluginAction::Enable(id.to_string()));
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_disable(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            enqueue_plugin_action(&ui, &view, PluginAction::Disable(id.to_string()));
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_configure(move |id, settings| {
            let Some(ui) = weak.upgrade() else { return };
            enqueue_plugin_action(
                &ui,
                &view,
                PluginAction::Configure(id.to_string(), settings.to_string()),
            );
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_request_update(move |id, source| {
            let Some(ui) = weak.upgrade() else { return };
            if source.trim().is_empty() {
                let mut view = view.borrow_mut();
                view.plugin_error = "Choose a folder or archive for the update.".into();
                refresh(&ui, &controller.borrow(), &mut view);
                return;
            }
            {
                let mut view = view.borrow_mut();
                view.plugin_confirm = Some(PluginConfirm::Update {
                    id: id.to_string(),
                    source: source.to_string(),
                    accept: false,
                });
                view.plugin_error.clear();
                view.plugin_notice.clear();
            }
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_request_uninstall(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut view = view.borrow_mut();
                view.plugin_confirm = Some(PluginConfirm::Uninstall(id.to_string()));
                view.plugin_error.clear();
                view.plugin_notice.clear();
            }
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_confirm(move || {
            let Some(ui) = weak.upgrade() else { return };
            let action = {
                let mut view = view.borrow_mut();
                match view.plugin_confirm.take() {
                    Some(PluginConfirm::Uninstall(id)) => Some(PluginAction::Uninstall(id)),
                    Some(PluginConfirm::Update { id, source, accept }) => {
                        Some(PluginAction::Update { id, source, accept })
                    }
                    None => None,
                }
            };
            if let Some(action) = action {
                enqueue_plugin_action(&ui, &view, action);
            }
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_cancel_confirm(move || {
            let Some(ui) = weak.upgrade() else { return };
            view.borrow_mut().plugin_confirm = None;
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_open_view(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            enqueue_plugin_action(&ui, &view, PluginAction::OpenView(id.to_string()));
        });
    }
    {
        let (weak, _controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_run_command(move |plugin, contribution| {
            let Some(ui) = weak.upgrade() else { return };
            enqueue_plugin_action(
                &ui,
                &view,
                PluginAction::InvokeCommand {
                    plugin: plugin.to_string(),
                    contribution: contribution.to_string(),
                },
            );
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_view_close(move || {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut view = view.borrow_mut();
                view.plugin_view_open = false;
                view.plugin_view_id = None;
                ui_close_plugin_view(&mut view);
                ui.set_plugin_view_open(false);
            }
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_view_send(move |message| {
            let Some(ui) = weak.upgrade() else { return };
            let view_id = view.borrow().plugin_view_id.clone();
            let Some(view_id) = view_id else {
                let mut view = view.borrow_mut();
                view.plugin_view_error = "No plugin view is open.".into();
                refresh(&ui, &controller.borrow(), &mut view);
                return;
            };
            enqueue_plugin_action(
                &ui,
                &view,
                PluginAction::SendView {
                    view: view_id,
                    message: message.to_string(),
                },
            );
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_plugin_view_browse(move || {
            let Some(ui) = weak.upgrade() else { return };
            let result = {
                let url = view.borrow().plugin_view_url.clone();
                if url.is_empty() {
                    Err("This view has no external browser URL.".to_owned())
                } else {
                    crate::browser::open_external_url(&url)
                }
            };
            let mut view = view.borrow_mut();
            match result {
                Ok(()) => view.plugin_view_error.clear(),
                Err(error) => view.plugin_view_error = error,
            }
            refresh(&ui, &controller.borrow(), &mut view);
        });
    }
}

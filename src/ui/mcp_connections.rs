use super::{AppWindow, McpConnectionRow, McpConnectionsModel, Shared};
use crate::app::Controller;
use crate::app::workspace_context;
use crate::domain::ThreadId;
use crate::mcp::connections::{ConnectionConfig, ConnectionInput, Connections};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::SystemTime;

#[derive(Default)]
pub(super) struct View {
    identity: Option<(ThreadId, PathBuf, crate::agents::AgentId)>,
    revision: Option<(u64, Option<SystemTime>)>,
    context: Option<Receiver<workspace_context::WorkspaceContext>>,
    advertised_skills: Vec<String>,
}

pub(super) fn sync(ui: &AppWindow, control: &Controller, view: &mut View) {
    let global = ui.global::<McpConnectionsModel>();
    let thread = control.selection().and_then(|id| control.thread(id));
    let advertised = thread.map_or(&[][..], |thread| control.advertised_skills(thread.id));
    if view.advertised_skills != advertised {
        view.advertised_skills = advertised.to_vec();
        global.set_reported_skills(ModelRc::new(VecModel::from(
            advertised
                .iter()
                .map(|name| SharedString::from(name.as_str()))
                .collect::<Vec<_>>(),
        )));
    }
    let identity = thread.map(|thread| (thread.id, thread.workspace.clone(), thread.agent));
    let revision = (
        control.mcp_revision(),
        control
            .profile_dir()
            .and_then(|profile| Connections::path(profile).metadata().ok()?.modified().ok()),
    );
    if view.identity != identity {
        global.set_instructions(ModelRc::default());
        global.set_skills(ModelRc::default());
        global.set_picker(false);
        view.context = identity.as_ref().and_then(|(_, path, agent)| {
            let (send, receive) = mpsc::channel();
            let (path, agent) = (path.clone(), *agent);
            std::thread::Builder::new()
                .name("workspace-context".into())
                .spawn(move || {
                    let _ = send.send(workspace_context::discover(&path, agent));
                })
                .ok()
                .map(|_| receive)
        });
    } else if let Some(result) = view.context.as_ref().map(Receiver::try_recv) {
        match result {
            Ok(info) => {
                global.set_instructions(ModelRc::new(VecModel::from(
                    info.instructions
                        .into_iter()
                        .map(SharedString::from)
                        .collect::<Vec<_>>(),
                )));
                global.set_skills(ModelRc::new(VecModel::from(
                    info.skills
                        .into_iter()
                        .map(SharedString::from)
                        .collect::<Vec<_>>(),
                )));
                view.context = None;
            }
            Err(TryRecvError::Disconnected) => view.context = None,
            Err(TryRecvError::Empty) => {}
        }
    }
    if view.identity == identity && view.revision == Some(revision) {
        return;
    }
    view.identity = identity;
    view.revision = Some(revision);
    match control.mcp_connections() {
        Ok(registry) => {
            global.set_available(true);
            global.set_pending(
                thread.is_some_and(|thread| control.mcp_changes_pending(thread.id, &registry)),
            );
            let rows = registry
                .entries
                .into_iter()
                .map(|entry| McpConnectionRow {
                    assigned: thread
                        .is_some_and(|thread| thread.mcp_connections.contains(&entry.id)),
                    id: entry.id.into(),
                    name: entry.input.name.into(),
                    description: entry.input.short_description.into(),
                    global: entry.input.enabled_for_all,
                })
                .collect::<Vec<_>>();
            global.set_rows(ModelRc::new(VecModel::from(rows)));
        }
        Err(error) => {
            global.set_available(false);
            global.set_rows(ModelRc::default());
            global.set_pending(false);
            if control.profile_dir().is_some() {
                global.set_error(error.into());
            }
        }
    }
}

pub(super) fn bind(
    ui: &AppWindow,
    controller: &Shared<Controller>,
    view: &Shared<super::ViewState>,
) {
    let global = ui.global::<McpConnectionsModel>();
    let edited = Rc::new(RefCell::new(None::<String>));
    {
        let (weak, controller, edited) = (ui.as_weak(), controller.clone(), edited.clone());
        global.on_edit(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let global = ui.global::<McpConnectionsModel>();
            let connection = (|| {
                if id.is_empty() {
                    return Ok(ConnectionInput::default());
                }
                controller
                    .borrow()
                    .mcp_connections()?
                    .get(id.as_str())
                    .map(|entry| entry.input.clone())
                    .ok_or_else(|| "MCP connection not found.".to_owned())
            })();
            match connection {
                Ok(input) => {
                    *edited.borrow_mut() = (!id.is_empty()).then(|| id.to_string());
                    global.set_name(input.name.into());
                    global.set_short_description(input.short_description.into());
                    global.set_long_description(input.long_description.into());
                    global.set_enabled_for_all(input.enabled_for_all);
                    let config = if id.is_empty() {
                        "{\n  \"command\": \"\",\n  \"args\": []\n}".to_owned()
                    } else {
                        serde_json::to_string_pretty(&input.config).unwrap_or_default()
                    };
                    global.set_config(config.into());
                    global.set_error("".into());
                    global.set_editor(true);
                }
                Err(error) => global.set_error(error.into()),
            }
        });
    }
    let update = || {
        let weak = ui.as_weak();
        let controller = controller.clone();
        let view = Rc::downgrade(view);
        move |operation: &dyn Fn(&AppWindow, &mut Controller) -> Result<(), String>| {
            let (Some(ui), Some(view)) = (weak.upgrade(), view.upgrade()) else {
                return;
            };
            let mut control = controller.borrow_mut();
            let result = operation(&ui, &mut control);
            sync(&ui, &control, &mut view.borrow_mut().mcp_connections);
            ui.global::<McpConnectionsModel>()
                .set_error(result.err().unwrap_or_default().into());
        }
    };
    {
        let update = update();
        global.on_save(move || {
            update(&|ui, control| {
                let global = ui.global::<McpConnectionsModel>();
                let input = ConnectionInput {
                    name: global.get_name().into(),
                    short_description: global.get_short_description().into(),
                    long_description: global.get_long_description().into(),
                    config: ConnectionConfig::parse(global.get_config().as_str())?,
                    enabled_for_all: global.get_enabled_for_all(),
                };
                control.save_mcp_connection(edited.borrow().as_deref(), input, true)?;
                global.set_editor(false);
                global.set_config("".into());
                Ok(())
            });
        });
    }
    {
        let update = update();
        global.on_toggle_global(move |id, enabled| {
            update(&|_, control| {
                let mut input = control
                    .mcp_connections()?
                    .get(id.as_str())
                    .map(|entry| entry.input.clone())
                    .ok_or("MCP connection not found.")?;
                input.enabled_for_all = enabled;
                control
                    .save_mcp_connection(Some(id.as_str()), input, true)
                    .map(|_| ())
            })
        });
    }
    {
        let update = update();
        global.on_delete_confirmed(move |id| {
            update(&|ui, control| {
                control.remove_mcp_connection(id.as_str(), true)?;
                ui.global::<McpConnectionsModel>().set_deletion("".into());
                Ok(())
            })
        });
    }
    {
        let update = update();
        global.on_set_assigned(move |id, enabled| {
            update(&|ui, control| {
                let thread = control.selection().ok_or("The chat is unavailable.")?;
                control.assign_mcp_connection(thread, id.as_str(), enabled)?;
                ui.global::<McpConnectionsModel>().set_picker(false);
                Ok(())
            })
        });
    }
    {
        let update = update();
        global.on_apply(move || {
            update(&|_, control| {
                let thread = control.selection().ok_or("The chat is unavailable.")?;
                control.apply_mcp_connections(thread)
            })
        });
    }
    {
        let weak = ui.as_weak();
        global.on_filter(move |query| {
            let Some(ui) = weak.upgrade() else { return };
            let global = ui.global::<McpConnectionsModel>();
            let query = query.trim().to_lowercase();
            let rows = global
                .get_rows()
                .iter()
                .filter(|row| !row.global && !row.assigned)
                .filter(|row| {
                    [&row.name, &row.id, &row.description]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query))
                })
                .collect::<Vec<_>>();
            global.set_error("".into());
            global.set_choices(ModelRc::new(VecModel::from(rows)));
        });
    }
}

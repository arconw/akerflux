//! Chat scripts UI state: Manage dialog CRUD, confirmation and Run popup
//! filtering/execution. The store is shared with the local API.

use super::{AppWindow, ScriptRow, Shared, ViewState};
use crate::app::Controller;
use crate::domain::ThreadId;
use crate::scripts::{
    ScopedScript, ScriptScope, ScriptStore, ScriptUpdate, TerminalRunError, filter_scripts,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct ScriptUi {
    entries: Vec<ScopedScript>,
    runnable: Vec<ScopedScript>,
    loaded: bool,
    dirty: bool,
    revision: u64,
    loaded_profile: Option<PathBuf>,
    loaded_workspace: Option<Option<PathBuf>>,
    selected_chat: Option<ThreadId>,
    selected: HashSet<String>,
    editor_original: Option<ScopedScript>,
    pending_delete: Vec<ScopedScript>,
    action_error: Option<String>,
    load_error: Option<String>,
    editor_error: String,
}

fn script_key(entry: &ScopedScript) -> String {
    let folder = entry
        .scope
        .folder()
        .map(|folder| folder.display().to_string())
        .unwrap_or_default();
    format!(
        "{}:{}:{}",
        entry.scope.label(),
        folder,
        entry.script.name.to_lowercase()
    )
}

fn script_row(entry: &ScopedScript, selected: bool) -> ScriptRow {
    ScriptRow {
        key: script_key(entry).into(),
        name: entry.script.name.clone().into(),
        description: entry.script.description.clone().into(),
        command: entry.script.command.clone().into(),
        scope: entry.scope.label().into(),
        folder: entry
            .scope
            .folder()
            .map(|folder| folder.display().to_string())
            .unwrap_or_default()
            .into(),
        selected,
    }
}

fn effective_error(state: &ScriptUi) -> String {
    state
        .action_error
        .clone()
        .or_else(|| state.load_error.clone())
        .unwrap_or_default()
}

fn workspace_for_scripts(controller: &Controller) -> Option<PathBuf> {
    let workspace = controller
        .selection()
        .and_then(|id| controller.thread(id))
        .map(|thread| thread.workspace.clone())?;
    let canonical = std::fs::canonicalize(&workspace).ok()?;
    canonical.is_dir().then_some(canonical)
}

fn workspace_display(controller: &Controller) -> String {
    let Some(workspace) = controller
        .selection()
        .and_then(|id| controller.thread(id))
        .map(|thread| thread.workspace.clone())
    else {
        return String::new();
    };
    std::fs::canonicalize(&workspace)
        .unwrap_or(workspace)
        .display()
        .to_string()
}

fn push_models(ui: &AppWindow, state: &ScriptUi) {
    let manage_rows = state
        .entries
        .iter()
        .map(|entry| script_row(entry, state.selected.contains(&script_key(entry))))
        .collect::<Vec<_>>();
    ui.set_scripts_selected_count(state.selected.len() as i32);
    ui.set_manage_scripts(ModelRc::new(VecModel::from(manage_rows)));
    let query = ui.get_scripts_filter().to_string();
    let run_rows = filter_scripts(&state.runnable, &query)
        .iter()
        .map(|entry| script_row(entry, false))
        .collect::<Vec<_>>();
    ui.set_run_scripts(ModelRc::new(VecModel::from(run_rows)));
    ui.set_scripts_available(!state.runnable.is_empty());
    ui.set_scripts_error(effective_error(state).into());
    if ui.get_scripts_editor_error().as_str() != state.editor_error {
        ui.set_scripts_editor_error(state.editor_error.clone().into());
    }
}

fn reload(ui: &AppWindow, controller: &Controller, state: &mut ScriptUi, force: bool) {
    let profile = controller.profile_dir().map(Path::to_path_buf);
    let workspace = workspace_for_scripts(controller);
    let selected_chat = controller.selection();
    let workspace_changed = state.loaded_workspace.as_ref() != Some(&workspace);
    let context_changed = state.selected_chat != selected_chat || workspace_changed;
    state.selected_chat = selected_chat;
    let changed = force
        || !state.loaded
        || state.dirty
        || state.revision != controller.script_revision()
        || state.loaded_profile != profile
        || workspace_changed;
    if changed {
        state.loaded = true;
        state.dirty = false;
        state.revision = controller.script_revision();
        state.loaded_profile = profile.clone();
        state.loaded_workspace = Some(workspace.clone());
        match profile {
            Some(profile) => {
                let folders = controller
                    .threads()
                    .iter()
                    .map(|thread| thread.workspace.clone());
                let (entries, error) = ScriptStore::new(profile).managed_scripts(folders);
                state.entries = entries;
                state.load_error = error.map(|error| error.to_string());
            }
            None => {
                state.entries.clear();
                state.load_error = None;
            }
        }
        update_runnable(state, workspace.as_deref());
        let keys = state.entries.iter().map(script_key).collect::<HashSet<_>>();
        state.selected.retain(|key| keys.contains(key));
        push_models(ui, state);
    } else {
        let error = effective_error(state);
        if ui.get_scripts_error().as_str() != error {
            ui.set_scripts_error(error.into());
        }
    }
    // The popup backdrop covers only the chat pane, so the chat can change
    // underneath an open popup. Close after reload to publish current rows.
    if context_changed && ui.get_scripts_run_open() {
        state.action_error = None;
        close_run(ui, state);
    }
}

pub(super) fn refresh(ui: &AppWindow, controller: &Controller, state: &mut ScriptUi) {
    reload(ui, controller, state, false);
}

fn update_runnable(state: &mut ScriptUi, workspace: Option<&Path>) {
    state.runnable = state.entries.iter().filter(|entry| {
        workspace.is_some_and(|workspace| entry.scope.folder().is_none_or(|folder| folder == workspace))
    }).cloned().collect();
}

pub(super) fn select_chat(ui: &AppWindow, controller: &Controller, state: &mut ScriptUi) {
    let selected = controller.selection();
    if state.selected_chat != selected {
        state.selected_chat = selected;
        update_runnable(state, workspace_for_scripts(controller).as_deref());
        state.action_error = None;
        close_run(ui, state);
    }
}

fn store_for(controller: &Controller) -> Result<ScriptStore, String> {
    controller
        .profile_dir()
        .map(ScriptStore::new)
        .ok_or_else(|| "The profile store is not configured for scripts.".to_owned())
}

fn close_run(ui: &AppWindow, state: &mut ScriptUi) {
    ui.set_scripts_run_open(false);
    if !ui.get_scripts_filter().is_empty() {
        ui.set_scripts_filter("".into());
    }
    push_models(ui, state);
}

fn close_editor(ui: &AppWindow, state: &mut ScriptUi) {
    state.editor_original = None;
    state.editor_error.clear();
    ui.set_scripts_editor_open(false);
    ui.set_scripts_editor_error("".into());
}

pub(super) fn bind(ui: &AppWindow, controller: &Shared<Controller>, view: &Shared<ViewState>) {
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_manage_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let controller = controller.borrow();
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            state.action_error = None;
            reload(&ui, &controller, state, true);
            if controller.profile_dir().is_none() {
                state.action_error =
                    Some("The profile store is not configured for scripts.".into());
            }
            push_models(&ui, state);
            ui.set_scripts_manage_open(true);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_manage_closed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            state.selected.clear();
            state.pending_delete.clear();
            state.action_error = None;
            state.load_error = None;
            close_editor(&ui, state);
            ui.set_scripts_manage_open(false);
            ui.set_scripts_confirm_open(false);
            ui.set_scripts_confirm_message("".into());
            push_models(&ui, state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_add_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let controller = controller.borrow();
            let current = workspace_display(&controller);
            drop(controller);
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            state.editor_original = None;
            state.editor_error.clear();
            ui.set_scripts_editor_title("Add script".into());
            ui.set_scripts_editor_name("".into());
            ui.set_scripts_editor_description("".into());
            ui.set_scripts_editor_command("".into());
            ui.set_scripts_editor_scope(0);
            ui.set_scripts_editor_folder(current.clone().into());
            ui.set_scripts_editor_current_folder(current.into());
            ui.set_scripts_editor_error("".into());
            ui.set_scripts_editor_open(true);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_row_toggled(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            if !state.selected.remove(key.as_str()) {
                state.selected.insert(key.to_string());
            }
            push_models(&ui, state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_row_edit(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let controller = controller.borrow();
            let current = workspace_display(&controller);
            drop(controller);
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            let Some(entry) = state
                .entries
                .iter()
                .find(|entry| script_key(entry) == key.as_str())
                .cloned()
            else {
                return;
            };
            state.editor_original = Some(entry.clone());
            state.editor_error.clear();
            ui.set_scripts_editor_title("Edit script".into());
            ui.set_scripts_editor_name(entry.script.name.clone().into());
            ui.set_scripts_editor_description(entry.script.description.clone().into());
            ui.set_scripts_editor_command(entry.script.command.clone().into());
            let is_folder = entry.scope.folder().is_some();
            ui.set_scripts_editor_scope(if is_folder { 1 } else { 0 });
            let folder = entry
                .scope
                .folder()
                .map(|folder| folder.display().to_string())
                .unwrap_or_else(|| current.clone());
            ui.set_scripts_editor_folder(folder.into());
            ui.set_scripts_editor_current_folder(current.into());
            ui.set_scripts_editor_error("".into());
            ui.set_scripts_editor_open(true);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_row_delete(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            let Some(entry) = state
                .entries
                .iter()
                .find(|entry| script_key(entry) == key.as_str())
                .cloned()
            else {
                return;
            };
            state.pending_delete = vec![entry];
            let name = state.pending_delete[0].script.name.clone();
            ui.set_scripts_confirm_message(format!("Delete script “{name}”?").into());
            ui.set_scripts_confirm_open(true);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_delete_selected(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            let pending = state
                .entries
                .iter()
                .filter(|entry| state.selected.contains(&script_key(entry)))
                .cloned()
                .collect::<Vec<_>>();
            if pending.is_empty() {
                return;
            }
            let count = pending.len();
            state.pending_delete = pending;
            let message = if count == 1 {
                "Delete 1 selected script?".to_owned()
            } else {
                format!("Delete {count} selected scripts?")
            };
            ui.set_scripts_confirm_message(message.into());
            ui.set_scripts_confirm_open(true);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_confirm_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            view.borrow_mut().scripts.pending_delete.clear();
            ui.set_scripts_confirm_open(false);
            ui.set_scripts_confirm_message("".into());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_confirm_delete(move || {
            let Some(ui) = weak.upgrade() else { return };
            let controller = controller.borrow();
            let store = match store_for(&controller) {
                Ok(store) => store,
                Err(error) => {
                    let mut view = view.borrow_mut();
                    let state = &mut view.scripts;
                    state.action_error = Some(error);
                    state.pending_delete.clear();
                    ui.set_scripts_confirm_open(false);
                    ui.set_scripts_confirm_message("".into());
                    push_models(&ui, state);
                    return;
                }
            };
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            let pending = std::mem::take(&mut state.pending_delete);
            state.action_error = None;
            for entry in pending {
                match store.remove(&entry.scope, &entry.script.name) {
                    Ok(removed) => {
                        state.selected.remove(&script_key(&ScopedScript {
                            script: removed.script,
                            scope: removed.scope,
                        }));
                    }
                    Err(error) => {
                        state.action_error = Some(error.to_string());
                        break;
                    }
                }
            }
            ui.set_scripts_confirm_open(false);
            ui.set_scripts_confirm_message("".into());
            reload(&ui, &controller, state, true);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_editor_closed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut view = view.borrow_mut();
            close_editor(&ui, &mut view.scripts);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_editor_save(move || {
            let Some(ui) = weak.upgrade() else { return };
            let name = ui.get_scripts_editor_name().to_string();
            let description = ui.get_scripts_editor_description().to_string();
            let command = ui.get_scripts_editor_command().to_string();
            let scope = if ui.get_scripts_editor_scope() == 1 {
                let folder = ui.get_scripts_editor_folder().to_string();
                if folder.trim().is_empty() {
                    let mut view = view.borrow_mut();
                    view.scripts.editor_error = "Folder scope requires a folder.".to_owned();
                    ui.set_scripts_editor_error(view.scripts.editor_error.clone().into());
                    return;
                }
                ScriptScope::Folder(PathBuf::from(folder))
            } else {
                ScriptScope::Global
            };
            let controller = controller.borrow();
            let store = match store_for(&controller) {
                Ok(store) => store,
                Err(error) => {
                    let mut view = view.borrow_mut();
                    view.scripts.editor_error = error;
                    ui.set_scripts_editor_error(view.scripts.editor_error.clone().into());
                    return;
                }
            };
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            let result = match state.editor_original.clone() {
                Some(original) => store.edit(
                    &original.scope,
                    &original.script.name,
                    ScriptUpdate {
                        new_name: Some(name),
                        description: Some(description),
                        command: Some(command),
                        new_scope: Some(scope),
                    },
                ),
                None => store.add(&scope, &name, &description, &command),
            };
            match result {
                Ok(_) => {
                    state.action_error = None;
                    close_editor(&ui, state);
                    reload(&ui, &controller, state, true);
                }
                Err(error) => {
                    state.editor_error = error.to_string();
                    ui.set_scripts_editor_error(state.editor_error.clone().into());
                }
            }
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_run_toggle(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_scripts_run_open() {
                let mut view = view.borrow_mut();
                view.scripts.action_error = None;
                close_run(&ui, &mut view.scripts);
            } else {
                let controller = controller.borrow();
                let mut view = view.borrow_mut();
                let state = &mut view.scripts;
                state.action_error = None;
                reload(&ui, &controller, state, false);
                ui.set_scripts_filter("".into());
                ui.set_scripts_run_open(true);
                push_models(&ui, state);
            }
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_run_closed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut view = view.borrow_mut();
            view.scripts.action_error = None;
            close_run(&ui, &mut view.scripts);
        });
    }
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_scripts_filter_changed(move |text| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_scripts_filter().as_str() != text.as_str() {
                ui.set_scripts_filter(text.clone());
            }
            let view = view.borrow();
            let rows = filter_scripts(&view.scripts.runnable, text.as_str())
                .iter()
                .map(|entry| script_row(entry, false))
                .collect::<Vec<_>>();
            ui.set_run_scripts(ModelRc::new(VecModel::from(rows)));
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_scripts_run_script(move |scope, folder, name| {
            let Some(ui) = weak.upgrade() else { return };
            let (entry, workspace) = {
                let controller = controller.borrow();
                let workspace = controller
                    .selection()
                    .and_then(|id| controller.thread(id))
                    .map(|thread| thread.workspace.clone());
                let view = view.borrow();
                let entry = view.scripts.runnable.iter().find(|entry| {
                    entry.scope.label() == scope.as_str()
                        && entry
                            .scope
                            .folder()
                            .map(|path| path.display().to_string())
                            .unwrap_or_default()
                            == folder.as_str()
                        && entry.script.name == name.as_str()
                });
                (entry.cloned(), workspace)
            };
            let Some(entry) = entry else {
                let mut view = view.borrow_mut();
                view.scripts.action_error = Some("Script no longer exists.".to_owned());
                close_run(&ui, &mut view.scripts);
                return;
            };
            let Some(workspace) = workspace else {
                let mut view = view.borrow_mut();
                view.scripts.action_error =
                    Some(TerminalRunError::NoWorkspace.message().to_owned());
                close_run(&ui, &mut view.scripts);
                return;
            };
            let command = entry.script.command;
            // The selected script command is sent verbatim; the terminal adds
            // one newline.
            let result = view
                .borrow_mut()
                .terminal
                .run_script_command(&ui, &workspace, &command);
            let mut view = view.borrow_mut();
            let state = &mut view.scripts;
            match result {
                Ok(()) => {
                    state.action_error = None;
                    close_run(&ui, state);
                    drop(view);
                    focus_terminal(&ui);
                }
                Err(error) => {
                    state.action_error = Some(error.message().to_owned());
                    close_run(&ui, state);
                }
            }
        });
    }
}

pub(super) fn focus_terminal(ui: &AppWindow) {
    ui.set_right_visible(true);
    ui.set_right_tab(3);
    ui.set_terminal_focus_request(ui.get_terminal_focus_request().wrapping_add(1));
}

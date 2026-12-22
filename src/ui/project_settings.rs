use super::{
    AppWindow, ChatCapabilityAction, ChatCapabilityGroup, ProjectItem, ProjectSettingsModel, Shared,
};
use crate::app::{Controller, SettingsScope};
use crate::mcp::connections::{ConnectionConfig, ConnectionInput, Connections};
use crate::store::{
    PERMISSION_PRESETS_FILE, PermissionPreset, PermissionPresets, PermissionRule, PermissionRules,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

const RULES: [PermissionRule; 4] = [
    PermissionRule::Default,
    PermissionRule::Ask,
    PermissionRule::Block,
    PermissionRule::Allow,
];

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

fn presets_path(control: &Controller) -> Result<PathBuf, String> {
    Ok(control
        .profile_dir()
        .ok_or("No application profile is configured.")?
        .join("config")
        .join(PERMISSION_PRESETS_FILE))
}

fn refresh(
    ui: &AppWindow,
    control: &Controller,
    scope: &SettingsScope,
    draft: Option<&PermissionRules>,
) -> Result<(), String> {
    control.project_settings()?;
    let target = ui.global::<ProjectSettingsModel>();
    let owned = control.scoped_settings(scope);
    match target.get_tab() {
        0 => {
            let mut access = control.access_settings(scope)?;
            let inherits = !matches!(scope, SettingsScope::Global)
                && access.allow_all.is_none()
                && access.rules.is_empty();
            target.set_inherits(inherits);
            // Show the values from above without saving them here.
            if inherits {
                access = control.inherited_access(scope)?;
            }
            target.set_allow_all(access.allow_all == Some(true));
            let expanded = target
                .get_groups()
                .iter()
                .filter(|group| group.expanded)
                .map(|group| group.id)
                .collect::<HashSet<_>>();
            let mut groups = BTreeMap::<_, Vec<_>>::new();
            for operation in crate::api::catalog::grantable_operations() {
                let rule = draft
                    .unwrap_or(&access.rules)
                    .get(operation.id)
                    .copied()
                    .unwrap_or_default();
                groups
                    .entry(operation.group)
                    .or_default()
                    .push(ChatCapabilityAction {
                        id: operation.id.into(),
                        summary: operation.summary.into(),
                        rule: RULES
                            .iter()
                            .position(|candidate| *candidate == rule)
                            .unwrap_or_default() as i32,
                        ..Default::default()
                    });
            }
            target.set_groups(model(
                groups
                    .into_iter()
                    .map(|(group, actions)| ChatCapabilityGroup {
                        id: group.into(),
                        title: crate::api::catalog::group_label(group).into(),
                        actions: model(actions),
                        expanded: expanded.contains(group),
                        ..Default::default()
                    })
                    .collect(),
            ));
            let presets = presets_path(control).and_then(|path| PermissionPresets::load(&path));
            target.set_presets(model(
                presets
                    .map(|presets| presets.presets.into_iter().map(|p| p.name.into()).collect())
                    .unwrap_or_default(),
            ));
        }
        1 => {
            let registry = control
                .mcp_connections()
                .unwrap_or_else(|_| Connections::default());
            target.set_items(model(
                control
                    .mcp_for_scope(scope, &registry)
                    .into_iter()
                    .map(|entry| {
                        let local =
                            owned.is_some_and(|settings| settings.mcp.get(&entry.id).is_some());
                        let overridden = owned
                            .is_some_and(|settings| settings.mcp_enabled.contains_key(&entry.id));
                        ProjectItem {
                            id: entry.id.into(),
                            name: entry.input.name.into(),
                            description: entry.input.short_description.into(),
                            enabled: entry.input.enabled_for_all,
                            local,
                            origin: origin(scope, local, overridden).into(),
                        }
                    })
                    .collect(),
            ));
        }
        _ => {
            target.set_items(model(
                control
                    .skills_for_scope(scope)
                    .skills
                    .into_iter()
                    .map(|skill| {
                        let local = owned
                            .is_some_and(|settings| settings.skills.skill(&skill.name).is_some());
                        let overridden = owned.is_some_and(|settings| {
                            settings.skill_enabled.contains_key(&skill.name)
                        });
                        ProjectItem {
                            id: skill.name.clone().into(),
                            name: skill.name.into(),
                            description: skill.description.into(),
                            enabled: skill.enabled,
                            local,
                            origin: origin(scope, local, overridden).into(),
                        }
                    })
                    .collect(),
            ));
        }
    }
    Ok(())
}

fn origin(scope: &SettingsScope, local: bool, overridden: bool) -> &'static str {
    if local {
        if matches!(scope, SettingsScope::Agent(_)) {
            "Agent"
        } else {
            "Folder"
        }
    } else if overridden {
        if matches!(scope, SettingsScope::Agent(_)) {
            "Agent override"
        } else {
            "Folder override"
        }
    } else if matches!(scope, SettingsScope::Agent(_)) {
        "Folder default"
    } else {
        "Global default"
    }
}

pub(super) fn bind(ui: &AppWindow, control: &Shared<Controller>) {
    let scope = Rc::new(RefCell::new(SettingsScope::Global));
    let preset_draft = Rc::new(RefCell::new(None::<PermissionRules>));
    let target = ui.global::<ProjectSettingsModel>();
    target.on_open_scope({
        let (weak, control, scope) = (ui.as_weak(), control.clone(), scope.clone());
        move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let control = control.borrow();
            let target = ui.global::<ProjectSettingsModel>();
            let (new_scope, title, path, inheritance, tab) = match key.as_str() {
                "" => (
                    SettingsScope::Global,
                    "Global access".into(),
                    "".into(),
                    "",
                    0,
                ),
                "agent" | "new-agent" => {
                    let Some(chat) = control.selection().and_then(|id| control.thread(id)) else {
                        return;
                    };
                    (
                        SettingsScope::Agent(chat.id),
                        format!("Agent settings · {}", chat.title),
                        chat.workspace.display().to_string(),
                        "Inherit folder",
                        1,
                    )
                }
                path => {
                    let folder = PathBuf::from(path);
                    let name = folder
                        .file_name()
                        .unwrap_or(folder.as_os_str())
                        .to_string_lossy();
                    (
                        SettingsScope::Folder(folder.clone()),
                        format!("{name} settings"),
                        path.into(),
                        "Inherit global",
                        0,
                    )
                }
            };
            target.set_global_scope(matches!(new_scope, SettingsScope::Global));
            target.set_draft_chat(key == "new-agent");
            target.set_title(title.into());
            target.set_path(path.into());
            target.set_inheritance_label(inheritance.into());
            target.set_tab(tab);
            target.set_editor(false);
            target.set_saving_preset(false);
            target.set_editing_preset(-1);
            target.set_deleting_preset(false);
            target.set_delete_id("".into());
            target.set_preset(-1);
            target.set_error(
                refresh(&ui, &control, &new_scope, None)
                    .err()
                    .unwrap_or_default()
                    .into(),
            );
            *scope.borrow_mut() = new_scope;
            target.set_open(true);
        }
    });

    let handler = || {
        let (weak, control, scope, preset_draft) = (
            ui.as_weak(),
            control.clone(),
            scope.clone(),
            preset_draft.clone(),
        );
        move |apply: &dyn Fn(
            &ProjectSettingsModel,
            &mut Controller,
            &SettingsScope,
        ) -> Result<(), String>| {
            let Some(ui) = weak.upgrade() else { return };
            let target = ui.global::<ProjectSettingsModel>();
            let scope = scope.borrow();
            let mut control = control.borrow_mut();
            let result = apply(&target, &mut control, &scope).and_then(|()| {
                let draft = preset_draft.borrow();
                refresh(
                    &ui,
                    &control,
                    &scope,
                    if target.get_saving_preset() {
                        draft.as_ref()
                    } else {
                        None
                    },
                )
            });
            target.set_error(result.err().unwrap_or_default().into());
        }
    };
    target.on_start_agent({
        let apply = handler();
        move || {
            apply(&|ui, control, scope| {
                let SettingsScope::Agent(thread) = scope else {
                    return Err("Choose a chat before starting an agent.".into());
                };
                control.connect(*thread)?;
                ui.set_draft_chat(false);
                ui.set_open(false);
                Ok(())
            })
        }
    });
    target.on_select_tab({
        let apply = handler();
        move |tab| {
            apply(&|ui, _, _| {
                ui.set_tab(tab);
                ui.set_editor(false);
                ui.set_delete_id("".into());
                Ok(())
            })
        }
    });
    target.on_inherit({
        let apply = handler();
        move |inherit| {
            apply(&|_, control, scope| {
                // Customizing starts from the inherited values, so choosing it
                // changes no permission by itself.
                let above = control.inherited_access(scope)?;
                control.update_settings(scope, |settings| {
                    if inherit {
                        settings.access.allow_all = None;
                        settings.access.rules.clear();
                    } else {
                        settings.access.allow_all = Some(above.allow_all == Some(true));
                        settings.access.rules = above.rules.clone();
                    }
                    Ok(())
                })
            })
        }
    });
    target.on_allow({
        let apply = handler();
        move |allow| {
            apply(&|_, control, scope| {
                control.update_settings(scope, |settings| {
                    settings.access.allow_all = Some(allow);
                    Ok(())
                })
            })
        }
    });
    target.on_rule({
        let apply = handler();
        let draft = preset_draft.clone();
        move |id, rule| {
            apply(&|ui, control, scope| {
                let rule = RULES.get(rule as usize).copied().ok_or("Invalid rule.")?;
                let set = |rules: &mut PermissionRules| {
                    if rule == PermissionRule::Default {
                        rules.remove(id.as_str());
                    } else {
                        rules.insert(id.to_string(), rule);
                    }
                };
                if ui.get_saving_preset()
                    && let Some(rules) = draft.borrow_mut().as_mut()
                {
                    set(rules);
                    return Ok(());
                }
                control.update_settings(scope, |settings| {
                    set(&mut settings.access.rules);
                    Ok(())
                })
            })
        }
    });
    target.on_expand({
        let weak = ui.as_weak();
        move |id, expanded| {
            let Some(ui) = weak.upgrade() else { return };
            let groups = ui.global::<ProjectSettingsModel>().get_groups();
            if let Some((index, mut group)) =
                groups.iter().enumerate().find(|(_, group)| group.id == id)
            {
                group.expanded = expanded;
                groups.set_row_data(index, group);
            }
        }
    });
    target.on_preset_action({
        let apply = handler();
        let weak = ui.as_weak();
        let draft = preset_draft.clone();
        move |action| {
            let filename = if matches!(action.as_str(), "import" | "export") {
                let Some(ui) = weak.upgrade() else { return };
                let filename = super::pick_permission_presets(&ui, "", action == "export");
                if filename.is_empty() {
                    return;
                }
                Some(PathBuf::from(filename.as_str()))
            } else {
                None
            };
            apply(&|ui, control, scope| {
                let path = presets_path(control)?;
                let mut presets = PermissionPresets::load(&path)?;
                let selected = ui.get_preset() as usize;
                match action.as_str() {
                    "apply" => {
                        let preset = presets.presets.get(selected).ok_or("Choose a preset.")?;
                        control.update_settings(scope, |settings| {
                            settings.access.rules = preset.rules.clone();
                            settings.access.allow_all = Some(false);
                            Ok(())
                        })?;
                    }
                    "edit" => {
                        let preset = presets.presets.get(selected).ok_or("Choose a preset.")?;
                        *draft.borrow_mut() = Some(preset.rules.clone());
                        ui.set_preset_name(preset.name.as_str().into());
                        ui.set_editing_preset(ui.get_preset());
                        ui.set_saving_preset(true);
                    }
                    "delete" => {
                        if selected >= presets.presets.len() {
                            return Err("Choose a preset.".into());
                        }
                        presets.presets.remove(selected);
                        presets.save(&path)?;
                        ui.set_preset(-1);
                        ui.set_deleting_preset(false);
                    }
                    "import" => {
                        presets.import(filename.as_deref().ok_or("Choose a file.")?)?;
                        presets.save(&path)?;
                    }
                    "export" => {
                        presets.save(filename.as_deref().ok_or("Choose a file.")?)?;
                    }
                    "cancel" => {
                        draft.borrow_mut().take();
                        ui.set_saving_preset(false);
                    }
                    "new" => {
                        draft.borrow_mut().take();
                        ui.set_editing_preset(-1);
                        ui.set_preset_name("".into());
                        ui.set_saving_preset(true);
                    }
                    _ => {
                        let name = ui.get_preset_name().trim().to_owned();
                        if let Some(preset) =
                            presets.presets.get_mut(ui.get_editing_preset() as usize)
                        {
                            preset.name = name;
                            if let Some(rules) = draft.borrow().as_ref() {
                                preset.rules = rules.clone();
                            }
                        } else {
                            let rules = control.access_settings(scope)?.rules;
                            presets.presets.push(PermissionPreset { name, rules });
                        }
                        presets.save(&path)?;
                        draft.borrow_mut().take();
                        ui.set_saving_preset(false);
                        ui.set_preset_name("".into());
                    }
                }
                Ok(())
            })
        }
    });
    target.on_toggle({
        let apply = handler();
        move |id, enabled| {
            apply(&|ui, control, scope| {
                if ui.get_tab() == 1
                    && let SettingsScope::Agent(thread) = scope
                {
                    return control.assign_mcp_connection(*thread, id.as_str(), enabled);
                }
                control.update_settings(scope, |settings| {
                    let overrides = if ui.get_tab() == 1 {
                        &mut settings.mcp_enabled
                    } else {
                        &mut settings.skill_enabled
                    };
                    overrides.insert(id.to_string(), enabled);
                    Ok(())
                })
            })
        }
    });
    target.on_edit({
        let apply = handler();
        move |id: SharedString| {
            apply(&|ui, control, scope| {
                ui.set_edit_id(id.clone());
                ui.set_name("".into());
                ui.set_description("".into());
                ui.set_details("".into());
                ui.set_content(if ui.get_tab() == 1 {
                    r#"{"command":"","args":[]}"#.into()
                } else {
                    "".into()
                });
                ui.set_enabled(ui.get_tab() != 1);
                if !id.is_empty() {
                    let owned = control.scoped_settings(scope).ok_or("Entry not found.")?;
                    if ui.get_tab() == 1 {
                        let entry = owned.mcp.get(id.as_str()).ok_or("Connection not found.")?;
                        ui.set_name(entry.input.name.as_str().into());
                        ui.set_description(entry.input.short_description.as_str().into());
                        ui.set_details(entry.input.long_description.as_str().into());
                        ui.set_content(
                            serde_json::to_string_pretty(&entry.input.config)
                                .map_err(|error| error.to_string())?
                                .into(),
                        );
                        ui.set_enabled(
                            owned
                                .mcp_enabled
                                .get(id.as_str())
                                .copied()
                                .unwrap_or(entry.input.enabled_for_all),
                        );
                    } else {
                        let skill = owned.skills.skill(id.as_str()).ok_or("Skill not found.")?;
                        ui.set_name(skill.name.as_str().into());
                        ui.set_description(skill.description.as_str().into());
                        ui.set_content(skill.body.as_str().into());
                        ui.set_enabled(
                            owned
                                .skill_enabled
                                .get(id.as_str())
                                .copied()
                                .unwrap_or(skill.enabled),
                        );
                    }
                }
                ui.set_editor(true);
                Ok(())
            })
        }
    });
    target.on_save({
        let apply = handler();
        move || {
            apply(&|ui, control, scope| {
                let id = ui.get_edit_id();
                let editing = (!id.is_empty()).then_some(id.as_str());
                control.update_settings(scope, |settings| {
                    if ui.get_tab() == 1 {
                        let input = ConnectionInput {
                            name: ui.get_name().into(),
                            short_description: ui.get_description().into(),
                            long_description: ui.get_details().into(),
                            enabled_for_all: ui.get_enabled(),
                            config: ConnectionConfig::parse(ui.get_content().as_str())?,
                        };
                        let prefix = if matches!(scope, SettingsScope::Folder(_)) {
                            "folder-"
                        } else {
                            "agent-"
                        };
                        let saved = settings.mcp.save_scoped_entry(editing, input, prefix)?;
                        settings.mcp_enabled.remove(&saved.id);
                    } else {
                        let (name, description, body) =
                            (ui.get_name(), ui.get_description(), ui.get_content());
                        if let Some(id) = editing {
                            let skill = settings
                                .skills
                                .edit(
                                    id,
                                    Some(name.as_str()),
                                    Some(description.as_str()),
                                    Some(body.as_str()),
                                )
                                .map_err(|error| error.to_string())?;
                            settings
                                .skills
                                .set_enabled(&skill.name, ui.get_enabled())
                                .map_err(|error| error.to_string())?;
                            settings.skill_enabled.remove(id);
                        } else {
                            settings
                                .skills
                                .add(
                                    name.as_str(),
                                    description.as_str(),
                                    body.as_str(),
                                    ui.get_enabled(),
                                )
                                .map_err(|error| error.to_string())?;
                        }
                    }
                    Ok(())
                })?;
                ui.set_editor(false);
                ui.set_content("".into());
                Ok(())
            })
        }
    });
    target.on_remove({
        let apply = handler();
        move |id| {
            apply(&|ui, control, scope| {
                control.update_settings(scope, |settings| {
                    if ui.get_tab() == 1 {
                        settings.mcp.remove(id.as_str())?;
                        settings.mcp_enabled.remove(id.as_str());
                    } else {
                        settings
                            .skills
                            .remove(id.as_str())
                            .map_err(|error| error.to_string())?;
                        settings.skill_enabled.remove(id.as_str());
                    }
                    Ok(())
                })?;
                ui.set_editor(false);
                ui.set_delete_id("".into());
                Ok(())
            })
        }
    });
}

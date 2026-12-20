use super::{ApiError, Caller, Controller, OperationSpec, Params, canonical_workspace_param, json};
use crate::app::SettingsScope;
use crate::domain::ThreadId;
use crate::mcp::connections::ConnectionInput;
use crate::store::AccessSettings;
use serde_json::Value;

pub(super) fn checked_scope(
    caller: &Caller,
    params: &mut Params,
    controller: &Controller,
) -> Result<SettingsScope, ApiError> {
    let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
    if !workspace.is_dir() {
        return Err(ApiError::invalid_params("Workspace must be a directory"));
    }
    if let Caller::Parent { thread, .. } = caller {
        let chat = controller
            .thread(*thread)
            .ok_or_else(|| ApiError::not_found("Chat unavailable"))?;
        if chat.workspace.canonicalize().ok().as_ref() != Some(&workspace) {
            return Err(ApiError::permission_denied());
        }
    }
    params.value["workspace"] = json!(workspace);
    if let Some(id) = params.get("thread").and_then(Value::as_u64) {
        let id = ThreadId::new(id);
        let chat = controller
            .thread(id)
            .ok_or_else(|| ApiError::not_found("Chat unavailable"))?;
        if chat.workspace.canonicalize().ok().as_ref() != Some(&workspace) {
            return Err(ApiError::permission_denied());
        }
        if let Caller::Parent { thread, .. } = caller
            && id != *thread
            && !chat
                .subagent
                .as_ref()
                .is_some_and(|child| child.parent == *thread)
        {
            return Err(ApiError::permission_denied());
        }
        return Ok(SettingsScope::Agent(id));
    }
    Ok(SettingsScope::Folder(workspace))
}

pub(super) fn dispatch(
    spec: &OperationSpec,
    params: &Params,
    scope: &SettingsScope,
    control: &mut Controller,
) -> Result<Value, ApiError> {
    if spec.id == "projects.access" {
        if let Some(value) = params.get("access") {
            let access: AccessSettings = serde_json::from_value(value.clone())
                .map_err(|error| ApiError::invalid_params(error.to_string()))?;
            crate::store::validate_rules(&access.rules).map_err(ApiError::invalid_params)?;
            control
                .update_settings(scope, |settings| {
                    settings.access = access;
                    Ok(())
                })
                .map_err(ApiError::store)?;
        }
        return Ok(json!({"access": control.access_settings(scope).map_err(ApiError::store)?}));
    }
    let mcp = spec.id == "projects.mcp";
    let action = params.required_str("action")?;
    let id = params.optional_str("id")?;
    if action == "list" {
        let settings = control.scoped_settings(scope);
        let entries = if mcp {
            let global = control.mcp_connections().map_err(ApiError::store)?;
            control.mcp_for_scope(scope, &global).into_iter().map(|entry| {
                json!({"id": entry.id, "name": entry.input.name, "description": entry.input.short_description,
                    "enabled": entry.input.enabled_for_all, "local": settings.is_some_and(|s| s.mcp.get(&entry.id).is_some())})
            }).collect::<Vec<_>>()
        } else {
            control
                .skills_for_scope(scope)
                .skills
                .into_iter()
                .map(|skill| {
                    let mut row = skill.summary_json();
                    row["local"] =
                        json!(settings.is_some_and(|s| s.skills.skill(&skill.name).is_some()));
                    row
                })
                .collect()
        };
        return Ok(json!({"entries": entries}));
    }
    if action == "enabled" {
        let id = id.ok_or_else(|| ApiError::invalid_params("id is required"))?;
        let enabled = params
            .optional_bool("enabled")?
            .ok_or_else(|| ApiError::invalid_params("enabled is required"))?;
        let exists = if mcp {
            let registry = control.mcp_connections().map_err(ApiError::store)?;
            control
                .mcp_for_scope(scope, &registry)
                .iter()
                .any(|entry| entry.id == id)
        } else {
            control.skills_for_scope(scope).skill(id).is_some()
        };
        if !exists {
            return Err(ApiError::not_found("Entry not found"));
        }
        control
            .update_settings(scope, |settings| {
                let switches = if mcp {
                    &mut settings.mcp_enabled
                } else {
                    &mut settings.skill_enabled
                };
                switches.insert(id.to_owned(), enabled);
                Ok(())
            })
            .map_err(ApiError::store)?;
        return Ok(json!({"id":id, "enabled":enabled}));
    }
    if action == "remove" {
        let id = id.ok_or_else(|| ApiError::invalid_params("id is required"))?;
        control
            .update_settings(scope, |settings| {
                if mcp {
                    settings.mcp.remove(id)?;
                    settings.mcp_enabled.remove(id);
                } else {
                    settings
                        .skills
                        .remove(id)
                        .map_err(|error| error.to_string())?;
                    settings.skill_enabled.remove(id);
                }
                Ok(())
            })
            .map_err(ApiError::invalid_params)?;
        return Ok(json!({"removed":true}));
    }
    if !matches!(action, "add" | "edit") {
        return Err(ApiError::invalid_params("Unknown settings action"));
    }
    let id = if action == "edit" {
        Some(id.ok_or_else(|| ApiError::invalid_params("id is required"))?)
    } else {
        None
    };
    let entry = params
        .get("entry")
        .cloned()
        .ok_or_else(|| ApiError::invalid_params("entry is required"))?;
    control
        .update_settings(scope, |settings| {
            if mcp {
                let input: ConnectionInput =
                    serde_json::from_value(entry).map_err(|error| error.to_string())?;
                let prefix = if matches!(scope, SettingsScope::Folder(_)) {
                    "folder-"
                } else {
                    "agent-"
                };
                let saved = settings.mcp.save_scoped_entry(id, input, prefix)?;
                settings.mcp_enabled.remove(&saved.id);
                Ok(json!({"id":saved.id, "name":saved.input.name}))
            } else {
                let skill: crate::skills::Skill =
                    serde_json::from_value(entry).map_err(|error| error.to_string())?;
                if let Some(id) = id {
                    let saved = settings
                        .skills
                        .edit(
                            id,
                            Some(&skill.name),
                            Some(&skill.description),
                            Some(&skill.body),
                        )
                        .map_err(|error| error.to_string())?;
                    settings.skill_enabled.remove(id);
                    settings
                        .skills
                        .set_enabled(&saved.name, skill.enabled)
                        .map_err(|error| error.to_string())?;
                } else {
                    settings
                        .skills
                        .add(&skill.name, &skill.description, &skill.body, skill.enabled)
                        .map_err(|error| error.to_string())?;
                }
                Ok(json!({"name":crate::skills::normalize_skill_name(&skill.name)?}))
            }
        })
        .map_err(ApiError::invalid_params)
}

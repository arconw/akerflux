use super::Controller;
use crate::domain::ThreadId;
use crate::mcp::connections::{Connection, ConnectionInput, Connections};
use crate::store::{
    AccessSettings, PermissionRule, ProjectSettings, ScopedSettings, SkillsSettings,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InitialEntries {
    mcp_enabled: BTreeMap<String, bool>,
    skill_enabled: BTreeMap<String, bool>,
    mcp_connections: Vec<ConnectionInput>,
    skills: Vec<crate::skills::Skill>,
}

#[derive(Clone, Debug)]
pub(crate) enum SettingsScope {
    Global,
    Folder(PathBuf),
    Agent(ThreadId),
}

impl Controller {
    pub(crate) fn initial_subagent_settings(
        &self,
        parent: ThreadId,
        value: Option<&serde_json::Value>,
    ) -> Result<ScopedSettings, String> {
        let Some(value) = value else {
            return Ok(ScopedSettings::default());
        };
        let entries: InitialEntries =
            serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        let scope = SettingsScope::Folder(
            self.thread(parent)
                .ok_or("Parent chat is unavailable.")?
                .workspace
                .clone(),
        );
        if !entries.mcp_enabled.is_empty() {
            let registry = self.mcp_connections()?;
            let available = self.mcp_for_scope(&scope, &registry);
            if entries
                .mcp_enabled
                .keys()
                .any(|id| !available.iter().any(|entry| entry.id == *id))
            {
                return Err("The initial configuration names an unknown MCP connection.".into());
            }
        }
        let skills = self.skills_for_scope(&scope);
        if entries
            .skill_enabled
            .keys()
            .any(|name| skills.skill(name).is_none())
        {
            return Err("The initial configuration names an unknown skill.".into());
        }
        let mut settings = ScopedSettings {
            mcp_enabled: entries.mcp_enabled,
            skill_enabled: entries.skill_enabled,
            ..Default::default()
        };
        for connection in entries.mcp_connections {
            settings.mcp.save_scoped_entry(None, connection, "agent-")?;
        }
        for skill in entries.skills {
            settings
                .skills
                .add(&skill.name, &skill.description, &skill.body, skill.enabled)
                .map_err(|error| error.to_string())?;
        }
        Ok(settings)
    }
    pub(crate) fn project_settings(&self) -> Result<&ProjectSettings, String> {
        self.project_settings.as_ref().map_err(Clone::clone)
    }

    pub(crate) fn scoped_settings(&self, scope: &SettingsScope) -> Option<&ScopedSettings> {
        match scope {
            SettingsScope::Global => None,
            SettingsScope::Folder(path) => self.project_settings().ok()?.folder(path),
            SettingsScope::Agent(id) => self.thread(*id).map(|thread| &thread.scoped_settings),
        }
    }

    pub(crate) fn update_settings<T>(
        &mut self,
        scope: &SettingsScope,
        update: impl FnOnce(&mut ScopedSettings) -> Result<T, String>,
    ) -> Result<T, String> {
        let value = match scope {
            SettingsScope::Global => {
                let mut settings = ScopedSettings {
                    access: self.project_settings()?.access.clone(),
                    ..Default::default()
                };
                let value = update(&mut settings)?;
                let mut projects = self.project_settings()?.clone();
                projects.access = settings.access;
                self.save_projects(projects)?;
                value
            }
            SettingsScope::Folder(path) => {
                let mut projects = self.project_settings()?.clone();
                let key = ProjectSettings::workspace_key(path);
                let settings = projects.folders.entry(key.clone()).or_default();
                let value = update(settings)?;
                if settings.is_empty() {
                    projects.folders.remove(&key);
                }
                self.save_projects(projects)?;
                value
            }
            SettingsScope::Agent(id) => {
                let thread = self
                    .chat
                    .thread_mut(*id)
                    .ok_or("The chat is unavailable.")?;
                let previous = thread.scoped_settings.clone();
                let mut settings = previous.clone();
                let value = update(&mut settings)?;
                if settings.access != previous.access {
                    settings.access.configured = true;
                }
                thread.scoped_settings = settings;
                self.touch();
                if let Err(error) = self.persist_now() {
                    if let Some(thread) = self.chat.thread_mut(*id) {
                        thread.scoped_settings = previous;
                    }
                    return Err(error);
                }
                value
            }
        };
        self.mcp_revision = self.mcp_revision.wrapping_add(1);
        self.touch();
        Ok(value)
    }

    fn save_projects(&mut self, projects: ProjectSettings) -> Result<(), String> {
        if let Some(profile) = self.profile_dir() {
            projects.save(profile)?;
        }
        self.project_settings = Ok(projects);
        Ok(())
    }

    fn scope_chain(&self, scope: &SettingsScope) -> [Option<&ScopedSettings>; 2] {
        let projects = self.project_settings().ok();
        match scope {
            SettingsScope::Global => [None, None],
            SettingsScope::Folder(path) => {
                [projects.and_then(|projects| projects.folder(path)), None]
            }
            SettingsScope::Agent(id) => self.thread(*id).map_or([None, None], |thread| {
                [
                    projects.and_then(|projects| projects.folder(&thread.workspace)),
                    Some(&thread.scoped_settings),
                ]
            }),
        }
    }

    pub(crate) fn inherited_access_rule(&self, id: ThreadId, action: &str) -> PermissionRule {
        self.access_decision(id, action).0
    }

    pub(crate) fn allows_profile_operation(&self, id: ThreadId, action: &str) -> bool {
        self.access_decision(id, action) == (PermissionRule::Allow, true)
    }

    fn access_decision(&self, id: ThreadId, action: &str) -> (PermissionRule, bool) {
        let [folder, agent] = self.scope_chain(&SettingsScope::Agent(id));
        // Unreadable settings give no global layer, so nothing is allowed by it.
        let global = self.access_settings(&SettingsScope::Global).ok();
        let global = global.as_ref();
        let layers = [agent.map(|s| &s.access), folder.map(|s| &s.access), global];
        let profile_allows_all = global.is_some_and(|layer| layer.allow_all == Some(true))
            && layers.iter().flatten().all(|layer| layer.allow_all != Some(false));
        let mut allow_all = true;
        for layer in layers.into_iter().flatten() {
            if allow_all && layer.allow_all == Some(true) {
                return (PermissionRule::Allow, profile_allows_all);
            }
            if let Some(rule) = layer.rule(action) {
                return (rule, true);
            }
            allow_all &= layer.allow_all != Some(false);
        }
        (PermissionRule::Default, false)
    }

    /// Puts an unsaved test controller in manual approval mode.
    #[cfg(test)]
    pub(crate) fn require_approvals(&mut self) {
        if let Ok(settings) = &mut self.project_settings {
            settings.access.allow_all = Some(false);
        }
    }

    pub(crate) fn access_settings(&self, scope: &SettingsScope) -> Result<AccessSettings, String> {
        match scope {
            SettingsScope::Global => {
                let mut access = self.project_settings()?.access.clone();
                // Allow all is on until the user turns it off. Global rules
                // written without it stay in force.
                access.allow_all = access.allow_all.or(Some(access.rules.is_empty()));
                Ok(access)
            }
            _ => Ok(self
                .scoped_settings(scope)
                .map(|s| s.access.clone())
                .unwrap_or_default()),
        }
    }

    /// What a scope shows and follows before it has choices of its own: the
    /// nearest customized level above it, ending at the global settings.
    pub(crate) fn inherited_access(&self, scope: &SettingsScope) -> Result<AccessSettings, String> {
        if let SettingsScope::Agent(id) = scope
            && let Some(thread) = self.thread(*id)
        {
            let folder =
                self.access_settings(&SettingsScope::Folder(thread.workspace.clone()))?;
            if folder.allow_all.is_some() || !folder.rules.is_empty() {
                return Ok(folder);
            }
        }
        self.access_settings(&SettingsScope::Global)
    }

    pub(crate) fn mcp_for_scope(
        &self,
        scope: &SettingsScope,
        global: &Connections,
    ) -> Vec<Connection> {
        if !matches!(scope, SettingsScope::Global) && self.project_settings.is_err() {
            return Vec::new();
        }
        let mut entries: BTreeMap<_, _> = global
            .entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.clone()))
            .collect();
        for layer in self.scope_chain(scope).into_iter().flatten() {
            entries.extend(
                layer
                    .mcp
                    .entries
                    .iter()
                    .map(|entry| (entry.id.clone(), entry.clone())),
            );
            for (id, enabled) in &layer.mcp_enabled {
                if let Some(entry) = entries.get_mut(id) {
                    entry.input.enabled_for_all = *enabled;
                }
            }
        }
        if let SettingsScope::Agent(id) = scope
            && let Some(thread) = self.thread(*id)
        {
            for id in &thread.mcp_connections {
                if !thread.scoped_settings.mcp_enabled.contains_key(id)
                    && let Some(entry) = entries.get_mut(id)
                {
                    entry.input.enabled_for_all = true;
                }
            }
        }
        entries.into_values().collect()
    }

    pub(crate) fn skills_for_scope(&self, scope: &SettingsScope) -> SkillsSettings {
        if !matches!(scope, SettingsScope::Global) && self.project_settings.is_err() {
            return SkillsSettings::default();
        }
        let mut entries: BTreeMap<_, _> = self
            .skills
            .skills
            .iter()
            .map(|skill| (skill.name.clone(), skill.clone()))
            .collect();
        for layer in self.scope_chain(scope).into_iter().flatten() {
            entries.extend(
                layer
                    .skills
                    .skills
                    .iter()
                    .map(|skill| (skill.name.clone(), skill.clone())),
            );
            for (name, enabled) in &layer.skill_enabled {
                if let Some(skill) = entries.get_mut(name) {
                    skill.enabled = *enabled;
                }
            }
        }
        SkillsSettings {
            skills: entries.into_values().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentId;
    use crate::mcp::connections::{ConnectionConfig, ConnectionInput};
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn allow_all_is_on_at_the_top_and_folders_inherit_it_until_changed() {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::tempdir_in(scratch).unwrap();
        let project_path = directory.path().join("project");
        std::fs::create_dir(&project_path).unwrap();
        let profile = crate::api::Profile::new(directory.path().join("profile"));
        let launch: crate::app::LaunchProvider =
            Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand));
        let mut controller = Controller::load(Some(profile.store()), launch);
        let chat = controller.create_thread(AgentId::Codex, &project_path);
        let folder = SettingsScope::Folder(project_path);

        assert!(controller.allows_profile_operation(chat, "threads.delete"));
        assert_eq!(controller.inherited_access(&folder).unwrap().allow_all, Some(true));
        assert_eq!(controller.access_settings(&folder).unwrap().allow_all, None);

        controller
            .update_settings(&folder, |settings| {
                settings.access.allow_all = Some(false);
                Ok(())
            })
            .unwrap();
        assert!(!controller.allows_profile_operation(chat, "threads.delete"));
        assert_eq!(
            controller.inherited_access(&SettingsScope::Agent(chat)).unwrap().allow_all,
            Some(false)
        );

        // Global rules saved without the switch are not overridden by it.
        controller
            .update_settings(&SettingsScope::Global, |settings| {
                settings
                    .access
                    .rules
                    .insert("threads.delete".into(), PermissionRule::Block);
                Ok(())
            })
            .unwrap();
        let global = controller.access_settings(&SettingsScope::Global).unwrap();
        assert_eq!(global.allow_all, Some(false));
        controller.shutdown();
    }

    #[test]
    fn folder_switches_override_global_and_each_agent_can_override_independently() {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::tempdir_in(scratch).unwrap();
        let project_path = directory.path().join("project");
        std::fs::create_dir(&project_path).unwrap();
        let profile = crate::api::Profile::new(directory.path().join("profile"));
        let launch: crate::app::LaunchProvider =
            Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand));
        let mut controller = Controller::load(Some(profile.store()), launch.clone());
        let one = controller.create_thread(AgentId::Codex, &project_path);
        let two = controller.create_thread(AgentId::Codex, &project_path);
        let connection = controller
            .save_mcp_connection(
                None,
                ConnectionInput {
                    name: "Repository reference".into(),
                    short_description: "Browse the reference".into(),
                    config: ConnectionConfig::parse(r#"{"command":"cat"}"#).unwrap(),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        controller
            .skill_add("review-project", "Review changes", "# Review", false)
            .unwrap();
        let folder = SettingsScope::Folder(project_path);
        let agent = SettingsScope::Agent(one);
        controller
            .update_settings(&folder, |settings| {
                settings.mcp_enabled.insert(connection.id.clone(), true);
                settings.skill_enabled.insert("review-project".into(), true);
                settings.access.allow_all = Some(true);
                Ok(())
            })
            .unwrap();
        controller
            .update_settings(&agent, |settings| {
                settings.mcp_enabled.insert(connection.id.clone(), false);
                settings
                    .skill_enabled
                    .insert("review-project".into(), false);
                settings
                    .access
                    .rules
                    .insert("threads.delete".into(), PermissionRule::Block);
                Ok(())
            })
            .unwrap();
        controller.shutdown();

        let mut reopened = Controller::load(Some(profile.store()), launch);
        let registry = reopened.mcp_connections().unwrap();
        assert!(
            !reopened.mcp_for_scope(&agent, &registry)[0]
                .input
                .enabled_for_all
        );
        assert!(
            reopened.mcp_for_scope(&SettingsScope::Agent(two), &registry)[0]
                .input
                .enabled_for_all
        );
        assert!(reopened.skills_for_scope(&agent).agent_hint().is_none());
        assert!(
            reopened
                .skills_for_scope(&SettingsScope::Agent(two))
                .agent_hint()
                .unwrap()
                .contains("review-project")
        );
        assert_eq!(
            reopened.inherited_access_rule(one, "threads.delete"),
            PermissionRule::Block
        );
        assert_eq!(
            reopened.inherited_access_rule(two, "threads.delete"),
            PermissionRule::Allow
        );
        reopened.shutdown();
    }
}

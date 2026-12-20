use super::{PermissionRule, PermissionRules, SkillsSettings, write_json};
use crate::mcp::connections::Connections;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct AccessSettings {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub configured: bool,
    pub allow_all: Option<bool>,
    #[serde(deserialize_with = "read_access_rules")]
    pub rules: PermissionRules,
}

fn read_access_rules<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<PermissionRules, D::Error> {
    let mut rules = PermissionRules::deserialize(deserializer)?;
    rules.retain(|id, _| !crate::api::catalog::is_retired_operation(id));
    Ok(rules)
}

impl AccessSettings {
    pub fn rule(&self, action: &str) -> Option<PermissionRule> {
        self.rules
            .get(action)
            .copied()
            .filter(|rule| *rule != PermissionRule::Default)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ScopedSettings {
    pub access: AccessSettings,
    pub mcp: Connections,
    pub skills: SkillsSettings,
    pub mcp_enabled: BTreeMap<String, bool>,
    pub skill_enabled: BTreeMap<String, bool>,
}

impl ScopedSettings {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ProjectSettings {
    pub access: AccessSettings,
    pub folders: BTreeMap<PathBuf, ScopedSettings>,
}

impl ProjectSettings {
    fn path(profile: &Path) -> PathBuf {
        profile.join("config").join("projects.json")
    }

    pub fn load(profile: &Path) -> Result<Self, String> {
        match std::fs::read(Self::path(profile)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn save(&self, profile: &Path) -> Result<(), String> {
        write_json(&Self::path(profile), self).map_err(|error| error.to_string())
    }

    pub fn workspace_key(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_owned())
    }

    pub fn folder(&self, path: &Path) -> Option<&ScopedSettings> {
        self.folders.get(&Self::workspace_key(path))
    }
}

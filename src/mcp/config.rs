//! The profile-scoped MCP policy. It is independent from terminal grants.

use crate::api::Profile;
use crate::api::catalog;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_VERSION: u32 = 1;
pub const CONFIG_FILE: &str = "mcp.json";

fn default_allow() -> Vec<String> {
    [
        "catalog.list",
        "threads.list",
        "threads.read",
        "queue.list",
        "preferences.get",
        "plugins.list",
        "plugins.views",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn default_enabled() -> bool {
    true
}

fn default_resources() -> bool {
    true
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

/// Operator policy for the stdio MCP bridge. Owner-only operations are never
/// accepted even when listed: a tool cannot install plugins or issue grants.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_allow")]
    pub allow: Vec<String>,
    #[serde(default)]
    pub plugin_tools: bool,
    #[serde(default = "default_resources")]
    pub resources: bool,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            enabled: default_enabled(),
            allow: default_allow(),
            plugin_tools: false,
            resources: default_resources(),
        }
    }
}

impl McpConfig {
    #[must_use]
    pub fn path(profile: &Profile) -> PathBuf {
        profile.dir().join(CONFIG_FILE)
    }

    /// Loads and validates the profile's MCP policy. A missing file means the
    /// safe default policy.
    pub fn load(profile: &Profile) -> Result<Self, String> {
        Self::load_path(&Self::path(profile))
    }

    pub fn load_path(path: &Path) -> Result<Self, String> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        let config: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid MCP policy in {}: {error}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != CONFIG_VERSION {
            return Err(format!(
                "MCP policy version {} is unsupported (expected {CONFIG_VERSION})",
                self.version
            ));
        }
        for pattern in &self.allow {
            let spec = resolve_pattern(pattern)?;
            let spec = spec.ok_or_else(|| {
                format!("MCP policy references unknown operation or group {pattern}")
            })?;
            if spec.owner_only {
                return Err(format!(
                    "MCP policy cannot expose owner-only operation {}",
                    spec.id
                ));
            }
        }
        Ok(())
    }

    /// Expands group patterns into stable operation IDs, preserving policy
    /// order and dropping duplicates.
    #[must_use]
    pub fn operations(&self) -> Vec<catalog::OperationSpec> {
        let mut seen = BTreeSet::new();
        let mut operations = Vec::new();
        for pattern in &self.allow {
            for spec in resolve_operations(pattern) {
                if spec.owner_only || !seen.insert(spec.id) {
                    continue;
                }
                operations.push(spec);
            }
        }
        operations
    }

    #[must_use]
    pub fn allows(&self, operation: &str) -> bool {
        self.operations()
            .iter()
            .any(|candidate| candidate.id == operation)
    }
}

fn resolve_pattern(pattern: &str) -> Result<Option<catalog::OperationSpec>, String> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err("MCP allowed operation must not be empty".into());
    }
    if let Some(group) = pattern.strip_suffix(".*") {
        if !catalog::groups().contains(&group) {
            return Ok(None);
        }
        return Ok(catalog::operations()
            .into_iter()
            .find(|spec| spec.group == group && !spec.owner_only));
    }
    if let Some(spec) = catalog::operation(pattern) {
        return Ok(Some(spec));
    }
    if catalog::groups().contains(&pattern) {
        return Ok(catalog::operations()
            .into_iter()
            .find(|spec| spec.group == pattern && !spec.owner_only));
    }
    Ok(None)
}

fn resolve_operations(pattern: &str) -> Vec<catalog::OperationSpec> {
    let pattern = pattern.trim();
    if let Some(group) = pattern
        .strip_suffix(".*")
        .or_else(|| catalog::groups().contains(&pattern).then_some(pattern))
    {
        return catalog::operations()
            .into_iter()
            .filter(|spec| spec.group == group && !spec.owner_only)
            .collect();
    }
    catalog::operation(pattern)
        .filter(|spec| !spec.owner_only)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_only_operations_never_enter_the_policy() {
        let config = McpConfig {
            allow: vec![
                "threads.list".into(),
                "plugins.install".into(),
                "grant.*".into(),
            ],
            ..McpConfig::default()
        };
        assert!(config.validate().is_err());

        let config = McpConfig {
            allow: vec!["threads.*".into()],
            ..McpConfig::default()
        };
        let ids = config
            .operations()
            .into_iter()
            .map(|operation| operation.id)
            .collect::<Vec<_>>();
        assert!(ids.contains(&"threads.list"));
        assert!(!ids.iter().any(|id| id.contains("grant")));
    }
}

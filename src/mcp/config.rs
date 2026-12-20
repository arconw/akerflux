//! The profile-scoped MCP tool exposure policy. Runtime authority remains in
//! the shared host evaluator and approval lifecycle.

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
        "mcp.connections.list",
        "mcp.connections.search",
        "mcp.connections.show",
        "mcp.connections.add",
        "mcp.connections.edit",
        "mcp.connections.remove",
        "projects.access",
        "projects.mcp",
        "projects.skills",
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

/// Operator policy for the stdio MCP bridge. Explicitly listing an owner-only
/// operation exposes it for an approval request; it never transfers owner
/// identity or lets the agent execute the operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_allow")]
    pub allow: Vec<String>,
    #[serde(default = "default_resources")]
    pub resources: bool,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            enabled: default_enabled(),
            allow: default_allow(),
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
        let invalid = |error: serde_json::Error| {
            format!("invalid MCP policy in {}: {error}", path.display())
        };
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).map_err(invalid)?;
        if let Some(fields) = value.as_object_mut() {
            fields.remove("plugin_tools");
            if let Some(allow) = fields.get_mut("allow").and_then(serde_json::Value::as_array_mut) {
                allow.retain(|entry| !entry.as_str().is_some_and(catalog::is_retired_operation));
            }
        }
        let config: Self = serde_json::from_value(value).map_err(invalid)?;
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
            let _spec = resolve_pattern(pattern)?.ok_or_else(|| {
                format!("MCP policy references unknown operation or group {pattern}")
            })?;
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
                if !seen.insert(spec.id) {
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
            .find(|spec| spec.group == group));
    }
    if let Some(spec) = catalog::operation(pattern) {
        return Ok(Some(spec));
    }
    if catalog::groups().contains(&pattern) {
        return Ok(catalog::operations()
            .into_iter()
            .find(|spec| spec.group == pattern));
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
            .filter(|spec| spec.group == group)
            .collect();
    }
    catalog::operation(pattern).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicitly_listed_owner_operations_are_exposed_for_approval() {
        let config = McpConfig {
            allow: vec![
                "threads.list".into(),
                "grants.*".into(),
            ],
            ..McpConfig::default()
        };
        assert!(config.validate().is_ok());
        let ids = config
            .operations()
            .into_iter()
            .map(|operation| operation.id)
            .collect::<Vec<_>>();
        assert!(ids.contains(&"grant.issue"));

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

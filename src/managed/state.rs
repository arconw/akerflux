//! Persisted managed-installation records.
//!
//! The launch selection itself stays in `AgentSettings`; this record keeps the
//! app-owned package path and verified artifact metadata so a restart can show
//! which version is installed and reuse it without downloading again.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManagedInstall {
    pub agent: String,
    pub version: String,
    /// Absolute app-owned installation directory.
    pub dir: String,
    /// Absolute launcher path selected for ACP launches.
    pub command: String,
    pub args: String,
    pub env: String,
    /// `name:algorithm:digest` entries verified before extraction.
    pub artifacts: Vec<String>,
    pub installed_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManagedSettings {
    pub installs: Vec<ManagedInstall>,
    /// Release versions postponed with "Later", per agent.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed: BTreeMap<String, String>,
}

impl ManagedSettings {
    #[must_use]
    pub fn get(&self, agent: &str) -> Option<&ManagedInstall> {
        self.installs.iter().find(|install| install.agent == agent)
    }

    pub fn upsert(&mut self, install: ManagedInstall) {
        match self
            .installs
            .iter_mut()
            .find(|existing| existing.agent == install.agent)
        {
            Some(existing) => *existing = install,
            None => self.installs.push(install),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut agents = BTreeSet::new();
        for install in &self.installs {
            if install.agent.trim().is_empty() {
                return Err("managed installation agent must not be empty".into());
            }
            if !agents.insert(install.agent.as_str()) {
                return Err(format!(
                    "duplicate managed installation for {}",
                    install.agent
                ));
            }
            if install.version.trim().is_empty() {
                return Err(format!(
                    "managed installation for {} has no version",
                    install.agent
                ));
            }
            if !std::path::Path::new(&install.dir).is_absolute()
                || !std::path::Path::new(&install.command).is_absolute()
            {
                return Err(format!(
                    "managed installation for {} must use absolute paths",
                    install.agent
                ));
            }
        }
        Ok(())
    }
}

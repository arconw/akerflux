//! Durable plugin metadata. The registry is separate from the thread store so
//! plugin failures remain visible even when the application state cannot load.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

pub const REGISTRY_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_range: String,
    pub enabled: bool,
    pub capabilities: Vec<String>,
    pub granted_capabilities: Vec<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    /// Package directory relative to the plugin install root.
    pub active_dir: String,
    pub source: SourceRecord,
    pub installed_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    /// `directory` or `archive`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RegistryFile {
    version: u32,
    #[serde(default)]
    plugins: Vec<PluginRecord>,
}

#[derive(Clone, Debug)]
pub struct Registry {
    path: PathBuf,
    plugins: Vec<PluginRecord>,
}

impl Registry {
    #[must_use]
    pub fn empty(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            plugins: Vec::new(),
        }
    }

    pub fn load(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    plugins: Vec::new(),
                });
            }
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        let file: RegistryFile = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid plugin registry {}: {error}", path.display()))?;
        if file.version != REGISTRY_VERSION {
            return Err(format!(
                "{} uses plugin registry version {}, but this build supports {REGISTRY_VERSION}",
                path.display(),
                file.version
            ));
        }
        let mut ids = BTreeSet::new();
        for plugin in &file.plugins {
            if plugin.id.trim().is_empty() || !ids.insert(plugin.id.as_str()) {
                return Err(format!(
                    "invalid or duplicate plugin id in {}",
                    path.display()
                ));
            }
            semver::Version::parse(&plugin.version).map_err(|error| {
                format!(
                    "plugin {} in {} has an invalid version: {error}",
                    plugin.id,
                    path.display()
                )
            })?;
            validate_active_dir(&plugin.active_dir).map_err(|error| {
                format!(
                    "plugin {} in {} has an invalid package directory: {error}",
                    plugin.id,
                    path.display()
                )
            })?;
        }
        Ok(Self {
            path,
            plugins: file.plugins,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn plugins(&self) -> &[PluginRecord] {
        &self.plugins
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&PluginRecord> {
        self.plugins.iter().find(|plugin| plugin.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut PluginRecord> {
        self.plugins.iter_mut().find(|plugin| plugin.id == id)
    }

    pub fn insert(&mut self, plugin: PluginRecord) -> Result<(), String> {
        if self.get(&plugin.id).is_some() {
            return Err(format!("plugin {} is already installed", plugin.id));
        }
        self.plugins.push(plugin);
        Ok(())
    }

    pub fn replace(&mut self, plugin: PluginRecord) -> Result<(), String> {
        let Some(existing) = self.get_mut(&plugin.id) else {
            return Err(format!("plugin {} is not installed", plugin.id));
        };
        *existing = plugin;
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> Option<PluginRecord> {
        let index = self.plugins.iter().position(|plugin| plugin.id == id)?;
        Some(self.plugins.remove(index))
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(directory) = self.path.parent() else {
            return Err("the plugin registry path has no parent directory".into());
        };
        fs::create_dir_all(directory)
            .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory).map_err(|error| {
            format!("could not create a plugin registry temporary file: {error}")
        })?;
        let file = RegistryFile {
            version: REGISTRY_VERSION,
            plugins: self.plugins.clone(),
        };
        serde_json::to_writer_pretty(&mut temporary, &file)
            .map_err(|error| format!("could not encode the plugin registry: {error}"))?;
        temporary
            .write_all(b"\n")
            .map_err(|error| format!("could not write the plugin registry: {error}"))?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| format!("could not sync the plugin registry: {error}"))?;
        temporary.persist(&self.path).map_err(|error| {
            format!("could not replace {}: {}", self.path.display(), error.error)
        })?;
        set_private(&self.path);
        Ok(())
    }
}

pub fn validate_active_dir(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("package directory must not be empty".into());
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err("package directory must be relative".into());
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            _ => return Err("package directory escapes the install root".into()),
        }
    }
    Ok(())
}

fn set_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trips_and_rejects_duplicates() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/10-plugin-runtime/unit");
        fs::create_dir_all(&root).expect("test root");
        let dir = tempfile::Builder::new()
            .prefix("registry-")
            .tempdir_in(root)
            .expect("temp registry");
        let path = dir.path().join("plugins.json");
        let mut registry = Registry::load(&path).expect("empty registry");
        registry
            .insert(PluginRecord {
                id: "dev.example.one".into(),
                name: "One".into(),
                version: "1.0.0".into(),
                api_range: ">=1.0.0, <2.0.0".into(),
                enabled: false,
                capabilities: Vec::new(),
                granted_capabilities: Vec::new(),
                settings: BTreeMap::new(),
                active_dir: "packages/dev.example.one/1.0.0".into(),
                source: SourceRecord {
                    kind: "directory".into(),
                    path: None,
                    digest: None,
                },
                installed_at: 1,
                updated_at: 1,
                last_error: None,
            })
            .expect("insert");
        assert!(
            registry.insert(registry.plugins()[0].clone()).is_err(),
            "duplicate IDs are rejected"
        );
        registry.save().expect("save");
        let loaded = Registry::load(&path).expect("load");
        assert_eq!(loaded.plugins().len(), 1);
        assert_eq!(loaded.plugins()[0].version, "1.0.0");
    }
}

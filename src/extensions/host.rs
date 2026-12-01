//! The extension host: package lifecycle, supervised runtimes, live
//! contribution registration, filtered events and bounded pre-action hooks.
//!
//! All blocking waits are bounded and run on the caller's (state-owner) thread.
//! A plugin cannot call back into the controller synchronously: its only host
//! requests are logging and ping.

use super::manifest::{
    CAP_EVENTS, CAP_HOOKS, Capability, ContributionKind, HOST_API_VERSION, HookSpec, Manifest,
    PLUGIN_PROTOCOL_VERSION, SubscriptionSpec, contribution_id, glob_matches, platform_key,
};
use super::package;
use super::registry::{PluginRecord, Registry, SourceRecord};
use super::runtime::{PluginRuntime, RuntimeEvent};
use crate::api::grants::unix_now;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const INVOKE_TIMEOUT_MAX_MS: u64 = 30_000;
const HOOK_BUDGET: Duration = Duration::from_secs(2);
const MAX_PENDING_REQUESTS: usize = 128;
const MAX_HOOK_INPUT_BYTES: usize = 64 * 1024;
const MAX_EVENT_DATA_BYTES: usize = 32 * 1024;
const MAX_EVENT_LOG: usize = 128;
const MAX_STDERR_LINES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeState {
    Starting,
    Running,
    Stopped,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct ContributionSummary {
    pub kind: &'static str,
    pub id: String,
    pub global_id: String,
    pub title: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_range: String,
    pub enabled: bool,
    pub state: &'static str,
    pub pid: Option<u32>,
    pub capabilities: Vec<String>,
    pub granted_capabilities: Vec<String>,
    pub settings: BTreeMap<String, Value>,
    pub package_dir: String,
    pub source: SourceRecord,
    pub last_error: Option<String>,
    pub hook_failures: u64,
    pub contributions: Vec<ContributionSummary>,
    pub manifest: Option<Manifest>,
    pub installed_at: u64,
    pub updated_at: u64,
}

/// A live plugin-owned view registration. The global ID is stable across
/// refreshes and is the only identifier accepted by host view operations.
#[derive(Clone, Debug, Serialize)]
pub struct SurfaceSummary {
    pub plugin: String,
    pub id: String,
    pub view_id: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub url: Option<String>,
}

/// The custom content and optional schema returned by a panel view.
#[derive(Clone, Debug, Serialize)]
pub struct PluginView {
    pub view_id: String,
    pub kind: String,
    pub title: String,
    pub url: Option<String>,
    pub schema: Option<Value>,
    pub content: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct PackageInspection {
    pub source: SourceRecord,
    pub digest: String,
    pub platform: String,
    pub entry: String,
    pub args: Vec<String>,
    pub manifest: Manifest,
}

#[derive(Clone, Debug, Serialize)]
pub struct PublishedEvent {
    pub seq: u64,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    pub scopes: Vec<String>,
    pub data: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookOutcome {
    Continue,
    Deny {
        plugin: String,
        hook: String,
        message: String,
    },
}

impl HookOutcome {
    #[must_use]
    pub fn denial(&self) -> Option<&str> {
        match self {
            Self::Deny { message, .. } => Some(message),
            Self::Continue => None,
        }
    }
}

struct PendingRequest {
    method: String,
}

struct RuntimeSlot {
    runtime: PluginRuntime,
    generation: u64,
    manifest: Manifest,
    state: RuntimeState,
    pid: u32,
    next_request: u64,
    pending: BTreeMap<u64, PendingRequest>,
    last_error: Option<String>,
    hook_failures: u64,
    diagnostics: VecDeque<String>,
}

#[derive(Clone, Debug)]
struct LiveSurface {
    plugin: String,
    id: String,
    view_id: String,
    kind: String,
    title: String,
    description: String,
    url: Option<String>,
}

#[derive(Clone, Debug)]
struct LiveContribution {
    plugin: String,
    kind: ContributionKind,
    id: String,
    title: String,
    description: String,
    global_id: String,
}

struct HookTarget {
    plugin: String,
    hook: HookSpec,
}

/// Owns the registry, running plugin processes, registered contributions and
/// the ordered extension event stream.
pub struct ExtensionHost {
    plugins_root: PathBuf,
    registry: Registry,
    load_error: Option<String>,
    runtimes: BTreeMap<String, RuntimeSlot>,
    contributions: BTreeMap<String, LiveContribution>,
    surfaces: BTreeMap<String, LiveSurface>,
    events_tx: SyncSender<RuntimeEvent>,
    events_rx: Receiver<RuntimeEvent>,
    completed: BTreeMap<(String, u64), Result<Value, String>>,
    event_log: VecDeque<PublishedEvent>,
    next_event_seq: u64,
    next_generation: u64,
    started: bool,
    changed: bool,
    recovery_error: Option<String>,
}

impl ExtensionHost {
    #[must_use]
    pub fn open(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        let plugins_root = data_dir.join("plugins");
        let (registry, load_error) = match Registry::load(data_dir.join("plugins.json")) {
            Ok(registry) => (registry, None),
            Err(error) => (Registry::empty(data_dir.join("plugins.json")), Some(error)),
        };
        // Reconcile staged removals only after the registry is known: a trash
        // entry still referenced by the registry was never committed and must
        // be restored, while a committed one is safe to delete.
        let recovery_error = if load_error.is_none() {
            reconcile_trash(&plugins_root, &registry)
        } else {
            None
        };
        let (events_tx, events_rx) = mpsc::sync_channel(256);
        Self {
            plugins_root,
            registry,
            load_error,
            runtimes: BTreeMap::new(),
            contributions: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            events_tx,
            events_rx,
            completed: BTreeMap::new(),
            event_log: VecDeque::new(),
            next_event_seq: 0,
            next_generation: 1,
            started: false,
            changed: false,
            recovery_error,
        }
    }

    #[must_use]
    pub fn startup_error(&self) -> Option<&str> {
        self.load_error
            .as_deref()
            .or(self.recovery_error.as_deref())
    }

    /// Starts every enabled plugin, in stable ID order, and publishes the
    /// `app.start` lifecycle event to subscribed plugins.
    pub fn start_enabled(&mut self) -> bool {
        if self.started {
            return false;
        }
        self.started = true;
        let ids = self
            .registry
            .plugins()
            .iter()
            .filter(|plugin| plugin.enabled)
            .map(|plugin| plugin.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            let Some(record) = self.registry.get(&id).cloned() else {
                continue;
            };
            let result = self
                .manifest_for_record(&record)
                .and_then(|manifest| self.start_slot(&record, &manifest));
            match result {
                Ok(()) => {
                    let cleared = self.registry.get_mut(&id).is_some_and(|record| {
                        let cleared = record.last_error.take().is_some();
                        if cleared {
                            record.updated_at = unix_now();
                        }
                        cleared
                    });
                    if cleared {
                        let _ = self.registry.save();
                    }
                }
                Err(error) => {
                    if let Some(record) = self.registry.get_mut(&id) {
                        record.last_error = Some(error);
                    }
                    let _ = self.registry.save();
                    self.changed = true;
                }
            }
        }
        self.emit_event(
            "app.start",
            None,
            &["app".to_owned()],
            json!({ "app_version": env!("CARGO_PKG_VERSION"), "api_version": HOST_API_VERSION }),
        );
        self.changed = true;
        true
    }

    /// Drains runtime messages without blocking. Returns whether observable
    /// plugin state changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(event) = self.events_rx.try_recv() {
            changed |= self.handle_event(event);
        }
        changed |= std::mem::take(&mut self.changed);
        changed
    }

    pub fn shutdown(&mut self) {
        if !self.started && self.runtimes.is_empty() {
            return;
        }
        self.emit_event(
            "app.stop",
            None,
            &["app".to_owned()],
            json!({ "app_version": env!("CARGO_PKG_VERSION") }),
        );
        let ids = self.runtimes.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            self.stop_runtime(&id);
        }
        self.started = false;
        self.changed = true;
    }

    #[must_use]
    pub fn list(&self) -> Vec<PluginSummary> {
        let mut ids = self
            .registry
            .plugins()
            .iter()
            .map(|plugin| plugin.id.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids.iter()
            .filter_map(|id| self.summary(id))
            .collect::<Vec<_>>()
    }

    #[must_use]
    pub fn summary(&self, id: &str) -> Option<PluginSummary> {
        let record = self.registry.get(id)?;
        let loaded = self.manifest_for_record(record);
        let slot = self.runtimes.get(id);
        let manifest = slot
            .map(|slot| slot.manifest.clone())
            .or_else(|| loaded.as_ref().ok().cloned());
        let state = match (record.enabled, slot.map(|slot| slot.state)) {
            (false, _) => "disabled",
            (true, Some(RuntimeState::Running)) => "running",
            (true, Some(RuntimeState::Starting)) => "starting",
            (true, Some(RuntimeState::Error)) => "error",
            (true, Some(RuntimeState::Stopped)) => "stopped",
            (true, None) => {
                if record.last_error.is_some() || loaded.is_err() {
                    "error"
                } else {
                    "stopped"
                }
            }
        };
        let last_error = slot
            .and_then(|slot| slot.last_error.clone())
            .or_else(|| record.last_error.clone())
            .or_else(|| loaded.err());
        let contributions = manifest
            .as_ref()
            .map(|manifest| {
                manifest
                    .contributions()
                    .into_iter()
                    .map(|(kind, contribution)| ContributionSummary {
                        kind: kind.as_str(),
                        id: contribution.id.clone(),
                        global_id: contribution_id(id, kind, &contribution.id),
                        title: contribution.title.clone(),
                        description: contribution.description.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Some(PluginSummary {
            id: record.id.clone(),
            name: record.name.clone(),
            version: record.version.clone(),
            api_range: record.api_range.clone(),
            enabled: record.enabled,
            state,
            pid: slot.map(|slot| slot.pid),
            capabilities: record.capabilities.clone(),
            granted_capabilities: record.granted_capabilities.clone(),
            settings: record.settings.clone(),
            package_dir: self
                .plugins_root
                .join(&record.active_dir)
                .display()
                .to_string(),
            source: record.source.clone(),
            last_error,
            hook_failures: slot.map_or(0, |slot| slot.hook_failures),
            contributions,
            manifest,
            installed_at: record.installed_at,
            updated_at: record.updated_at,
        })
    }

    pub fn inspect_source(
        &mut self,
        source: &Path,
        digest: Option<&str>,
    ) -> Result<PackageInspection, String> {
        let staged = package::stage(source, &self.plugins_root.join(".staging"), digest)?;
        let entry = staged.manifest.resolved_entry(&staged.dir)?;
        Ok(PackageInspection {
            source: staged.source.clone(),
            digest: staged.digest.clone(),
            platform: platform_key(),
            entry: entry.command.display().to_string(),
            args: entry.args,
            manifest: staged.manifest.clone(),
        })
    }

    pub fn install(
        &mut self,
        source: &Path,
        digest: Option<&str>,
    ) -> Result<PluginSummary, String> {
        self.ensure_registry_writable()?;
        let staged = package::stage(source, &self.plugins_root.join(".staging"), digest)?;
        let manifest = staged.manifest.clone();
        let source_record = staged.source.clone();
        if self.registry.get(&manifest.id).is_some() {
            return Err(format!(
                "plugin {} is already installed; use update",
                manifest.id
            ));
        }
        let settings = manifest.resolve_settings(&BTreeMap::new())?;
        let destination = package::version_dir(&self.plugins_root, &manifest.id, &manifest.version);
        if destination.exists() {
            return Err(format!(
                "package directory {} already exists",
                destination.display()
            ));
        }
        let committed = staged.commit(&destination)?;
        let now = unix_now();
        let record = PluginRecord {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            api_range: manifest.api.range.clone(),
            enabled: false,
            capabilities: manifest.capability_strings(),
            granted_capabilities: manifest.capability_strings(),
            settings,
            active_dir: relative_active_dir(&manifest.id, &manifest.version),
            source: source_record,
            installed_at: now,
            updated_at: now,
            last_error: None,
        };
        if let Err(error) = self.registry.insert(record) {
            let _ = package::remove_package_dir(&self.plugins_root, &committed);
            return Err(error);
        }
        if let Err(error) = self.registry.save() {
            self.registry.remove(&manifest.id);
            let _ = package::remove_package_dir(&self.plugins_root, &committed);
            return Err(error);
        }
        self.changed = true;
        self.summary(&manifest.id)
            .ok_or_else(|| "the installed plugin disappeared".to_owned())
    }

    pub fn configure(
        &mut self,
        id: &str,
        settings: &BTreeMap<String, Value>,
    ) -> Result<PluginSummary, String> {
        self.ensure_registry_writable()?;
        let record = self
            .registry
            .get(id)
            .cloned()
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        let manifest = self.manifest_for_record(&record)?;
        let mut values = record.settings.clone();
        for (key, value) in settings {
            values.insert(key.clone(), value.clone());
        }
        let resolved = manifest.resolve_settings(&values)?;
        let old = record.clone();
        let mut updated = record;
        updated.settings = resolved;
        updated.updated_at = unix_now();
        updated.last_error = None;
        self.registry.replace(updated.clone())?;
        if let Err(error) = self.registry.save() {
            let _ = self.registry.replace(old);
            self.changed = true;
            return Err(error);
        }
        if let Some(slot) = self.runtimes.get(id)
            && slot.state == RuntimeState::Running
            && let Err(error) = slot.runtime.send(&json!({
                "jsonrpc": "2.0",
                "method": "settings",
                "params": { "settings": updated.settings }
            }))
        {
            let error = format!("plugin {id} could not apply its settings: {error}");
            self.fail_runtime(id, &error, true);
            return Err(error);
        }
        self.changed = true;
        self.summary(id)
            .ok_or_else(|| format!("plugin {id} disappeared"))
    }

    pub fn enable(&mut self, id: &str) -> Result<PluginSummary, String> {
        self.ensure_registry_writable()?;
        let old = self
            .registry
            .get(id)
            .cloned()
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        if let Some(slot) = self.runtimes.get(id)
            && slot.state == RuntimeState::Running
        {
            return self
                .summary(id)
                .ok_or_else(|| format!("plugin {id} disappeared"));
        }
        self.stop_runtime(id);
        let manifest = match self.manifest_for_record(&old) {
            Ok(manifest) => manifest,
            Err(error) => {
                self.record_error(id, error.clone());
                return Err(error);
            }
        };
        if let Err(error) = self.start_slot(&old, &manifest) {
            self.record_error(id, error.clone());
            return Err(error);
        }
        if let Some(record) = self.registry.get_mut(id) {
            record.enabled = true;
            record.last_error = None;
            record.updated_at = unix_now();
        }
        if let Err(error) = self.registry.save() {
            self.stop_runtime(id);
            let _ = self.registry.replace(old);
            self.changed = true;
            return Err(error);
        }
        self.changed = true;
        self.summary(id)
            .ok_or_else(|| format!("plugin {id} disappeared"))
    }

    pub fn disable(&mut self, id: &str) -> Result<PluginSummary, String> {
        self.ensure_registry_writable()?;
        let old = self
            .registry
            .get(id)
            .cloned()
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        let was_running = self.runtimes.get(id).is_some_and(|slot| {
            matches!(slot.state, RuntimeState::Running | RuntimeState::Starting)
        });
        self.stop_runtime(id);
        if let Some(record) = self.registry.get_mut(id) {
            record.enabled = false;
            record.updated_at = unix_now();
        }
        if let Err(error) = self.registry.save() {
            let _ = self.registry.replace(old.clone());
            if was_running && let Ok(manifest) = self.manifest_for_record(&old) {
                let _ = self.start_slot(&old, &manifest);
            }
            self.changed = true;
            return Err(error);
        }
        self.changed = true;
        self.summary(id)
            .ok_or_else(|| format!("plugin {id} disappeared"))
    }

    pub fn update(
        &mut self,
        id: &str,
        source: &Path,
        digest: Option<&str>,
        accept_capabilities: bool,
    ) -> Result<PluginSummary, String> {
        self.ensure_registry_writable()?;
        let old = self
            .registry
            .get(id)
            .cloned()
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        let staged = package::stage(source, &self.plugins_root.join(".staging"), digest)?;
        let manifest = staged.manifest.clone();
        if manifest.id != id {
            return Err(format!(
                "package id {} does not match installed plugin {id}",
                manifest.id
            ));
        }
        if manifest.version == old.version {
            return Err(format!(
                "plugin {id} already has version {}; provide a different version",
                old.version
            ));
        }
        let new_capabilities = manifest.capability_strings();
        let old_granted: BTreeSet<String> = old.granted_capabilities.iter().cloned().collect();
        let new_set: BTreeSet<String> = new_capabilities.iter().cloned().collect();
        let added: Vec<String> = new_set.difference(&old_granted).cloned().collect();
        if !added.is_empty() && !accept_capabilities {
            return Err(format!(
                "update adds capabilities that need review ({}); rerun with accept_capabilities",
                added.join(", ")
            ));
        }
        let retained: BTreeMap<String, Value> = old
            .settings
            .iter()
            .filter(|(key, _)| manifest.settings.iter().any(|setting| &setting.id == *key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let new_settings = manifest.resolve_settings(&retained)?;
        let destination = package::version_dir(&self.plugins_root, id, &manifest.version);
        if destination.exists() {
            return Err(format!(
                "package directory {} already exists",
                destination.display()
            ));
        }
        let source_record = staged.source.clone();
        let committed = staged.commit(&destination)?;
        let mut candidate = old.clone();
        candidate.version = manifest.version.clone();
        candidate.api_range = manifest.api.range.clone();
        candidate.capabilities = new_capabilities.clone();
        candidate.granted_capabilities = new_set.iter().cloned().collect();
        candidate.settings = new_settings;
        candidate.active_dir = relative_active_dir(id, &manifest.version);
        candidate.source = source_record;
        candidate.updated_at = unix_now();
        candidate.last_error = None;
        let was_running = self.runtimes.get(id).is_some_and(|slot| {
            matches!(slot.state, RuntimeState::Running | RuntimeState::Starting)
        });
        self.stop_runtime(id);
        if let Err(error) = self.start_slot(&candidate, &manifest) {
            let _ = package::remove_package_dir(&self.plugins_root, &committed);
            self.registry.replace(rollback_record(&old, &error))?;
            let _ = self.registry.save();
            if was_running && let Ok(manifest) = self.manifest_for_record(&old) {
                let _ = self.start_slot(&old, &manifest);
            }
            self.changed = true;
            return Err(error);
        }
        if let Err(error) = self.registry.replace(candidate.clone()) {
            self.stop_runtime(id);
            let _ = package::remove_package_dir(&self.plugins_root, &committed);
            return Err(error);
        }
        if let Err(error) = self.registry.save() {
            self.stop_runtime(id);
            let _ = self.registry.replace(old.clone());
            let _ = self.registry.save();
            let _ = package::remove_package_dir(&self.plugins_root, &committed);
            if was_running && let Ok(manifest) = self.manifest_for_record(&old) {
                let _ = self.start_slot(&old, &manifest);
            }
            return Err(error);
        }
        if !candidate.enabled {
            self.stop_runtime(id);
        }
        if old.active_dir != candidate.active_dir {
            let old_dir = self.plugins_root.join(&old.active_dir);
            let _ = package::remove_package_dir(&self.plugins_root, &old_dir);
        }
        self.changed = true;
        self.summary(id)
            .ok_or_else(|| format!("plugin {id} disappeared"))
    }

    pub fn uninstall(&mut self, id: &str) -> Result<PluginSummary, String> {
        self.ensure_registry_writable()?;
        let old = self
            .registry
            .get(id)
            .cloned()
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        let was_running = self.runtimes.get(id).is_some_and(|slot| {
            matches!(slot.state, RuntimeState::Running | RuntimeState::Starting)
        });
        self.stop_runtime(id);
        let summary = self
            .summary(id)
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        let staged = match StagedRemoval::stage(&self.plugins_root, id) {
            Ok(staged) => staged,
            Err(error) => {
                if was_running && let Ok(manifest) = self.manifest_for_record(&old) {
                    let _ = self.start_slot(&old, &manifest);
                }
                self.changed = true;
                return Err(error);
            }
        };
        self.registry
            .remove(id)
            .ok_or_else(|| format!("plugin {id} is not installed"))?;
        if let Err(error) = self.registry.save() {
            let _ = self.registry.insert(old.clone());
            let restore = staged.restore();
            if was_running && let Ok(manifest) = self.manifest_for_record(&old) {
                let _ = self.start_slot(&old, &manifest);
            }
            self.changed = true;
            return match restore {
                Ok(()) => Err(error),
                Err(restore_error) => Err(format!(
                    "{error}; the plugin files could not be restored either: {restore_error}"
                )),
            };
        }
        self.changed = true;
        match staged.cleanup() {
            Ok(()) => Ok(summary),
            Err(error) => Err(format!(
                "plugin {id} was uninstalled, but its staged files could not be removed: \
                 {error}; cleanup will be retried on the next start"
            )),
        }
    }

    pub fn invoke(
        &mut self,
        id: &str,
        kind: ContributionKind,
        contribution: &str,
        input: Value,
        timeout_ms: Option<u64>,
    ) -> Result<Value, String> {
        if !self
            .runtimes
            .get(id)
            .is_some_and(|slot| slot.state == RuntimeState::Running)
        {
            return Err(format!("plugin {id} is not running"));
        }
        let global = contribution_id(id, kind, contribution);
        if !self.contributions.contains_key(&global) {
            return Err(format!(
                "plugin {id} has no registered {} {contribution}",
                kind.as_str()
            ));
        }
        if serde_json::to_vec(&input)
            .map_err(|error| format!("could not encode the plugin input: {error}"))?
            .len()
            > super::runtime::MAX_MESSAGE_BYTES / 2
        {
            return Err("plugin input is too large".into());
        }
        let timeout = timeout_ms.unwrap_or(5_000).clamp(50, INVOKE_TIMEOUT_MAX_MS);
        let request = self.send_request(
            id,
            kind.method(),
            json!({ "id": contribution, "input": input }),
            timeout,
        )?;
        self.wait_response(id, request, timeout)
    }

    pub fn health(&mut self, id: &str) -> Result<Value, String> {
        let request =
            self.send_request(id, "health", json!({}), HEALTH_TIMEOUT.as_millis() as u64)?;
        self.wait_response(id, request, HEALTH_TIMEOUT.as_millis() as u64)
    }

    /// Runs the declared pre-action hooks in deterministic plugin/hook order.
    /// Timeouts and failures fail open after a bounded total budget; one deny
    /// result stops the chain and is returned to the caller.
    pub fn run_pre_action(&mut self, action: &str, input: Value) -> HookOutcome {
        if serde_json::to_vec(&input).map_or(true, |bytes| bytes.len() > MAX_HOOK_INPUT_BYTES) {
            return HookOutcome::Continue;
        }
        let mut targets = Vec::new();
        for (plugin, slot) in &self.runtimes {
            if slot.state != RuntimeState::Running {
                continue;
            }
            let granted = self
                .registry
                .get(plugin)
                .map(|record| record.granted_capabilities.clone())
                .unwrap_or_default();
            let capabilities = granted
                .iter()
                .filter_map(|value| Capability::parse(value).ok())
                .collect::<Vec<_>>();
            if !capabilities
                .iter()
                .any(|capability| capability.allows(CAP_HOOKS, action))
            {
                continue;
            }
            for hook in &slot.manifest.hooks {
                if glob_matches(&hook.action, action) {
                    targets.push(HookTarget {
                        plugin: plugin.clone(),
                        hook: hook.clone(),
                    });
                }
            }
        }
        targets.sort_by(|left, right| {
            left.plugin
                .cmp(&right.plugin)
                .then_with(|| left.hook.id.cmp(&right.hook.id))
        });
        let started = Instant::now();
        for target in targets {
            let remaining = HOOK_BUDGET.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let timeout = Duration::from_millis(target.hook.timeout_ms).min(remaining);
            let timeout_ms = timeout.as_millis() as u64;
            let request = match self.send_request(
                &target.plugin,
                "hook",
                json!({
                    "hook": target.hook.id,
                    "action": action,
                    "input": input.clone(),
                    "deadline_ms": timeout_ms
                }),
                timeout_ms,
            ) {
                Ok(request) => request,
                Err(error) => {
                    self.record_hook_failure(&target.plugin, &error);
                    continue;
                }
            };
            match self.wait_response(&target.plugin, request, timeout_ms) {
                Ok(result) => {
                    let decision = result.get("decision").and_then(Value::as_str).unwrap_or("");
                    match decision {
                        "continue" => {}
                        "deny" => {
                            let message = result
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("the plugin denied the action")
                                .chars()
                                .take(512)
                                .collect::<String>();
                            return HookOutcome::Deny {
                                plugin: target.plugin,
                                hook: target.hook.id,
                                message,
                            };
                        }
                        other => {
                            self.record_hook_failure(
                                &target.plugin,
                                &format!(
                                    "hook {} returned an invalid decision {other}",
                                    target.hook.id
                                ),
                            );
                        }
                    }
                }
                Err(error) => {
                    self.record_hook_failure(&target.plugin, &error);
                }
            }
        }
        HookOutcome::Continue
    }

    pub fn emit_action_post(&mut self, action: &str, result: &Value) {
        let thread = result
            .pointer("/thread/id")
            .and_then(Value::as_u64)
            .or_else(|| result.get("thread").and_then(Value::as_u64));
        let mut scopes = vec!["action".to_owned()];
        if let Some(thread) = thread {
            scopes.push("threads".to_owned());
            scopes.push(format!("thread:{thread}"));
        }
        self.emit_event(
            "action.post",
            Some(action),
            &scopes,
            json!({ "action": action, "thread": thread, "status": "ok" }),
        );
    }

    pub fn emit_event(
        &mut self,
        event: &str,
        action: Option<&str>,
        scopes: &[String],
        data: Value,
    ) {
        if serde_json::to_vec(&data).map_or(true, |bytes| bytes.len() > MAX_EVENT_DATA_BYTES) {
            return;
        }
        self.next_event_seq = self.next_event_seq.saturating_add(1);
        let published = PublishedEvent {
            seq: self.next_event_seq,
            event: event.to_owned(),
            action: action.map(ToOwned::to_owned),
            scopes: scopes.to_vec(),
            data: data.clone(),
        };
        self.event_log.push_back(published.clone());
        while self.event_log.len() > MAX_EVENT_LOG {
            self.event_log.pop_front();
        }
        let mut deliveries = Vec::new();
        for (plugin, slot) in &self.runtimes {
            if slot.state != RuntimeState::Running {
                continue;
            }
            let granted = self
                .registry
                .get(plugin)
                .map(|record| record.granted_capabilities.clone())
                .unwrap_or_default();
            let capabilities = granted
                .iter()
                .filter_map(|value| Capability::parse(value).ok())
                .collect::<Vec<_>>();
            if !capabilities
                .iter()
                .any(|capability| capability.allows(CAP_EVENTS, event))
            {
                continue;
            }
            for subscription in &slot.manifest.subscriptions {
                if subscription_matches(subscription, event, action, scopes) {
                    deliveries.push((
                        plugin.clone(),
                        subscription.id.clone(),
                        subscription.events.clone(),
                    ));
                }
            }
        }
        deliveries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        for (plugin, subscription_id, _) in deliveries {
            if let Some(slot) = self.runtimes.get(&plugin) {
                let notification = json!({
                    "jsonrpc": "2.0",
                    "method": "event",
                    "params": {
                        "seq": published.seq,
                        "event": published.event,
                        "action": published.action,
                        "scopes": published.scopes,
                        "subscription": subscription_id,
                        "data": published.data
                    }
                });
                if let Err(error) = slot.runtime.send(&notification) {
                    self.record_hook_failure(&plugin, &error);
                }
            }
        }
    }

    #[must_use]
    pub fn events(&self) -> Vec<PublishedEvent> {
        self.event_log.iter().cloned().collect()
    }

    /// View pushes newer than `seq`, oldest first. The event log bounds the
    /// result, and each event is already owner-checked by the host.
    #[must_use]
    pub fn view_events_after(&self, seq: u64) -> Vec<PublishedEvent> {
        self.event_log
            .iter()
            .filter(|event| event.seq > seq && event.event == "view.event")
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn latest_event_seq(&self) -> u64 {
        self.next_event_seq
    }

    #[must_use]
    pub fn contributions(&self) -> Vec<ContributionSummary> {
        self.contributions
            .values()
            .map(|contribution| ContributionSummary {
                kind: contribution.kind.as_str(),
                id: contribution.id.clone(),
                global_id: contribution.global_id.clone(),
                title: contribution.title.clone(),
                description: contribution.description.clone(),
            })
            .collect()
    }

    #[must_use]
    pub fn has_contribution(&self, global_id: &str) -> bool {
        self.contributions.contains_key(global_id)
    }

    /// Live view registrations in stable ID order. Disable, uninstall and a
    /// crashed runtime remove them before this is next observed.
    #[must_use]
    pub fn surfaces(&self) -> Vec<SurfaceSummary> {
        let mut surfaces = self.surfaces.values().collect::<Vec<_>>();
        surfaces.sort_by(|left, right| left.view_id.cmp(&right.view_id));
        surfaces
            .into_iter()
            .map(|surface| SurfaceSummary {
                plugin: surface.plugin.clone(),
                id: surface.id.clone(),
                view_id: surface.view_id.clone(),
                kind: surface.kind.clone(),
                title: surface.title.clone(),
                description: surface.description.clone(),
                url: surface.url.clone(),
            })
            .collect()
    }

    /// Opens one live view. URL surfaces return their validated URL and are
    /// rendered by the caller; panel-like surfaces ask their owning plugin for
    /// schema-backed content.
    pub fn open_view(&mut self, view_id: &str) -> Result<PluginView, String> {
        let surface = self
            .surfaces
            .get(view_id)
            .cloned()
            .ok_or_else(|| format!("plugin view {view_id} is not live"))?;
        if !self
            .runtimes
            .get(&surface.plugin)
            .is_some_and(|slot| slot.state == RuntimeState::Running)
        {
            return Err(format!("plugin {} is not running", surface.plugin));
        }
        if surface.kind == "url" {
            let url = surface
                .url
                .clone()
                .ok_or_else(|| format!("plugin view {view_id} has no URL"))?;
            crate::browser::validate_url(&url)?;
            return Ok(PluginView {
                view_id: surface.view_id,
                kind: surface.kind,
                title: surface.title,
                url: Some(url.clone()),
                schema: None,
                content: json!({ "url": url }),
            });
        }
        let result = self.request_view(&surface, "open", json!({}))?;
        Ok(view_from_result(surface, result))
    }

    /// Delivers one scoped host message to a panel-like view. External URL
    /// surfaces have no privileged bridge and are rejected here.
    pub fn send_view_message(
        &mut self,
        view_id: &str,
        message: Value,
    ) -> Result<PluginView, String> {
        if serde_json::to_vec(&message).map_or(true, |bytes| bytes.len() > MAX_HOOK_INPUT_BYTES) {
            return Err("the view message is too large".into());
        }
        let surface = self
            .surfaces
            .get(view_id)
            .cloned()
            .ok_or_else(|| format!("plugin view {view_id} is not live"))?;
        if surface.kind == "url" {
            return Err(
                "external URL surfaces do not accept host bridge messages; use a panel view".into(),
            );
        }
        if !self
            .runtimes
            .get(&surface.plugin)
            .is_some_and(|slot| slot.state == RuntimeState::Running)
        {
            return Err(format!("plugin {} is not running", surface.plugin));
        }
        let result = self.request_view(&surface, "message", message)?;
        Ok(view_from_result(surface, result))
    }

    fn request_view(
        &mut self,
        surface: &LiveSurface,
        action: &str,
        message: Value,
    ) -> Result<Value, String> {
        let timeout = 5_000;
        let request = self.send_request(
            &surface.plugin,
            "view",
            json!({
                "id": surface.id,
                "action": action,
                "message": message
            }),
            timeout,
        )?;
        let result = self.wait_response(&surface.plugin, request, timeout)?;
        let object = result.as_object().ok_or_else(|| {
            format!(
                "plugin view {} returned a non-object result",
                surface.view_id
            )
        })?;
        if let Some(schema) = object.get("schema")
            && !schema.is_null()
            && !schema.is_object()
        {
            return Err(format!(
                "plugin view {} returned a non-object schema",
                surface.view_id
            ));
        }
        if !object.contains_key("content") {
            return Err(format!(
                "plugin view {} returned no content",
                surface.view_id
            ));
        }
        for key in ["content", "schema"] {
            let Some(value) = object.get(key) else {
                continue;
            };
            if serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() > MAX_EVENT_DATA_BYTES * 4) {
                return Err(format!(
                    "plugin view {} returned an oversized {key}",
                    surface.view_id
                ));
            }
        }
        Ok(result)
    }

    fn handle_view_event(&mut self, plugin: &str, value: &Value) {
        let Some(surface_id) = value.pointer("/params/view").and_then(Value::as_str) else {
            return;
        };
        let message = value
            .pointer("/params/message")
            .cloned()
            .unwrap_or(Value::Null);
        if serde_json::to_vec(&message).map_or(true, |bytes| bytes.len() > MAX_HOOK_INPUT_BYTES) {
            return;
        }
        let view_id = surface_registration_id(plugin, surface_id);
        let Some(surface) = self.surfaces.get(&view_id) else {
            return;
        };
        if surface.plugin != plugin {
            return;
        }
        let view_id = surface.view_id.clone();
        self.emit_event(
            "view.event",
            None,
            &["plugins".to_owned()],
            json!({ "plugin": plugin, "view": view_id, "message": message }),
        );
        self.changed = true;
    }

    fn ensure_registry_writable(&self) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(format!(
                "the plugin registry could not be loaded and will not be overwritten: {error}"
            ));
        }
        Ok(())
    }

    fn record_error(&mut self, id: &str, error: String) {
        if let Some(record) = self.registry.get_mut(id) {
            record.last_error = Some(error);
            record.updated_at = unix_now();
        }
        let _ = self.registry.save();
        self.changed = true;
    }

    fn manifest_for_record(&self, record: &PluginRecord) -> Result<Manifest, String> {
        let directory = self.plugins_root.join(&record.active_dir);
        let manifest = Manifest::load(&directory)?;
        if manifest.id != record.id {
            return Err(format!(
                "installed manifest id {} does not match registry id {}",
                manifest.id, record.id
            ));
        }
        if manifest.version != record.version {
            return Err(format!(
                "installed manifest version {} does not match registry version {}",
                manifest.version, record.version
            ));
        }
        let declared = manifest.capability_strings();
        if declared != record.capabilities {
            return Err(format!(
                "plugin {} capabilities changed on disk; reinstall or update the package",
                record.id
            ));
        }
        let granted: BTreeSet<&str> = record
            .granted_capabilities
            .iter()
            .map(String::as_str)
            .collect();
        let missing = declared
            .iter()
            .filter(|capability| !granted.contains(capability.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "plugin {} needs capability review before it can start: {}",
                record.id,
                missing.join(", ")
            ));
        }
        manifest.resolve_settings(&record.settings)?;
        Ok(manifest)
    }

    fn start_slot(&mut self, record: &PluginRecord, manifest: &Manifest) -> Result<(), String> {
        if self.runtimes.contains_key(record.id.as_str()) {
            self.stop_runtime(&record.id);
        }
        let directory = self.plugins_root.join(&record.active_dir);
        let entry = manifest.resolved_entry(&directory)?;
        let data = self.ensure_plugin_data(&record.id)?;
        let env = launch_environment(&directory, &data, record, manifest)?;
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let runtime = PluginRuntime::spawn(
            &record.id,
            generation,
            &entry.command,
            &entry.args,
            &directory,
            &env,
            self.events_tx.clone(),
        )?;
        let pid = runtime.pid();
        self.runtimes.insert(
            record.id.clone(),
            RuntimeSlot {
                runtime,
                generation,
                manifest: manifest.clone(),
                state: RuntimeState::Starting,
                pid,
                next_request: 1,
                pending: BTreeMap::new(),
                last_error: None,
                hook_failures: 0,
                diagnostics: VecDeque::new(),
            },
        );
        let initialize = json!({
            "protocol_version": PLUGIN_PROTOCOL_VERSION,
            "app": { "name": "akerflux", "version": env!("CARGO_PKG_VERSION") },
            "plugin": { "id": record.id, "version": record.version },
            "capabilities": record.granted_capabilities,
            "settings": record.settings,
            "package_dir": directory.display().to_string(),
            "protocol": {
                "framing": "newline-json",
                "max_message_bytes": super::runtime::MAX_MESSAGE_BYTES,
                "max_line_bytes": super::runtime::MAX_LINE_BYTES
            },
            "contributions": manifest.contributions().into_iter().map(
                |(kind, contribution)| json!({
                    "kind": kind.as_str(),
                    "id": contribution.id,
                    "title": contribution.title
                })
            ).collect::<Vec<_>>()
        });
        let request = match self.send_request(
            &record.id,
            "initialize",
            initialize,
            STARTUP_TIMEOUT.as_millis() as u64,
        ) {
            Ok(request) => request,
            Err(error) => {
                self.fail_slot(&record.id, error.clone());
                return Err(error);
            }
        };
        let initialized =
            match self.wait_response(&record.id, request, STARTUP_TIMEOUT.as_millis() as u64) {
                Ok(result) => result,
                Err(error) => {
                    self.fail_slot(&record.id, error.clone());
                    return Err(error);
                }
            };
        if let Err(error) = validate_initialize(&initialized, record, manifest) {
            self.fail_slot(&record.id, error.clone());
            return Err(error);
        }
        let request = match self.send_request(
            &record.id,
            "health",
            json!({}),
            HEALTH_TIMEOUT.as_millis() as u64,
        ) {
            Ok(request) => request,
            Err(error) => {
                self.fail_slot(&record.id, error.clone());
                return Err(error);
            }
        };
        let health =
            match self.wait_response(&record.id, request, HEALTH_TIMEOUT.as_millis() as u64) {
                Ok(result) => result,
                Err(error) => {
                    self.fail_slot(&record.id, error.clone());
                    return Err(error);
                }
            };
        if health.get("status").and_then(Value::as_str) != Some("ok") {
            let error = format!(
                "plugin {} failed its startup health check: {health}",
                record.id
            );
            self.fail_slot(&record.id, error.clone());
            return Err(error);
        }
        let Some(slot) = self.runtimes.get_mut(&record.id) else {
            return Err("the plugin runtime disappeared during startup".into());
        };
        slot.state = RuntimeState::Running;
        slot.last_error = None;
        self.register_contributions(record.id.as_str(), manifest);
        self.changed = true;
        Ok(())
    }

    fn fail_slot(&mut self, plugin: &str, error: String) {
        if let Some(mut slot) = self.runtimes.remove(plugin) {
            slot.last_error = Some(error);
            slot.runtime.stop();
        }
        self.contributions
            .retain(|_, contribution| contribution.plugin != plugin);
        self.surfaces.retain(|_, surface| surface.plugin != plugin);
        self.changed = true;
    }

    /// Common failure teardown: fail every pending request, revoke live
    /// contributions and persist the error. Fatal protocol I/O also terminates
    /// and reaps the process group.
    fn fail_runtime(&mut self, plugin: &str, error: &str, terminate: bool) -> bool {
        let Some(slot) = self.runtimes.get_mut(plugin) else {
            return false;
        };
        if slot.state == RuntimeState::Stopped {
            return false;
        }
        let pending = std::mem::take(&mut slot.pending);
        for (request, _) in pending {
            self.completed.insert(
                (plugin.to_owned(), request),
                Err(format!("plugin {plugin} failed before answering: {error}")),
            );
        }
        slot.state = RuntimeState::Error;
        slot.last_error = Some(error.to_owned());
        self.contributions
            .retain(|_, contribution| contribution.plugin != plugin);
        self.surfaces.retain(|_, surface| surface.plugin != plugin);
        if let Some(record) = self.registry.get_mut(plugin) {
            record.last_error = Some(error.to_owned());
            let _ = self.registry.save();
        }
        if terminate && let Some(slot) = self.runtimes.remove(plugin) {
            slot.runtime.stop();
        }
        self.changed = true;
        true
    }

    fn stop_runtime(&mut self, plugin: &str) -> bool {
        self.contributions
            .retain(|_, contribution| contribution.plugin != plugin);
        self.surfaces.retain(|_, surface| surface.plugin != plugin);
        let Some(slot) = self.runtimes.remove(plugin) else {
            return false;
        };
        let _ = slot.runtime.send(&json!({
            "jsonrpc": "2.0",
            "method": "shutdown",
            "params": {}
        }));
        slot.runtime.stop_gracefully(SHUTDOWN_GRACE);
        self.changed = true;
        true
    }

    fn register_contributions(&mut self, plugin: &str, manifest: &Manifest) {
        for (kind, contribution) in manifest.contributions() {
            let global_id = contribution_id(plugin, kind, &contribution.id);
            self.contributions.insert(
                global_id.clone(),
                LiveContribution {
                    plugin: plugin.to_owned(),
                    kind,
                    id: contribution.id.clone(),
                    title: contribution.title.clone(),
                    description: contribution.description.clone(),
                    global_id,
                },
            );
        }
        for surface in &manifest.surfaces {
            let view_id = surface_registration_id(plugin, &surface.id);
            self.surfaces.insert(
                view_id.clone(),
                LiveSurface {
                    plugin: plugin.to_owned(),
                    id: surface.id.clone(),
                    view_id,
                    kind: surface.kind.clone(),
                    title: surface.title.clone(),
                    description: surface.description.clone(),
                    url: surface.url.clone(),
                },
            );
        }
    }

    fn ensure_plugin_data(&self, plugin: &str) -> Result<PathBuf, String> {
        let path = self.plugins_root.join("data").join(plugin);
        fs::create_dir_all(&path)
            .map_err(|error| format!("could not create {}: {error}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        }
        Ok(path)
    }

    fn send_request(
        &mut self,
        plugin: &str,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<u64, String> {
        let Some(slot) = self.runtimes.get_mut(plugin) else {
            return Err(format!("plugin {plugin} is not running"));
        };
        if slot.pending.len() >= MAX_PENDING_REQUESTS {
            return Err(format!("plugin {plugin} has too many outstanding requests"));
        }
        let request = slot.next_request;
        slot.next_request = slot.next_request.saturating_add(1);
        slot.pending.insert(
            request,
            PendingRequest {
                method: method.to_owned(),
            },
        );
        let value = json!({
            "jsonrpc": "2.0",
            "id": request,
            "method": method,
            "params": params
        });
        if let Err(error) = slot.runtime.send(&value) {
            slot.pending.remove(&request);
            return Err(error);
        }
        let _ = timeout_ms;
        Ok(request)
    }

    fn wait_response(
        &mut self,
        plugin: &str,
        request: u64,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
        loop {
            if let Some(result) = self.completed.remove(&(plugin.to_owned(), request)) {
                return result;
            }
            let now = Instant::now();
            if now >= deadline {
                let method = self
                    .runtimes
                    .get_mut(plugin)
                    .and_then(|slot| slot.pending.remove(&request))
                    .map_or_else(|| "request".to_owned(), |pending| pending.method);
                if let Some(slot) = self.runtimes.get(plugin) {
                    let _ = slot.runtime.send(&json!({
                        "jsonrpc": "2.0",
                        "method": "cancel",
                        "params": { "id": request }
                    }));
                }
                return Err(format!(
                    "plugin {plugin} did not answer {method} request {request} within {timeout_ms} ms"
                ));
            }
            let remaining = deadline.saturating_duration_since(now);
            match self
                .events_rx
                .recv_timeout(remaining.min(Duration::from_millis(50)))
            {
                Ok(event) => {
                    if self.handle_event(event) {
                        self.changed = true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("the plugin runtime channel closed".into());
                }
            }
        }
    }

    fn handle_event(&mut self, event: RuntimeEvent) -> bool {
        match event {
            RuntimeEvent::Line {
                plugin,
                generation,
                line,
            } => {
                if !self.current_generation(&plugin, generation) {
                    return false;
                }
                self.handle_line(&plugin, &line)
            }
            RuntimeEvent::Exited {
                plugin,
                generation,
                status,
            } => {
                if !self.current_generation(&plugin, generation) {
                    return false;
                }
                let error = format!("plugin process exited ({status})");
                self.fail_runtime(&plugin, &error, false)
            }
            RuntimeEvent::Stderr {
                plugin,
                generation,
                line,
            } => {
                if !self.current_generation(&plugin, generation) {
                    return false;
                }
                if let Some(slot) = self.runtimes.get_mut(&plugin) {
                    slot.diagnostics.push_back(line);
                    while slot.diagnostics.len() > MAX_STDERR_LINES {
                        slot.diagnostics.pop_front();
                    }
                }
                false
            }
            RuntimeEvent::Io {
                plugin,
                generation,
                message,
            } => {
                if !self.current_generation(&plugin, generation) {
                    return false;
                }
                if let Some(slot) = self.runtimes.get_mut(&plugin) {
                    slot.diagnostics.push_back(message.clone());
                    while slot.diagnostics.len() > MAX_STDERR_LINES {
                        slot.diagnostics.pop_front();
                    }
                } else {
                    return false;
                }
                let error = format!("plugin {plugin} protocol I/O failed: {message}");
                self.fail_runtime(&plugin, &error, true)
            }
        }
    }

    fn current_generation(&self, plugin: &str, generation: u64) -> bool {
        self.runtimes
            .get(plugin)
            .is_some_and(|slot| slot.generation == generation)
    }

    fn handle_line(&mut self, plugin: &str, line: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            if let Some(slot) = self.runtimes.get_mut(plugin) {
                slot.last_error = Some("plugin sent invalid JSON".into());
                slot.diagnostics
                    .push_back("invalid protocol message".to_owned());
                while slot.diagnostics.len() > MAX_STDERR_LINES {
                    slot.diagnostics.pop_front();
                }
                return true;
            }
            return false;
        };
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if value.get("id").is_none() && method == "view.event" {
                self.handle_view_event(plugin, &value);
                return true;
            }
            self.handle_plugin_request(plugin, &value, method);
            return false;
        }
        let Some(request) = value.get("id").and_then(Value::as_u64) else {
            return false;
        };
        let Some(slot) = self.runtimes.get_mut(plugin) else {
            return false;
        };
        let Some(_) = slot.pending.remove(&request) else {
            return false;
        };
        let result = match (value.get("result"), value.get("error")) {
            (Some(result), _) => Ok(result.clone()),
            (_, Some(error)) => Err(format!(
                "plugin {plugin} returned error {}: {}",
                error.get("code").and_then(Value::as_i64).unwrap_or(0),
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown plugin error")
            )),
            _ => Err(format!(
                "plugin {plugin} response {request} had no result or error"
            )),
        };
        self.completed.insert((plugin.to_owned(), request), result);
        false
    }

    fn handle_plugin_request(&mut self, plugin: &str, value: &Value, method: &str) {
        let Some(id) = value.get("id").cloned() else {
            return;
        };
        let response = match method {
            "host.log" => {
                let line = value
                    .pointer("/params/message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(2048)
                    .collect::<String>();
                if let Some(slot) = self.runtimes.get_mut(plugin) {
                    slot.diagnostics.push_back(line);
                    while slot.diagnostics.len() > MAX_STDERR_LINES {
                        slot.diagnostics.pop_front();
                    }
                }
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "logged": true }
                })
            }
            "host.ping" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "status": "ok" }
            }),
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("unknown host method {other}")
                }
            }),
        };
        if let Some(slot) = self.runtimes.get(plugin) {
            let _ = slot.runtime.send(&response);
        }
    }

    fn record_hook_failure(&mut self, plugin: &str, error: &str) {
        if let Some(slot) = self.runtimes.get_mut(plugin) {
            slot.hook_failures = slot.hook_failures.saturating_add(1);
            slot.last_error = Some(error.chars().take(512).collect());
        }
        self.changed = true;
    }
}

impl Drop for ExtensionHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

const TRASH_MARKER_SUFFIX: &str = ".plugin-id";

/// Package and data directories moved out of the live layout before an
/// uninstall commits. A sibling marker file records the plugin ID; together
/// with the registry it is the durable journal: an entry whose plugin ID is
/// still in the registry was never committed and is restored on the next
/// start. The marker outlives the directory so a partial cleanup can be
/// retried. A failed removal stays in place and is retried by
/// [`ExtensionHost::open`].
struct StagedRemoval {
    trash: PathBuf,
    marker: PathBuf,
    moves: Vec<(PathBuf, PathBuf)>,
}

impl StagedRemoval {
    fn stage(root: &Path, id: &str) -> Result<Self, String> {
        let token = crate::api::grants::random_token(8, "plugin removal")
            .map_err(|error| format!("could not allocate a removal name: {error}"))?;
        let trash = root.join(".trash").join(format!("{id}-{token}"));
        let marker = trash_marker_path(&trash);
        fs::create_dir_all(&trash)
            .map_err(|error| format!("could not create {}: {error}", trash.display()))?;
        if let Err(error) = fs::write(&marker, format!("{id}\n")) {
            let _ = fs::remove_dir_all(&trash);
            let _ = fs::remove_file(&marker);
            return Err(format!("could not write {}: {error}", marker.display()));
        }
        let mut moves = Vec::new();
        let sources = [
            (root.join("packages").join(id), "packages"),
            (root.join("data").join(id), "data"),
        ];
        for (source, name) in sources {
            if !source.exists() {
                continue;
            }
            let destination = trash.join(name);
            if let Err(error) = fs::rename(&source, &destination) {
                let restore_error = rename_back(&moves).err();
                let cleanup_error = restore_error
                    .is_none()
                    .then(|| remove_trash(&trash, &marker).err())
                    .flatten();
                return Err(match (restore_error, cleanup_error) {
                    (Some(restore_error), _) => format!(
                        "could not stage {} for removal: {error}; restoring the moved \
                         directories also failed: {restore_error}; the staged copy under {} \
                         is kept for startup recovery",
                        source.display(),
                        trash.display()
                    ),
                    (None, Some(cleanup_error)) => format!(
                        "could not stage {} for removal: {error}; the empty staging area \
                         could not be removed: {cleanup_error}",
                        source.display()
                    ),
                    (None, None) => {
                        format!("could not stage {} for removal: {error}", source.display())
                    }
                });
            }
            moves.push((source, destination));
        }
        Ok(Self {
            trash,
            marker,
            moves,
        })
    }

    fn restore(self) -> Result<(), String> {
        if let Err(error) = rename_back(&self.moves) {
            return Err(format!(
                "{error}; the staged removal under {} is kept for startup recovery",
                self.trash.display()
            ));
        }
        remove_trash(&self.trash, &self.marker)
    }

    fn cleanup(self) -> Result<(), String> {
        remove_trash(&self.trash, &self.marker)
    }
}

fn trash_marker_path(trash: &Path) -> PathBuf {
    let mut name = trash.file_name().unwrap_or_default().to_os_string();
    name.push(TRASH_MARKER_SUFFIX);
    trash.with_file_name(name)
}

fn remove_trash(trash: &Path, marker: &Path) -> Result<(), String> {
    fs::remove_dir_all(trash)
        .map_err(|error| format!("could not remove {}: {error}", trash.display()))?;
    match fs::remove_file(marker) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not remove {}: {error}", marker.display())),
    }
}

fn rename_back(moves: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut errors = Vec::new();
    for (original, moved) in moves.iter().rev() {
        if let Err(error) = fs::rename(moved, original) {
            errors.push(format!("{}: {error}", original.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Restores uncommitted staged removals and deletes committed ones. The
/// registry is loaded before this runs so a trash entry is never deleted while
/// metadata still references its plugin.
fn reconcile_trash(root: &Path, registry: &Registry) -> Option<String> {
    let trash_root = root.join(".trash");
    let Ok(entries) = fs::read_dir(&trash_root) else {
        return None;
    };
    let mut errors = Vec::new();
    for entry in entries.flatten() {
        let marker = entry.path();
        let Some(name) = marker.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(trash_name) = name.strip_suffix(TRASH_MARKER_SUFFIX) else {
            // Unknown directories without a durable marker are never deleted.
            continue;
        };
        let trash = marker.with_file_name(trash_name);
        let Ok(id) = fs::read_to_string(&marker) else {
            errors.push(format!(
                "could not read the staged removal marker {}",
                marker.display()
            ));
            continue;
        };
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        if !trash.is_dir() {
            let _ = fs::remove_file(&marker);
            continue;
        }
        match registry.get(id) {
            Some(record) => {
                if let Err(error) = restore_trash(root, id, &record.active_dir, &trash, &marker) {
                    errors.push(format!(
                        "could not restore plugin {id} from {}: {error}",
                        trash.display()
                    ));
                }
            }
            None => {
                if let Err(error) = remove_trash(&trash, &marker) {
                    errors.push(format!(
                        "could not remove committed staged removal {}: {error}",
                        trash.display()
                    ));
                }
            }
        }
    }
    let _ = fs::remove_dir(&trash_root);
    if errors.is_empty() {
        None
    } else {
        Some(errors.join("; "))
    }
}

fn restore_trash(
    root: &Path,
    id: &str,
    active_dir: &str,
    trash: &Path,
    marker: &Path,
) -> Result<(), String> {
    if id.contains(['/', '\\']) || id == "." || id == ".." {
        return Err("the staged removal has an unsafe plugin id".into());
    }
    let package_parent = Path::new(active_dir)
        .parent()
        .ok_or_else(|| "the plugin package directory has no parent".to_owned())?;
    let targets = [
        ("packages", root.join(package_parent)),
        ("data", root.join("data").join(id)),
    ];
    let mut errors = Vec::new();
    for (name, target) in targets {
        let source = trash.join(name);
        if !source.exists() {
            continue;
        }
        if target.exists() {
            errors.push(format!("{} already exists", target.display()));
            continue;
        }
        if let Some(parent) = target.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            errors.push(format!("could not create {}: {error}", parent.display()));
            continue;
        }
        if let Err(error) = fs::rename(&source, &target) {
            errors.push(format!(
                "could not move {} to {}: {error}",
                source.display(),
                target.display()
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    remove_trash(trash, marker)
}

#[must_use]
pub fn surface_registration_id(plugin: &str, surface: &str) -> String {
    format!("{plugin}/view/{surface}")
}

fn view_from_result(surface: LiveSurface, result: Value) -> PluginView {
    PluginView {
        view_id: surface.view_id,
        kind: surface.kind,
        title: surface.title,
        url: surface.url,
        schema: result
            .get("schema")
            .cloned()
            .filter(|value| !value.is_null()),
        content: result.get("content").cloned().unwrap_or(Value::Null),
    }
}

fn subscription_matches(
    subscription: &SubscriptionSpec,
    event: &str,
    action: Option<&str>,
    scopes: &[String],
) -> bool {
    if !subscription
        .events
        .iter()
        .any(|pattern| glob_matches(pattern, event))
    {
        return false;
    }
    if let Some(action) = action
        && !subscription
            .actions
            .iter()
            .any(|pattern| glob_matches(pattern, action))
    {
        return false;
    }
    subscription
        .scopes
        .iter()
        .any(|pattern| pattern == "*" || scopes.iter().any(|scope| glob_matches(pattern, scope)))
}

fn validate_initialize(
    result: &Value,
    record: &PluginRecord,
    manifest: &Manifest,
) -> Result<(), String> {
    let version = result
        .get("protocol_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| "plugin initialize response is missing protocol_version".to_owned())?;
    if version != u64::from(PLUGIN_PROTOCOL_VERSION) {
        return Err(format!(
            "plugin {} negotiated unsupported protocol version {version}",
            record.id
        ));
    }
    if let Some(id) = result.pointer("/plugin/id").and_then(Value::as_str)
        && id != record.id
    {
        return Err(format!(
            "plugin runtime identified as {id}, expected {}",
            record.id
        ));
    }
    if let Some(version) = result.pointer("/plugin/version").and_then(Value::as_str)
        && version != record.version
    {
        return Err(format!(
            "plugin runtime reported version {version}, expected {}",
            record.version
        ));
    }
    if let Some(capabilities) = result.get("capabilities") {
        let capabilities = capabilities
            .as_array()
            .ok_or_else(|| "plugin capabilities must be an array".to_owned())?;
        let granted: BTreeSet<&str> = record
            .granted_capabilities
            .iter()
            .map(String::as_str)
            .collect();
        for capability in capabilities {
            let capability = capability
                .as_str()
                .ok_or_else(|| "plugin capability entries must be strings".to_owned())?;
            if !granted.contains(capability) {
                return Err(format!(
                    "plugin {} claimed ungranted capability {capability}",
                    record.id
                ));
            }
        }
    }
    if let Some(contributions) = result.get("contributions") {
        let contributions = contributions
            .as_object()
            .ok_or_else(|| "plugin contributions must be an object".to_owned())?;
        for (kind_name, values) in contributions {
            let kind = ContributionKind::parse(kind_name)
                .ok_or_else(|| format!("unknown contribution kind {kind_name}"))?;
            let values = values
                .as_array()
                .ok_or_else(|| "registered contribution IDs must be an array".to_owned())?;
            let declared: BTreeSet<&str> = manifest
                .contributions()
                .into_iter()
                .filter(|(declared_kind, _)| *declared_kind == kind)
                .map(|(_, contribution)| contribution.id.as_str())
                .collect();
            for value in values {
                let id = value
                    .as_str()
                    .ok_or_else(|| "registered contribution IDs must be strings".to_owned())?;
                if !declared.contains(id) {
                    return Err(format!(
                        "plugin {} registered undeclared {} {id}",
                        record.id,
                        kind.as_str()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn rollback_record(old: &PluginRecord, error: &str) -> PluginRecord {
    let mut record = old.clone();
    record.last_error = Some(format!(
        "update failed; kept version {}: {error}",
        old.version
    ));
    record.updated_at = unix_now();
    record
}

fn relative_active_dir(id: &str, version: &str) -> String {
    format!("packages/{id}/{version}")
}

fn launch_environment(
    package_dir: &Path,
    data_dir: &Path,
    record: &PluginRecord,
    _manifest: &Manifest,
) -> Result<Vec<(OsString, OsString)>, String> {
    let mut env = Vec::new();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
        "SHELL",
        "SystemRoot",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PATHEXT",
        "COMSPEC",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.push((OsString::from(key), value));
        }
    }
    for (key, value) in [
        (
            "AKERFLUX_PLUGIN_PROTOCOL",
            PLUGIN_PROTOCOL_VERSION.to_string(),
        ),
        ("AKERFLUX_PLUGIN_ID", record.id.clone()),
        ("AKERFLUX_PLUGIN_VERSION", record.version.clone()),
        ("AKERFLUX_PLUGIN_PACKAGE", package_dir.display().to_string()),
        ("AKERFLUX_PLUGIN_DATA", data_dir.display().to_string()),
    ] {
        env.push((OsString::from(key), OsString::from(value)));
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_filters_match_actions_and_scopes() {
        let subscription = SubscriptionSpec {
            id: "log".into(),
            events: vec!["action.*".into()],
            actions: vec!["threads.*".into()],
            scopes: vec!["thread:*".into()],
        };
        assert!(subscription_matches(
            &subscription,
            "action.post",
            Some("threads.send"),
            &["thread:4".into()]
        ));
        assert!(!subscription_matches(
            &subscription,
            "action.post",
            Some("queue.list"),
            &["thread:4".into()]
        ));
        assert!(!subscription_matches(
            &subscription,
            "app.start",
            None,
            &["app".into()]
        ));
    }

    #[test]
    fn hook_outcome_denial_is_visible() {
        let outcome = HookOutcome::Deny {
            plugin: "dev.example.one".into(),
            hook: "guard".into(),
            message: "no".into(),
        };
        assert_eq!(outcome.denial(), Some("no"));
        assert_eq!(HookOutcome::Continue.denial(), None);
    }

    #[test]
    fn active_dirs_are_registry_relative() {
        assert_eq!(
            relative_active_dir("dev.example.one", "1.2.3"),
            "packages/dev.example.one/1.2.3"
        );
    }

    fn test_root(prefix: &str) -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/10-plugin-runtime/unit");
        fs::create_dir_all(&root).expect("test root");
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(&root)
            .expect("temp plugin root")
    }

    fn write_package_and_data(plugins: &Path, id: &str) {
        fs::create_dir_all(plugins.join("packages").join(id).join("1.0.0")).expect("package");
        fs::write(
            plugins.join("packages").join(id).join("1.0.0/file"),
            b"package",
        )
        .expect("package file");
        fs::create_dir_all(plugins.join("data").join(id)).expect("data");
    }

    fn record(id: &str) -> PluginRecord {
        PluginRecord {
            id: id.into(),
            name: "One".into(),
            version: "1.0.0".into(),
            api_range: ">=1.0.0, <2.0.0".into(),
            enabled: false,
            capabilities: Vec::new(),
            granted_capabilities: Vec::new(),
            settings: BTreeMap::new(),
            active_dir: relative_active_dir(id, "1.0.0"),
            source: SourceRecord {
                kind: "directory".into(),
                path: None,
                digest: None,
            },
            installed_at: 1,
            updated_at: 1,
            last_error: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn staged_removal_cleanup_failure_is_retried() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_root("trash-");
        let plugins = dir.path();
        write_package_and_data(plugins, "dev.example.one");
        let staged = StagedRemoval::stage(plugins, "dev.example.one").expect("stage removal");
        let trash = staged.trash.clone();
        assert!(!plugins.join("packages/dev.example.one").exists());
        assert!(!plugins.join("data/dev.example.one").exists());

        fs::set_permissions(&trash, fs::Permissions::from_mode(0o000)).expect("lock trash");
        let error = staged
            .cleanup()
            .expect_err("unreadable trash fails cleanup");
        assert!(error.contains("could not remove"), "{error}");
        let empty = Registry::empty(plugins.join("plugins.json"));
        let error = reconcile_trash(plugins, &empty).expect("startup cleanup is reported");
        assert!(error.contains("could not remove"), "{error}");
        fs::set_permissions(&trash, fs::Permissions::from_mode(0o700)).expect("unlock trash");
        assert!(
            reconcile_trash(plugins, &empty).is_none(),
            "startup cleanup retries the staged removal"
        );
        assert!(!trash.exists());
    }

    #[test]
    fn staged_removal_for_an_installed_plugin_is_restored() {
        let dir = test_root("trash-restore-");
        let plugins = dir.path();
        write_package_and_data(plugins, "dev.example.one");
        let staged = StagedRemoval::stage(plugins, "dev.example.one").expect("stage removal");
        let trash = staged.trash.clone();
        let mut registry = Registry::empty(plugins.join("plugins.json"));
        registry.insert(record("dev.example.one")).expect("record");

        assert!(
            reconcile_trash(plugins, &registry).is_none(),
            "the uncommitted removal restores cleanly"
        );
        assert!(plugins.join("packages/dev.example.one/1.0.0/file").exists());
        assert!(plugins.join("data/dev.example.one").exists());
        assert!(!trash.exists());
    }

    #[test]
    fn failed_restore_keeps_and_reports_the_staged_copy() {
        let dir = test_root("trash-conflict-");
        let plugins = dir.path();
        write_package_and_data(plugins, "dev.example.one");
        let staged = StagedRemoval::stage(plugins, "dev.example.one").expect("stage removal");
        let trash = staged.trash.clone();
        fs::create_dir_all(plugins.join("packages/dev.example.one")).expect("conflicting package");
        let mut registry = Registry::empty(plugins.join("plugins.json"));
        registry.insert(record("dev.example.one")).expect("record");

        let error = reconcile_trash(plugins, &registry).expect("the failed restore is reported");
        assert!(error.contains("already exists"), "{error}");
        assert!(
            trash.join("packages/1.0.0/file").exists(),
            "the only package copy is retained for a later retry"
        );
    }
}

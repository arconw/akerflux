//! Versioned local state with validation and atomic replacement.
//!
//! The store keeps threads, selection, queue, agent settings and interface
//! settings in one JSON document. Reads and writes are explicit so the app can
//! start from an empty real store and recover from unreadable data without
//! overwriting it.

mod settings;
mod permission_presets;
mod project_settings;

pub use permission_presets::{PermissionPreset, PermissionPresets, PermissionRule, PermissionRules};
pub(crate) use permission_presets::{FILE_NAME as PERMISSION_PRESETS_FILE, validate_rules};
pub(crate) use project_settings::{AccessSettings, ProjectSettings, ScopedSettings};

pub use crate::skills::{Skill, SkillError, SkillsSettings, normalize_skill_name};
pub use settings::{
    AgentSetting, AgentSettings, DEFAULT_MAX_SUBAGENTS, MAX_MAX_SUBAGENTS, MAX_SCALE_PERCENT,
    MIN_MAX_SUBAGENTS, MIN_SCALE_PERCENT, PeerSendPolicy, PolicySettings,
    ThreadListSettings, ThreadSortBy, UiSettings,
};

use crate::domain::{ChatState, IdGenerator, Thread, ThreadId};
use crate::managed::ManagedSettings;
use crate::voice::VoiceSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const CURRENT_VERSION: u32 = 1;
pub const STORE_FILE_NAME: &str = "state.json";
pub const LEGACY_SCALE_FILE_NAME: &str = "ui-scale";

/// Everything the application persists between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersistedState {
    pub version: u32,
    pub threads: Vec<Thread>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<ThreadId>,
    pub ids: IdGenerator,
    #[serde(default)]
    pub agents: AgentSettings,
    #[serde(default)]
    pub managed: ManagedSettings,
    #[serde(default)]
    pub voice: VoiceSettings,
    #[serde(default)]
    pub policy: PolicySettings,
    #[serde(default)]
    pub skills: SkillsSettings,
    #[serde(default)]
    pub ui: UiSettings,
}

impl PersistedState {
    #[must_use]
    pub fn empty(ui: UiSettings) -> Self {
        Self {
            version: CURRENT_VERSION,
            threads: Vec::new(),
            selection: None,
            ids: IdGenerator::new(),
            agents: AgentSettings::default(),
            managed: ManagedSettings::default(),
            voice: VoiceSettings::default(),
            policy: PolicySettings::default(),
            skills: SkillsSettings::default(),
            ui,
        }
    }

    #[must_use]
    pub fn from_chat(chat: &ChatState, agents: AgentSettings, ui: UiSettings) -> Self {
        Self::from_chat_with_managed(chat, agents, ManagedSettings::default(), ui)
    }

    #[must_use]
    pub fn from_chat_with_managed(
        chat: &ChatState,
        agents: AgentSettings,
        managed: ManagedSettings,
        ui: UiSettings,
    ) -> Self {
        Self {
            version: CURRENT_VERSION,
            threads: chat.threads.clone(),
            selection: chat.selection,
            ids: chat.ids.clone(),
            agents,
            managed,
            voice: VoiceSettings::default(),
            policy: PolicySettings::default(),
            skills: SkillsSettings::default(),
            ui,
        }
    }

    #[must_use]
    pub fn into_chat(self) -> ChatState {
        ChatState::from_parts(self.threads, self.selection, self.ids)
    }

    /// Older profiles could start chats using a discovered adapter before
    /// saving a connector. Keep those existing bindings configurable.
    pub(crate) fn restore_legacy_connectors(&mut self) {
        for spec in crate::agents::SPECS {
            if self.agents.get(spec.id).is_none()
                && !self.agents.is_missing(spec.id)
                && (self.ui.default_agent == Some(spec.id)
                    || self.threads.iter().any(|thread| {
                        thread.agent == spec.id
                            || thread
                                .segments
                                .iter()
                                .any(|segment| segment.agent == spec.id)
                    }))
            {
                self.agents.agents.push(AgentSetting {
                    id: spec.id.as_str().into_owned(),
                    enabled: true,
                    command: spec.command.into(),
                    args: spec.args.into(),
                    ..Default::default()
                });
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != CURRENT_VERSION {
            return Err(format!(
                "unsupported store version {} (supported {CURRENT_VERSION})",
                self.version
            ));
        }
        ChatState::validate_threads(&self.threads, self.selection)?;
        self.agents.validate()?;
        self.managed.validate()?;
        self.voice.validate()?;
        self.policy.validate()?;
        self.skills.validate()?;
        self.ui.validate()
    }
}

/// A recoverable read or write failure. The path and a human-readable message
/// are kept; no state is modified when a read fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    Io {
        path: PathBuf,
        message: String,
    },
    Unreadable {
        path: PathBuf,
        message: String,
    },
    UnsupportedVersion {
        path: PathBuf,
        version: u64,
        supported: u32,
    },
    Invalid {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(formatter, "could not access {}: {message}", path.display())
            }
            Self::Unreadable { path, message } => {
                write!(formatter, "could not read {}: {message}", path.display())
            }
            Self::UnsupportedVersion {
                path,
                version,
                supported,
            } => write!(
                formatter,
                "{} uses store version {version}, but this build supports {supported}",
                path.display()
            ),
            Self::Invalid { path, message } => {
                write!(formatter, "invalid state in {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for StoreError {}

/// A versioned state file. Missing files load as an empty store; unreadable or
/// invalid files report an error and are left untouched.
#[derive(Clone, Debug)]
pub struct Store {
    path: PathBuf,
    legacy_scale: Option<PathBuf>,
    profile: Option<PathBuf>,
    settings_path: Option<PathBuf>,
    settings_saved: Arc<Mutex<Option<PortableSettings>>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct PortableSettings {
    version: u32,
    ui: UiSettings,
    policy: PolicySettings,
}

impl Store {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let legacy_scale = path
            .parent()
            .map(|directory| directory.join(LEGACY_SCALE_FILE_NAME));
        Self {
            path,
            legacy_scale,
            profile: None,
            settings_path: None,
            settings_saved: Arc::default(),
        }
    }

    /// Overrides where the prototype's scale value is read from.
    #[must_use]
    pub fn with_legacy_scale(mut self, path: Option<PathBuf>) -> Self {
        self.legacy_scale = path;
        self
    }

    pub(crate) fn with_profile(mut self, profile: PathBuf, settings_path: PathBuf) -> Self {
        self.profile = Some(profile);
        self.settings_path = Some(settings_path);
        self
    }

    #[must_use]
    pub fn profile_dir(&self) -> Option<&Path> {
        self.profile.as_deref().or_else(|| self.path.parent())
    }

    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        crate::api::Profile::default_profile().ok().map(|profile| profile.store_path())
    }

    pub(crate) fn legacy_default_path() -> Option<PathBuf> {
        config_directory().map(|directory| directory.join("akerflux").join(STORE_FILE_NAME))
    }

    #[must_use]
    pub fn open_default() -> Option<Self> {
        crate::api::Profile::default_profile().ok().map(|profile| profile.store())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads and validates the store. A missing file is an empty state with the
    /// legacy scale migrated in. Loaded in-flight turns are interrupted and
    /// dispatch is paused, so opening a store never sends a prompt.
    pub fn load(&self) -> Result<PersistedState, StoreError> {
        let mut state = self.load_local()?;
        self.apply_portable_settings(&mut state)?;
        Ok(state)
    }

    fn apply_portable_settings(&self, state: &mut PersistedState) -> Result<(), StoreError> {
        let Some(path) = &self.settings_path else { return Ok(()) };
        let Some(settings) = read_portable_settings(path)? else { return Ok(()) };
        if let Ok(mut saved) = self.settings_saved.lock() {
            *saved = Some(settings.clone());
        }
        let collapsed_groups = std::mem::take(&mut state.ui.collapsed_thread_groups);
        state.ui = settings.ui;
        state.ui.collapsed_thread_groups = collapsed_groups;
        state.policy = settings.policy;
        Ok(())
    }

    fn load_local(&self) -> Result<PersistedState, StoreError> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(self.empty_state());
            }
            Err(error) => {
                return Err(StoreError::Io {
                    path: self.path.clone(),
                    message: error.to_string(),
                });
            }
        };
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|error| StoreError::Unreadable {
                path: self.path.clone(),
                message: error.to_string(),
            })?;
        let version = value
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| StoreError::Unreadable {
                path: self.path.clone(),
                message: "missing or invalid version".into(),
            })?;
        if version != u64::from(CURRENT_VERSION) {
            return Err(StoreError::UnsupportedVersion {
                path: self.path.clone(),
                version,
                supported: CURRENT_VERSION,
            });
        }
        let state: PersistedState =
            serde_json::from_value(value).map_err(|error| StoreError::Invalid {
                path: self.path.clone(),
                message: error.to_string(),
            })?;
        state.validate().map_err(|message| StoreError::Invalid {
            path: self.path.clone(),
            message,
        })?;

        let PersistedState {
            threads,
            selection,
            ids,
            agents,
            managed,
            voice,
            policy,
            skills,
            ui,
            ..
        } = state;
        let mut chat = ChatState::from_parts(threads, selection, ids);
        chat.restore_after_load();
        Ok(PersistedState {
            version: CURRENT_VERSION,
            threads: chat.threads,
            selection: chat.selection,
            ids: chat.ids,
            agents,
            managed,
            voice,
            policy,
            skills,
            ui,
        })
    }

    /// Returns an empty state plus the read error, for callers that choose to
    /// start fresh while surfacing the problem instead of overwriting it.
    #[must_use]
    pub fn load_recovering(&self) -> (PersistedState, Option<StoreError>) {
        match self.load_local() {
            Ok(mut state) => {
                let error = self.apply_portable_settings(&mut state).err();
                (state, error)
            }
            Err(error) => (self.empty_state(), Some(error)),
        }
    }

    #[must_use]
    pub fn empty_state(&self) -> PersistedState {
        let mut ui = UiSettings::default();
        if let Some(percent) = self.legacy_scale() {
            ui.scale_percent = percent;
        }
        PersistedState::empty(ui)
    }

    /// Validates, writes a sibling temporary file, syncs it and atomically
    /// replaces the target. A failed write leaves the previous store intact.
    pub fn save(&self, state: &PersistedState) -> Result<(), StoreError> {
        state.validate().map_err(|message| StoreError::Invalid {
            path: self.path.clone(),
            message,
        })?;
        if let Some(path) = &self.settings_path {
            let mut ui = state.ui.clone();
            ui.collapsed_thread_groups.clear();
            let settings = PortableSettings {
                version: CURRENT_VERSION,
                ui,
                policy: state.policy.clone(),
            };
            let mut saved = self.settings_saved.lock().unwrap_or_else(|error| error.into_inner());
            if saved.as_ref() != Some(&settings) {
                if read_portable_settings(path)?.as_ref() != Some(&settings) {
                    write_json(path, &settings)?;
                }
                *saved = Some(settings);
            }
        }
        write_json(&self.path, state)
    }

    fn legacy_scale(&self) -> Option<i32> {
        let path = self.legacy_scale.as_ref()?;
        let value = fs::read_to_string(path).ok()?;
        let percent = value.trim().parse::<i32>().ok()?;
        UiSettings::valid_scale(percent).then_some(percent)
    }
}

fn read_portable_settings(path: &Path) -> Result<Option<PortableSettings>, StoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Io { path: path.into(), message: error.to_string() }),
    };
    let invalid = |message| StoreError::Invalid { path: path.into(), message };
    let settings: PortableSettings = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(error.to_string()))?;
    if settings.version != CURRENT_VERSION {
        return Err(StoreError::UnsupportedVersion {
            path: path.into(), version: settings.version.into(), supported: CURRENT_VERSION,
        });
    }
    settings.ui.validate().map_err(invalid)?;
    settings.policy.validate().map_err(invalid)?;
    Ok(Some(settings))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), StoreError> {
    let io_error = |message| StoreError::Io { path: path.into(), message };
    let directory = path.parent().ok_or_else(|| io_error("file has no parent directory".into()))?;
    fs::create_dir_all(directory).map_err(|error| io_error(error.to_string()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)
        .map_err(|error| io_error(error.to_string()))?;
    serde_json::to_writer_pretty(&mut temporary, value).map_err(|error| io_error(error.to_string()))?;
    temporary.write_all(b"\n").map_err(|error| io_error(error.to_string()))?;
    temporary.as_file().sync_all().map_err(|error| io_error(error.to_string()))?;
    temporary.persist(path).map_err(|error| io_error(error.error.to_string()))?;
    sync_directory(directory);
    Ok(())
}

fn config_directory() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::home_dir().map(|home| home.join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
    }
}

fn sync_directory(directory: &Path) {
    #[cfg(unix)]
    {
        if let Ok(file) = fs::File::open(directory) {
            let _ = file.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
    }
}

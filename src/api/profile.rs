//! One application profile: its store, private endpoint, lock and grants.

use crate::store::Store;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The explicit data directory shared by the desktop and the headless host.
/// `AKERFLUX_PROFILE` selects it; otherwise it matches the desktop store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    dir: PathBuf,
    local: bool,
}

impl Profile {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let local = dir.join("local").is_dir()
            || (dir.file_name().is_some_and(|name| name == ".akerflux")
                && !dir.join(crate::store::STORE_FILE_NAME).exists()
                && !dir.join("host.sock").exists());
        Self { dir, local }
    }

    /// Resolves an explicit directory, `AKERFLUX_PROFILE`, or the default
    /// desktop configuration directory.
    pub fn resolve(explicit: Option<&Path>) -> Result<Self, String> {
        if let Some(dir) = explicit {
            if dir.as_os_str().is_empty() {
                return Err("the profile directory is empty".into());
            }
            return Ok(Self::new(normalize(dir)));
        }
        if let Some(dir) = env::var_os("AKERFLUX_PROFILE") {
            let path = PathBuf::from(dir);
            if path.as_os_str().is_empty() {
                return Err("AKERFLUX_PROFILE is empty".into());
            }
            return Ok(Self::new(normalize(&path)));
        }
        Self::default_profile()
    }

    pub fn from_env() -> Result<Self, String> {
        Self::resolve(None)
    }

    pub fn default_profile() -> Result<Self, String> {
        let preferred = env::home_dir().map(|directory| directory.join(".akerflux"));
        let legacy = Store::legacy_default_path();
        let existing = legacy
            .as_deref()
            .and_then(Path::parent)
            .filter(|directory| {
                [
                    "state.json",
                    "grants.json",
                    "mcp.json",
                    "ui-scale",
                    "host.sock",
                ]
                .iter()
                .any(|name| directory.join(name).exists())
            });
        if let Some(directory) = preferred.as_ref().filter(|directory| {
            directory.join("local").is_dir() || directory.join("state.json").exists()
        }) {
            return Ok(Self::new(directory));
        }
        existing
            .map(Self::new)
            .or_else(|| preferred.map(Self::new))
            .ok_or_else(|| "could not determine the application configuration directory".to_owned())
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    #[must_use]
    pub fn configuration_dir(&self) -> PathBuf {
        self.dir.join("config")
    }

    #[must_use]
    pub fn store(&self) -> Store {
        Store::new(self.store_path()).with_profile(
            self.dir.clone(),
            self.configuration_dir().join("settings.json"),
        )
    }

    fn local_path(&self, name: &str) -> PathBuf {
        if self.local {
            self.dir.join("local").join(name)
        } else {
            self.dir.join(name)
        }
    }

    #[must_use]
    pub fn store_path(&self) -> PathBuf {
        self.local_path(crate::store::STORE_FILE_NAME)
    }

    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.local_path("host.sock")
    }

    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        self.local_path("host.lock")
    }

    #[must_use]
    pub fn owner_token_path(&self) -> PathBuf {
        self.local_path("owner.token")
    }

    #[must_use]
    pub fn grants_path(&self) -> PathBuf {
        self.local_path("grants.json")
    }

    #[must_use]
    pub fn approvals_path(&self) -> PathBuf {
        self.local_path("approvals.json")
    }

    /// Files written for pasted text too large to keep inline in a draft.
    #[must_use]
    pub fn pasted_text_dir(&self) -> PathBuf {
        self.local_path("pasted-text")
    }

    /// The opaque endpoint name reported to clients and used in launch
    /// environments.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("unix:{}", self.socket_path().display())
    }

    /// Creates a new profile directory with user-only access on Unix. Existing
    /// directories keep their operator-selected permissions.
    pub fn ensure_dir(&self) -> io::Result<()> {
        let existed = self.dir.exists();
        fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        if !existed {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        }
        if self.local {
            fs::create_dir_all(self.dir.join("local"))?;
        }
        fs::create_dir_all(self.configuration_dir())?;
        Ok(())
    }
}

fn normalize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{PersistedState, UiSettings};

    #[test]
    fn portable_preferences_can_be_copied_without_touching_local_state() {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        fs::create_dir_all(&parent).unwrap();
        let directory = tempfile::tempdir_in(parent).unwrap();
        let original = Profile::new(directory.path().join(".akerflux"));
        let other = Profile::new(directory.path().join("other").join(".akerflux"));
        original.ensure_dir().unwrap();
        other.ensure_dir().unwrap();

        let mut state = PersistedState::empty(UiSettings::default());
        state.ui.theme = "daylight".into();
        state.policy.max_subagents = 7;
        state
            .ui
            .collapsed_thread_groups
            .insert("/local/example".into());
        original.store().save(&state).unwrap();
        assert!(original.store_path().ends_with("local/state.json"));
        assert!(original.owner_token_path().ends_with("local/owner.token"));

        let source = original.configuration_dir().join("settings.json");
        assert!(
            !fs::read_to_string(&source)
                .unwrap()
                .contains("/local/example")
        );
        fs::copy(source, other.configuration_dir().join("settings.json")).unwrap();
        let loaded = other.store().load().unwrap();
        assert_eq!(loaded.ui.theme, "daylight");
        assert_eq!(loaded.policy.max_subagents, 7);
        assert!(loaded.ui.collapsed_thread_groups.is_empty());
        assert!(!other.store_path().exists());
        assert_eq!(
            original.store().load().unwrap().ui.collapsed_thread_groups,
            state.ui.collapsed_thread_groups
        );
    }
}

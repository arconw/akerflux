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
}

impl Profile {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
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
        let path = Store::default_path().ok_or_else(|| {
            "could not determine the application configuration directory".to_owned()
        })?;
        let dir = path
            .parent()
            .ok_or_else(|| "the application store path has no parent directory".to_owned())?;
        Ok(Self::new(dir))
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    #[must_use]
    pub fn store_path(&self) -> PathBuf {
        self.dir.join(crate::store::STORE_FILE_NAME)
    }

    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.dir.join("host.sock")
    }

    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join("host.lock")
    }

    #[must_use]
    pub fn owner_token_path(&self) -> PathBuf {
        self.dir.join("owner.token")
    }

    #[must_use]
    pub fn grants_path(&self) -> PathBuf {
        self.dir.join("grants.json")
    }

    #[must_use]
    pub fn approvals_path(&self) -> PathBuf {
        self.dir.join("approvals.json")
    }

    /// Files written for pasted text too large to keep inline in a draft.
    #[must_use]
    pub fn pasted_text_dir(&self) -> PathBuf {
        self.dir.join("pasted-text")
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

//! Persisted, default-deny terminal grants for ACP-launched callers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const GRANTS_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GrantFile {
    version: u32,
    #[serde(default)]
    grants: Vec<Grant>,
}

/// One revocable caller grant. The token is persisted only in the private
/// profile file and is never included in list responses.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub token: String,
    pub caller: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub allow: Vec<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub inject: bool,
}

impl Grant {
    #[must_use]
    pub fn active(&self, now: u64) -> bool {
        !self.revoked && self.expires_at.is_none_or(|expires| expires > now)
    }

    /// Default-deny authorization for one operation. Group patterns and exact
    /// IDs are the only accepted forms; `*` is an explicit full grant.
    #[must_use]
    pub fn allows(&self, operation: &str, group: &str, owner_only: bool, now: u64) -> bool {
        if owner_only || !self.active(now) {
            return false;
        }
        self.allow.iter().any(|pattern| {
            pattern == "*"
                || pattern == operation
                || pattern == group
                || pattern == &format!("{group}.*")
        })
    }

    #[must_use]
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "caller": self.caller,
            "agent": self.agent,
            "label": self.label,
            "allow": self.allow,
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "revoked": self.revoked,
            "inject": self.inject
        })
    }
}

/// The profile's grant file. Missing files mean no grants, so every agent call
/// is denied until the owner issues a scope.
#[derive(Clone, Debug)]
pub struct GrantStore {
    path: PathBuf,
    grants: Vec<Grant>,
}

impl GrantStore {
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    grants: Vec::new(),
                });
            }
            Err(error) => {
                return Err(format!("could not read {}: {error}", path.display()));
            }
        };
        let file: GrantFile = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid grants in {}: {error}", path.display()))?;
        if file.version != GRANTS_VERSION {
            return Err(format!(
                "{} uses grant version {}, but this build supports {GRANTS_VERSION}",
                path.display(),
                file.version
            ));
        }
        let mut ids = BTreeSet::new();
        let mut tokens = BTreeSet::new();
        for grant in &file.grants {
            if grant.id.trim().is_empty() || !ids.insert(grant.id.as_str()) {
                return Err(format!(
                    "invalid or duplicate grant id in {}",
                    path.display()
                ));
            }
            if grant.token.trim().is_empty() || !tokens.insert(grant.token.as_str()) {
                return Err(format!(
                    "invalid or duplicate grant token in {}",
                    path.display()
                ));
            }
        }
        Ok(Self {
            path,
            grants: file.grants,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(directory) = self.path.parent() else {
            return Err("grant path has no parent directory".into());
        };
        fs::create_dir_all(directory)
            .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)
            .map_err(|error| format!("could not create a grant temporary file: {error}"))?;
        let file = GrantFile {
            version: GRANTS_VERSION,
            grants: self.grants.clone(),
        };
        serde_json::to_writer_pretty(&mut temporary, &file)
            .map_err(|error| format!("could not encode grants: {error}"))?;
        temporary
            .write_all(b"\n")
            .map_err(|error| format!("could not write grants: {error}"))?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| format!("could not sync grants: {error}"))?;
        temporary.persist(&self.path).map_err(|error| {
            format!("could not replace {}: {}", self.path.display(), error.error)
        })?;
        set_private(&self.path);
        Ok(())
    }

    pub fn issue(
        &mut self,
        caller: String,
        agent: Option<String>,
        allow: Vec<String>,
        label: Option<String>,
        expires_in: Option<u64>,
        inject: bool,
    ) -> Result<Grant, String> {
        let allow = normalize_allow(allow)?;
        if allow.is_empty() {
            return Err("at least one allowed operation or group is required".into());
        }
        if inject && agent.is_none() {
            return Err("inject requires an agent identity".into());
        }
        if let Some(agent) = &agent
            && !crate::agents::SPECS
                .iter()
                .any(|spec| spec.id.as_str() == agent)
        {
            return Err(format!("unknown agent identity {agent}"));
        }
        let now = unix_now();
        let grant = Grant {
            id: format!("grant-{}", random_token(6, "grant id")?),
            token: random_token(32, "grant token")?,
            caller,
            agent,
            label,
            allow,
            created_at: now,
            expires_at: expires_in.map(|seconds| now.saturating_add(seconds)),
            revoked: false,
            inject,
        };
        self.grants.push(grant.clone());
        self.save()?;
        Ok(grant)
    }

    pub fn revoke(&mut self, id: &str) -> Result<Grant, String> {
        let Some(grant) = self.grants.iter_mut().find(|grant| grant.id == id) else {
            return Err(format!("grant {id} does not exist"));
        };
        grant.revoked = true;
        let updated = grant.clone();
        self.save()?;
        Ok(updated)
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Grant> {
        self.grants.iter().find(|grant| grant.id == id)
    }

    #[must_use]
    pub fn by_token(&self, token: &str) -> Option<&Grant> {
        self.grants.iter().find(|grant| grant.token == token)
    }

    #[must_use]
    pub fn summaries(&self) -> Vec<Value> {
        self.grants.iter().map(Grant::summary).collect()
    }

    #[must_use]
    pub fn active_injected_for_agent(&self, agent: &str) -> Option<&Grant> {
        let now = unix_now();
        self.grants.iter().rev().find(|grant| {
            grant.inject && grant.agent.as_deref() == Some(agent) && grant.active(now)
        })
    }
}

fn normalize_allow(allow: Vec<String>) -> Result<Vec<String>, String> {
    let groups = crate::api::catalog::groups();
    let mut normalized: Vec<String> = Vec::new();
    for pattern in allow {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Err("allowed operation must not be empty".into());
        }
        let canonical = if pattern == "*" {
            pattern.to_owned()
        } else if let Some(group) = pattern.strip_suffix(".*") {
            if !groups.contains(&group) {
                return Err(format!("unknown operation group {group}"));
            }
            format!("{group}.*")
        } else if crate::api::catalog::operation(pattern).is_some() {
            pattern.to_owned()
        } else if groups.contains(&pattern) {
            format!("{pattern}.*")
        } else {
            return Err(format!("unknown operation or group {pattern}"));
        };
        if !normalized.contains(&canonical) {
            normalized.push(canonical);
        }
    }
    Ok(normalized)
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

/// Generates a hex token from the OS random source.
pub fn random_token(bytes: usize, purpose: &str) -> Result<String, String> {
    let mut buffer = vec![0u8; bytes];
    let mut source = File::open("/dev/urandom").map_err(|error| {
        format!("could not open the system random source for {purpose}: {error}")
    })?;
    source.read_exact(&mut buffer).map_err(|error| {
        format!("could not read the system random source for {purpose}: {error}")
    })?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn set_owner_token(path: &Path, token: &str) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    writeln!(file, "{token}")
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("could not sync {}: {error}", path.display()))?;
    set_private(path);
    Ok(())
}

#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

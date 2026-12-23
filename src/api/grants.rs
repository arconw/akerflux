//! Persisted, default-deny terminal grants for ACP-launched callers.

use crate::agents::AgentId;
use crate::domain::ThreadId;
use crate::store::{PermissionRule, PermissionRules, validate_rules};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const GRANTS_VERSION: u32 = 1;

#[derive(Clone, Default)]
pub(crate) struct ParentGrants(Arc<Mutex<HashMap<ThreadId, Vec<ParentGrant>>>>);

#[derive(Clone)]
pub(crate) struct ParentGrant {
    pub id: String,
    pub agent: AgentId,
    pub manual_token: Option<String>,
    token: String,
}

impl ParentGrants {
    pub fn token(
        &self,
        thread: ThreadId,
        agent: AgentId,
        manual_token: Option<String>,
    ) -> Result<String, String> {
        let mut grants = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let grants = grants.entry(thread).or_default();
        if let Some(grant) = grants
            .iter()
            .find(|grant| grant.agent == agent && grant.manual_token == manual_token)
        {
            return Ok(grant.token.clone());
        }
        let grant = ParentGrant {
            id: random_token(12, "parent grant ID")?,
            agent,
            manual_token,
            token: random_token(32, "parent grant token")?,
        };
        let token = grant.token.clone();
        grants.retain(|grant| grant.agent != agent);
        grants.push(grant);
        Ok(token)
    }

    pub fn authenticate(&self, token: &str) -> Option<(ThreadId, ParentGrant)> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .find_map(|(thread, grants)| {
                grants
                    .iter()
                    .find(|grant| grant.token == token)
                    .map(|grant| (*thread, grant.clone()))
            })
    }

    pub fn get(&self, thread: ThreadId, id: &str) -> Option<ParentGrant> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&thread)
            .and_then(|grants| grants.iter().find(|grant| grant.id == id))
            .cloned()
    }

    pub fn remove(&self, thread: ThreadId) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&thread);
    }

    pub fn keep_connector(&self, thread: ThreadId, agent: AgentId) {
        if let Some(grants) = self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(&thread)
        {
            grants.retain(|grant| grant.agent == agent);
        }
    }

    #[cfg(test)]
    pub fn cached_token(&self, thread: ThreadId) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&thread)
            .and_then(|grants| grants.first())
            .map(|grant| grant.token.clone())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GrantFile {
    version: u32,
    #[serde(default)]
    grants: Vec<Grant>,
    #[serde(default)]
    policy: TerminalPolicy,
}

/// Legacy standalone terminal policy and persisted per-chat rules.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TerminalPolicy {
    #[serde(default)]
    allow: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chat_blocks: BTreeMap<u64, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chat_asks: BTreeMap<u64, BTreeSet<String>>,
}

impl TerminalPolicy {
    #[must_use]
    pub fn allows(&self, operation: &str) -> bool {
        self.allow
            .as_ref()
            .is_none_or(|allow| allow.iter().any(|id| id == operation))
    }

    #[must_use]
    pub fn effective_allow(&self) -> Vec<String> {
        self.allow.clone().unwrap_or_else(|| {
            crate::api::catalog::grantable_operations()
                .into_iter()
                .map(|operation| operation.id.to_owned())
                .collect()
        })
    }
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
    policy: TerminalPolicy,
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
                    policy: TerminalPolicy::default(),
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
            policy: file.policy,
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
            policy: self.policy.clone(),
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
            && crate::agents::AgentId::parse(agent).is_none()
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
    pub fn policy_allows(&self, operation: &str) -> bool {
        self.policy.allows(operation)
    }

    /// Returns true only for an explicitly configured allow entry. An absent
    /// profile allowlist does not bypass approval for parent thread reads.
    #[must_use]
    pub fn policy_explicitly_allows(&self, operation: &str) -> bool {
        self.policy
            .allow
            .as_ref()
            .is_some_and(|allow| allow.iter().any(|id| id == operation))
    }

    #[must_use]
    pub fn policy_allow(&self) -> Vec<String> {
        self.policy.effective_allow()
    }

    pub(crate) fn chat_blocks(&self, thread: ThreadId, action: &str) -> bool {
        self.policy
            .chat_blocks
            .get(&thread.get())
            .is_some_and(|actions| actions.contains(action))
    }

    pub(crate) fn chat_rule(&self, thread: ThreadId, action: &str) -> PermissionRule {
        if self.chat_blocks(thread, action) {
            PermissionRule::Block
        } else if self.policy.chat_asks.get(&thread.get()).is_some_and(|actions| actions.contains(action)) {
            PermissionRule::Ask
        } else {
            PermissionRule::Default
        }
    }

    /// Chats whose stored rules ask about or block one of `actions`.
    pub(crate) fn chats_limiting(&self, actions: &[&str]) -> HashSet<ThreadId> {
        self.policy
            .chat_asks
            .iter()
            .chain(&self.policy.chat_blocks)
            .filter(|(_, limited)| actions.iter().any(|action| limited.contains(*action)))
            .map(|(id, _)| ThreadId::new(*id))
            .collect()
    }

    pub(crate) fn chat_rules(&self, thread: ThreadId) -> PermissionRules {
        self.policy.chat_asks.get(&thread.get()).into_iter().flatten()
            .map(|action| (action.clone(), PermissionRule::Ask))
            .chain(self.policy.chat_blocks.get(&thread.get()).into_iter().flatten()
                .map(|action| (action.clone(), PermissionRule::Block)))
            .filter(|(action, _)| !super::catalog::is_retired_operation(action))
            .collect()
    }

    pub(crate) fn replace_chat_rules(&mut self, thread: ThreadId, rules: &PermissionRules) -> Result<(), String> {
        validate_rules(rules)?;
        let previous = self.policy.clone();
        let id = thread.get();
        self.policy.chat_asks.remove(&id);
        self.policy.chat_blocks.remove(&id);
        for (action, rule) in rules {
            let map = match rule {
                PermissionRule::Ask => &mut self.policy.chat_asks,
                PermissionRule::Block => &mut self.policy.chat_blocks,
                PermissionRule::Default | PermissionRule::Allow => continue,
            };
            map.entry(id).or_default().insert(action.clone());
        }
        if let Err(error) = self.save() {
            self.policy = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Replaces the profile terminal policy. Group names and `group.*` expand
    /// to their grantable actions so later child overrides are unambiguous.
    pub fn set_policy(&mut self, allow: Vec<String>) -> Result<(), String> {
        let allow = normalize_policy_allow(allow)?;
        let previous = self.policy.clone();
        self.policy.allow = Some(allow);
        if let Err(error) = self.save() {
            self.policy = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Enables or disables every grantable action in one group while preserving
    /// unrelated explicit overrides.
    pub fn set_policy_group(&mut self, group: &str, enabled: bool) -> Result<(), String> {
        let operations = crate::api::catalog::grantable_group_operations(group);
        if operations.is_empty() {
            return Err(format!(
                "group {group} does not exist or has no grantable operations"
            ));
        }
        let mut allow = self
            .policy
            .effective_allow()
            .into_iter()
            .collect::<BTreeSet<_>>();
        for operation in operations {
            if enabled {
                allow.insert(operation.id.to_owned());
            } else {
                allow.remove(operation.id);
            }
        }
        self.set_policy(allow.into_iter().collect())
    }

    /// Enables or disables one grantable action while preserving the rest of
    /// the group. This is how the mixed state is expressed.
    pub fn set_policy_action(&mut self, action: &str, enabled: bool) -> Result<(), String> {
        let Some(operation) = crate::api::catalog::grantable_operation(action) else {
            return Err(format!(
                "operation {action} does not exist or requires owner authority"
            ));
        };
        let mut allow = self
            .policy
            .effective_allow()
            .into_iter()
            .collect::<BTreeSet<_>>();
        if enabled {
            allow.insert(operation.id.to_owned());
        } else {
            allow.remove(operation.id);
        }
        self.set_policy(allow.into_iter().collect())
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

fn normalize_policy_allow(allow: Vec<String>) -> Result<Vec<String>, String> {
    let all = crate::api::catalog::grantable_operations();
    let mut selected = BTreeSet::new();
    for pattern in allow {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Err("allowed operation must not be empty".into());
        }
        if pattern == "*" || pattern == "all" {
            selected.extend(all.iter().map(|operation| operation.id.to_owned()));
            continue;
        }
        if let Some(group) = pattern.strip_suffix(".*") {
            if !crate::api::catalog::groups().contains(&group) {
                return Err(format!("unknown operation group {group}"));
            }
            let operations = crate::api::catalog::grantable_group_operations(group);
            if operations.is_empty() {
                return Err(format!("group {group} has no grantable operations"));
            }
            selected.extend(
                operations
                    .into_iter()
                    .map(|operation| operation.id.to_owned()),
            );
            continue;
        }
        if let Some(operation) = crate::api::catalog::operation(pattern) {
            if operation.owner_only {
                return Err(format!(
                    "operation {pattern} requires owner authority and cannot be granted"
                ));
            }
            selected.insert(operation.id.to_owned());
            continue;
        }
        let operations = crate::api::catalog::grantable_group_operations(pattern);
        if operations.is_empty() {
            if crate::api::catalog::groups().contains(&pattern) {
                return Err(format!("group {pattern} has no grantable operations"));
            }
            return Err(format!("unknown operation or group {pattern}"));
        }
        selected.extend(
            operations
                .into_iter()
                .map(|operation| operation.id.to_owned()),
        );
    }
    Ok(all
        .into_iter()
        .filter(|operation| selected.contains(operation.id))
        .map(|operation| operation.id.to_owned())
        .collect())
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

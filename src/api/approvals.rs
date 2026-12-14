//! Persisted approval requests, exact-scope grants, and their audit history.

use crate::domain::ThreadId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const APPROVALS_VERSION: u32 = 1;

/// A requester name comes from the authenticated ACP identity. The owning chat
/// is stored separately so credentials from another chat cannot join a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAttempt {
    #[serde(default)]
    pub owning_thread: Option<ThreadId>,
    /// Stable authenticated identity for either a chat credential or a
    /// profile terminal grant. Chat identity is per chat; revisit if a chat
    /// can hold several credentials.
    pub requester: String,
    pub capability: String,
    pub target: String,
    pub scope: String,
    pub reason: String,
}

impl ApprovalAttempt {
    fn validate(&self) -> Result<(), ApprovalError> {
        for (name, value) in [
            ("requester", self.requester.as_str()),
            ("capability", self.capability.as_str()),
            ("target", self.target.as_str()),
            ("scope", self.scope.as_str()),
            ("reason", self.reason.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(ApprovalError::Invalid(format!(
                    "approval {name} must not be empty"
                )));
            }
        }
        validate_scope(&self.capability, &self.scope)?;
        validate_target(&self.capability, &self.target, &self.scope)?;
        Ok(())
    }
}

fn validate_scope(capability: &str, scope: &str) -> Result<(), ApprovalError> {
    if super::catalog::requestable_capability(capability).is_none() {
        return Err(ApprovalError::Invalid(format!(
            "approval capability {capability} is not supported"
        )));
    }
    if matches!(
        capability,
        "threads.create" | "workspace.set" | "sessions.resolve"
    ) {
        let Some(destination) = scope.strip_prefix("workspace:") else {
            return Err(ApprovalError::Invalid(format!(
                "scope for {capability} must be workspace:<canonical absolute path>"
            )));
        };
        let path = Path::new(destination);
        if capability == "sessions.resolve" {
            let normalized = lexical_absolute_path(path).ok_or_else(|| {
                ApprovalError::Invalid(format!(
                    "scope for {capability} must use a canonical absolute workspace path"
                ))
            })?;
            if destination.is_empty() || normalized.to_str() != Some(destination) {
                return Err(ApprovalError::Invalid(format!(
                    "scope for {capability} must use a canonical absolute workspace path"
                )));
            }
            return Ok(());
        }
        let canonical = path.canonicalize().map_err(|_| {
            ApprovalError::Invalid(format!(
                "scope for {capability} must name an existing canonical workspace"
            ))
        })?;
        if destination.is_empty() || !path.is_absolute() || canonical.to_str() != Some(destination)
        {
            return Err(ApprovalError::Invalid(format!(
                "scope for {capability} must use a canonical absolute workspace path"
            )));
        }
        return Ok(());
    }
    let allowed_scope = match capability {
        "events.subscribe" if scope == "profile" => "profile",
        _ if super::catalog::chat_authority_capability(capability).is_some() => "thread",
        _ => match scope {
            "profile" | "agent" | "plugin" | "view" | "contribution" | "thread" => scope,
            _ => {
                return Err(ApprovalError::Invalid(format!(
                    "scope {scope} is not allowed for {capability}"
                )));
            }
        },
    };
    if scope != allowed_scope {
        return Err(ApprovalError::Invalid(format!(
            "scope {scope} is not allowed for {capability}; allowed scope: {allowed_scope}"
        )));
    }
    Ok(())
}

fn validate_target(capability: &str, target: &str, scope: &str) -> Result<(), ApprovalError> {
    if scope.starts_with("workspace:") {
        let destination = scope.strip_prefix("workspace:").unwrap_or_default();
        let path = Path::new(destination);
        if capability == "sessions.resolve" {
            if destination.is_empty()
                || !lexical_absolute_path(path)
                    .is_some_and(|normalized| normalized.to_str() == Some(destination))
            {
                return Err(ApprovalError::Invalid(
                    "scope for sessions.resolve must use a canonical absolute workspace path"
                        .into(),
                ));
            }
            return if valid_resource_key(target) {
                Ok(())
            } else {
                Err(ApprovalError::Invalid(
                    "session target must be a non-empty resource key".into(),
                ))
            };
        }
        let canonical = path.canonicalize().map_err(|_| {
            ApprovalError::Invalid(format!(
                "scope for {capability} must name an existing canonical workspace"
            ))
        })?;
        if destination.is_empty() || !path.is_absolute() || canonical.to_str() != Some(destination)
        {
            return Err(ApprovalError::Invalid(format!(
                "scope for {capability} must use a canonical absolute workspace path"
            )));
        }
        return if target == "profile" {
            Ok(())
        } else {
            validate_thread_target(target)
        };
    }
    match scope {
        "thread" => validate_thread_target(target),
        "profile" if valid_resource_key(target) => Ok(()),
        "agent" | "plugin" | "view" | "contribution" if valid_resource_key(target) => Ok(()),
        _ => Err(ApprovalError::Invalid(format!(
            "target is not valid for scope {scope}"
        ))),
    }
}

fn lexical_absolute_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::Normal(part) => normalized.push(part),
            std::path::Component::CurDir | std::path::Component::ParentDir => return None,
            std::path::Component::Prefix(_) => return None,
        }
    }
    normalized.is_absolute().then_some(normalized)
}

fn validate_thread_target(target: &str) -> Result<(), ApprovalError> {
    let id = target
        .parse::<u64>()
        .map_err(|_| ApprovalError::Invalid("target must be a canonical thread ID".into()))?;
    if id == 0 || id.to_string() != target {
        return Err(ApprovalError::Invalid(
            "target must be a canonical thread ID".into(),
        ));
    }
    Ok(())
}

fn valid_resource_key(target: &str) -> bool {
    !target.is_empty() && target.len() <= 512 && !target.chars().any(char::is_control)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalGrantStatus {
    Active,
    Revoked,
    Invalidated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    #[serde(default)]
    pub owning_thread: Option<ThreadId>,
    pub requester: String,
    pub capability: String,
    pub target: String,
    pub scope: String,
    pub reason: String,
    pub status: ApprovalStatus,
    pub created_at: u64,
    #[serde(default)]
    pub decided_at: Option<u64>,
    #[serde(default)]
    pub grant_id: Option<String>,
    #[serde(default)]
    pub grant_status: Option<ApprovalGrantStatus>,
}

impl ApprovalRequest {
    fn from_attempt(id: String, attempt: &ApprovalAttempt, created_at: u64) -> Self {
        Self {
            id,
            owning_thread: attempt.owning_thread,
            requester: attempt.requester.clone(),
            capability: attempt.capability.clone(),
            target: attempt.target.clone(),
            scope: attempt.scope.clone(),
            reason: attempt.reason.clone(),
            status: ApprovalStatus::Pending,
            created_at,
            decided_at: None,
            grant_id: None,
            grant_status: None,
        }
    }

    fn matches(&self, attempt: &ApprovalAttempt) -> bool {
        self.owning_thread == attempt.owning_thread
            && self.requester == attempt.requester
            && self.capability == attempt.capability
            && self.target == attempt.target
            && self.scope == attempt.scope
    }

    fn as_attempt(&self) -> ApprovalAttempt {
        ApprovalAttempt {
            owning_thread: self.owning_thread,
            requester: self.requester.clone(),
            capability: self.capability.clone(),
            target: self.target.clone(),
            scope: self.scope.clone(),
            reason: self.reason.clone(),
        }
    }
}

fn reusable_request(request: &ApprovalRequest, reopen_settled: bool) -> bool {
    match (request.status, request.grant_status) {
        (ApprovalStatus::Pending, _) => true,
        (ApprovalStatus::Denied, _) => !reopen_settled,
        (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => true,
        (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => !reopen_settled,
        (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated) | None) => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalGrant {
    pub id: String,
    pub request_id: String,
    pub requester: String,
    pub capability: String,
    pub target: String,
    pub scope: String,
    pub status: ApprovalGrantStatus,
    pub issued_at: u64,
    #[serde(default)]
    pub ended_at: Option<u64>,
}

impl ApprovalGrant {
    fn from_request(id: String, request: &ApprovalRequest, issued_at: u64) -> Self {
        Self {
            id,
            request_id: request.id.clone(),
            requester: request.requester.clone(),
            capability: request.capability.clone(),
            target: request.target.clone(),
            scope: request.scope.clone(),
            status: ApprovalGrantStatus::Active,
            issued_at,
            ended_at: None,
        }
    }

    fn allows(&self, request: &ApprovalRequest, attempt: &ApprovalAttempt) -> bool {
        self.status == ApprovalGrantStatus::Active
            && request.matches(attempt)
            && self.request_id == request.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalEventKind {
    Requested,
    Approved,
    Denied,
    Revoked,
    Invalidated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAuditEvent {
    pub event: ApprovalEventKind,
    pub timestamp: u64,
    pub actor: String,
    pub request_id: String,
    pub requester: String,
    pub capability: String,
    pub target: String,
    pub scope: String,
    #[serde(default)]
    pub grant_id: Option<String>,
}

/// Internal binding captured when an owner approves a read-only session lookup.
/// It is persisted separately from public request metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "availability", rename_all = "snake_case")]
pub(crate) enum SessionApprovalBinding {
    Resolved {
        connector: String,
        session_id: String,
        canonical_workspace: PathBuf,
        /// Adapter metadata captured with the exact row at decision time.
        /// Older records deserialize with no metadata and may only be served
        /// from an independently observed exact row.
        #[serde(default)]
        metadata: Option<SessionApprovalMetadata>,
    },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionApprovalMetadata {
    pub title: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalError {
    Invalid(String),
    NotFound,
    WrongScope,
    Settled,
    PermissionDenied,
    Storage(String),
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Storage(message) => formatter.write_str(message),
            Self::NotFound => formatter.write_str("approval request does not exist"),
            Self::WrongScope => formatter.write_str("decision scope does not match the request"),
            Self::Settled => formatter.write_str("approval request is already settled"),
            Self::PermissionDenied => formatter.write_str("permission denied"),
        }
    }
}

impl std::error::Error for ApprovalError {}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ApprovalFile {
    version: u32,
    #[serde(default)]
    requests: Vec<ApprovalRequest>,
    #[serde(default)]
    grants: Vec<ApprovalGrant>,
    #[serde(default)]
    events: Vec<ApprovalAuditEvent>,
    #[serde(default)]
    session_bindings: BTreeMap<String, SessionApprovalBinding>,
}

impl Default for ApprovalFile {
    fn default() -> Self {
        Self {
            version: APPROVALS_VERSION,
            requests: Vec::new(),
            grants: Vec::new(),
            events: Vec::new(),
            session_bindings: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
struct ApprovalStoreInner {
    path: PathBuf,
    file: ApprovalFile,
}

/// Profile-local approval records and exact-scope grants.
#[derive(Clone)]
pub struct ApprovalStore(Arc<Mutex<ApprovalStoreInner>>);

impl ApprovalStore {
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let file = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<ApprovalFile>(&bytes)
                .map_err(|error| format!("invalid approvals in {}: {error}", path.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => ApprovalFile::default(),
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        validate_file(&path, &file)?;
        Ok(Self(Arc::new(Mutex::new(ApprovalStoreInner {
            path,
            file,
        }))))
    }

    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .path
            .clone()
    }

    /// Reuses an implicit blocked-attempt binding, including settled denials
    /// and revocations. Reason text does not split a request.
    pub fn request(
        &self,
        attempt: ApprovalAttempt,
    ) -> Result<(ApprovalRequest, bool), ApprovalError> {
        self.request_with_reopen(attempt, false)
    }

    /// An explicit request may reopen a denied or revoked binding while
    /// preserving its previous request and grant records.
    pub fn request_explicit(
        &self,
        attempt: ApprovalAttempt,
    ) -> Result<(ApprovalRequest, bool), ApprovalError> {
        self.request_with_reopen(attempt, true)
    }

    fn request_with_reopen(
        &self,
        attempt: ApprovalAttempt,
        reopen_settled: bool,
    ) -> Result<(ApprovalRequest, bool), ApprovalError> {
        attempt.validate()?;
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = inner
            .file
            .requests
            .iter()
            .rev()
            .find(|request| request.matches(&attempt))
            .cloned()
            && reusable_request(&previous, reopen_settled)
        {
            return Ok((previous, false));
        }

        let previous = inner.file.clone();
        let created_at = super::grants::unix_now();
        let id = format!(
            "approval-{}",
            super::grants::random_token(12, "approval ID").map_err(ApprovalError::Storage)?
        );
        let request = ApprovalRequest::from_attempt(id, &attempt, created_at);
        inner.file.requests.push(request.clone());
        append_event(
            &mut inner.file,
            &request,
            ApprovalEventKind::Requested,
            created_at,
            format!("agent:{}", request.requester),
            None,
        );
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok((request, true))
    }

    pub fn decide(
        &self,
        request_id: &str,
        scope: &str,
        approve: bool,
        user: &str,
    ) -> Result<(ApprovalRequest, Option<ApprovalGrant>), ApprovalError> {
        self.decide_with_session_binding(request_id, scope, approve, user, None)
    }

    pub(crate) fn decide_with_session_binding(
        &self,
        request_id: &str,
        scope: &str,
        approve: bool,
        user: &str,
        session_binding: Option<SessionApprovalBinding>,
    ) -> Result<(ApprovalRequest, Option<ApprovalGrant>), ApprovalError> {
        if user.trim().is_empty() {
            return Err(ApprovalError::PermissionDenied);
        }
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let index = inner
            .file
            .requests
            .iter()
            .position(|request| request.id == request_id)
            .ok_or(ApprovalError::NotFound)?;
        let mut request = inner.file.requests[index].clone();
        // A settled decision always conflicts, even if its supplied scope is invalid.
        if request.status != ApprovalStatus::Pending {
            return Err(ApprovalError::Settled);
        }
        validate_scope(&request.capability, scope)?;
        if request.scope != scope {
            return Err(ApprovalError::WrongScope);
        }
        // Agents cannot reach this method through the API; retain this check as
        // defense in depth if caller routing changes later.
        if request.requester == user {
            return Err(ApprovalError::PermissionDenied);
        }

        let previous = inner.file.clone();
        let timestamp = super::grants::unix_now();
        request.decided_at = Some(timestamp);
        let grant = if approve {
            request.status = ApprovalStatus::Approved;
            let id = format!(
                "approval-grant-{}",
                super::grants::random_token(12, "approval grant ID")
                    .map_err(ApprovalError::Storage)?
            );
            let grant = ApprovalGrant::from_request(id, &request, timestamp);
            request.grant_id = Some(grant.id.clone());
            request.grant_status = Some(ApprovalGrantStatus::Active);
            inner.file.grants.push(grant.clone());
            if request.capability == "sessions.resolve"
                && let Some(binding) = session_binding
            {
                inner
                    .file
                    .session_bindings
                    .insert(request.id.clone(), binding);
            }
            Some(grant)
        } else {
            request.status = ApprovalStatus::Denied;
            None
        };
        inner.file.requests[index] = request.clone();
        append_event(
            &mut inner.file,
            &request,
            if approve {
                ApprovalEventKind::Approved
            } else {
                ApprovalEventKind::Denied
            },
            timestamp,
            format!("user:{user}"),
            grant.as_ref().map(|grant| grant.id.clone()),
        );
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok((request, grant))
    }

    #[must_use]
    pub(crate) fn session_binding(&self, request_id: &str) -> Option<SessionApprovalBinding> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .session_bindings
            .get(request_id)
            .cloned()
    }

    /// Invalidates an active grant after its resolved session tuple changes.
    pub(crate) fn invalidate_grant(
        &self,
        grant_id: &str,
        actor: &str,
    ) -> Result<bool, ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let Some(grant_index) = inner
            .file
            .grants
            .iter()
            .position(|grant| grant.id == grant_id)
        else {
            return Err(ApprovalError::NotFound);
        };
        if inner.file.grants[grant_index].status != ApprovalGrantStatus::Active {
            return Ok(false);
        }
        let request_id = inner.file.grants[grant_index].request_id.clone();
        let request_index = inner
            .file
            .requests
            .iter()
            .position(|request| request.id == request_id)
            .ok_or(ApprovalError::NotFound)?;
        let previous = inner.file.clone();
        let timestamp = super::grants::unix_now();
        inner.file.grants[grant_index].status = ApprovalGrantStatus::Invalidated;
        inner.file.grants[grant_index].ended_at = Some(timestamp);
        inner.file.requests[request_index].grant_status = Some(ApprovalGrantStatus::Invalidated);
        let grant = inner.file.grants[grant_index].clone();
        let request = inner.file.requests[request_index].clone();
        append_event(
            &mut inner.file,
            &request,
            ApprovalEventKind::Invalidated,
            timestamp,
            actor.to_owned(),
            Some(grant.id),
        );
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok(true)
    }

    /// Revocation is idempotent and takes effect on the next authorization
    /// check. No token or authorization cache is involved.
    pub fn revoke(&self, grant_id: &str, user: &str) -> Result<ApprovalGrant, ApprovalError> {
        if user.trim().is_empty() {
            return Err(ApprovalError::PermissionDenied);
        }
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let index = inner
            .file
            .grants
            .iter()
            .position(|grant| grant.id == grant_id)
            .ok_or(ApprovalError::NotFound)?;
        let mut grant = inner.file.grants[index].clone();
        if grant.status != ApprovalGrantStatus::Active {
            return Ok(grant);
        }
        let request_index = inner
            .file
            .requests
            .iter()
            .position(|request| request.id == grant.request_id)
            .ok_or(ApprovalError::NotFound)?;
        let previous = inner.file.clone();
        let timestamp = super::grants::unix_now();
        grant.status = ApprovalGrantStatus::Revoked;
        grant.ended_at = Some(timestamp);
        inner.file.grants[index] = grant.clone();
        inner.file.requests[request_index].grant_status = Some(ApprovalGrantStatus::Revoked);
        let event_request = inner.file.requests[request_index].clone();
        append_event(
            &mut inner.file,
            &event_request,
            ApprovalEventKind::Revoked,
            timestamp,
            format!("user:{user}"),
            Some(grant.id.clone()),
        );
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok(grant)
    }

    /// Invalidates every active grant whose target object is being deleted.
    pub fn invalidate_target(&self, target: ThreadId) -> Result<usize, ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let target = target.get().to_string();
        let matches = inner
            .file
            .grants
            .iter()
            .enumerate()
            .filter(|(_, grant)| {
                grant.status == ApprovalGrantStatus::Active
                    && grant.target == target
                    && (grant.scope == "thread" || grant.scope.starts_with("workspace:"))
            })
            .map(|(index, grant)| {
                let request_index = inner
                    .file
                    .requests
                    .iter()
                    .position(|request| request.id == grant.request_id)
                    .ok_or(ApprovalError::NotFound)?;
                Ok((index, request_index, grant.id.clone()))
            })
            .collect::<Result<Vec<_>, ApprovalError>>()?;
        if matches.is_empty() {
            return Ok(0);
        }

        let previous = inner.file.clone();
        let timestamp = super::grants::unix_now();
        let mut affected = Vec::with_capacity(matches.len());
        for (grant_index, request_index, grant_id) in matches {
            inner.file.grants[grant_index].status = ApprovalGrantStatus::Invalidated;
            inner.file.grants[grant_index].ended_at = Some(timestamp);
            inner.file.requests[request_index].grant_status =
                Some(ApprovalGrantStatus::Invalidated);
            affected.push((inner.file.requests[request_index].clone(), grant_id));
        }
        for (request, grant_id) in &affected {
            append_event(
                &mut inner.file,
                request,
                ApprovalEventKind::Invalidated,
                timestamp,
                "system:target_deleted".into(),
                Some(grant_id.clone()),
            );
        }
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok(affected.len())
    }

    #[must_use]
    pub fn allows(&self, attempt: &ApprovalAttempt) -> bool {
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        inner.file.grants.iter().any(|grant| {
            inner
                .file
                .requests
                .iter()
                .find(|request| request.id == grant.request_id)
                .is_some_and(|request| grant.allows(request, attempt))
        })
    }

    #[must_use]
    pub fn request_for_binding(&self, attempt: &ApprovalAttempt) -> Option<ApprovalRequest> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .requests
            .iter()
            .rev()
            .find(|request| request.matches(attempt))
            .cloned()
    }

    #[must_use]
    pub fn request_record(&self, request_id: &str) -> Option<ApprovalRequest> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .requests
            .iter()
            .find(|request| request.id == request_id)
            .cloned()
    }

    #[must_use]
    pub fn requests(&self) -> Vec<ApprovalRequest> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .requests
            .clone()
    }

    #[must_use]
    pub fn pending(&self) -> Vec<ApprovalRequest> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .requests
            .iter()
            .filter(|request| request.status == ApprovalStatus::Pending)
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn requests_for(&self, owning_thread: ThreadId, requester: &str) -> Vec<ApprovalRequest> {
        self.requests_for_identity(Some(owning_thread), requester)
    }

    #[must_use]
    pub fn requests_for_identity(
        &self,
        owning_thread: Option<ThreadId>,
        requester: &str,
    ) -> Vec<ApprovalRequest> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .requests
            .iter()
            .filter(|request| {
                request.owning_thread == owning_thread && request.requester == requester
            })
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn grants(&self) -> Vec<ApprovalGrant> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .grants
            .clone()
    }

    #[must_use]
    pub fn grant(&self, grant_id: &str) -> Option<ApprovalGrant> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .grants
            .iter()
            .find(|grant| grant.id == grant_id)
            .cloned()
    }

    #[must_use]
    pub fn events(&self) -> Vec<ApprovalAuditEvent> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file
            .events
            .clone()
    }
}

fn append_event(
    file: &mut ApprovalFile,
    request: &ApprovalRequest,
    event: ApprovalEventKind,
    timestamp: u64,
    actor: String,
    grant_id: Option<String>,
) {
    file.events.push(ApprovalAuditEvent {
        event,
        timestamp,
        actor,
        request_id: request.id.clone(),
        requester: request.requester.clone(),
        capability: request.capability.clone(),
        target: request.target.clone(),
        scope: request.scope.clone(),
        grant_id,
    });
}

fn validate_file(path: &Path, file: &ApprovalFile) -> Result<(), String> {
    if file.version != APPROVALS_VERSION {
        return Err(format!(
            "{} uses approval version {}, but this build supports {APPROVALS_VERSION}",
            path.display(),
            file.version
        ));
    }
    let mut request_ids = std::collections::BTreeSet::new();
    for request in &file.requests {
        if request.id.trim().is_empty() || !request_ids.insert(request.id.as_str()) {
            return Err(format!(
                "invalid or duplicate approval ID in {}",
                path.display()
            ));
        }
        request.as_attempt().validate().map_err(|error| {
            format!(
                "invalid approval {} in {}: {error}",
                request.id,
                path.display()
            )
        })?;
    }
    let mut grant_ids = std::collections::BTreeSet::new();
    for grant in &file.grants {
        if grant.id.trim().is_empty()
            || !grant_ids.insert(grant.id.as_str())
            || !request_ids.contains(grant.request_id.as_str())
        {
            return Err(format!("invalid approval grant in {}", path.display()));
        }
    }
    for event in &file.events {
        if !request_ids.contains(event.request_id.as_str()) {
            return Err(format!("invalid approval audit in {}", path.display()));
        }
    }
    Ok(())
}

fn persist(path: &Path, file: &ApprovalFile) -> Result<(), String> {
    let Some(directory) = path.parent() else {
        return Err("approval path has no parent directory".into());
    };
    fs::create_dir_all(directory)
        .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)
        .map_err(|error| format!("could not create an approval temporary file: {error}"))?;
    serde_json::to_writer_pretty(&mut temporary, file)
        .map_err(|error| format!("could not encode approvals: {error}"))?;
    use std::io::Write;
    temporary
        .write_all(b"\n")
        .map_err(|error| format!("could not write approvals: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("could not sync approvals: {error}"))?;
    temporary
        .persist(path)
        .map_err(|error| format!("could not replace {}: {}", path.display(), error.error))?;
    set_private(path);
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

    fn attempt() -> ApprovalAttempt {
        ApprovalAttempt {
            owning_thread: Some(ThreadId::new(10)),
            requester: "opencode".into(),
            capability: "threads.read".into(),
            target: "20".into(),
            scope: "thread".into(),
            reason: "Read the requested thread.".into(),
        }
    }

    fn owner_decision() -> &'static str {
        "owner"
    }

    #[test]
    fn explicit_requests_reopen_final_denials_and_revocations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let original = store.request(attempt()).unwrap().0;
        store
            .decide(&original.id, "thread", false, owner_decision())
            .unwrap();

        let implicit = store.request(attempt()).unwrap();
        assert_eq!(implicit.0.id, original.id);
        assert!(!implicit.1);
        let reopened = store.request_explicit(attempt()).unwrap();
        assert!(reopened.1);
        assert_ne!(reopened.0.id, original.id);
        assert_eq!(
            store.request_record(&original.id).unwrap().status,
            ApprovalStatus::Denied
        );

        let (_, grant) = store
            .decide(&reopened.0.id, "thread", true, owner_decision())
            .unwrap();
        let grant = grant.unwrap();
        store.revoke(&grant.id, owner_decision()).unwrap();
        let implicit = store.request(attempt()).unwrap();
        assert_eq!(implicit.0.id, reopened.0.id);
        assert!(!implicit.1);
        let reopened_again = store.request_explicit(attempt()).unwrap();
        assert!(reopened_again.1);
        assert_ne!(reopened_again.0.id, reopened.0.id);
        assert_eq!(
            store.grant(&grant.id).unwrap().status,
            ApprovalGrantStatus::Revoked
        );
    }

    #[test]
    fn scopes_are_capability_specific_and_settled_decisions_conflict_first() {
        let directory = tempfile::tempdir().unwrap();
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let mut invalid_scope = attempt();
        invalid_scope.scope = "workspace".into();
        assert!(matches!(
            store.request_explicit(invalid_scope),
            Err(ApprovalError::Invalid(_))
        ));

        let request = store.request(attempt()).unwrap().0;
        assert!(matches!(
            store.decide(&request.id, "workspace", false, owner_decision()),
            Err(ApprovalError::Invalid(_))
        ));
        store
            .decide(&request.id, "thread", false, owner_decision())
            .unwrap();
        assert_eq!(
            store.decide(&request.id, "workspace", true, owner_decision()),
            Err(ApprovalError::Settled)
        );
    }

    #[test]
    fn session_resolution_binding_is_persisted_separately_from_request_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let workspace = directory.path().to_path_buf();
        let attempt = ApprovalAttempt {
            owning_thread: None,
            requester: "terminal:grant-1".into(),
            capability: "sessions.resolve".into(),
            target: "codex:session-1".into(),
            scope: format!("workspace:{}", workspace.display()),
            reason: "Resolve one session.".into(),
        };
        let request = store.request(attempt).unwrap().0;
        let binding = SessionApprovalBinding::Resolved {
            connector: "codex".into(),
            session_id: "session-1".into(),
            canonical_workspace: workspace,
            metadata: Some(SessionApprovalMetadata {
                title: Some("Private adapter title".into()),
                updated_at: Some("2026-01-02T03:04:05Z".into()),
            }),
        };
        store
            .decide_with_session_binding(
                &request.id,
                &request.scope,
                true,
                owner_decision(),
                Some(binding.clone()),
            )
            .unwrap();
        let public_request =
            serde_json::to_value(store.request_record(&request.id).unwrap()).unwrap();
        assert!(public_request.get("session_binding").is_none());
        assert_eq!(store.session_binding(&request.id), Some(binding.clone()));

        let reloaded = ApprovalStore::load(&path).unwrap();
        assert_eq!(reloaded.session_binding(&request.id), Some(binding));
    }

    #[test]
    fn destination_scopes_are_canonical_and_separate_create_and_move_bindings() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let first = fs::canonicalize(first).unwrap();
        let second = fs::canonicalize(second).unwrap();
        let first_scope = format!("workspace:{}", first.to_str().unwrap());
        let second_scope = format!("workspace:{}", second.to_str().unwrap());
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();

        let mut create_a = attempt();
        create_a.capability = "threads.create".into();
        create_a.scope.clone_from(&first_scope);
        let request_a = store.request(create_a.clone()).unwrap().0;
        store
            .decide(&request_a.id, &first_scope, false, owner_decision())
            .unwrap();

        let mut create_b = create_a.clone();
        create_b.scope.clone_from(&second_scope);
        assert!(store.request(create_b).unwrap().1);

        let mut move_a = attempt();
        move_a.capability = "workspace.set".into();
        move_a.scope.clone_from(&first_scope);
        let move_request = store.request(move_a.clone()).unwrap().0;
        store
            .decide(&move_request.id, &first_scope, true, owner_decision())
            .unwrap();
        assert!(store.allows(&move_a));
        let mut move_b = move_a;
        move_b.scope.clone_from(&second_scope);
        assert!(!store.allows(&move_b));
        assert!(store.request(move_b).unwrap().1);

        for capability in ["threads.create", "workspace.set"] {
            let missing = format!("workspace:{}", directory.path().join("missing").display());
            for invalid in [
                "thread",
                "workspace:",
                "workspace:relative",
                "workspace:/tmp/../tmp",
                missing.as_str(),
            ] {
                let mut attempt = attempt();
                attempt.capability = capability.into();
                attempt.scope = invalid.into();
                assert!(matches!(
                    store.request_explicit(attempt),
                    Err(ApprovalError::Invalid(_))
                ));
            }
        }
    }

    #[test]
    fn deduplicating_reads_do_not_write_and_deleted_targets_invalidate_grants() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let original = store.request(attempt()).unwrap().0;
        let before = fs::read(&path).unwrap();
        let mut changed_reason = attempt();
        changed_reason.reason = "Another reason for the same binding.".into();
        let reused = store.request(changed_reason).unwrap();
        assert!(!reused.1);
        assert_eq!(reused.0.id, original.id);
        assert_eq!(fs::read(&path).unwrap(), before);

        let (_, grant) = store
            .decide(&original.id, "thread", true, owner_decision())
            .unwrap();
        let grant = grant.unwrap();
        assert_eq!(store.invalidate_target(ThreadId::new(20)).unwrap(), 1);
        let invalidated = store.grant(&grant.id).unwrap();
        assert_eq!(invalidated.status, ApprovalGrantStatus::Invalidated);
        assert!(invalidated.ended_at.is_some());
        assert_eq!(
            store.request_record(&original.id).unwrap().grant_status,
            Some(ApprovalGrantStatus::Invalidated)
        );
        assert_eq!(
            store.events().last().unwrap().event,
            ApprovalEventKind::Invalidated
        );
        let fresh = store.request(attempt()).unwrap();
        assert!(fresh.1);
        assert_ne!(fresh.0.id, original.id);
    }
}

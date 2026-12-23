//! Persisted approval requests, exact-scope grants, and their audit history.

use super::catalog::BindingShape;
use crate::domain::{SessionIdentity, ThreadId, TurnId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const APPROVALS_VERSION: u32 = 1;

/// Capabilities whose exact grant applies only to the chat's effective ACP
/// session at approval time. A change of that session ends the grant.
const LIVE_SESSION_CAPABILITIES: [&str; 3] =
    ["session.options", "session.configure", "sessions.reconnect"];

pub(crate) fn live_session_capability(capability: &str) -> bool {
    LIVE_SESSION_CAPABILITIES.contains(&capability)
}

/// What the chat holds for a live-session target when a decision is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiveSessionState {
    /// The chat does not hold the target. Its deletion settlement owns it.
    Absent,
    /// The chat holds the target without a bound session.
    Unbound,
    Bound(SessionIdentity),
}

/// Actor recorded for a grant that ended because its session changed.
const SESSION_CHANGED_ACTOR: &str = "system:session_binding_changed";

/// Capability used by one native ACP `session/request_permission` prompt.
/// It is intentionally not an API route, so an approved record never becomes
/// standing authority for a later adapter request.
pub(crate) const NATIVE_PERMISSION_CAPABILITY: &str = "acp.permission";

/// One trusted choice offered by the adapter in a native permission request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AdapterPermissionChoice {
    pub option_id: String,
    pub name: String,
    pub kind: AdapterPermissionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AdapterPermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Unknown,
}

impl AdapterPermissionKind {
    #[must_use]
    pub(crate) fn is_allow(self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowAlways)
    }

    #[must_use]
    pub(crate) fn is_reject(self) -> bool {
        matches!(self, Self::RejectOnce | Self::RejectAlways)
    }
}

/// Private durable binding for one live native ACP permission request. The
/// public request carries only the thread and scope; the adapter session,
/// turn, worker request and offered choices stay exact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AdapterPermissionBinding {
    pub thread: ThreadId,
    pub turn: TurnId,
    pub generation: u64,
    pub session: SessionIdentity,
    pub worker: u64,
    pub local_id: u64,
    pub options: Vec<AdapterPermissionChoice>,
}

/// An owner decision for a native adapter permission. CLI approve/deny let
/// the store choose from the trusted offered choices; desktop selections name
/// an offered option exactly, and cancel returns ACP cancellation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AdapterPermissionDecision {
    Approve,
    Deny,
    Select(String),
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AdapterPermissionPlan {
    pub approve: bool,
    pub outcome: Option<String>,
    pub binding: AdapterPermissionBinding,
}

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
    /// Checks the fields, then the binding against the shape its capability
    /// declares. A destination must exist now as a canonical directory on this host.
    pub fn validate(&self) -> Result<(), ApprovalError> {
        self.validate_fields()?;
        validate_binding(self, true)
    }

    /// Checks only that every field is present. Stored records use this check
    /// so that historical bindings stay readable.
    fn validate_fields(&self) -> Result<(), ApprovalError> {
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
        Ok(())
    }
}

/// The scope name a binding uses; every workspace destination is `workspace`.
fn scope_kind(scope: &str) -> &str {
    if scope == "workspace" || scope.starts_with("workspace:") {
        "workspace"
    } else {
        scope
    }
}

/// Checks a binding against the shapes its capability declares. With `inspect`
/// set, a destination must also exist as a canonical directory now. Without it,
/// only the lexical form is checked, so stored grants can be matched without
/// touching the filesystem.
fn validate_binding(attempt: &ApprovalAttempt, inspect: bool) -> Result<(), ApprovalError> {
    let shapes = super::catalog::binding_shapes(&attempt.capability);
    if shapes.is_empty() {
        return Err(ApprovalError::Invalid(format!(
            "approval capability {} is not supported",
            attempt.capability
        )));
    }
    let kind = scope_kind(&attempt.scope);
    let Some(shape) = shapes
        .iter()
        .copied()
        .find(|shape| shape.scope_kind() == kind)
    else {
        let allowed = shapes
            .iter()
            .map(|shape| shape.scope_kind())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ApprovalError::Invalid(format!(
            "scope {} is not allowed for {}; allowed scope: {allowed}",
            attempt.scope, attempt.capability
        )));
    };
    let capability = attempt.capability.as_str();
    let target = attempt.target.as_str();
    match shape {
        BindingShape::Thread => validate_thread_target(target),
        BindingShape::Profile if target == "profile" => Ok(()),
        BindingShape::Profile => Err(ApprovalError::Invalid(format!(
            "target must be profile for {capability}"
        ))),
        BindingShape::Skill => {
            if crate::skills::normalize_skill_name(target).as_deref() == Ok(target) {
                Ok(())
            } else {
                Err(ApprovalError::Invalid(
                    "target must be an exact normalized skill name".into(),
                ))
            }
        }
        BindingShape::ProfileScript | BindingShape::WorkspaceScript => {
            if shape == BindingShape::WorkspaceScript {
                validate_destination(capability, &attempt.scope, inspect)?;
            }
            if target == "scripts" || (valid_resource_key(target) && target.starts_with("script:"))
            {
                Ok(())
            } else {
                Err(ApprovalError::Invalid(
                    "target must identify a script or script listing".into(),
                ))
            }
        }
        BindingShape::Team => match team_members(target) {
            Some(_) => Ok(()),
            None => Err(ApprovalError::Invalid(
                "target must list at least two thread IDs in ascending order, such as 12,13".into(),
            )),
        },
        BindingShape::Agent => {
            if valid_resource_key(target) {
                Ok(())
            } else {
                Err(ApprovalError::Invalid(
                    "target must be a non-empty resource key".into(),
                ))
            }
        }
        BindingShape::Session => {
            validate_destination(capability, &attempt.scope, false)?;
            if valid_resource_key(target) {
                Ok(())
            } else {
                Err(ApprovalError::Invalid(
                    "session target must be a non-empty resource key".into(),
                ))
            }
        }
        BindingShape::MoveThread => {
            validate_destination(capability, &attempt.scope, inspect)?;
            validate_thread_target(target)
        }
        BindingShape::CreateInWorkspace => {
            validate_destination(capability, &attempt.scope, inspect)?;
            // An unbound credential creates against the profile; a chat-bound
            // caller creates against its own thread.
            let expected = attempt
                .owning_thread
                .map_or_else(|| "profile".to_owned(), |thread| thread.get().to_string());
            if target == expected {
                Ok(())
            } else {
                Err(ApprovalError::Invalid(format!(
                    "target must be {expected} for {capability}"
                )))
            }
        }
    }
}

fn validate_destination(capability: &str, scope: &str, inspect: bool) -> Result<(), ApprovalError> {
    let destination = scope.strip_prefix("workspace:").ok_or_else(|| {
        ApprovalError::Invalid(format!(
            "scope for {capability} must be workspace:<canonical absolute path>"
        ))
    })?;
    let path = Path::new(destination);
    let lexical_matches = lexical_absolute_path(path)
        .as_deref()
        .and_then(Path::to_str)
        == Some(destination);
    if !lexical_matches {
        return Err(ApprovalError::Invalid(format!(
            "scope for {capability} must use a canonical absolute workspace path"
        )));
    }
    if inspect {
        let canonical = path.canonicalize().map_err(|_| {
            ApprovalError::Invalid(format!(
                "scope for {capability} must name an existing canonical workspace directory"
            ))
        })?;
        if !canonical.is_dir() {
            return Err(ApprovalError::Invalid(format!(
                "scope for {capability} must name an existing canonical workspace directory"
            )));
        }
        if canonical.to_str() != Some(destination) {
            return Err(ApprovalError::Invalid(format!(
                "scope for {capability} must use a canonical absolute workspace path"
            )));
        }
    }
    Ok(())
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

/// The members a team target names.
pub(crate) fn team_members(target: &str) -> Option<Vec<ThreadId>> {
    if !valid_resource_key(target) {
        return None;
    }
    let members = target
        .split(',')
        .map(|id| {
            validate_thread_target(id).ok()?;
            id.parse().ok().map(ThreadId::new)
        })
        .collect::<Option<Vec<_>>>()?;
    (members.len() > 1 && members.windows(2).all(|pair| pair[0] < pair[1])).then_some(members)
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
    InvalidState(String),
    NotFound,
    WrongScope,
    Settled,
    PermissionDenied,
    Storage(String),
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::InvalidState(message) | Self::Storage(message) => {
                formatter.write_str(message)
            }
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
    /// Private effective-session identity captured with each live-session
    /// approval, keyed by request ID. Legacy approvals have no entry.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    live_sessions: BTreeMap<String, SessionIdentity>,
    /// Chat deletions written before their chat commit. Settlement removes
    /// each record after invalidating the grants of targets the chat lost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_deletions: Vec<PendingTargetDeletion>,
    /// Private exact bindings for native ACP permission requests, keyed by
    /// request ID. They never appear in public request, grant or audit rows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    adapter_permissions: BTreeMap<String, AdapterPermissionBinding>,
}

impl Default for ApprovalFile {
    fn default() -> Self {
        Self {
            version: APPROVALS_VERSION,
            requests: Vec::new(),
            grants: Vec::new(),
            events: Vec::new(),
            session_bindings: BTreeMap::new(),
            live_sessions: BTreeMap::new(),
            pending_deletions: Vec::new(),
            adapter_permissions: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingTargetDeletion {
    targets: Vec<String>,
}

#[derive(Clone)]
struct ApprovalStoreInner {
    path: PathBuf,
    file: ApprovalFile,
    /// Targets the chat no longer holds whose pending invalidation failed to
    /// persist. Their grants stop authorizing until settlement succeeds.
    unsettled: BTreeSet<String>,
    /// Live-session grants whose session change could not be persisted. They
    /// stop authorizing and report `store_error` until settlement succeeds.
    fenced: BTreeSet<String>,
}

const TARGET_DELETED_ACTOR: &str = "system:target_deleted";

/// Reported for an exact grant held back by an unsettled deletion. It names no
/// target, so callers cannot learn from it whether the target existed.
const UNSETTLED_DELETION_MESSAGE: &str =
    "approval finalization for a deleted chat is pending; retry after the profile store recovers";

/// Reported when an active grant does not pair with its approval request.
const UNVERIFIED_GRANT_MESSAGE: &str =
    "the grant does not pair with its approval request; the records are unchanged";

/// Reported for a live-session grant whose session change is not yet recorded.
const UNSETTLED_SESSION_MESSAGE: &str = "approval finalization for a changed chat session is pending; retry after the profile store recovers";

fn target_grant_scope(scope: &str) -> bool {
    scope == "thread" || scope.starts_with("workspace:")
}

fn target_strings(targets: &[ThreadId]) -> Vec<String> {
    targets
        .iter()
        .map(|target| target.get().to_string())
        .collect()
}

/// A grant and its request agree on the approved state, the grant state, every
/// bound field and both back-links. Anything else is not an exact authority.
fn grant_matches_request(grant: &ApprovalGrant, request: &ApprovalRequest) -> bool {
    request.status == ApprovalStatus::Approved
        && request.grant_status == Some(grant.status)
        && request.grant_id.as_deref() == Some(grant.id.as_str())
        && grant.request_id == request.id
        && grant.requester == request.requester
        && grant.capability == request.capability
        && grant.target == request.target
        && grant.scope == request.scope
}

/// The index of the request a grant verifiably pairs with. A mismatched or
/// orphan grant has none.
fn verified_request_index(file: &ApprovalFile, grant: &ApprovalGrant) -> Option<usize> {
    file.requests
        .iter()
        .position(|request| grant_matches_request(grant, request))
}

fn verified_request<'a>(
    file: &'a ApprovalFile,
    grant: &ApprovalGrant,
) -> Option<&'a ApprovalRequest> {
    verified_request_index(file, grant).map(|index| &file.requests[index])
}

/// Active live-session grants whose captured session `current` no longer
/// reports, as indexes into `file.grants`. Only verified pairs count, so a
/// contradictory or mismatched row neither changes nor fences.
fn ending_live_sessions(
    file: &ApprovalFile,
    current: &impl Fn(ThreadId) -> LiveSessionState,
) -> Vec<usize> {
    file.grants
        .iter()
        .enumerate()
        .filter(|(_, grant)| {
            grant.status == ApprovalGrantStatus::Active
                && live_session_capability(&grant.capability)
        })
        .filter_map(|(index, grant)| {
            let thread = grant
                .target
                .parse::<u64>()
                .ok()
                .filter(|id| *id != 0)
                .map(ThreadId::new)?;
            let request = file
                .requests
                .iter()
                .find(|request| request.id == grant.request_id)?;
            if !grant_matches_request(grant, request) {
                return None;
            }
            let state = current(thread);
            if state == LiveSessionState::Absent {
                return None;
            }
            let holds = match (&state, file.live_sessions.get(&grant.request_id)) {
                (LiveSessionState::Bound(identity), Some(bound)) => identity == bound,
                _ => false,
            };
            (!holds).then_some(index)
        })
        .collect()
}

/// Whether `grant` is a verified active pair that covers `attempt`. A
/// live-session grant also needs the captured session to be the current one.
fn grant_authorizes(
    file: &ApprovalFile,
    grant: &ApprovalGrant,
    attempt: &ApprovalAttempt,
    session: &LiveSessionState,
) -> bool {
    let Some(request) = file
        .requests
        .iter()
        .find(|request| request.id == grant.request_id)
    else {
        return false;
    };
    if !grant.allows(request, attempt) || !grant_matches_request(grant, request) {
        return false;
    }
    if live_session_capability(&request.capability) {
        let LiveSessionState::Bound(current) = session else {
            return false;
        };
        return file.live_sessions.get(&request.id) == Some(current);
    }
    true
}

/// The index of the pending request a decision may settle. Every refusal is
/// decided here, before anything is written.
fn pending_decision(
    file: &ApprovalFile,
    request_id: &str,
    scope: &str,
    approve: bool,
    user: &str,
    live_session_bound: bool,
) -> Result<usize, ApprovalError> {
    if user.trim().is_empty() {
        return Err(ApprovalError::PermissionDenied);
    }
    let index = file
        .requests
        .iter()
        .position(|request| request.id == request_id)
        .ok_or(ApprovalError::NotFound)?;
    let request = &file.requests[index];
    // A settled decision always conflicts, even if its supplied scope is invalid.
    if request.status != ApprovalStatus::Pending {
        return Err(ApprovalError::Settled);
    }
    // The stored binding and the supplied scope must both satisfy the
    // current shape, so an under-bound pending record cannot become authority.
    ApprovalAttempt {
        scope: scope.to_owned(),
        ..request.as_attempt()
    }
    .validate()?;
    if request.scope != scope {
        return Err(ApprovalError::WrongScope);
    }
    // Agents cannot reach this method through the API; retain this check as
    // defense in depth if caller routing changes later.
    if request.requester == user {
        return Err(ApprovalError::PermissionDenied);
    }
    if approve && live_session_capability(&request.capability) && !live_session_bound {
        return Err(ApprovalError::InvalidState(
            "the target chat has no bound session; the approval request is unchanged".into(),
        ));
    }
    Ok(index)
}

fn validate_adapter_binding(
    attempt: &ApprovalAttempt,
    binding: &AdapterPermissionBinding,
) -> Result<(), ApprovalError> {
    if attempt.capability != NATIVE_PERMISSION_CAPABILITY {
        return Err(ApprovalError::InvalidState(
            "the approval request is not a native adapter permission".into(),
        ));
    }
    if attempt.owning_thread != Some(binding.thread)
        || attempt.target != binding.thread.get().to_string()
        || attempt.scope != "thread"
    {
        return Err(ApprovalError::InvalidState(
            "the native adapter permission target does not match its binding".into(),
        ));
    }
    if binding.session.session_id.trim().is_empty() {
        return Err(ApprovalError::InvalidState(
            "the native adapter permission session binding is invalid".into(),
        ));
    }
    if binding.options.is_empty() {
        return Err(ApprovalError::Invalid(
            "a native adapter permission must offer at least one choice".into(),
        ));
    }
    let mut ids = BTreeSet::new();
    for option in &binding.options {
        if option.option_id.trim().is_empty() || !ids.insert(option.option_id.as_str()) {
            return Err(ApprovalError::Invalid(
                "native adapter permission options must have unique non-empty IDs".into(),
            ));
        }
    }
    Ok(())
}

fn adapter_permission_plan(
    file: &ApprovalFile,
    request_id: &str,
    scope: &str,
    decision: AdapterPermissionDecision,
    user: &str,
) -> Result<(usize, AdapterPermissionPlan), ApprovalError> {
    let index = pending_decision(file, request_id, scope, false, user, false)?;
    let request = &file.requests[index];
    if request.capability != NATIVE_PERMISSION_CAPABILITY {
        return Err(ApprovalError::InvalidState(
            "the approval request is not a native adapter permission".into(),
        ));
    }
    let binding = file
        .adapter_permissions
        .get(request_id)
        .cloned()
        .ok_or_else(|| {
            ApprovalError::InvalidState("the native adapter permission binding is missing".into())
        })?;
    validate_adapter_binding(&request.as_attempt(), &binding)?;
    let allow_option = || {
        binding
            .options
            .iter()
            .find(|option| option.kind == AdapterPermissionKind::AllowOnce)
    };
    let reject_option = || {
        binding
            .options
            .iter()
            .find(|option| option.kind == AdapterPermissionKind::RejectOnce)
    };
    let (approve, outcome) = match decision {
        AdapterPermissionDecision::Approve => {
            let option = allow_option().ok_or_else(|| {
                ApprovalError::InvalidState(
                    "the adapter request offers no one-time allow choice; select an offered choice explicitly".into(),
                )
            })?;
            (true, Some(option.option_id.clone()))
        }
        AdapterPermissionDecision::Deny => (
            false,
            reject_option().map(|option| option.option_id.clone()),
        ),
        AdapterPermissionDecision::Cancel => (false, None),
        AdapterPermissionDecision::Select(option_id) => {
            let option = binding
                .options
                .iter()
                .find(|option| option.option_id == option_id)
                .ok_or_else(|| {
                    ApprovalError::InvalidState(
                        "the selected outcome was not offered by the adapter".into(),
                    )
                })?;
            if option.kind.is_allow() {
                (true, Some(option.option_id.clone()))
            } else if option.kind.is_reject() {
                (false, Some(option.option_id.clone()))
            } else {
                return Err(ApprovalError::InvalidState(
                    "the selected adapter outcome has no allow or reject kind".into(),
                ));
            }
        }
    };
    Ok((
        index,
        AdapterPermissionPlan {
            approve,
            outcome,
            binding,
        },
    ))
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
            unsettled: BTreeSet::new(),
            fenced: BTreeSet::new(),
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

    /// Registers one live native ACP permission prompt as a durable request.
    /// The exact adapter binding and offered choices stay private to the store.
    /// A past request ID can never become attached to a new worker's prompt.
    pub(crate) fn request_adapter_permission(
        &self,
        attempt: ApprovalAttempt,
        binding: AdapterPermissionBinding,
    ) -> Result<ApprovalRequest, ApprovalError> {
        attempt.validate()?;
        validate_adapter_binding(&attempt, &binding)?;
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let previous = inner.file.clone();
        let created_at = super::grants::unix_now();
        let id = format!(
            "approval-{}",
            super::grants::random_token(12, "approval ID").map_err(ApprovalError::Storage)?
        );
        let request = ApprovalRequest::from_attempt(id, &attempt, created_at);
        inner.file.requests.push(request.clone());
        inner
            .file
            .adapter_permissions
            .insert(request.id.clone(), binding);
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
        Ok(request)
    }

    /// Validates an owner decision for a native adapter permission without
    /// writing, so the caller can match it to the live adapter request first.
    pub(crate) fn check_adapter_permission(
        &self,
        request_id: &str,
        scope: &str,
        decision: AdapterPermissionDecision,
        user: &str,
    ) -> Result<AdapterPermissionPlan, ApprovalError> {
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let (_, plan) = adapter_permission_plan(&inner.file, request_id, scope, decision, user)?;
        Ok(plan)
    }

    /// Settles a native adapter permission, choosing only a trusted offered
    /// outcome. A storage failure changes nothing and returns no adapter
    /// outcome, so the caller must not answer the adapter.
    pub(crate) fn decide_adapter_permission(
        &self,
        request_id: &str,
        scope: &str,
        decision: AdapterPermissionDecision,
        user: &str,
    ) -> Result<(ApprovalRequest, Option<ApprovalGrant>, Option<String>), ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let (index, plan) =
            adapter_permission_plan(&inner.file, request_id, scope, decision, user)?;
        let mut request = inner.file.requests[index].clone();
        let previous = inner.file.clone();
        let timestamp = super::grants::unix_now();
        request.decided_at = Some(timestamp);
        let grant = if plan.approve {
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
            Some(grant)
        } else {
            request.status = ApprovalStatus::Denied;
            None
        };
        inner.file.requests[index] = request.clone();
        append_event(
            &mut inner.file,
            &request,
            if plan.approve {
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
        Ok((request, grant, plan.outcome))
    }

    pub fn decide(
        &self,
        request_id: &str,
        scope: &str,
        approve: bool,
        user: &str,
    ) -> Result<(ApprovalRequest, Option<ApprovalGrant>), ApprovalError> {
        self.decide_with_bindings(request_id, scope, approve, user, None, None)
    }

    /// Runs the checks a decision makes before it writes. The owner path calls
    /// this before a chat write, so a refused decision writes nothing.
    pub(crate) fn check_decision(
        &self,
        request_id: &str,
        scope: &str,
        approve: bool,
        user: &str,
        live_session_bound: bool,
    ) -> Result<(), ApprovalError> {
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        pending_decision(
            &inner.file,
            request_id,
            scope,
            approve,
            user,
            live_session_bound,
        )
        .map(|_| ())
    }

    /// `live_session` is the chat's effective session when the owner decides.
    /// A live-session approval without one is refused and leaves the request
    /// pending, so the grant never exists without a bound session.
    pub(crate) fn decide_with_bindings(
        &self,
        request_id: &str,
        scope: &str,
        approve: bool,
        user: &str,
        session_binding: Option<SessionApprovalBinding>,
        live_session: Option<SessionIdentity>,
    ) -> Result<(ApprovalRequest, Option<ApprovalGrant>), ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let index = pending_decision(
            &inner.file,
            request_id,
            scope,
            approve,
            user,
            live_session.is_some(),
        )?;
        if inner.file.requests[index].capability == NATIVE_PERMISSION_CAPABILITY {
            return Err(ApprovalError::InvalidState(
                "a native adapter permission must be resolved through its live request".into(),
            ));
        }
        let mut request = inner.file.requests[index].clone();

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
            if live_session_capability(&request.capability)
                && let Some(identity) = live_session
            {
                inner
                    .file
                    .live_sessions
                    .insert(request.id.clone(), identity);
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
    /// Only a verified request/grant pair ends; a damaged active row is refused.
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
        let Some(request_index) =
            verified_request_index(&inner.file, &inner.file.grants[grant_index])
        else {
            return Err(ApprovalError::InvalidState(UNVERIFIED_GRANT_MESSAGE.into()));
        };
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
        let Some(request_index) = verified_request_index(&inner.file, &grant) else {
            return Err(ApprovalError::InvalidState(UNVERIFIED_GRANT_MESSAGE.into()));
        };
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

    /// Whether a verified active grant is bound to one of the chats, so deleting
    /// them must use the recoverable path. Damaged rows never need the journal.
    pub(crate) fn has_active_target_grants(&self, targets: &[ThreadId]) -> bool {
        let targets = target_strings(targets);
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        inner.file.grants.iter().any(|grant| {
            grant.status == ApprovalGrantStatus::Active
                && targets.contains(&grant.target)
                && target_grant_scope(&grant.scope)
                && verified_request(&inner.file, grant).is_some()
        })
    }

    /// Records a chat deletion before its chat commit. Grants stay active until
    /// `settle_pending_deletions` runs after the commit, so a failed or
    /// interrupted deletion leaves them untouched.
    pub(crate) fn prepare_target_deletion(
        &self,
        targets: &[ThreadId],
    ) -> Result<Vec<String>, ApprovalError> {
        let targets = target_strings(targets);
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if inner
            .file
            .pending_deletions
            .iter()
            .any(|pending| pending.targets == targets)
        {
            return Ok(targets);
        }
        let previous = inner.file.clone();
        inner.file.pending_deletions.push(PendingTargetDeletion {
            targets: targets.clone(),
        });
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok(targets)
    }

    /// Removes a record whose chat commit did not happen. No grant or audit
    /// event changed, so there is nothing to restore.
    pub(crate) fn cancel_target_deletion(&self, targets: &[String]) -> Result<(), ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if !inner
            .file
            .pending_deletions
            .iter()
            .any(|pending| pending.targets == targets)
        {
            return Ok(());
        }
        let previous = inner.file.clone();
        inner
            .file
            .pending_deletions
            .retain(|pending| pending.targets != targets);
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            return Err(ApprovalError::Storage(error));
        }
        Ok(())
    }

    /// Finishes pending chat deletions against the chat as it now stands. Active
    /// grants of targets that `chat_holds` reports absent are invalidated with
    /// one event each. Every record is cleared in the same write, so a repeat
    /// after success does nothing. A failed write keeps the records and blocks
    /// the affected grants in this process until a later call succeeds.
    pub(crate) fn settle_pending_deletions(
        &self,
        chat_holds: impl Fn(&str) -> bool,
    ) -> Result<(), ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if inner.file.pending_deletions.is_empty() {
            return Ok(());
        }
        let removed: BTreeSet<String> = inner
            .file
            .pending_deletions
            .iter()
            .flat_map(|pending| pending.targets.iter())
            .filter(|target| !chat_holds(target))
            .cloned()
            .collect();
        let timestamp = super::grants::unix_now();
        let previous = inner.file.clone();
        // Only verified pairs end. A damaged row stays as it is and cannot hold
        // the journal open.
        let selected: Vec<usize> = inner
            .file
            .grants
            .iter()
            .enumerate()
            .filter(|(_, grant)| {
                grant.status == ApprovalGrantStatus::Active
                    && removed.contains(&grant.target)
                    && target_grant_scope(&grant.scope)
                    && verified_request(&inner.file, grant).is_some()
            })
            .map(|(index, _)| index)
            .collect();
        let mut affected = Vec::with_capacity(selected.len());
        for index in selected {
            let grant = &mut inner.file.grants[index];
            grant.status = ApprovalGrantStatus::Invalidated;
            grant.ended_at = Some(timestamp);
            affected.push((grant.request_id.clone(), grant.id.clone()));
        }
        for (request_id, grant_id) in affected {
            let Some(request_index) = inner
                .file
                .requests
                .iter()
                .position(|request| request.id == request_id)
            else {
                inner.file = previous;
                return Err(ApprovalError::NotFound);
            };
            inner.file.requests[request_index].grant_status =
                Some(ApprovalGrantStatus::Invalidated);
            let request = inner.file.requests[request_index].clone();
            append_event(
                &mut inner.file,
                &request,
                ApprovalEventKind::Invalidated,
                timestamp,
                TARGET_DELETED_ACTOR.into(),
                Some(grant_id),
            );
        }
        inner.file.pending_deletions.clear();
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            inner.unsettled.extend(removed);
            return Err(ApprovalError::Storage(error));
        }
        for target in &removed {
            inner.unsettled.remove(target);
        }
        Ok(())
    }

    /// Whether a verified active grant covers `attempt`, without a live session.
    /// Live-session bindings never match here, so they need `allows_with_session`.
    #[must_use]
    pub fn allows(&self, attempt: &ApprovalAttempt) -> bool {
        self.allows_with_session(attempt, &LiveSessionState::Absent)
    }

    /// Whether a verified active grant covers `attempt`. A live-session grant
    /// also needs `session` to be the captured effective session.
    pub(crate) fn allows_with_session(
        &self,
        attempt: &ApprovalAttempt,
        session: &LiveSessionState,
    ) -> bool {
        // Historical grants never authorize a binding the current shapes reject.
        if validate_binding(attempt, false).is_err() {
            return false;
        }
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        inner.file.grants.iter().any(|grant| {
            !inner.unsettled.contains(&grant.target)
                && !inner.fenced.contains(&grant.id)
                && grant_authorizes(&inner.file, grant, attempt, session)
        })
    }

    /// Fails while an active grant that `attempt` names belongs to a target
    /// whose deletion has not settled, or to a session change that could not
    /// be recorded. Every exact-grant path runs this before it reads the
    /// binding's request record, because that record still reads `active`.
    pub(crate) fn ensure_settled(&self, attempt: &ApprovalAttempt) -> Result<(), ApprovalError> {
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let names_grant = |grant: &ApprovalGrant| {
            verified_request(&inner.file, grant)
                .is_some_and(|request| grant.allows(request, attempt))
        };
        if inner
            .file
            .grants
            .iter()
            .any(|grant| inner.unsettled.contains(&grant.target) && names_grant(grant))
        {
            return Err(ApprovalError::Storage(UNSETTLED_DELETION_MESSAGE.into()));
        }
        if inner
            .file
            .grants
            .iter()
            .any(|grant| inner.fenced.contains(&grant.id) && names_grant(grant))
        {
            return Err(ApprovalError::Storage(UNSETTLED_SESSION_MESSAGE.into()));
        }
        Ok(())
    }

    /// False for an approved record whose grant row, grant state or back-link
    /// disagrees with it. Such a record stays readable for audit and confers
    /// no authority.
    #[must_use]
    pub(crate) fn approved_record_is_consistent(&self, request: &ApprovalRequest) -> bool {
        if request.status != ApprovalStatus::Approved {
            return true;
        }
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let Some(grant_id) = request.grant_id.as_deref() else {
            return false;
        };
        inner
            .file
            .grants
            .iter()
            .find(|grant| grant.id == grant_id)
            .is_some_and(|grant| grant_matches_request(grant, request))
    }

    /// Ends each active live-session grant whose captured session is not the
    /// chat's current effective session, with one audit event per grant and a
    /// single write. Grants on absent targets are left to deletion settlement.
    /// A failed write fences the affected grants until a later call succeeds.
    pub(crate) fn settle_live_sessions(
        &self,
        current: impl Fn(ThreadId) -> LiveSessionState,
    ) -> Result<(), ApprovalError> {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let ending = ending_live_sessions(&inner.file, &current);
        if ending.is_empty() {
            inner.fenced.clear();
            return Ok(());
        }

        let ending_ids: Vec<String> = ending
            .iter()
            .map(|index| inner.file.grants[*index].id.clone())
            .collect();
        let previous = inner.file.clone();
        let timestamp = super::grants::unix_now();
        for index in ending {
            let grant = &mut inner.file.grants[index];
            grant.status = ApprovalGrantStatus::Invalidated;
            grant.ended_at = Some(timestamp);
            let (request_id, grant_id) = (grant.request_id.clone(), grant.id.clone());
            if let Some(request_index) = inner
                .file
                .requests
                .iter()
                .position(|request| request.id == request_id)
            {
                inner.file.requests[request_index].grant_status =
                    Some(ApprovalGrantStatus::Invalidated);
                let request = inner.file.requests[request_index].clone();
                append_event(
                    &mut inner.file,
                    &request,
                    ApprovalEventKind::Invalidated,
                    timestamp,
                    SESSION_CHANGED_ACTOR.into(),
                    Some(grant_id),
                );
            }
        }
        if let Err(error) = persist(&inner.path, &inner.file) {
            inner.file = previous;
            inner.fenced.extend(ending_ids);
            return Err(ApprovalError::Storage(error));
        }
        inner.fenced.clear();
        Ok(())
    }

    /// Whether settlement would end a live-session grant under `current`. The
    /// chat writes its session change before any grant ends.
    pub(crate) fn session_change_pending(
        &self,
        current: impl Fn(ThreadId) -> LiveSessionState,
    ) -> bool {
        let inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        !ending_live_sessions(&inner.file, &current).is_empty()
    }

    /// Fences the live-session grants that `current` would end, until a later
    /// settlement commits or the chat no longer disagrees with them.
    pub(crate) fn fence_session_changes(&self, current: impl Fn(ThreadId) -> LiveSessionState) {
        let mut inner = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let ids: Vec<String> = ending_live_sessions(&inner.file, &current)
            .into_iter()
            .map(|index| inner.file.grants[index].id.clone())
            .collect();
        inner.fenced.extend(ids);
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
        // Shape and destination checks belong to new and decided bindings. A
        // stored record stays readable even when its binding is historical.
        request.as_attempt().validate_fields().map_err(|error| {
            format!(
                "invalid approval {} in {}: {error}",
                request.id,
                path.display()
            )
        })?;
    }
    let mut grant_ids = std::collections::BTreeSet::new();
    for grant in &file.grants {
        // A grant without its request stays readable for audit and confers no
        // authority, because authority needs the verified pair.
        if grant.id.trim().is_empty() || !grant_ids.insert(grant.id.as_str()) {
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
    use serde_json::{Value, json};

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
            .decide_with_bindings(
                &request.id,
                &request.scope,
                true,
                owner_decision(),
                Some(binding.clone()),
                None,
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
        // A chat-bound create names the caller's own chat as its target.
        create_a.target = "10".into();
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

    #[cfg(unix)]
    #[test]
    fn unsettled_deletion_fails_closed_only_for_the_holder_of_its_grant() {
        use std::os::unix::fs::PermissionsExt;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        fs::create_dir_all(&root).unwrap();
        let directory = tempfile::tempdir_in(root).unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let (request, _) = store.request(attempt()).unwrap();
        store
            .decide(&request.id, "thread", true, owner_decision())
            .unwrap();
        let holder = attempt();
        let mut stranger = attempt();
        stranger.requester = "codex".into();
        let mut other_target = attempt();
        other_target.target = "21".into();
        assert!(store.ensure_settled(&holder).is_ok());

        store.prepare_target_deletion(&[ThreadId::new(20)]).unwrap();
        let mode = fs::metadata(directory.path()).unwrap().permissions().mode();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let failed = store.settle_pending_deletions(|_| false);
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(mode)).unwrap();
        assert!(matches!(failed, Err(ApprovalError::Storage(_))));

        assert!(matches!(
            store.ensure_settled(&holder),
            Err(ApprovalError::Storage(_))
        ));
        assert!(!store.allows(&holder));
        assert!(
            store.request_for_binding(&holder).is_some_and(|request| {
                request.status == ApprovalStatus::Approved
                    && request.grant_status == Some(ApprovalGrantStatus::Active)
            }),
            "the record still reads active, which is why the gate must run first"
        );
        assert!(store.ensure_settled(&stranger).is_ok());
        assert!(store.ensure_settled(&other_target).is_ok());

        store
            .settle_pending_deletions(|target| target != "20")
            .unwrap();
        assert!(store.ensure_settled(&holder).is_ok());
        assert!(!store.allows(&holder));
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
        assert!(store.has_active_target_grants(&[ThreadId::new(20)]));
        store.prepare_target_deletion(&[ThreadId::new(20)]).unwrap();
        assert_eq!(
            store.grant(&grant.id).unwrap().status,
            ApprovalGrantStatus::Active
        );
        store
            .settle_pending_deletions(|target| target != "20")
            .unwrap();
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
    fn live_attempt(capability: &str, target: u64) -> ApprovalAttempt {
        ApprovalAttempt {
            owning_thread: Some(ThreadId::new(10)),
            requester: "opencode".into(),
            capability: capability.into(),
            target: target.to_string(),
            scope: "thread".into(),
            reason: "Use one live session.".into(),
        }
    }

    fn live_identity(binding: u64, session: &str) -> SessionIdentity {
        SessionIdentity {
            segment: crate::domain::SegmentId::new(7),
            binding,
            agent: crate::agents::AgentId::Codex,
            session_id: session.into(),
        }
    }

    fn bound(binding: u64, session: &str) -> LiveSessionState {
        LiveSessionState::Bound(live_identity(binding, session))
    }

    fn approve_live(
        store: &ApprovalStore,
        attempt: &ApprovalAttempt,
        session: Option<SessionIdentity>,
    ) -> Result<(ApprovalRequest, Option<ApprovalGrant>), ApprovalError> {
        let request = store.request(attempt.clone()).unwrap().0;
        store.decide_with_bindings(
            &request.id,
            &attempt.scope,
            true,
            owner_decision(),
            None,
            session,
        )
    }

    /// Rewrites the approval file on disk, for records no current writer makes.
    fn edit_file(path: &Path, edit: impl FnOnce(&mut Value)) {
        let mut value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        edit(&mut value);
        fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }

    fn event_count(store: &ApprovalStore, kind: ApprovalEventKind) -> usize {
        store
            .events()
            .iter()
            .filter(|event| event.event == kind)
            .count()
    }

    #[test]
    fn live_session_approval_without_a_bound_session_is_refused_and_stays_pending() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let attempt = live_attempt("session.options", 20);
        let request = store.request(attempt.clone()).unwrap().0;
        let before = fs::read(&path).unwrap();

        assert!(matches!(
            store.decide_with_bindings(&request.id, "thread", true, owner_decision(), None, None),
            Err(ApprovalError::InvalidState(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), before, "no partial decision");
        assert_eq!(
            store.request_record(&request.id).unwrap().status,
            ApprovalStatus::Pending
        );
        // Denial needs no session and still settles the request.
        store
            .decide_with_bindings(&request.id, "thread", false, owner_decision(), None, None)
            .unwrap();
        assert_eq!(
            store.request_record(&request.id).unwrap().status,
            ApprovalStatus::Denied
        );
    }

    #[test]
    fn live_session_grant_covers_only_the_session_it_captured_and_survives_reload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let attempt = live_attempt("session.configure", 20);
        let (_, grant) =
            approve_live(&store, &attempt, Some(live_identity(1, "session-a"))).unwrap();
        assert!(grant.is_some());

        let captured = bound(1, "session-a");
        assert!(store.allows_with_session(&attempt, &captured));
        assert!(!store.allows(&attempt), "no session never authorizes");
        for other in [
            LiveSessionState::Absent,
            LiveSessionState::Unbound,
            bound(2, "session-a"),
            bound(1, "session-b"),
        ] {
            assert!(!store.allows_with_session(&attempt, &other), "{other:?}");
        }
        let reloaded = ApprovalStore::load(&path).unwrap();
        assert!(reloaded.allows_with_session(&attempt, &captured));
        assert!(!reloaded.allows_with_session(&attempt, &bound(2, "session-a")));
    }

    #[test]
    fn session_change_ends_only_mismatched_live_grants_with_one_event_each() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let changed = live_attempt("session.options", 20);
        let steady = live_attempt("sessions.reconnect", 21);
        approve_live(&store, &changed, Some(live_identity(1, "session-a"))).unwrap();
        approve_live(&store, &steady, Some(live_identity(1, "session-b"))).unwrap();
        let current = |thread: ThreadId| match thread.get() {
            // The same wire session ID under a new binding is a replacement.
            20 => bound(2, "session-a"),
            _ => bound(1, "session-b"),
        };
        let events_before = store.events().len();

        store.settle_live_sessions(current).unwrap();
        let new_events = &store.events()[events_before..];
        assert_eq!(new_events.len(), 1);
        assert_eq!(new_events[0].event, ApprovalEventKind::Invalidated);
        assert_eq!(new_events[0].actor, SESSION_CHANGED_ACTOR);
        assert_eq!(new_events[0].target, "20");
        let changed_request = store.request_for_binding(&changed).unwrap();
        assert_eq!(
            changed_request.grant_status,
            Some(ApprovalGrantStatus::Invalidated)
        );
        let grant = store
            .grant(changed_request.grant_id.as_deref().unwrap())
            .unwrap();
        assert_eq!(grant.status, ApprovalGrantStatus::Invalidated);
        assert!(grant.ended_at.is_some());
        assert!(store.allows_with_session(&steady, &bound(1, "session-b")));

        // A repeated settlement records nothing further, and the old identity
        // never authorizes again.
        store.settle_live_sessions(current).unwrap();
        assert_eq!(store.events().len(), events_before + 1);
        assert!(!store.allows_with_session(&changed, &bound(2, "session-a")));
        assert!(!store.allows_with_session(&changed, &bound(1, "session-a")));
    }

    #[test]
    fn absent_targets_are_left_to_deletion_and_legacy_live_grants_end_on_settlement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let absent = live_attempt("session.options", 20);
        approve_live(&store, &absent, Some(live_identity(1, "session-a"))).unwrap();
        store
            .settle_live_sessions(|_| LiveSessionState::Absent)
            .unwrap();
        assert_eq!(
            store.request_for_binding(&absent).unwrap().grant_status,
            Some(ApprovalGrantStatus::Active)
        );

        // A grant with no captured binding is legacy and never attaches.
        let legacy = live_attempt("session.configure", 21);
        approve_live(&store, &legacy, Some(live_identity(1, "session-b"))).unwrap();
        edit_file(&path, |value| {
            value.as_object_mut().unwrap().remove("live_sessions");
        });
        let store = ApprovalStore::load(&path).unwrap();
        assert!(!store.allows_with_session(&legacy, &bound(1, "session-b")));
        store
            .settle_live_sessions(|thread| match thread.get() {
                21 => bound(1, "session-b"),
                _ => LiveSessionState::Absent,
            })
            .unwrap();
        assert_eq!(
            store.request_for_binding(&legacy).unwrap().grant_status,
            Some(ApprovalGrantStatus::Invalidated)
        );
        assert_eq!(event_count(&store, ApprovalEventKind::Invalidated), 1);
    }

    #[cfg(unix)]
    #[test]
    fn failed_session_settlement_fences_only_its_grant_until_the_original_binding_returns() {
        use std::os::unix::fs::PermissionsExt;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        fs::create_dir_all(&root).unwrap();
        let directory = tempfile::tempdir_in(root).unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let changed = live_attempt("session.options", 20);
        let steady = live_attempt("sessions.reconnect", 21);
        approve_live(&store, &changed, Some(live_identity(1, "session-a"))).unwrap();
        approve_live(&store, &steady, Some(live_identity(1, "session-b"))).unwrap();
        let replaced = |thread: ThreadId| match thread.get() {
            20 => bound(2, "session-a"),
            _ => bound(1, "session-b"),
        };

        let mode = fs::metadata(directory.path()).unwrap().permissions().mode();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let failed = store.settle_live_sessions(replaced);
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(mode)).unwrap();
        assert!(matches!(failed, Err(ApprovalError::Storage(_))));

        // The affected call fails closed; the unrelated grant keeps working.
        assert!(matches!(
            store.ensure_settled(&changed),
            Err(ApprovalError::Storage(_))
        ));
        assert!(store.ensure_settled(&steady).is_ok());
        assert!(store.allows_with_session(&steady, &bound(1, "session-b")));
        assert_eq!(
            store.request_for_binding(&changed).unwrap().grant_status,
            Some(ApprovalGrantStatus::Active),
            "the failed write left the record unchanged"
        );

        // If the original binding is authoritative again, the fence lifts and
        // the grant is preserved without an event.
        store
            .settle_live_sessions(|thread| match thread.get() {
                20 => bound(1, "session-a"),
                _ => bound(1, "session-b"),
            })
            .unwrap();
        assert!(store.ensure_settled(&changed).is_ok());
        assert!(store.allows_with_session(&changed, &bound(1, "session-a")));
        assert_eq!(event_count(&store, ApprovalEventKind::Invalidated), 0);
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_session_settlement_settles_exactly_once_after_restart() {
        use std::os::unix::fs::PermissionsExt;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        fs::create_dir_all(&root).unwrap();
        let directory = tempfile::tempdir_in(root).unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let changed = live_attempt("session.options", 20);
        approve_live(&store, &changed, Some(live_identity(1, "session-a"))).unwrap();
        let replaced = |_: ThreadId| bound(2, "session-a");

        let mode = fs::metadata(directory.path()).unwrap().permissions().mode();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let failed = store.settle_live_sessions(replaced);
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(mode)).unwrap();
        assert!(failed.is_err());
        // Restart: the in-memory fence is gone, and the durable record is still active.
        drop(store);
        let reloaded = ApprovalStore::load(&path).unwrap();
        assert!(reloaded.ensure_settled(&changed).is_ok());
        assert!(!reloaded.allows_with_session(&changed, &bound(2, "session-a")));

        reloaded.settle_live_sessions(replaced).unwrap();
        reloaded.settle_live_sessions(replaced).unwrap();
        assert_eq!(event_count(&reloaded, ApprovalEventKind::Invalidated), 1);
        let grant = reloaded
            .grant(
                reloaded
                    .request_for_binding(&changed)
                    .unwrap()
                    .grant_id
                    .as_deref()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(grant.status, ApprovalGrantStatus::Invalidated);
        assert!(grant.ended_at.is_some());
    }

    #[test]
    fn settlement_ends_only_verified_live_pairs_and_leaves_inconsistent_rows_intact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let identity = live_identity(0, "session-a");
        let valid = live_attempt("session.options", 21);
        let mismatched = live_attempt("session.options", 22);
        let contradictory = live_attempt("session.options", 23);
        let legacy = live_attempt("session.options", 24);
        for attempt in [&valid, &mismatched, &contradictory, &legacy] {
            approve_live(&store, attempt, Some(identity.clone())).unwrap();
        }
        let legacy_request = store.request(legacy.clone()).unwrap().0.id;
        let valid_request = store.request_for_binding(&valid).unwrap().id;
        // Row 0 is the valid pair on target 21. Rows 1 and 2 are the mismatched
        // and contradictory pairs. Row 3 is a coherent historical pair without a
        // captured identity. The mismatched grant points back at the valid
        // request, which it does not match on its own fields or grant link.
        edit_file(&path, |value| {
            value["grants"][1]["request_id"] = json!(valid_request);
            value["requests"][2]["grant_status"] = Value::Null;
            value["live_sessions"]
                .as_object_mut()
                .unwrap()
                .remove(&legacy_request);
        });
        let read_rows = || -> Vec<Value> {
            let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            vec![
                file["grants"][0].clone(),
                file["requests"][0].clone(),
                file["grants"][1].clone(),
                file["requests"][1].clone(),
                file["grants"][2].clone(),
                file["requests"][2].clone(),
            ]
        };
        let intact = read_rows();

        let store = ApprovalStore::load(&path).unwrap();
        let current = |thread: ThreadId| match thread.get() {
            21 | 24 => bound(0, "session-a"),
            22 => bound(1, "session-b"),
            23 => LiveSessionState::Unbound,
            _ => LiveSessionState::Absent,
        };
        assert!(store.session_change_pending(&current));
        store.settle_live_sessions(&current).unwrap();

        assert_eq!(
            read_rows(),
            intact,
            "the valid pair and inconsistent rows keep their metadata"
        );
        let valid_grant = store
            .request_for_binding(&valid)
            .and_then(|request| request.grant_id)
            .expect("valid grant");
        assert_eq!(
            store.grant(&valid_grant).unwrap().status,
            ApprovalGrantStatus::Active
        );
        assert!(store.ensure_settled(&valid).is_ok());
        assert!(store.0.lock().unwrap().fenced.is_empty(), "no fence");
        let invalidated: Vec<String> = store
            .events()
            .into_iter()
            .filter(|event| event.event == ApprovalEventKind::Invalidated)
            .map(|event| event.request_id)
            .collect();
        assert_eq!(
            invalidated,
            vec![legacy_request.clone()],
            "only the coherent legacy pair is audited"
        );
        assert!(store.allows_with_session(&valid, &bound(0, "session-a")));
        assert!(!store.allows_with_session(&mismatched, &current(ThreadId::new(22))));
        assert!(!store.allows_with_session(&contradictory, &current(ThreadId::new(23))));
        assert!(store.ensure_settled(&mismatched).is_ok());
        assert!(store.ensure_settled(&contradictory).is_ok());
        let grant_id = store
            .request_for_binding(&legacy)
            .and_then(|request| request.grant_id)
            .expect("legacy grant");
        let ended = store.grant(&grant_id).expect("legacy grant row");
        assert_eq!(ended.status, ApprovalGrantStatus::Invalidated);
        assert!(ended.ended_at.is_some());
        assert_eq!(event_count(&store, ApprovalEventKind::Invalidated), 1);

        // A reload and a second settlement change nothing.
        let reloaded = ApprovalStore::load(&path).unwrap();
        assert!(!reloaded.session_change_pending(&current));
        reloaded.settle_live_sessions(&current).unwrap();
        assert_eq!(event_count(&reloaded, ApprovalEventKind::Invalidated), 1);
        assert_eq!(read_rows(), intact);
    }

    #[test]
    fn approved_records_confer_authority_only_as_verified_pairs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let contradicted = attempt();
        let mut control = attempt();
        control.target = "22".into();
        for candidate in [&contradicted, &control] {
            let request = store.request(candidate.clone()).unwrap().0;
            store
                .decide(&request.id, "thread", true, owner_decision())
                .unwrap();
        }
        let intact = fs::read(&path).unwrap();
        type Mutation = fn(&mut Value);
        let cases: [(&str, Mutation); 4] = [
            ("contradictory active row", |value| {
                value["requests"][0]["grant_status"] = Value::Null;
            }),
            ("approved row without its grant", |value| {
                value["grants"].as_array_mut().unwrap().remove(0);
            }),
            ("mismatched back-link", |value| {
                value["grants"][0]["request_id"] = json!("approval-other");
            }),
            ("mismatched binding field", |value| {
                value["grants"][0]["target"] = json!("21");
            }),
        ];
        for (case, corrupt) in cases {
            fs::write(&path, &intact).unwrap();
            edit_file(&path, corrupt);
            let store =
                ApprovalStore::load(&path).unwrap_or_else(|error| panic!("{case}: {error}"));
            assert!(!store.allows(&contradicted), "{case}");
            assert!(
                store.allows(&control),
                "{case}: unrelated grant stays usable"
            );
            let request = store.request_for_binding(&contradicted).expect(case);
            assert!(!store.approved_record_is_consistent(&request), "{case}");
            assert_eq!(
                event_count(&store, ApprovalEventKind::Approved),
                2,
                "{case}"
            );
        }

        // A standalone grant row stays readable for audit and confers nothing.
        fs::write(&path, &intact).unwrap();
        edit_file(&path, |value| {
            let mut orphan = value["grants"][0].clone();
            orphan["id"] = json!("approval-grant-orphan");
            orphan["request_id"] = json!("approval-missing");
            value["grants"].as_array_mut().unwrap().push(orphan);
        });
        let store = ApprovalStore::load(&path).unwrap();
        assert!(store.grant("approval-grant-orphan").is_some());
        assert!(store.allows(&control));
    }

    #[test]
    fn revoking_or_invalidating_a_damaged_active_grant_is_refused_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let store = ApprovalStore::load(&path).unwrap();
        let valid = attempt();
        let mut control = attempt();
        control.target = "22".into();
        for candidate in [&valid, &control] {
            let request = store.request(candidate.clone()).unwrap().0;
            store
                .decide(&request.id, "thread", true, owner_decision())
                .unwrap();
        }
        let genuine = store.request_for_binding(&valid).unwrap().grant_id.unwrap();
        edit_file(&path, |value| {
            let rows = value["grants"].as_array_mut().unwrap();
            let genuine_row = rows
                .iter()
                .find(|row| row["id"] == json!(genuine))
                .unwrap()
                .clone();
            // Both damaged rows are active and readable. The malformed row
            // names the genuine request, whose back-link names the genuine grant.
            let mut malformed = genuine_row.clone();
            malformed["id"] = json!("approval-grant-malformed");
            let mut orphan = genuine_row;
            orphan["id"] = json!("approval-grant-orphan");
            orphan["request_id"] = json!("approval-missing");
            rows.push(malformed);
            rows.push(orphan);
        });
        let store = ApprovalStore::load(&path).unwrap();
        let intact = fs::read(&path).unwrap();

        for id in ["approval-grant-malformed", "approval-grant-orphan"] {
            assert!(
                matches!(
                    store.revoke(id, "owner"),
                    Err(ApprovalError::InvalidState(_))
                ),
                "{id}: revoke"
            );
            assert!(
                matches!(
                    store.invalidate_grant(id, "system:test"),
                    Err(ApprovalError::InvalidState(_))
                ),
                "{id}: invalidate"
            );
            assert_eq!(
                store.grant(id).unwrap().status,
                ApprovalGrantStatus::Active,
                "{id}: stays readable and active"
            );
        }
        assert_eq!(
            store.revoke("approval-grant-absent", "owner"),
            Err(ApprovalError::NotFound)
        );
        assert_eq!(
            store.invalidate_grant("approval-grant-absent", "system:test"),
            Err(ApprovalError::NotFound)
        );
        assert_eq!(fs::read(&path).unwrap(), intact);
        assert_eq!(event_count(&store, ApprovalEventKind::Revoked), 0);
        assert_eq!(event_count(&store, ApprovalEventKind::Invalidated), 0);
        assert!(store.allows(&valid));
        assert!(store.allows(&control));

        // The genuine grant still revokes once, and a repeat settles without an event.
        assert_eq!(
            store.revoke(&genuine, "owner").unwrap().status,
            ApprovalGrantStatus::Revoked
        );
        store.revoke(&genuine, "owner").unwrap();
        assert_eq!(event_count(&store, ApprovalEventKind::Revoked), 1);
        assert!(!store.allows(&valid));
        assert!(store.allows(&control));
        assert_eq!(store.invalidate_grant(&genuine, "system:test"), Ok(false));
    }
}

#[cfg(test)]
mod binding_shape_tests {
    use super::*;
    use serde_json::{Value, json};

    fn chat(capability: &str, target: &str, scope: &str) -> ApprovalAttempt {
        ApprovalAttempt {
            owning_thread: Some(ThreadId::new(10)),
            requester: "opencode".into(),
            capability: capability.into(),
            target: target.into(),
            scope: scope.into(),
            reason: "Test binding shape.".into(),
        }
    }

    fn unbound(capability: &str, target: &str, scope: &str) -> ApprovalAttempt {
        ApprovalAttempt {
            owning_thread: None,
            requester: "terminal:grant-1".into(),
            ..chat(capability, target, scope)
        }
    }

    fn workspace_scope(path: &Path) -> String {
        fs::create_dir_all(path).unwrap();
        format!(
            "workspace:{}",
            fs::canonicalize(path).unwrap().to_str().unwrap()
        )
    }

    fn seed(path: &Path, requests: Value, grants: Value, events: Value) {
        let file = json!({
            "version": APPROVALS_VERSION,
            "requests": requests,
            "grants": grants,
            "events": events,
            "session_bindings": {}
        });
        fs::write(path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
    }

    #[test]
    fn routes_reject_targets_and_scopes_outside_their_declared_shape() {
        let directory = tempfile::tempdir().unwrap();
        let destination = workspace_scope(&directory.path().join("dest"));
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let cases = [
            chat("terminal.set", "opencode", "profile"),
            chat("terminal.set", "profile", "agent"),
            chat("agents.config", "opencode", "thread"),
            chat("threads.read", "20", "profile"),
            chat("threads.read", "0", "thread"),
            chat("workspace.set", "profile", &destination),
            chat("workspace.set", "20", "workspace"),
            chat("threads.create", "20", &destination),
            unbound("threads.create", "10", &destination),
            unbound("threads.create", "20", &destination),
            chat("events.subscribe", "20", "profile"),
            chat("permissions.approve", "20", "thread"),
        ];
        for attempt in cases {
            let rejected = store.request_explicit(attempt.clone());
            assert!(
                matches!(rejected, Err(ApprovalError::Invalid(_))),
                "{attempt:?} must be rejected, got {rejected:?}"
            );
        }
        assert!(
            store.requests().is_empty(),
            "rejected bindings create no request"
        );
    }

    #[test]
    fn declared_shapes_accept_their_exact_binding_and_dedupe() {
        let directory = tempfile::tempdir().unwrap();
        let destination = workspace_scope(&directory.path().join("dest"));
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let valid = [
            unbound("threads.create", "profile", &destination),
            chat("threads.create", "10", &destination),
            unbound("workspace.set", "20", &destination),
            chat("terminal.set", "profile", "profile"),
            chat("agents.config", "opencode", "agent"),
            chat("events.subscribe", "20", "thread"),
            unbound("events.subscribe", "profile", "profile"),
            chat("sessions.resolve", "opencode:session-1", &destination),
        ];
        for attempt in valid {
            let (first, created) = store.request(attempt.clone()).unwrap();
            assert!(created, "{attempt:?} opens one request");
            let (second, created_again) = store.request(attempt).unwrap();
            assert!(!created_again);
            assert_eq!(first.id, second.id);
        }
    }

    #[test]
    fn historical_records_load_without_destinations_and_never_authorize_under_bound_moves() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let gone = directory.path().join("gone");
        let gone_scope = workspace_scope(&gone);
        fs::remove_dir(&gone).unwrap();
        let scope = workspace_scope(&directory.path().join("live"));
        seed(
            &path,
            json!([
                {
                    "id": "approval-legacy-move",
                    "owning_thread": null,
                    "requester": "terminal:legacy",
                    "capability": "workspace.set",
                    "target": "profile",
                    "scope": scope,
                    "reason": "former profile-wide move",
                    "status": "approved",
                    "created_at": 1,
                    "decided_at": 2,
                    "grant_id": "approval-grant-legacy-move",
                    "grant_status": "active"
                },
                {
                    "id": "approval-legacy-gone",
                    "owning_thread": null,
                    "requester": "terminal:legacy",
                    "capability": "threads.create",
                    "target": "profile",
                    "scope": gone_scope,
                    "reason": "destination was deleted",
                    "status": "denied",
                    "created_at": 3,
                    "decided_at": 4,
                    "grant_id": null,
                    "grant_status": null
                }
            ]),
            json!([{
                "id": "approval-grant-legacy-move",
                "request_id": "approval-legacy-move",
                "requester": "terminal:legacy",
                "capability": "workspace.set",
                "target": "profile",
                "scope": scope,
                "status": "active",
                "issued_at": 2,
                "ended_at": null
            }]),
            json!([]),
        );

        let store = ApprovalStore::load(&path).expect("historical records stay readable");
        assert_eq!(store.requests().len(), 2);
        assert!(store.request_record("approval-legacy-gone").is_some());
        let under_bound = unbound("workspace.set", "profile", &scope);
        assert!(
            !store.allows(&under_bound),
            "an active under-bound grant matching its own stored fields must not authorize"
        );
        assert!(!store.allows(&unbound("workspace.set", "20", &scope)));
        assert!(store.grant("approval-grant-legacy-move").is_some());
    }

    #[test]
    fn under_bound_pending_record_is_never_decided_into_authority() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let scope = workspace_scope(&directory.path().join("pending"));
        seed(
            &path,
            json!([
                {
                    "id": "approval-pending-under-bound",
                    "owning_thread": null,
                    "requester": "terminal:legacy",
                    "capability": "workspace.set",
                    "target": "profile",
                    "scope": scope,
                    "reason": "pending former move",
                    "status": "pending",
                    "created_at": 1,
                    "decided_at": null,
                    "grant_id": null,
                    "grant_status": null
                }
            ]),
            json!([]),
            json!([]),
        );
        let store = ApprovalStore::load(&path).unwrap();
        let before = store.requests();

        for approve in [true, false] {
            let decision = store.decide("approval-pending-under-bound", &scope, approve, "owner");
            assert!(
                matches!(decision, Err(ApprovalError::Invalid(_))),
                "under-bound pending record must be rejected: {decision:?}"
            );
        }
        assert_eq!(store.requests(), before);
        assert!(store.grants().is_empty());
        assert!(store.events().is_empty());
        assert!(!store.allows(&unbound("workspace.set", "profile", &scope)));
    }

    #[test]
    fn settled_legacy_decision_conflicts_before_shape_checks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approvals.json");
        let gone = directory.path().join("gone");
        let gone_scope = workspace_scope(&gone);
        fs::remove_dir(&gone).unwrap();
        seed(
            &path,
            json!([{
                "id": "approval-settled-gone",
                "owning_thread": null,
                "requester": "terminal:legacy",
                "capability": "workspace.set",
                "target": "profile",
                "scope": gone_scope,
                "reason": "settled former move",
                "status": "denied",
                "created_at": 1,
                "decided_at": 2,
                "grant_id": null,
                "grant_status": null
            }]),
            json!([]),
            json!([]),
        );
        let store = ApprovalStore::load(&path).unwrap();
        assert_eq!(
            store.decide("approval-settled-gone", &gone_scope, true, "owner"),
            Err(ApprovalError::Settled)
        );
    }

    fn scratch() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }

    fn file_scope(path: &Path) -> String {
        fs::write(path, b"not a directory").unwrap();
        format!(
            "workspace:{}",
            fs::canonicalize(path).unwrap().to_str().unwrap()
        )
    }

    #[test]
    fn explicit_directory_destinations_reject_regular_files() {
        let directory = scratch();
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let file = file_scope(&directory.path().join("regular"));
        let folder = workspace_scope(&directory.path().join("folder"));
        for (capability, target) in [("workspace.set", "20"), ("threads.create", "10")] {
            let rejected = store.request_explicit(chat(capability, target, &file));
            assert!(
                matches!(rejected, Err(ApprovalError::Invalid(_))),
                "{capability} must reject a regular file: {rejected:?}"
            );
            assert!(matches!(
                store.request(chat(capability, target, &file)),
                Err(ApprovalError::Invalid(_))
            ));
            assert!(
                store
                    .request_explicit(chat(capability, target, &folder))
                    .unwrap()
                    .1,
                "{capability} still accepts a directory"
            );
        }
        assert_eq!(
            store.requests().len(),
            2,
            "rejected bindings create no request"
        );
    }

    #[test]
    fn pending_destination_missing_or_replaced_by_file_is_never_decided() {
        let directory = scratch();
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let moved = directory.path().join("moved");
        let scope = workspace_scope(&moved);
        let request = store
            .request_explicit(chat("workspace.set", "20", &scope))
            .unwrap()
            .0;
        let (requests, events) = (store.requests(), store.events());

        fs::remove_dir(&moved).unwrap();
        for approve in [true, false] {
            let decision = store.decide(&request.id, &scope, approve, "owner");
            assert!(
                matches!(decision, Err(ApprovalError::Invalid(_))),
                "missing destination must not be decided: {decision:?}"
            );
        }
        fs::write(&moved, b"not a directory").unwrap();
        for approve in [true, false] {
            let decision = store.decide(&request.id, &scope, approve, "owner");
            assert!(
                matches!(decision, Err(ApprovalError::Invalid(_))),
                "destination replaced by a file must not be decided: {decision:?}"
            );
        }
        assert_eq!(store.requests(), requests);
        assert_eq!(store.events(), events);
        assert!(store.grants().is_empty());
        assert!(!store.allows(&chat("workspace.set", "20", &scope)));
    }

    #[test]
    fn settled_decision_conflicts_before_destination_is_checked_as_a_file() {
        let directory = scratch();
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let moved = directory.path().join("settled");
        let scope = workspace_scope(&moved);
        let request = store
            .request_explicit(chat("threads.create", "10", &scope))
            .unwrap()
            .0;
        store.decide(&request.id, &scope, false, "owner").unwrap();

        fs::remove_dir(&moved).unwrap();
        fs::write(&moved, b"not a directory").unwrap();
        for approve in [true, false] {
            assert_eq!(
                store.decide(&request.id, &scope, approve, "owner"),
                Err(ApprovalError::Settled)
            );
        }
    }

    #[test]
    fn discovery_keeps_lexical_destination_validation() {
        let directory = scratch();
        let store = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let file = file_scope(&directory.path().join("discovery-file"));
        let (request, created) = store
            .request_explicit(chat("sessions.resolve", "opencode:session-1", &file))
            .unwrap();
        assert!(created);
        assert_eq!(request.status, ApprovalStatus::Pending);
    }
}

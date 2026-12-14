//! Private Unix-socket JSON-RPC host bound to authenticated callers.

use super::approvals::{
    ApprovalAttempt, ApprovalError, ApprovalGrantStatus, ApprovalStatus, ApprovalStore,
    SessionApprovalBinding, SessionApprovalMetadata,
};
use super::catalog::{self, OperationSpec};
use super::error::ApiError;
use super::grants::{GrantStore, ParentGrants, random_token, set_owner_token, unix_now};
use super::profile::Profile;
use crate::agents::{self, AgentId};
use crate::app::{
    ConfigControl, ConfigSelection, Controller, ImportCallerKey, ImportListingError, ImportOwner,
    ImportSession, PermissionView, SendRejection,
};
use crate::domain::{QueueEntryId, Thread, ThreadId, TurnId};
use crate::extensions::ContributionKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

const MAX_CONNECTIONS: usize = 64;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_WRITE_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVENT_QUEUE_BYTES: usize = 512 * 1024;
// A diff response includes both the body and its lines, plus JSON escaping and line metadata.
const MAX_RESPONSE_BYTES: usize = 16 * crate::git_diff::MAX_DIFF_BYTES;
const EVENT_RETENTION: usize = 256;
const MAX_SCOPES: usize = 64;

mod subagents;

#[derive(Debug)]
pub enum HostStartError {
    AlreadyRunning { endpoint: String },
    Io(String),
    Path(String),
}

impl fmt::Display for HostStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning { endpoint } => {
                write!(
                    formatter,
                    "another Akerflux host is already running at {endpoint}"
                )
            }
            Self::Io(message) | Self::Path(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for HostStartError {}

/// The authenticated identity bound to one IPC connection. Agent connections
/// can never be promoted to owner access.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Caller {
    Owner {
        client: String,
    },
    Agent {
        id: String,
        grant: String,
        agent: Option<String>,
    },
    Parent {
        thread: ThreadId,
        grant: String,
    },
}

impl Caller {
    #[must_use]
    pub fn is_owner(&self) -> bool {
        matches!(self, Self::Owner { .. })
    }
}

fn owner_action_required(operation: &str) -> ApiError {
    ApiError::new(
        crate::api::error::codes::PERMISSION_DENIED,
        "permission_denied",
        format!(
            "{operation} requires owner authority; approval does not transfer identity, so the owner must run it separately"
        ),
    )
    .with_details(json!({ "owner_only": true, "operation": operation }))
}

fn approval_decision_owner_only() -> ApiError {
    ApiError::new(
        crate::api::error::codes::PERMISSION_DENIED,
        "permission_denied",
        "approval and adapter permission decisions are owner-executed and cannot be requested",
    )
    .with_details(json!({
        "owner_only": true,
        "requestable": false,
        "decision_operation": true
    }))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HostLock {
    instance: String,
    endpoint: String,
    started_at: u64,
}

struct Peer {
    id: u64,
    stream: UnixStream,
    read: Vec<u8>,
    write: Vec<u8>,
    events: Vec<u8>,
    caller: Option<Caller>,
    subscriptions: BTreeSet<String>,
    parent_scoped_events: bool,
    parent_manual_events: bool,
    last_seq: u64,
    resync_pending: bool,
    closed: bool,
}

impl Peer {
    fn new(id: u64, stream: UnixStream) -> Self {
        Self {
            id,
            stream,
            read: Vec::new(),
            write: Vec::new(),
            events: Vec::new(),
            caller: None,
            subscriptions: BTreeSet::new(),
            parent_scoped_events: false,
            parent_manual_events: false,
            last_seq: 0,
            resync_pending: false,
            closed: false,
        }
    }

    fn queue_json(&mut self, value: &Value) {
        let Ok(line) = serialize_line(value) else {
            self.closed = true;
            return;
        };
        let limit = if self.write.is_empty() {
            MAX_RESPONSE_BYTES
        } else {
            MAX_WRITE_BYTES
        };
        if self.write.len().saturating_add(line.len()) > limit {
            self.closed = true;
            return;
        }
        self.write.extend_from_slice(&line);
    }

    fn queue_event_json(&mut self, value: &Value) {
        let Ok(line) = serialize_line(value) else {
            self.closed = true;
            return;
        };
        if self.events.len().saturating_add(line.len()) > MAX_WRITE_BYTES {
            self.closed = true;
            return;
        }
        self.events.extend_from_slice(&line);
    }

    fn overflow_event_queue(&mut self) -> bool {
        if self.events.len() <= MAX_EVENT_QUEUE_BYTES {
            return false;
        }
        self.events.clear();
        self.resync_pending = true;
        true
    }

    fn queue_result(&mut self, id: Value, result: Value) {
        self.queue_json(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn queue_error(&mut self, id: Value, error: &ApiError) {
        self.queue_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": error.to_json()
        }));
    }

    fn queue_notification(&mut self, method: &str, params: Value) {
        self.queue_event_json(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }
}

fn serialize_line(value: &Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(line)
}

struct CompletedCheck {
    peer: u64,
    id: Value,
    result: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprints {
    threads: BTreeMap<u64, ThreadFingerprint>,
    selection: Option<u64>,
    agents: String,
    preferences: String,
    import: String,
    chat_imports: BTreeMap<String, String>,
    permissions: BTreeMap<u64, String>,
    configs: BTreeMap<u64, String>,
    diffs: BTreeMap<u64, Option<DiffFingerprint>>,
    plugins: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThreadFingerprint {
    metadata: Value,
    message_count: usize,
    transcript_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffFingerprint {
    workspace: PathBuf,
    revision: u64,
    loading: bool,
    error: Option<String>,
}

impl Fingerprints {
    fn read(controller: &Controller) -> Self {
        let threads = controller
            .threads()
            .iter()
            .map(|thread| {
                (
                    thread.id.get(),
                    ThreadFingerprint {
                        metadata: json!({
                            "title": thread.title,
                            "title_edited": thread.title_edited,
                            "workspace": thread.workspace,
                            "agent": thread.agent,
                            "updated_at": thread.updated_at,
                            "segments": thread.segments,
                            "active_segment": thread.active_segment,
                            "completed_turns": thread.completed_turns,
                            "branch": thread.branch,
                            "handoff": thread.handoff,
                            "queue": queue_json(&thread.queue),
                            "status": thread.status,
                            "active_turn": thread.active_turn(),
                            "pending_send_now": thread.pending_send_now,
                            "dispatch_paused": thread.dispatch_paused,
                        }),
                        // History replay and appended messages grow the list.
                        // Updates to existing messages advance the revision.
                        message_count: thread.messages.len(),
                        transcript_revision: controller.transcript_content_revision(thread.id),
                    },
                )
            })
            .collect();
        let configs = controller
            .threads()
            .iter()
            .map(|thread| {
                (
                    thread.id.get(),
                    serde_json::to_string(&config_state_json(
                        &controller.session_config(thread.id),
                        controller.can_compact(thread.id),
                    ))
                    .unwrap_or_default(),
                )
            })
            .collect();
        let diffs = controller
            .threads()
            .iter()
            .map(|thread| {
                (
                    thread.id.get(),
                    controller
                        .diff_snapshot(thread.id)
                        .map(|snapshot| DiffFingerprint {
                            workspace: thread.workspace.clone(),
                            revision: snapshot.revision,
                            loading: snapshot.loading,
                            error: snapshot.error.clone(),
                        }),
                )
            })
            .collect();
        let permissions = controller
            .threads()
            .iter()
            .filter_map(|thread| {
                controller
                    .permission_for(thread.id)
                    .map(|permission| (thread.id.get(), permission_json(permission).to_string()))
            })
            .collect();
        Self {
            threads,
            selection: controller.selection().map(ThreadId::get),
            agents: format!(
                "{}|{}",
                serde_json::to_string(controller.agent_settings()).unwrap_or_default(),
                serde_json::to_string(&controller.managed_statuses()).unwrap_or_default()
            ),
            preferences: serde_json::to_string(&preferences_json(controller)).unwrap_or_default(),
            import: import_json(controller.import_state()).to_string(),
            chat_imports: controller
                .chat_import_states()
                .map(|(key, state)| (chat_import_scope(key), import_json(state).to_string()))
                .collect(),
            permissions,
            configs,
            diffs,
            plugins: serde_json::to_string(&plugin_rows(controller)).unwrap_or_default(),
        }
    }

    fn changes(&self, next: &Self) -> Vec<String> {
        let mut scopes = Vec::new();
        let mut thread_changes = BTreeSet::new();
        for (id, value) in &next.threads {
            if self.threads.get(id) != Some(value) {
                thread_changes.insert(*id);
            }
        }
        for id in self.threads.keys() {
            if !next.threads.contains_key(id) {
                thread_changes.insert(*id);
            }
        }
        if !thread_changes.is_empty() {
            scopes.push("threads".to_owned());
            for id in thread_changes {
                scopes.push(format!("thread:{id}"));
            }
        }
        if self.selection != next.selection {
            scopes.push("selection".to_owned());
            scopes.push("threads".to_owned());
        }
        if self.agents != next.agents {
            scopes.push("agents".to_owned());
        }
        if self.preferences != next.preferences {
            scopes.push("preferences".to_owned());
        }
        if self.import != next.import {
            scopes.push("import".to_owned());
        }
        for scope in self.chat_imports.keys().chain(next.chat_imports.keys()) {
            if self.chat_imports.get(scope) != next.chat_imports.get(scope) {
                scopes.push(scope.clone());
            }
        }
        if self.plugins != next.plugins {
            scopes.push("plugins".to_owned());
        }
        let mut session_changed = false;
        for (id, value) in &next.configs {
            if self.configs.get(id) != Some(value) {
                scopes.push(format!("thread:{id}"));
                session_changed = true;
            }
        }
        let mut diff_changed = false;
        for (id, value) in &next.diffs {
            if self.diffs.get(id) != Some(value) {
                scopes.push(format!("thread:{id}"));
                diff_changed = true;
            }
        }
        if diff_changed {
            scopes.push("diff".to_owned());
        }
        let mut permission_changed = false;
        for (id, value) in &next.permissions {
            if self.permissions.get(id) != Some(value) {
                scopes.push(format!("thread:{id}"));
                permission_changed = true;
            }
        }
        for id in self.permissions.keys() {
            if !next.permissions.contains_key(id) {
                scopes.push(format!("thread:{id}"));
                permission_changed = true;
            }
        }
        if permission_changed {
            scopes.push("permissions".to_owned());
        }
        if session_changed {
            scopes.push("session".to_owned());
        }
        if scopes.is_empty() {
            scopes.push("app".to_owned());
        }
        scopes.sort();
        scopes.dedup();
        scopes
    }
}

struct EventRecord {
    seq: u64,
    scopes: Vec<String>,
    params: Value,
}

/// The local application host. It is polled by the UI thread or the headless
/// loop, which keeps exactly one controller as the state owner.
pub struct ApiServer {
    profile: Profile,
    listener: UnixListener,
    lock: File,
    endpoint: String,
    instance: String,
    pid: u32,
    started_at: u64,
    owner_token: String,
    grants: GrantStore,
    approvals: ApprovalStore,
    parent_grants: ParentGrants,
    peers: Vec<Peer>,
    next_peer_id: u64,
    next_seq: u64,
    event_log: VecDeque<EventRecord>,
    fingerprints: Fingerprints,
    published_revision: u64,
    terminal_revision: u64,
    check_tx: Sender<CompletedCheck>,
    check_rx: Receiver<CompletedCheck>,
    shutdown: bool,
}

impl ApiServer {
    pub fn start(profile: &Profile) -> Result<Self, HostStartError> {
        if profile.socket_path().as_os_str().as_encoded_bytes().len() > 100 {
            return Err(HostStartError::Path(
                "the profile socket path is too long for a Unix socket".into(),
            ));
        }
        profile.ensure_dir().map_err(|error| {
            HostStartError::Io(format!("could not create the profile directory: {error}"))
        })?;
        let instance = random_token(8, "host instance").map_err(HostStartError::Io)?;
        let owner_token = random_token(32, "owner token").map_err(HostStartError::Io)?;
        let started_at = unix_now();
        let mut lock = acquire_lock(profile)?;
        if endpoint_reachable(&profile.socket_path()) {
            let endpoint =
                read_lock_endpoint(profile).unwrap_or_else(|| profile.endpoint().to_string());
            return Err(HostStartError::AlreadyRunning { endpoint });
        }
        let _ = std::fs::remove_file(profile.socket_path());
        let lock_value = serde_json::to_vec_pretty(&HostLock {
            instance: instance.clone(),
            endpoint: profile.endpoint(),
            started_at,
        })
        .map_err(|error| HostStartError::Io(format!("could not encode the host lock: {error}")))?;
        if let Err(error) = write_lock(&mut lock, &lock_value) {
            cleanup_owned(profile, &lock, false);
            return Err(HostStartError::Io(format!(
                "could not write the host lock: {error}"
            )));
        }
        let listener = match bind_listener(profile) {
            Ok(listener) => listener,
            Err(error) => {
                cleanup_owned(profile, &lock, false);
                return Err(error);
            }
        };
        set_private(&profile.socket_path());
        if let Err(error) = set_owner_token(&profile.owner_token_path(), &owner_token) {
            cleanup_owned(profile, &lock, true);
            return Err(HostStartError::Io(error));
        }
        let grants = match GrantStore::load(profile.grants_path()) {
            Ok(grants) => grants,
            Err(error) => {
                cleanup_owned(profile, &lock, true);
                return Err(HostStartError::Io(error));
            }
        };
        let approvals = match ApprovalStore::load(profile.approvals_path()) {
            Ok(approvals) => approvals,
            Err(error) => {
                cleanup_owned(profile, &lock, true);
                return Err(HostStartError::Io(error));
            }
        };
        let (check_tx, check_rx) = mpsc::channel();
        Ok(Self {
            profile: profile.clone(),
            listener,
            lock,
            endpoint: profile.endpoint(),
            instance,
            pid: std::process::id(),
            started_at,
            owner_token,
            grants,
            approvals,
            parent_grants: ParentGrants::default(),
            peers: Vec::new(),
            next_peer_id: 1,
            next_seq: 0,
            event_log: VecDeque::new(),
            fingerprints: Fingerprints {
                threads: BTreeMap::new(),
                selection: None,
                agents: String::new(),
                preferences: String::new(),
                import: String::new(),
                chat_imports: BTreeMap::new(),
                permissions: BTreeMap::new(),
                configs: BTreeMap::new(),
                diffs: BTreeMap::new(),
                plugins: "[]".to_owned(),
            },
            published_revision: 0,
            terminal_revision: 0,
            check_tx,
            check_rx,
            shutdown: false,
        })
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    #[must_use]
    pub fn instance(&self) -> &str {
        &self.instance
    }

    #[must_use]
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    #[must_use]
    pub fn approvals(&self) -> &ApprovalStore {
        &self.approvals
    }

    fn approval_identity(&self, caller: &Caller) -> Option<(Option<ThreadId>, String)> {
        match caller {
            Caller::Parent { thread, grant } => {
                let grant = self.parent_grants.get(*thread, grant)?;
                // Requester identity is the chat's agent identity; revisit
                // this if a chat can hold several credentials.
                Some((Some(*thread), grant.agent.as_str().into_owned()))
            }
            Caller::Agent { grant, .. } => {
                let grant = self.grants.get(grant)?;
                grant
                    .active(unix_now())
                    .then(|| (None, format!("terminal:{}", grant.id)))
            }
            Caller::Owner { .. } => None,
        }
    }

    fn approval_attempt(
        &self,
        caller: &Caller,
        capability: String,
        target: String,
        scope: String,
        reason: String,
    ) -> Result<ApprovalAttempt, ApiError> {
        let (owning_thread, requester) = self
            .approval_identity(caller)
            .ok_or_else(ApiError::permission_denied)?;
        Ok(ApprovalAttempt {
            owning_thread,
            requester,
            capability,
            target,
            scope,
            reason,
        })
    }

    fn require_approval(
        &self,
        caller: &Caller,
        capability: &str,
        target: ThreadId,
        reason: String,
    ) -> Result<(), ApiError> {
        self.require_approval_scoped(caller, capability, target, "thread", reason)
    }

    fn require_approval_scoped(
        &self,
        caller: &Caller,
        capability: &str,
        target: ThreadId,
        scope: &str,
        reason: String,
    ) -> Result<(), ApiError> {
        let attempt = self.approval_attempt(
            caller,
            capability.to_owned(),
            target.get().to_string(),
            scope.to_owned(),
            reason,
        )?;
        if self.approvals.allows(&attempt) {
            return Ok(());
        }
        let (request, _) = self
            .approvals
            .request(attempt)
            .map_err(approval_api_error)?;
        match (request.status, request.grant_status) {
            (ApprovalStatus::Pending, _) => Err(ApiError::permission_request_pending(&request.id)),
            (ApprovalStatus::Denied, _) => Err(ApiError::permission_request_denied(&request.id)),
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => Err(
                ApiError::grant_revoked(&request.id, request.grant_id.as_deref().unwrap_or("")),
            ),
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated)) => {
                Err(ApiError::permission_request_pending(&request.id))
            }
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => Ok(()),
            (ApprovalStatus::Approved, None) => Err(ApiError::permission_denied()),
        }
    }

    fn operation_approval_attempt(
        &self,
        caller: &Caller,
        spec: &OperationSpec,
        params: &Params,
    ) -> Result<ApprovalAttempt, ApiError> {
        let capability = catalog::requestable_capability(spec.id)
            .ok_or_else(|| ApiError::permission_denied_by_rule("approval capability", spec.id))?;
        let owning_thread = self
            .approval_identity(caller)
            .and_then(|(thread, _)| thread);

        let (target, scope) = if capability == "sessions.resolve" {
            let agent = parse_agent(params.required_str("agent")?)?;
            let session_id = params.required_str("session_id")?;
            if session_id.is_empty() {
                return Err(ApiError::invalid_params("session_id must not be empty"));
            }
            let workspace = lexical_absolute_workspace(params.required_str("workspace")?)?;
            (
                format!("{}:{session_id}", agent.as_str()),
                lexical_workspace_scope(&workspace)?,
            )
        } else if matches!(capability, "threads.create" | "workspace.set") {
            let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
            if !workspace.is_dir() {
                return Err(ApiError::invalid_params(
                    "workspace must be an existing directory",
                ));
            }
            (
                owning_thread.map_or_else(|| "profile".to_owned(), |id| id.get().to_string()),
                workspace_scope(&workspace)?,
            )
        } else if let Some(contribution) = params.get("contribution").and_then(Value::as_str) {
            (
                format!(
                    "{}:{contribution}",
                    params
                        .get("plugin")
                        .and_then(Value::as_str)
                        .unwrap_or("plugin")
                ),
                "contribution".to_owned(),
            )
        } else if let Some(caller) = params.get("caller").and_then(Value::as_str) {
            (caller.to_owned(), "agent".to_owned())
        } else if let Some(thread) = params.get("thread").and_then(Value::as_u64) {
            (thread.to_string(), "thread".to_owned())
        } else if let Some(agent) = params.get("agent").and_then(Value::as_str) {
            (agent.to_owned(), "agent".to_owned())
        } else if let Some(plugin) = params.get("plugin").and_then(Value::as_str) {
            (plugin.to_owned(), "plugin".to_owned())
        } else if let Some(view) = params.get("view").and_then(Value::as_str) {
            (view.to_owned(), "view".to_owned())
        } else if let Some(source) = params.get("source").and_then(Value::as_str) {
            (source.to_owned(), "plugin".to_owned())
        } else if let Some(request) = params.get("request_id").and_then(Value::as_str) {
            (request.to_owned(), "profile".to_owned())
        } else {
            ("profile".to_owned(), "profile".to_owned())
        };

        let reason = format!("Request access to {} on {target}.", spec.id);
        self.approval_attempt(caller, capability.to_owned(), target, scope, reason)
    }

    fn require_operation_authority(
        &self,
        caller: &Caller,
        spec: &OperationSpec,
        params: &Params,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        if caller.is_owner() {
            return Ok(());
        }
        if matches!(
            spec.id,
            "permissions.approve" | "permissions.deny" | "permissions.resolve"
        ) {
            return Err(approval_decision_owner_only());
        }
        if spec.id == "events.unsubscribe" {
            return Ok(());
        }
        let attempt = self.operation_approval_attempt(caller, spec, params)?;
        if self.approvals.allows(&attempt) {
            return if spec.owner_only {
                Err(owner_action_required(spec.id))
            } else {
                Ok(())
            };
        }

        let policy_allows = self.grants.policy_allows(spec.id);
        let policy_explicitly_allows = self.grants.policy_explicitly_allows(spec.id);
        let individually_allowed = match caller {
            Caller::Parent { thread, grant } => {
                self.parent_manual_allows(*thread, grant, spec)
                    || matches!(spec.id, "threads.list" | "sessions.list" | "sessions.state")
                    || subagents::parent_operation(spec)
            }
            Caller::Agent { grant, .. } => self.grants.get(grant).is_some_and(|grant| {
                grant.allows(spec.id, spec.group, spec.owner_only, unix_now())
            }),
            Caller::Owner { .. } => true,
        };
        if !spec.owner_only && (policy_explicitly_allows || (policy_allows && individually_allowed))
        {
            return Ok(());
        }

        if let Some(request) = self.approvals.request_for_binding(&attempt) {
            match (request.status, request.grant_status) {
                (ApprovalStatus::Pending, _) => {
                    if spec.id == "sessions.resolve" {
                        controller.refresh_approval_pins();
                    }
                    return Err(ApiError::permission_request_pending(&request.id));
                }
                (ApprovalStatus::Denied, _) => {
                    return Err(ApiError::permission_request_denied(&request.id));
                }
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => {
                    return Err(ApiError::grant_revoked(
                        &request.id,
                        request.grant_id.as_deref().unwrap_or(""),
                    ));
                }
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated))
                | (ApprovalStatus::Approved, None) => {}
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => {
                    return if spec.owner_only {
                        Err(owner_action_required(spec.id))
                    } else {
                        Ok(())
                    };
                }
            }
        }

        let (request, _) = self
            .approvals
            .request(attempt)
            .map_err(approval_api_error)?;
        if spec.id == "sessions.resolve" {
            controller.refresh_approval_pins();
        }
        match (request.status, request.grant_status) {
            (ApprovalStatus::Pending, _) => Err(ApiError::permission_request_pending(&request.id)),
            (ApprovalStatus::Denied, _) => Err(ApiError::permission_request_denied(&request.id)),
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => Err(
                ApiError::grant_revoked(&request.id, request.grant_id.as_deref().unwrap_or("")),
            ),
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated) | None) => {
                Err(ApiError::permission_request_pending(&request.id))
            }
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => {
                if spec.owner_only {
                    Err(owner_action_required(spec.id))
                } else {
                    Ok(())
                }
            }
        }
    }

    fn chat_target_in_scope(
        &self,
        controller: &Controller,
        caller_thread: ThreadId,
        target_thread: ThreadId,
    ) -> bool {
        let Some(caller) = controller.thread(caller_thread) else {
            return false;
        };
        let Some(target) = controller.thread(target_thread) else {
            return false;
        };
        if caller_thread == target_thread {
            return true;
        }
        let Some(caller_workspace) = canonical_workspace(&caller.workspace) else {
            return false;
        };
        let Some(target_workspace) = canonical_workspace(&target.workspace) else {
            return false;
        };
        let strict_descendant =
            target_workspace != caller_workspace && target_workspace.starts_with(&caller_workspace);
        strict_descendant
            || (same_directory_subchat_access(caller, target)
                && target_workspace == caller_workspace)
    }

    fn workspace_in_chat_scope(
        &self,
        controller: &Controller,
        caller_thread: ThreadId,
        workspace: &Path,
    ) -> bool {
        let Some(caller) = controller.thread(caller_thread) else {
            return false;
        };
        let Some(caller_workspace) = canonical_workspace(&caller.workspace) else {
            return false;
        };
        let Some(workspace) = canonical_workspace_for_authority(workspace) else {
            return false;
        };
        workspace == caller_workspace || workspace.starts_with(caller_workspace)
    }

    fn session_visible_to_parent(
        &self,
        controller: &Controller,
        caller_thread: ThreadId,
        session: &crate::app::ImportSession,
    ) -> bool {
        let Some(workspace) = canonical_workspace(&session.workspace) else {
            return false;
        };
        let matching_threads = controller
            .threads()
            .iter()
            .filter(|thread| {
                canonical_workspace(&thread.workspace).as_ref() == Some(&workspace)
                    && thread.segments.iter().any(|segment| {
                        segment.agent == session.agent
                            && segment.session_id.as_deref() == Some(&session.session_id)
                    })
            })
            .collect::<Vec<_>>();
        if matching_threads.is_empty() {
            self.workspace_in_chat_scope(controller, caller_thread, &workspace)
        } else {
            matching_threads
                .iter()
                .all(|thread| self.chat_target_in_scope(controller, caller_thread, thread.id))
        }
    }

    fn session_target_in_scope(
        &self,
        controller: &Controller,
        caller_thread: ThreadId,
        agent: AgentId,
        session_id: &str,
        workspace: &Path,
    ) -> bool {
        let Some(caller) = controller.thread(caller_thread) else {
            return false;
        };
        let Some(caller_workspace) = canonical_workspace(&caller.workspace) else {
            return false;
        };
        let Some(workspace) = canonical_workspace_for_authority(workspace) else {
            return false;
        };
        if workspace != caller_workspace {
            return workspace.starts_with(caller_workspace);
        }
        if caller.segments.iter().any(|segment| {
            segment.agent == agent && segment.session_id.as_deref() == Some(session_id)
        }) {
            return true;
        }
        let matches = controller
            .threads()
            .iter()
            .filter(|thread| {
                canonical_workspace(&thread.workspace).as_ref() == Some(&workspace)
                    && thread.segments.iter().any(|segment| {
                        segment.agent == agent && segment.session_id.as_deref() == Some(session_id)
                    })
            })
            .collect::<Vec<_>>();
        !matches.is_empty()
            && matches
                .iter()
                .all(|thread| self.chat_target_in_scope(controller, caller_thread, thread.id))
    }

    fn caller_can_see_thread(
        &self,
        caller: &Caller,
        controller: &Controller,
        target: ThreadId,
    ) -> bool {
        match caller {
            Caller::Owner { .. } => true,
            Caller::Parent { thread, .. } => self.chat_target_in_scope(controller, *thread, target),
            // Terminal grants have no chat binding and therefore carry no
            // workspace authority for discovery.
            Caller::Agent { .. } => false,
        }
    }

    fn event_scopes_for_caller(
        &self,
        caller: &Caller,
        controller: &Controller,
        scopes: &[String],
    ) -> Vec<String> {
        if caller.is_owner() {
            return scopes
                .iter()
                .filter(|scope| !scope.starts_with("import:chat:"))
                .cloned()
                .collect();
        }
        let caller_import_scope = match caller {
            Caller::Parent { thread, grant } => Some(chat_import_scope(&ImportCallerKey {
                thread: *thread,
                credential: grant.clone(),
            })),
            Caller::Agent { .. } => None,
            Caller::Owner { .. } => unreachable!(),
        };
        let visible_thread_scope = scopes.iter().any(|scope| {
            scope
                .strip_prefix("thread:")
                .and_then(|id| id.parse::<u64>().ok())
                .map(ThreadId::new)
                .is_some_and(|id| self.caller_can_see_thread(caller, controller, id))
        });
        scopes
            .iter()
            .filter_map(|scope| {
                if scope.starts_with("import:chat:") {
                    return (caller_import_scope.as_deref() == Some(scope.as_str()))
                        .then(|| "import".to_owned());
                }
                if scope == "import" {
                    return caller.is_owner().then(|| scope.clone());
                }
                if scope == "threads" {
                    return visible_thread_scope.then(|| scope.clone());
                }
                if let Some(id) = scope
                    .strip_prefix("thread:")
                    .and_then(|id| id.parse::<u64>().ok())
                    .map(ThreadId::new)
                {
                    return self
                        .caller_can_see_thread(caller, controller, id)
                        .then(|| scope.clone());
                }
                (!scope.starts_with("thread:")).then(|| scope.clone())
            })
            .collect()
    }

    fn session_visible_to_caller(
        &self,
        caller: &Caller,
        controller: &Controller,
        session: &crate::app::ImportSession,
    ) -> bool {
        match caller {
            Caller::Owner { .. } => true,
            Caller::Parent { thread, .. } => {
                self.session_visible_to_parent(controller, *thread, session)
            }
            Caller::Agent { .. } => false,
        }
    }

    fn visible_import_sessions(
        &self,
        caller: &Caller,
        controller: &Controller,
        sessions: &[ImportSession],
    ) -> Vec<ImportSession> {
        sessions
            .iter()
            .filter(|session| self.session_visible_to_caller(caller, controller, session))
            .cloned()
            .collect()
    }

    fn workspace_path_in_scope(
        &self,
        controller: &Controller,
        caller_thread: ThreadId,
        target_thread: ThreadId,
        workspace: &Path,
    ) -> bool {
        let Some(caller) = controller.thread(caller_thread) else {
            return false;
        };
        let Some(target) = controller.thread(target_thread) else {
            return false;
        };
        let Some(caller_workspace) = canonical_workspace(&caller.workspace) else {
            return false;
        };
        let Some(workspace) = canonical_workspace(workspace) else {
            return false;
        };
        (workspace != caller_workspace && workspace.starts_with(&caller_workspace))
            || (workspace == caller_workspace
                && (caller_thread == target_thread
                    || same_directory_subchat_access(caller, target)))
    }

    fn require_chat_target_authority(
        &self,
        caller: &Caller,
        target: ThreadId,
        operation: &str,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        let in_scope = self.caller_can_see_thread(caller, controller, target);
        self.require_chat_target_authority_scoped(
            caller, target, operation, "thread", in_scope, controller,
        )
    }

    fn require_chat_target_authority_scoped(
        &self,
        caller: &Caller,
        target: ThreadId,
        operation: &str,
        scope: &str,
        in_scope: bool,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        if caller.is_owner() {
            return Ok(());
        }
        let capability = catalog::chat_authority_capability(operation)
            .ok_or_else(ApiError::permission_denied)?;
        let reason = format!(
            "Access {operation} on thread {} with scope {scope}.",
            target.get()
        );
        self.require_scoped_chat_authority(
            caller,
            operation,
            capability,
            target.get().to_string(),
            scope,
            reason,
            in_scope,
            controller,
        )
    }

    fn require_session_resolve_authority(
        &self,
        caller: &Caller,
        agent: AgentId,
        session_id: &str,
        workspace: &str,
        controller: &mut Controller,
    ) -> Result<Option<ImportSession>, ApiError> {
        if caller.is_owner() {
            return Ok(None);
        }
        let workspace = lexical_absolute_workspace(workspace)?;
        let target = format!("{}:{session_id}", agent.as_str());
        let scope = lexical_workspace_scope(&workspace)?;
        let reason = format!(
            "Resolve ACP session metadata for {} in workspace {}.",
            agent.as_str(),
            workspace.display()
        );
        let attempt =
            self.approval_attempt(caller, "sessions.resolve".to_owned(), target, scope, reason)?;
        if let Some(request) = self.approvals.request_for_binding(&attempt)
            && request.status == ApprovalStatus::Approved
            && request.grant_status == Some(ApprovalGrantStatus::Active)
        {
            match self.approvals.session_binding(&request.id) {
                Some(SessionApprovalBinding::Unavailable) => {
                    // A decision made before the adapter exposed a row stays
                    // closed until the exact approved selector is positively
                    // observed. Once it appears, end that grant and require a
                    // fresh owner decision for the now-resolvable target.
                    let Some(current_workspace) =
                        canonical_workspace(&workspace).filter(|path| path.is_dir())
                    else {
                        return Err(ApiError::not_found("ACP session does not exist"));
                    };
                    if controller
                        .observed_import_session(agent, session_id, &current_workspace)
                        .is_none()
                    {
                        return Err(ApiError::not_found("ACP session does not exist"));
                    }
                    if let Some(grant_id) = request.grant_id.as_deref() {
                        self.approvals
                            .invalidate_grant(grant_id, "system:session_binding_changed")
                            .map_err(approval_api_error)?;
                    }
                    self.require_scoped_chat_authority(
                        caller,
                        "sessions.resolve",
                        "sessions.resolve",
                        attempt.target.clone(),
                        &attempt.scope,
                        attempt.reason.clone(),
                        false,
                        controller,
                    )?;
                    return Ok(None);
                }
                None => {
                    return Err(ApiError::not_found("ACP session does not exist"));
                }
                Some(SessionApprovalBinding::Resolved {
                    connector,
                    session_id: pinned_id,
                    canonical_workspace: pinned_workspace,
                    metadata,
                }) => {
                    // A temporarily missing or unresolvable selector is not
                    // evidence that the approved object changed.
                    let Some(current_workspace) =
                        canonical_workspace(&workspace).filter(|path| path.is_dir())
                    else {
                        return Err(ApiError::not_found("ACP session does not exist"));
                    };
                    if connector == agent.as_str()
                        && pinned_id == session_id
                        && pinned_workspace == current_workspace
                    {
                        let session = metadata
                            .map(|metadata| ImportSession {
                                agent,
                                session_id: pinned_id,
                                workspace: pinned_workspace,
                                title: metadata.title,
                                updated_at: metadata.updated_at,
                            })
                            .or_else(|| {
                                controller.observed_import_session(
                                    agent,
                                    session_id,
                                    &current_workspace,
                                )
                            });
                        return session
                            .map(Some)
                            .ok_or_else(|| ApiError::not_found("ACP session does not exist"));
                    }

                    // Only a positively observed replacement tuple proves a
                    // retarget. A scan reset or missing row leaves the grant
                    // untouched and the selector unavailable.
                    if controller
                        .observed_import_session(agent, session_id, &current_workspace)
                        .is_none()
                    {
                        return Err(ApiError::not_found("ACP session does not exist"));
                    }
                    if let Some(grant_id) = request.grant_id.as_deref() {
                        self.approvals
                            .invalidate_grant(grant_id, "system:session_binding_changed")
                            .map_err(approval_api_error)?;
                    }
                    self.require_scoped_chat_authority(
                        caller,
                        "sessions.resolve",
                        "sessions.resolve",
                        attempt.target.clone(),
                        &attempt.scope,
                        attempt.reason.clone(),
                        false,
                        controller,
                    )?;
                    return Ok(None);
                }
            }
        }
        let target = attempt.target.clone();
        let scope = attempt.scope.clone();
        let reason = attempt.reason.clone();
        let in_scope = match caller {
            Caller::Parent { thread, .. } => {
                // Resolve only a lexically local candidate so symlinked
                // ancestors cannot widen scope. The final path is validated
                // after this authority check; outside values pend directly.
                let caller_workspace = controller
                    .thread(*thread)
                    .and_then(|thread| canonical_workspace(&thread.workspace));
                let candidate_is_local = caller_workspace
                    .as_ref()
                    .is_some_and(|root| workspace == *root || workspace.starts_with(root));
                candidate_is_local
                    && canonical_workspace_for_authority(&workspace).is_some_and(|canonical| {
                        self.session_target_in_scope(
                            controller, *thread, agent, session_id, &canonical,
                        )
                    })
            }
            Caller::Agent { .. } => false,
            Caller::Owner { .. } => true,
        };
        self.require_scoped_chat_authority(
            caller,
            "sessions.resolve",
            "sessions.resolve",
            target,
            &scope,
            reason,
            in_scope,
            controller,
        )?;
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn require_scoped_chat_authority(
        &self,
        caller: &Caller,
        operation: &str,
        capability: &str,
        target: String,
        scope: &str,
        reason: String,
        in_scope: bool,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        let attempt = self.approval_attempt(
            caller,
            capability.to_owned(),
            target,
            scope.to_owned(),
            reason.clone(),
        )?;
        if self.approvals.allows(&attempt) {
            return Ok(());
        }
        let request = self.approvals.request_for_binding(&attempt);
        if let Some(request) = &request {
            match (request.status, request.grant_status) {
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => {
                    return Err(ApiError::grant_revoked(
                        &request.id,
                        request.grant_id.as_deref().unwrap_or(""),
                    ));
                }
                (ApprovalStatus::Approved, None) => return Err(ApiError::permission_denied()),
                _ => {}
            }
        }

        // Check the configured profile allowlist before considering an
        // in-scope automatic path. An exact approval above remains authoritative.
        let policy_allows = self.grants.policy_allows(operation);
        let auto_allowed = in_scope_auto_allowed(operation);
        if in_scope && policy_allows && auto_allowed {
            return Ok(());
        }
        if let Some(request) = request {
            match (request.status, request.grant_status) {
                (ApprovalStatus::Pending, _) => {
                    if capability == "sessions.resolve" {
                        controller.refresh_approval_pins();
                    }
                    return Err(ApiError::permission_request_pending(&request.id));
                }
                (ApprovalStatus::Denied, _) => {
                    return Err(ApiError::permission_request_denied(&request.id));
                }
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => {
                    return Err(ApiError::grant_revoked(
                        &request.id,
                        request.grant_id.as_deref().unwrap_or(""),
                    ));
                }
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated)) => {}
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => return Ok(()),
                (ApprovalStatus::Approved, None) => return Err(ApiError::permission_denied()),
            }
        }
        let (request, _) = self
            .approvals
            .request(attempt)
            .map_err(approval_api_error)?;
        if capability == "sessions.resolve" {
            controller.refresh_approval_pins();
        }
        match (request.status, request.grant_status) {
            (ApprovalStatus::Pending, _) => Err(ApiError::permission_request_pending(&request.id)),
            (ApprovalStatus::Denied, _) => Err(ApiError::permission_request_denied(&request.id)),
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked)) => Err(
                ApiError::grant_revoked(&request.id, request.grant_id.as_deref().unwrap_or("")),
            ),
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated)) => {
                Err(ApiError::permission_request_pending(&request.id))
            }
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => Ok(()),
            (ApprovalStatus::Approved, None) => Err(ApiError::permission_denied()),
        }
    }

    fn chat_target_authorized(
        &self,
        caller: &Caller,
        target: ThreadId,
        capability: &str,
        controller: &Controller,
    ) -> bool {
        if !self.caller_can_see_thread(caller, controller, target) {
            return false;
        }
        if caller.is_owner() {
            return true;
        }
        let attempt = self.approval_attempt(
            caller,
            capability.to_owned(),
            target.get().to_string(),
            "thread".into(),
            format!("Access {capability} on thread {}.", target.get()),
        );
        let Ok(attempt) = attempt else {
            return false;
        };
        if self.approvals.allows(&attempt) {
            return true;
        }
        let policy_allows = self.grants.policy_allows("events.subscribe");
        policy_allows && in_scope_auto_allowed("events.subscribe")
    }

    fn global_event_authorized(&self, caller: &Caller, manual: bool) -> bool {
        let Some(spec) = catalog::operation("events.subscribe") else {
            return false;
        };
        let Ok(attempt) =
            self.operation_approval_attempt(caller, &spec, &Params { value: json!({}) })
        else {
            return false;
        };
        if self.approvals.allows(&attempt) {
            return true;
        }
        match caller {
            Caller::Parent { .. } => {
                self.grants.policy_explicitly_allows("events.subscribe")
                    || (manual && self.grants.policy_allows("events.subscribe"))
            }
            Caller::Agent { grant, .. } => {
                self.grants.policy_explicitly_allows("events.subscribe")
                    || self.grants.get(grant).is_some_and(|grant| {
                        grant.allows("events.subscribe", "events", false, unix_now())
                            && self.grants.policy_allows("events.subscribe")
                    })
            }
            Caller::Owner { .. } => true,
        }
    }

    fn require_transcript_access(
        &self,
        caller: &Caller,
        target: ThreadId,
        spec: &OperationSpec,
    ) -> Result<(), ApiError> {
        let Caller::Parent { thread, grant } = caller else {
            return Ok(());
        };
        let read_spec =
            catalog::operation("threads.read").ok_or_else(ApiError::method_not_found)?;
        if !transcript_gated_operation(spec.id) {
            return Ok(());
        }
        if self.parent_manual_allows(*thread, grant, &read_spec)
            || self.grants.policy_explicitly_allows("threads.read")
        {
            return Ok(());
        }
        self.require_approval(
            caller,
            "threads.read",
            target,
            format!("Read thread {}.", target.get()),
        )
    }

    #[must_use]
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown
    }

    #[cfg(test)]
    pub(crate) fn event_sequence(&self) -> u64 {
        self.next_seq
    }

    /// Injects the current revocable grant into each ACP launch
    /// context. Every ACP launch is marked as an agent caller so the CLI never
    /// falls back to ambient owner-token discovery; a caller without a grant
    /// gets no token and therefore only default-deny access.
    pub fn apply_launch_environment(&self, controller: &mut Controller) {
        controller.set_parent_grants(self.parent_grants.clone());
        controller.set_approval_store(self.approvals.clone());
        controller.set_default_agent_launch_env(vec![
            (
                "AKERFLUX_CLI".to_owned(),
                std::env::current_exe()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| "akerflux".into()),
            ),
            ("AKERFLUX_ENDPOINT".to_owned(), self.endpoint.clone()),
            ("AKERFLUX_CALLER".to_owned(), "agent".to_owned()),
            (
                "AKERFLUX_PROFILE".to_owned(),
                self.profile.dir().display().to_string(),
            ),
        ]);
        let settings = controller.agent_settings();
        let ids = settings
            .ids()
            .chain(
                agents::SPECS
                    .iter()
                    .map(|spec| spec.id)
                    .filter(|agent| settings.get(*agent).is_none() && !settings.is_missing(*agent)),
            )
            .collect::<Vec<_>>();
        for agent in ids {
            if let Some(grant) = self.grants.active_injected_for_agent(&agent.as_str()) {
                controller.set_agent_launch_env(
                    agent,
                    vec![("AKERFLUX_GRANT".into(), grant.token.clone())],
                );
            } else {
                controller.clear_agent_launch_env(agent);
            }
        }
    }

    /// The persisted terminal policy and a catalog-shaped view for the
    /// Settings tree. The UI rebuilds only when this revision changes.
    #[must_use]
    pub fn terminal_policy_json(&self) -> Value {
        terminal_policy_json(&self.grants.policy_allow())
    }

    #[must_use]
    pub fn terminal_policy_revision(&self) -> u64 {
        self.terminal_revision
    }

    #[must_use]
    pub fn terminal_policy_allow(&self) -> Vec<String> {
        self.grants.policy_allow()
    }

    pub fn set_terminal_policy(
        &mut self,
        controller: &mut Controller,
        allow: Vec<String>,
    ) -> Result<(), String> {
        self.grants.set_policy(allow)?;
        self.terminal_revision = self.terminal_revision.saturating_add(1);
        self.publish_terminal_change(controller);
        Ok(())
    }

    pub fn set_terminal_group(
        &mut self,
        controller: &mut Controller,
        group: &str,
        enabled: bool,
    ) -> Result<(), String> {
        self.grants.set_policy_group(group, enabled)?;
        self.terminal_revision = self.terminal_revision.saturating_add(1);
        self.publish_terminal_change(controller);
        Ok(())
    }

    pub fn set_terminal_action(
        &mut self,
        controller: &mut Controller,
        action: &str,
        enabled: bool,
    ) -> Result<(), String> {
        self.grants.set_policy_action(action, enabled)?;
        self.terminal_revision = self.terminal_revision.saturating_add(1);
        self.publish_terminal_change(controller);
        Ok(())
    }

    fn publish_terminal_change(&mut self, controller: &mut Controller) {
        self.emit(
            controller,
            vec!["terminal".to_owned()],
            "changed",
            json!({ "policy": "terminal", "scopes": ["terminal"] }),
        );
    }

    /// Accepts connections and applies complete request frames.
    pub fn poll(&mut self, controller: &mut Controller) -> bool {
        self.accept_connections();
        self.drain_completed_checks(controller);
        let mut changed = false;
        let mut index = 0;
        while index < self.peers.len() && !self.shutdown {
            let lines = self.read_peer(index);
            for line in lines {
                if self.peers.get(index).is_none_or(|peer| peer.closed) {
                    break;
                }
                let before = controller.revision();
                self.process_line(index, &line, controller);
                if controller.revision() != before {
                    changed = true;
                }
                if self.shutdown {
                    break;
                }
            }
            index += 1;
        }
        self.flush_all();
        changed
    }

    /// Publishes one scoped change event when the controller revision advanced
    /// and the observable state differs from the last published snapshot. The
    /// revision check keeps polling cheap; the fingerprint check suppresses
    /// events for revisions without observable changes.
    pub fn publish(&mut self, controller: &mut Controller) {
        let revision = controller.revision();
        if revision == self.published_revision {
            return;
        }
        self.published_revision = revision;
        let next = Fingerprints::read(controller);
        if next == self.fingerprints {
            return;
        }
        let scopes = self.fingerprints.changes(&next);
        self.fingerprints = next;
        let extra = json!({ "scopes": scopes });
        self.emit(controller, scopes, "changed", extra);
    }

    fn emit(&mut self, controller: &mut Controller, scopes: Vec<String>, kind: &str, extra: Value) {
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        let mut params = json!({
            "seq": seq,
            "revision": controller.revision(),
            "instance": self.instance,
            "kind": kind
        });
        if let (Some(target), Value::Object(values)) = (params.as_object_mut(), extra) {
            for (key, value) in values {
                target.insert(key, value);
            }
        }
        self.event_log.push_back(EventRecord {
            seq,
            scopes: scopes.clone(),
            params: params.clone(),
        });
        while self.event_log.len() > EVENT_RETENTION {
            self.event_log.pop_front();
        }
        for index in 0..self.peers.len() {
            if !self.peer_may_receive_events(index, controller) {
                self.peers[index].subscriptions.clear();
                continue;
            }
            let Some(caller) = self.peers[index].caller.clone() else {
                continue;
            };
            let visible_scopes = self.event_scopes_for_caller(&caller, controller, &scopes);
            if !matches_scopes(&self.peers[index].subscriptions, &visible_scopes) {
                continue;
            }
            if self.peers[index].overflow_event_queue() {
                continue;
            }
            if !self.peers[index].resync_pending {
                let mut event = params.clone();
                if self.peers[index].parent_scoped_events {
                    event["scopes"] = json!(
                        visible_scopes
                            .iter()
                            .filter(|scope| self.peers[index].subscriptions.contains(*scope))
                            .collect::<Vec<_>>()
                    );
                }
                self.peers[index].queue_notification("event", event);
                self.peers[index].last_seq = seq;
            }
        }
        let resync = (0..self.peers.len())
            .filter(|index| self.peers[*index].resync_pending)
            .collect::<Vec<_>>();
        for index in resync {
            let subscriptions = self.peers[index].subscriptions.clone();
            let Some(caller) = self.peers[index].caller.clone() else {
                continue;
            };
            let state = self.snapshot(&caller, controller, &subscriptions);
            self.peers[index].resync_pending = false;
            self.peers[index].last_seq = seq;
            self.peers[index].queue_notification(
                "event",
                json!({
                    "seq": seq,
                    "revision": controller.revision(),
                    "instance": self.instance,
                    "kind": "resync_required",
                    "state": state
                }),
            );
        }
        self.flush_all();
    }

    fn drain_completed_checks(&mut self, controller: &mut Controller) {
        let mut completed = Vec::new();
        while let Ok(check) = self.check_rx.try_recv() {
            completed.push(check);
        }
        for check in completed {
            if let Some(peer) = self
                .peers
                .iter_mut()
                .find(|peer| peer.id == check.peer && !peer.closed)
            {
                peer.queue_result(check.id, check.result.clone());
            }
            self.emit(
                controller,
                vec!["agents".into()],
                "agents.check",
                check.result,
            );
        }
    }

    fn accept_connections(&mut self) {
        while self.peers.len() < MAX_CONNECTIONS {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
                    let id = self.next_peer_id;
                    self.next_peer_id = self.next_peer_id.wrapping_add(1);
                    self.peers.push(Peer::new(id, stream));
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    fn read_peer(&mut self, index: usize) -> Vec<String> {
        let Some(peer) = self.peers.get_mut(index) else {
            return Vec::new();
        };
        if peer.closed {
            return Vec::new();
        }
        let mut buffer = [0u8; 8192];
        loop {
            match peer.stream.read(&mut buffer) {
                Ok(0) => {
                    peer.closed = true;
                    break;
                }
                Ok(read) => peer.read.extend_from_slice(&buffer[..read]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::TimedOut => break,
                Err(_) => {
                    peer.closed = true;
                    break;
                }
            }
        }
        let mut lines = Vec::new();
        while let Some(position) = peer.read.iter().position(|byte| *byte == b'\n') {
            let line = peer.read.drain(..=position).collect::<Vec<_>>();
            let line = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]).into_owned();
            if !line.trim().is_empty() {
                lines.push(line);
            }
        }
        if peer.read.len() > MAX_REQUEST_BYTES {
            peer.closed = true;
        }
        lines
    }

    fn process_line(&mut self, index: usize, line: &str, controller: &mut Controller) {
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                if let Some(peer) = self.peers.get_mut(index) {
                    peer.queue_error(Value::Null, &ApiError::parse(error.to_string()));
                }
                return;
            }
        };
        let Some(id) = value.get("id").cloned() else {
            return;
        };
        if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if let Some(peer) = self.peers.get_mut(index) {
                peer.queue_error(id, &ApiError::invalid_request("jsonrpc must be \"2.0\""));
            }
            return;
        }
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let Some(method) = method else {
            if let Some(peer) = self.peers.get_mut(index) {
                peer.queue_error(id, &ApiError::invalid_request("method must be a string"));
            }
            return;
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        if method == "auth" {
            let (result, error) = self.authenticate(index, params);
            if let Some(peer) = self.peers.get_mut(index) {
                match (result, error) {
                    (Some(result), _) => peer.queue_result(id, result),
                    (_, Some(error)) => peer.queue_error(id, &error),
                    _ => {}
                }
            }
            return;
        }
        let Some(caller) = self.peers.get(index).and_then(|peer| peer.caller.clone()) else {
            if let Some(peer) = self.peers.get_mut(index) {
                peer.queue_error(id, &ApiError::permission_denied());
            }
            return;
        };
        if method == "agents.check" {
            self.start_agent_check(index, id, params, controller);
            return;
        }
        let outcome = match method.as_str() {
            "events.subscribe" => self
                .authorize(&caller, &method)
                .and_then(|spec| self.subscribe(index, params, controller, &spec)),
            "events.unsubscribe" => self
                .authorize(&caller, &method)
                .and_then(|spec| {
                    Params::new(params)?.validate(&spec)?;
                    Ok(())
                })
                .map(|()| {
                    if let Some(peer) = self.peers.get_mut(index) {
                        peer.subscriptions.clear();
                    }
                    json!({ "subscribed": false })
                }),
            _ => self.dispatch(&caller, &method, params, controller),
        };
        if let Ok(result) = &outcome
            && !matches!(method.as_str(), "events.subscribe" | "events.unsubscribe")
        {
            controller.plugin_action_post(&method, result);
        }
        if let Some(peer) = self.peers.get_mut(index) {
            match outcome {
                Ok(result) => peer.queue_result(id, result),
                Err(error) => peer.queue_error(id, &error),
            }
        }
    }

    /// Runs one ACP initialize handshake on a worker so a stalled adapter never
    /// blocks the state-owning loop. The result is written when the worker
    /// completes and is also published as a scoped `agents.check` event.
    fn start_agent_check(
        &mut self,
        index: usize,
        id: Value,
        params: Value,
        controller: &Controller,
    ) {
        let prepared = self
            .peers
            .get(index)
            .and_then(|peer| peer.caller.clone())
            .ok_or_else(ApiError::permission_denied)
            .and_then(|caller| self.authorize(&caller, "agents.check"))
            .and_then(|spec| {
                let params = Params::new(params)?;
                params.validate(&spec)?;
                let agent = parse_agent(params.required_str("agent")?)?;
                let timeout = params
                    .optional_u64("timeout_ms")?
                    .unwrap_or(8000)
                    .clamp(1, 120_000);
                let setting = controller
                    .agent_setting(agent)
                    .ok_or_else(|| ApiError::not_found("ACP connector does not exist"))?;
                Ok((
                    agent,
                    setting.command,
                    setting.args,
                    setting.env,
                    Duration::from_millis(timeout),
                ))
            });
        let (agent, command, args, env, timeout) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if let Some(peer) = self.peers.get_mut(index) {
                    peer.queue_error(id, &error);
                }
                return;
            }
        };
        let Some(peer) = self.peers.get(index).map(|peer| peer.id) else {
            return;
        };
        let tx = self.check_tx.clone();
        let error_id = id.clone();
        let spawn = thread::Builder::new()
            .name(format!("akerflux-check-{}", agent.as_str()))
            .spawn(move || {
                let result = check_json(agent, &command, &args, &env, timeout);
                let _ = tx.send(CompletedCheck { peer, id, result });
            });
        if let Err(error) = spawn
            && let Some(peer) = self.peers.get_mut(index)
        {
            peer.queue_error(
                error_id,
                &ApiError::internal(format!("could not start the agent check: {error}")),
            );
        }
    }

    fn authenticate(&mut self, index: usize, params: Value) -> (Option<Value>, Option<ApiError>) {
        let Some(token) = params
            .get("token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
        else {
            return (None, Some(ApiError::permission_denied()));
        };
        let caller = if token == self.owner_token {
            Caller::Owner {
                client: "owner".into(),
            }
        } else if let Some(grant) = self.grants.by_token(token) {
            let now = unix_now();
            if !grant.active(now) {
                return (None, Some(ApiError::permission_denied()));
            }
            Caller::Agent {
                id: grant.caller.clone(),
                grant: grant.id.clone(),
                agent: grant.agent.clone(),
            }
        } else if let Some((thread, grant)) = self.parent_grants.authenticate(token) {
            Caller::Parent {
                thread,
                grant: grant.id,
            }
        } else {
            return (None, Some(ApiError::permission_denied()));
        };
        if let Some(peer) = self.peers.get_mut(index) {
            peer.caller = Some(caller.clone());
        }
        (Some(json!({ "authorized": true, "caller": caller })), None)
    }

    fn subscribe(
        &mut self,
        index: usize,
        params: Value,
        controller: &mut Controller,
        spec: &OperationSpec,
    ) -> Result<Value, ApiError> {
        let params = Params::new(params)?;
        params.validate(spec)?;
        let scopes = params
            .optional_string_array("scopes")?
            .unwrap_or_else(|| vec!["app".into()]);
        if scopes.len() > MAX_SCOPES {
            return Err(ApiError::invalid_params("too many scopes"));
        }
        for scope in &scopes {
            validate_scope(scope)?;
        }
        let caller = self
            .peers
            .get(index)
            .and_then(|peer| peer.caller.clone())
            .ok_or_else(ApiError::permission_denied)?;
        let parent_scope = !caller.is_owner();
        let manual_events = if let Caller::Parent { thread, grant } = &caller {
            let manual = self.parent_manual_allows(*thread, grant, spec);
            let mut authorized = BTreeSet::new();
            let mut first_scope_error = None;
            for scope in &scopes {
                if let Some(id) = parse_event_thread_scope(scope)? {
                    // A failed target scope creates or reuses its approval
                    // request, while other authorized scopes remain active.
                    match self.require_chat_target_authority(
                        &caller,
                        id,
                        "events.subscribe",
                        controller,
                    ) {
                        Ok(()) => {
                            authorized.insert(scope.clone());
                        }
                        Err(error) => {
                            first_scope_error.get_or_insert(error);
                        }
                    }
                } else {
                    match self.require_operation_authority(
                        &caller,
                        spec,
                        &Params { value: json!({}) },
                        controller,
                    ) {
                        Ok(()) => {
                            authorized.insert(scope.clone());
                        }
                        Err(error) => {
                            first_scope_error.get_or_insert(error);
                        }
                    }
                }
            }
            if authorized.is_empty()
                && let Some(error) = first_scope_error
            {
                return Err(error);
            }
            let allowed = authorized.into_iter().collect::<Vec<_>>();
            return self.subscribe_authorized(
                index,
                params,
                &caller,
                controller,
                &allowed,
                parent_scope,
                manual,
            );
        } else {
            false
        };
        if matches!(caller, Caller::Agent { .. }) {
            let mut authorized = BTreeSet::new();
            let mut first_scope_error = None;
            for scope in &scopes {
                let params = parse_event_thread_scope(scope)?
                    .map(|thread| json!({"thread": thread.get()}))
                    .unwrap_or_else(|| json!({}));
                match self.require_operation_authority(
                    &caller,
                    spec,
                    &Params { value: params },
                    controller,
                ) {
                    Ok(()) => {
                        authorized.insert(scope.clone());
                    }
                    Err(error) => {
                        first_scope_error.get_or_insert(error);
                    }
                }
            }
            if authorized.is_empty()
                && let Some(error) = first_scope_error
            {
                return Err(error);
            }
            let allowed = authorized.into_iter().collect::<Vec<_>>();
            return self.subscribe_authorized(
                index,
                params,
                &caller,
                controller,
                &allowed,
                parent_scope,
                manual_events,
            );
        }
        self.subscribe_authorized(
            index,
            params,
            &caller,
            controller,
            &scopes,
            parent_scope,
            manual_events,
        )
    }

    fn subscribe_authorized(
        &mut self,
        index: usize,
        params: Params,
        caller: &Caller,
        controller: &mut Controller,
        scopes: &[String],
        parent_scope: bool,
        manual_events: bool,
    ) -> Result<Value, ApiError> {
        let last_seq = params.optional_u64("last_seq")?;
        let requested_instance = params.optional_str("instance")?;
        let min_retained = self
            .event_log
            .front()
            .map_or(self.next_seq, |event| event.seq);
        let too_old = last_seq
            .is_some_and(|last| last < self.next_seq && last.saturating_add(1) < min_retained);
        let too_new = last_seq.is_some_and(|last| last > self.next_seq);
        let instance_mismatch =
            requested_instance.is_some_and(|instance| instance != self.instance);
        let resync = too_old || too_new || instance_mismatch;
        let subscription: BTreeSet<String> = scopes.iter().cloned().collect();
        let mut replay = Vec::new();
        if !resync && let Some(last_seq) = last_seq {
            replay = self
                .event_log
                .iter()
                .filter_map(|event| {
                    if event.seq <= last_seq {
                        return None;
                    }
                    let visible_scopes =
                        self.event_scopes_for_caller(caller, controller, &event.scopes);
                    if !matches_scopes(&subscription, &visible_scopes) {
                        return None;
                    }
                    let mut params = event.params.clone();
                    if parent_scope {
                        params["scopes"] = json!(
                            visible_scopes
                                .iter()
                                .filter(|scope| subscription.contains(*scope))
                                .collect::<Vec<_>>()
                        );
                    }
                    Some(params)
                })
                .collect();
        }
        if let Some(peer) = self.peers.get_mut(index) {
            peer.subscriptions = subscription.clone();
            peer.parent_scoped_events = parent_scope;
            peer.parent_manual_events = manual_events;
            peer.last_seq = self.next_seq;
        }
        Ok(json!({
            "subscribed": true,
            "scopes": subscription,
            "seq": self.next_seq,
            "instance": self.instance,
            "resync": resync,
            "replay": replay,
            "state": resync.then(|| self.snapshot(caller, controller, &subscription))
        }))
    }

    fn snapshot(
        &mut self,
        caller: &Caller,
        controller: &mut Controller,
        scopes: &BTreeSet<String>,
    ) -> Value {
        let everything = scopes.contains("all") || scopes.contains("app");
        let import_state = (everything || scopes.contains("import"))
            .then(|| import_json_for(self, caller, controller));
        let wants_thread = |id: u64| {
            everything || scopes.contains("threads") || scopes.contains(&format!("thread:{id}"))
        };
        let visible_thread =
            |thread: &Thread| self.caller_can_see_thread(caller, controller, thread.id);
        let threads = controller
            .threads()
            .iter()
            .filter(|thread| visible_thread(thread) && wants_thread(thread.id.get()))
            .map(|thread| thread_summary(controller, thread))
            .collect::<Vec<_>>();
        let selection = controller
            .selection()
            .filter(|selected| controller.thread(*selected).is_some_and(visible_thread));
        let mut state = json!({
            "instance": self.instance,
            "seq": self.next_seq,
            "revision": controller.revision()
        });
        if everything || scopes.contains("threads") || scopes.contains("selection") {
            state["selection"] = json!(selection.map(ThreadId::get));
        }
        if everything
            || scopes.contains("threads")
            || scopes.iter().any(|scope| scope.starts_with("thread:"))
        {
            state["threads"] = json!(threads);
        }
        if everything || scopes.contains("agents") {
            state["agents"] = json!(agent_rows(controller));
        }
        if everything || scopes.contains("preferences") {
            state["preferences"] = preferences_json(controller);
        }
        if let Some(import_state) = import_state {
            state["import"] = import_state;
        }
        if everything || scopes.contains("permissions") {
            state["permissions"] = json!(
                controller
                    .threads()
                    .iter()
                    .filter(|thread| visible_thread(thread))
                    .filter_map(|thread| controller.permission_for(thread.id))
                    .map(permission_json)
                    .collect::<Vec<_>>()
            );
        }
        if everything || scopes.contains("plugins") {
            state["plugins"] = json!(plugin_rows(controller));
            state["views"] = json!(controller.plugin_views().unwrap_or_default());
        }
        if everything
            || scopes.contains("session")
            || scopes.iter().any(|scope| scope.starts_with("thread:"))
        {
            let configs = controller
                .threads()
                .iter()
                .filter(|thread| visible_thread(thread) && wants_thread(thread.id.get()))
                .map(|thread| {
                    (
                        thread.id.get().to_string(),
                        config_state_json(
                            &controller.session_config(thread.id),
                            controller.can_compact(thread.id),
                        ),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            state["configs"] = json!(configs);
        }
        if !matches!(caller, Caller::Parent { .. })
            && (everything
                || scopes.contains("diff")
                || scopes.iter().any(|scope| scope.starts_with("thread:")))
        {
            let diffs = controller
                .threads()
                .iter()
                .filter(|thread| visible_thread(thread) && wants_thread(thread.id.get()))
                .filter_map(|thread| {
                    controller.diff_snapshot(thread.id).and_then(|snapshot| {
                        serde_json::to_value(snapshot)
                            .ok()
                            .map(|value| (thread.id.get().to_string(), value))
                    })
                })
                .collect::<BTreeMap<_, _>>();
            state["diffs"] = json!(diffs);
        }
        state
    }

    fn authorize(&self, caller: &Caller, operation: &str) -> Result<OperationSpec, ApiError> {
        let spec = catalog::operation(operation).ok_or_else(ApiError::method_not_found)?;
        if let Caller::Parent { thread, grant } = caller {
            if self.parent_grants.get(*thread, grant).is_none() {
                return Err(ApiError::no_standing_grant());
            }
            return Ok(spec);
        }
        if !caller.is_owner() {
            let Caller::Agent { grant, .. } = caller else {
                return Err(ApiError::no_standing_grant());
            };
            let Some(grant) = self.grants.get(grant) else {
                return Err(ApiError::no_standing_grant());
            };
            if !grant.active(unix_now()) {
                return Err(ApiError::no_standing_grant());
            }
        }
        Ok(spec)
    }

    fn parent_manual_allows(&self, thread: ThreadId, id: &str, spec: &OperationSpec) -> bool {
        self.parent_grants
            .get(thread, id)
            .and_then(|grant| grant.manual_token)
            .and_then(|token| self.grants.by_token(&token))
            .is_some_and(|grant| grant.allows(spec.id, spec.group, spec.owner_only, unix_now()))
    }

    fn peer_may_receive_events(&mut self, index: usize, controller: &Controller) -> bool {
        let Some(peer) = self.peers.get(index) else {
            return false;
        };
        let Some(caller) = peer.caller.clone() else {
            return false;
        };
        let subscriptions = peer.subscriptions.clone();
        let manual_events = peer.parent_manual_events;
        let Ok(_spec) = self.authorize(&caller, "events.subscribe") else {
            return false;
        };
        if matches!(caller, Caller::Parent { .. }) {
            let authorized = subscriptions
                .iter()
                .filter(|scope| {
                    if let Ok(Some(id)) = parse_event_thread_scope(scope) {
                        self.chat_target_authorized(&caller, id, "events.subscribe", controller)
                    } else {
                        self.global_event_authorized(&caller, manual_events)
                    }
                })
                .cloned()
                .collect::<BTreeSet<_>>();
            if let Some(peer) = self.peers.get_mut(index) {
                peer.subscriptions = authorized.clone();
            }
            return !authorized.is_empty();
        }
        if matches!(caller, Caller::Agent { .. }) {
            let authorized = subscriptions
                .iter()
                .filter(|scope| {
                    if let Ok(Some(target)) = parse_event_thread_scope(scope) {
                        self.approval_attempt(
                            &caller,
                            "events.subscribe".into(),
                            target.get().to_string(),
                            "thread".into(),
                            format!("Subscribe to thread {} events.", target.get()),
                        )
                        .is_ok_and(|attempt| self.approvals.allows(&attempt))
                            || self.global_event_authorized(&caller, false)
                    } else {
                        self.global_event_authorized(&caller, false)
                    }
                })
                .cloned()
                .collect::<BTreeSet<_>>();
            if let Some(peer) = self.peers.get_mut(index) {
                peer.subscriptions = authorized.clone();
            }
            return !authorized.is_empty();
        }
        true
    }

    fn revoke_peer_grants(&mut self, grant_id: &str) {
        // Revocation notices are targeted at the revoked caller and are not
        // replayed, but they still consume a monotonic host sequence number.
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        let params = json!({
            "seq": seq,
            "instance": self.instance,
            "kind": "grant_revoked",
            "grant": grant_id
        });
        for peer in &mut self.peers {
            if let Some(Caller::Agent { grant, .. }) = &peer.caller
                && grant == grant_id
            {
                peer.subscriptions.clear();
                peer.last_seq = seq;
                peer.queue_notification("event", params.clone());
            }
        }
    }

    fn dispatch(
        &mut self,
        caller: &Caller,
        method: &str,
        params: Value,
        controller: &mut Controller,
    ) -> Result<Value, ApiError> {
        let spec = self.authorize(caller, method)?;
        let params = Params::new(params)?;
        params.validate(&spec)?;
        let mut resolved_session = None;
        let parent_chat_operation = matches!(caller, Caller::Parent { .. })
            && catalog::chat_authority_capability(spec.id).is_some();
        let approval_lifecycle_read = matches!(
            spec.id,
            "permissions.request" | "permissions.requests" | "permissions.status"
        );
        let parent_session_resolve =
            matches!(caller, Caller::Parent { .. }) && spec.id == "sessions.resolve";
        if !parent_chat_operation && !approval_lifecycle_read && !parent_session_resolve {
            self.require_operation_authority(caller, &spec, &params, controller)?;
        }
        if spec.id == "sessions.resolve" && !caller.is_owner() {
            let agent = parse_agent(params.required_str("agent")?)?;
            let session_id = params.required_str("session_id")?;
            if session_id.is_empty() {
                return Err(ApiError::invalid_params("session_id must not be empty"));
            }
            let workspace = params.required_str("workspace")?;
            resolved_session = self.require_session_resolve_authority(
                caller, agent, session_id, workspace, controller,
            )?;
            let workspace = canonical_workspace_param(workspace)?;
            if !workspace.is_dir() {
                return Err(ApiError::invalid_params(
                    "workspace must be an existing directory",
                ));
            }
        }
        if matches!(caller, Caller::Agent { .. })
            && matches!(spec.id, "threads.read" | "threads.resolve")
        {
            let target = thread_id(&params)?;
            let in_scope = self.caller_can_see_thread(caller, controller, target);
            self.require_chat_target_authority_scoped(
                caller, target, spec.id, "thread", in_scope, controller,
            )?;
        }
        if let Caller::Parent {
            thread: caller_thread,
            ..
        } = caller
        {
            let Some(_capability) = catalog::chat_authority_capability(spec.id) else {
                // Non-targeted routes still pass through the shared operation
                // authority and approval evaluator above.
                return self.dispatch_authorized(
                    caller,
                    spec,
                    params,
                    controller,
                    resolved_session,
                );
            };
            if spec.id == "threads.create" {
                let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
                if !workspace.is_dir() {
                    return Err(ApiError::invalid_params(
                        "workspace must be an existing directory",
                    ));
                }
                let in_scope = controller
                    .thread(*caller_thread)
                    .and_then(|thread| canonical_workspace(&thread.workspace))
                    .zip(canonical_workspace(&workspace))
                    .is_some_and(|(caller, workspace)| {
                        workspace != caller && workspace.starts_with(&caller)
                    });
                let scope = workspace_scope(&workspace)?;
                self.require_chat_target_authority_scoped(
                    caller,
                    *caller_thread,
                    spec.id,
                    &scope,
                    in_scope,
                    controller,
                )?;
            } else if spec.id == "subagents.create" {
                if controller
                    .thread(*caller_thread)
                    .is_some_and(|thread| thread.subagent.is_some())
                {
                    // This depth limit cannot be changed by approval, so
                    // reject before creating an approval request.
                    return Err(ApiError::invalid_state(
                        "A subchat cannot create a subagent.",
                    ));
                }
                self.require_chat_target_authority_scoped(
                    caller,
                    *caller_thread,
                    spec.id,
                    "thread",
                    true,
                    controller,
                )?;
            } else if spec.id == "subagents.stop" && params.optional_bool("all")?.unwrap_or(false) {
                let targets = controller
                    .threads()
                    .iter()
                    .filter(|thread| {
                        thread.status == crate::domain::ThreadStatus::Running
                            && thread
                                .subagent
                                .as_ref()
                                .is_some_and(|child| child.parent == *caller_thread)
                    })
                    .map(|thread| thread.id)
                    .collect::<Vec<_>>();
                for target in targets {
                    self.require_chat_target_authority(caller, target, spec.id, controller)?;
                }
            } else if spec.id == "permissions.list" && params.get("thread").is_none() {
                // Bind an untargeted listing to this chat so it follows the
                // same profile allowlist and approval rules as a targeted call.
                self.require_chat_target_authority(caller, *caller_thread, spec.id, controller)?;
            } else if let Some(target) = params
                .get("thread")
                .and_then(Value::as_u64)
                .map(ThreadId::new)
            {
                if spec.id == "workspace.set" {
                    let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
                    if !workspace.is_dir() {
                        return Err(ApiError::invalid_params(
                            "workspace must be an existing directory",
                        ));
                    }
                    let in_scope = self.workspace_path_in_scope(
                        controller,
                        *caller_thread,
                        target,
                        &workspace,
                    );
                    let scope = workspace_scope(&workspace)?;
                    self.require_chat_target_authority_scoped(
                        caller, target, spec.id, &scope, in_scope, controller,
                    )?;
                } else {
                    self.require_chat_target_authority(caller, target, spec.id, controller)?;
                }
                if transcript_gated_operation(spec.id) {
                    self.require_transcript_access(caller, target, &spec)?;
                }
            }
        }
        self.dispatch_authorized(caller, spec, params, controller, resolved_session)
    }

    fn dispatch_authorized(
        &mut self,
        caller: &Caller,
        spec: OperationSpec,
        params: Params,
        controller: &mut Controller,
        resolved_session: Option<ImportSession>,
    ) -> Result<Value, ApiError> {
        if spec.group == "subagents" {
            let Caller::Parent { thread, .. } = caller else {
                return Err(ApiError::permission_denied());
            };
            if spec.id == "subagents.list" {
                let threads = controller
                    .threads()
                    .iter()
                    .filter(|target| {
                        target
                            .subagent
                            .as_ref()
                            .is_some_and(|child| child.parent == *thread)
                            && self.chat_target_in_scope(controller, *thread, target.id)
                    })
                    .map(|target| thread_summary(controller, target))
                    .collect::<Vec<_>>();
                return Ok(json!({ "threads": threads }));
            }
            return subagents::dispatch(controller, *thread, spec.id, &params);
        }
        if let Some(id) = params
            .get("thread")
            .and_then(Value::as_u64)
            .map(ThreadId::new)
            && controller
                .thread(id)
                .is_some_and(|thread| thread.subagent.is_some())
            && !matches!(caller, Caller::Parent { .. })
            && !matches!(
                spec.id,
                "threads.read"
                    | "threads.resolve"
                    | "threads.select"
                    | "queue.list"
                    | "workspace.diff"
                    | "session.options"
                    | "permissions.list"
            )
            && !(caller.is_owner() && matches!(spec.id, "threads.delete" | "permissions.resolve"))
        {
            return Err(ApiError::permission_denied());
        }
        match spec.id {
            "system.version" => Ok(json!({
                "app_version": env!("CARGO_PKG_VERSION"),
                "api_version": catalog::API_VERSION,
                "protocol": catalog::PROTOCOL,
                "instance": self.instance,
                "endpoint": self.endpoint,
                "profile": self.profile.dir().display().to_string(),
                "caller": caller,
                "capabilities": capabilities()
            })),
            "catalog.list" => {
                let group = params.optional_str("group")?;
                if let Some(group) = group
                    && !catalog::groups().contains(&group)
                {
                    return Err(ApiError::invalid_params(format!("unknown group {group}")));
                }
                Ok(catalog::catalog_json(group))
            }
            "host.status" => Ok(host_status(
                &self.endpoint,
                &self.profile,
                self.pid,
                &self.instance,
                self.started_at,
            )),
            "host.stop" => {
                self.shutdown = true;
                // Stop accepting new callers right away. The profile lock and
                // owner token stay until the state owner has saved and shut
                // down, so a competing host cannot load the profile early.
                let _ = std::fs::remove_file(self.profile.socket_path());
                Ok(json!({ "stopping": true }))
            }
            "threads.list" => {
                let visible = controller
                    .threads()
                    .iter()
                    .filter(|target| self.caller_can_see_thread(caller, controller, target.id))
                    .collect::<Vec<_>>();
                let threads = visible
                    .iter()
                    .map(|thread| thread_summary(controller, thread))
                    .collect::<Vec<_>>();
                let selection = controller
                    .selection()
                    .filter(|selected| visible.iter().any(|thread| thread.id == *selected));
                Ok(json!({
                    "threads": threads,
                    "selection": selection.map(ThreadId::get)
                }))
            }
            "threads.resolve" => {
                let id = thread_id(&params)?;
                Ok(json!({ "thread": thread_metadata(controller, expect_thread(controller, id)?) }))
            }
            "threads.create" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let settings = controller.agent_settings();
                if !settings.available_for_new(agent) {
                    return Err(ApiError::invalid_state(
                        "ACP connector is unavailable for new threads",
                    ));
                }
                let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
                if !workspace.is_dir() {
                    return Err(ApiError::invalid_params(
                        "workspace must be an existing directory",
                    ));
                }
                let id = controller.create_thread(agent, workspace);
                if !caller.is_owner() {
                    controller.mark_agent_created(id);
                }
                Ok(json!({ "thread": thread_summary(controller, expect_thread(controller, id)?) }))
            }
            "threads.select" => {
                let id = thread_id(&params)?;
                if !controller.select(id) {
                    return Err(ApiError::not_found("thread does not exist"));
                }
                Ok(json!({ "selection": id.get() }))
            }
            "threads.read" => {
                let id = thread_id(&params)?;
                thread_read(controller, id)
            }
            "threads.rename" => {
                let id = thread_id(&params)?;
                let title = params.required_str("title")?;
                if title.trim().is_empty() {
                    return Err(ApiError::invalid_params("title must not be empty"));
                }
                expect_thread(controller, id)?;
                controller.rename(id, title);
                Ok(json!({ "thread": thread_summary(controller, expect_thread(controller, id)?) }))
            }
            "threads.edit" => {
                let id = thread_id(&params)?;
                let title = params.required_str("title")?;
                if title.trim().is_empty() {
                    return Err(ApiError::invalid_params("title must not be empty"));
                }
                let thread = expect_thread(controller, id)?;
                let agent = params
                    .optional_str("agent")?
                    .map(parse_agent)
                    .transpose()?
                    .unwrap_or(thread.agent);
                let carry = params.optional_bool("carry_context")?.unwrap_or(true);
                controller
                    .edit_thread(id, title, agent, carry)
                    .map_err(ApiError::from_controller)?;
                let thread = expect_thread(controller, id)?;
                Ok(json!({
                    "thread": thread_summary(controller, thread),
                    "cli_change_pending": controller.cli_change_pending(id),
                    "error": controller.cli_change_error(id)
                }))
            }
            "threads.switch" => {
                let id = thread_id(&params)?;
                let agent = parse_agent(params.required_str("agent")?)?;
                let carry = params.optional_bool("carry_context")?.unwrap_or(true);
                controller
                    .change_cli(id, agent, carry)
                    .map_err(ApiError::from_controller)?;
                let thread = expect_thread(controller, id)?;
                Ok(json!({
                    "thread": thread_summary(controller, thread),
                    "cli_change_pending": controller.cli_change_pending(id),
                    "error": controller.cli_change_error(id)
                }))
            }
            "threads.fork" => {
                let id = thread_id(&params)?;
                let anchor = TurnId::new(params.required_u64("anchor")?);
                let thread = expect_thread(controller, id)?;
                let title = params.optional_str("title")?.unwrap_or("Forked thread");
                let agent = params
                    .optional_str("agent")?
                    .map(parse_agent)
                    .transpose()?
                    .unwrap_or(thread.agent);
                let forked = controller
                    .fork(id, title, agent, anchor)
                    .map_err(ApiError::from_controller)?;
                if !caller.is_owner() {
                    controller.mark_agent_created(forked);
                }
                Ok(
                    json!({ "thread": thread_summary(controller, expect_thread(controller, forked)?) }),
                )
            }
            "threads.delete" => {
                let id = thread_id(&params)?;
                if !controller.delete(id) {
                    return Err(ApiError::not_found("thread does not exist"));
                }
                Ok(json!({
                    "deleted": true,
                    "selection": controller.selection().map(ThreadId::get)
                }))
            }
            "threads.send" => {
                let id = thread_id(&params)?;
                let text = params.required_str("text")?;
                if text.trim().is_empty() {
                    return Err(ApiError::invalid_params("text must not be empty"));
                }
                let was_idle =
                    expect_thread(controller, id)?.status == crate::domain::ThreadStatus::Idle;
                match controller.send_checked(id, text) {
                    Ok(true) => {}
                    Ok(false) | Err(SendRejection::Rejected) => {
                        return Err(ApiError::invalid_state(
                            "the thread cannot accept a prompt now",
                        ));
                    }
                    Err(SendRejection::ScreenshotUnavailable(message)) => {
                        return Err(ApiError::invalid_state(message));
                    }
                    Err(error @ SendRejection::MissingConnector) => {
                        return Err(ApiError::invalid_state(error.to_string()));
                    }
                    Err(SendRejection::HookDenied {
                        plugin,
                        hook,
                        message,
                    }) => {
                        return Err(ApiError::hook_denied(format!(
                            "plugin {plugin} hook {hook} denied threads.send: {message}"
                        )));
                    }
                }
                let thread = expect_thread(controller, id)?;
                let queue_entry = thread.queue.last().map(|entry| entry.id.get());
                Ok(json!({
                    "status": if was_idle { "started" } else { "queued" },
                    "queue_entry": queue_entry,
                    "thread": thread_summary(controller, thread)
                }))
            }
            "threads.stop" => {
                let id = thread_id(&params)?;
                let before = expect_thread(controller, id)?.status;
                let stopped = controller.stop(id);
                Ok(json!({ "status": stop_status(stopped, before) }))
            }
            "threads.compact" => {
                let id = thread_id(&params)?;
                controller.compact(id).map_err(ApiError::from_controller)?;
                Ok(json!({ "status": "started" }))
            }
            "queue.list" => {
                let id = thread_id(&params)?;
                Ok(json!({ "queue": queue_json(&expect_thread(controller, id)?.queue) }))
            }
            "queue.edit" => {
                let id = thread_id(&params)?;
                let entry = QueueEntryId::new(params.required_u64("entry")?);
                let text = params.required_str("text")?;
                if text.trim().is_empty() {
                    return Err(ApiError::invalid_params("text must not be empty"));
                }
                if !controller.edit_queue(id, entry, text) {
                    return Err(ApiError::not_found("queue entry does not exist"));
                }
                Ok(json!({ "queue": queue_json(&expect_thread(controller, id)?.queue) }))
            }
            "queue.remove" => {
                let id = thread_id(&params)?;
                let entry = QueueEntryId::new(params.required_u64("entry")?);
                if !controller.remove_queue(id, entry) {
                    return Err(ApiError::not_found("queue entry does not exist"));
                }
                Ok(json!({
                    "removed": true,
                    "queue": queue_json(&expect_thread(controller, id)?.queue)
                }))
            }
            "queue.send_now" => {
                let id = thread_id(&params)?;
                let entry = QueueEntryId::new(params.required_u64("entry")?);
                let exists = expect_thread(controller, id)?
                    .queue
                    .iter()
                    .any(|queued| queued.id == entry);
                if !exists {
                    return Err(ApiError::not_found("queue entry does not exist"));
                }
                if !controller.send_now(id, entry) {
                    return Err(ApiError::invalid_state("the queue entry was not accepted"));
                }
                Ok(json!({
                    "status": "accepted",
                    "queue": queue_json(&expect_thread(controller, id)?.queue)
                }))
            }
            "workspace.set" => {
                let id = thread_id(&params)?;
                let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
                if !workspace.is_dir() {
                    return Err(ApiError::invalid_params(
                        "workspace must be an existing directory",
                    ));
                }
                controller
                    .set_workspace(id, workspace)
                    .map_err(ApiError::from_controller)?;
                Ok(json!({
                    "thread": thread_summary(controller, expect_thread(controller, id)?),
                    "diff": controller.diff_snapshot(id).and_then(|diff| serde_json::to_value(diff).ok())
                }))
            }
            "diff.get" => {
                let id = thread_id(&params)?;
                expect_thread(controller, id)?;
                Ok(json!({
                    "diff": controller.diff_snapshot(id).and_then(|diff| serde_json::to_value(diff).ok())
                }))
            }
            "diff.refresh" => {
                let id = thread_id(&params)?;
                if !controller.refresh_diff(id) {
                    return Err(ApiError::not_found(
                        "thread does not exist or the diff job could not start",
                    ));
                }
                let snapshot = controller.diff_snapshot(id);
                Ok(json!({
                    "diff": snapshot.and_then(|diff| serde_json::to_value(diff).ok()),
                    "loading": snapshot.is_some_and(|diff| diff.loading)
                }))
            }
            "sessions.list" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let more = params.optional_bool("more")?.unwrap_or(false);
                let started = match caller {
                    Caller::Agent { .. } => false,
                    Caller::Parent { thread, grant } if !more => controller
                        .start_chat_import_bounded(
                            ImportCallerKey {
                                thread: *thread,
                                credential: grant.clone(),
                            },
                            agent,
                        ),
                    Caller::Parent { .. } => false,
                    Caller::Owner { .. } if more => controller.import_more(),
                    Caller::Owner { .. } => controller.start_import(agent),
                };
                Ok(sessions_json_for(self, caller, controller, started))
            }
            "sessions.state" => Ok(import_json_for(self, caller, controller)),
            "sessions.resolve" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let session_id = params.required_str("session_id")?;
                let workspace = canonical_workspace_param(params.required_str("workspace")?)?;
                let session = resolved_session
                    .or_else(|| controller.observed_import_session(agent, session_id, &workspace))
                    .or_else(|| controller.live_import_session(agent, session_id, &workspace));
                let Some(session) = session.filter(|session| {
                    session.agent == agent
                        && session.session_id == session_id
                        && canonical_workspace(&session.workspace).as_ref() == Some(&workspace)
                }) else {
                    return Err(ApiError::not_found("ACP session does not exist"));
                };
                Ok(json!({ "session": import_session_json(&session) }))
            }
            "sessions.import" => {
                let listing_id = params.required_str("listing_id")?;
                if listing_id.is_empty() {
                    return Err(ApiError::invalid_params("listing_id must not be empty"));
                }
                let index = usize::try_from(params.required_u64("index")?)
                    .map_err(|_| ApiError::invalid_params("index is too large"))?;
                let owner = import_owner(caller).ok_or_else(|| {
                    ApiError::conflict("Session listing changed or expired. List sessions again.")
                })?;
                let state = import_state_for(caller, controller);
                let visible = if caller.is_owner() {
                    state.sessions.clone()
                } else {
                    self.visible_import_sessions(caller, controller, &state.sessions)
                };
                let id = controller
                    .select_listing_import(&owner, listing_id, index, &visible, !caller.is_owner())
                    .map_err(import_listing_error)?;
                Ok(json!({
                    "thread": thread_summary(controller, expect_thread(controller, id)?),
                    "import": import_json_for(self, caller, controller)
                }))
            }
            "sessions.reconnect" => {
                let id = thread_id(&params)?;
                let outcome = controller
                    .reconnect(id)
                    .map_err(ApiError::from_controller)?;
                let status = match outcome {
                    crate::app::ReconnectOutcome::AlreadyConnected => "already_connected",
                    crate::app::ReconnectOutcome::Reopening => "reconnecting",
                };
                Ok(json!({
                    "thread": thread_summary(controller, expect_thread(controller, id)?),
                    "status": status
                }))
            }
            "agents.catalog" => Ok(crate::managed::catalog::current_catalog_json()),
            "agents.install" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let status = controller.start_managed_install(agent).map_err(|error| {
                    if error.to_ascii_lowercase().contains("already running") {
                        ApiError::conflict(error)
                    } else {
                        ApiError::from_controller(error)
                    }
                })?;
                Ok(json!({ "install": status }))
            }
            "agents.install.status" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                Ok(json!({ "install": controller.managed_status(agent) }))
            }
            "agents.install.cancel" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let status = controller
                    .cancel_managed_install(agent)
                    .map_err(ApiError::invalid_state)?;
                Ok(json!({ "install": status }))
            }
            "agents.list" => Ok(json!({ "agents": agent_rows(controller) })),
            "agents.config" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let mut setting = controller
                    .agent_setting(agent)
                    .ok_or_else(|| ApiError::not_found("ACP connector does not exist"))?;
                if controller.agent_settings().get(agent).is_none() {
                    setting.enabled = true;
                }
                if let Some(enabled) = params.optional_bool("enabled")? {
                    setting.enabled = enabled;
                    setting.archived = false;
                }
                if let Some(command) = params.optional_str("command")? {
                    if command.trim().is_empty() {
                        return Err(ApiError::invalid_params("command must not be empty"));
                    }
                    setting.command = command.to_owned();
                }
                if let Some(args) = params.optional_str("args")? {
                    agents::parse_args(args)
                        .map_err(|error| ApiError::invalid_params(error.to_string()))?;
                    setting.args = args.to_owned();
                }
                if let Some(env) = params.optional_str("env")? {
                    agents::parse_env(env)
                        .map_err(|error| ApiError::invalid_params(error.to_string()))?;
                    setting.env = env.to_owned();
                }
                controller.upsert_agent_setting(setting);
                let row = agent_rows(controller)
                    .into_iter()
                    .find(|row| {
                        row.get("id").and_then(Value::as_str) == Some(agent.as_str().as_ref())
                    })
                    .unwrap_or(Value::Null);
                Ok(json!({ "agent": row }))
            }
            "session.options" => {
                let id = thread_id(&params)?;
                expect_thread(controller, id)?;
                Ok(config_state_json(
                    &controller.session_config(id),
                    controller.can_compact(id),
                ))
            }
            "session.configure" => {
                let id = thread_id(&params)?;
                let option = params.required_str("option")?;
                let value = params
                    .get("value")
                    .ok_or_else(|| ApiError::invalid_params("missing field value"))?;
                let selection = match value {
                    Value::String(value) => ConfigSelection::Value(value.clone()),
                    Value::Bool(value) => ConfigSelection::Boolean(*value),
                    _ => {
                        return Err(ApiError::invalid_params(
                            "value must be a string or boolean",
                        ));
                    }
                };
                if !controller.configure(id, option, selection) {
                    return Err(ApiError::invalid_params(
                        "the option is unavailable or the value is not offered",
                    ));
                }
                Ok(config_state_json(
                    &controller.session_config(id),
                    controller.can_compact(id),
                ))
            }
            "preferences.get" => Ok(json!({ "preferences": preferences_json(controller) })),
            "preferences.set" => {
                let object = params
                    .get("preferences")
                    .and_then(Value::as_object)
                    .ok_or_else(|| ApiError::invalid_params("preferences must be an object"))?;
                if object.contains_key("max_subagents") && !caller.is_owner() {
                    return Err(ApiError::permission_denied());
                }
                let allowed = serde_json::to_value(crate::store::UiSettings::default())
                    .ok()
                    .and_then(|value| value.as_object().cloned())
                    .unwrap_or_default();
                let mut max_subagents = None;
                for (key, value) in object {
                    if key == "max_subagents" {
                        let limit = value.as_u64().ok_or_else(|| {
                            ApiError::invalid_params("max_subagents must be a positive integer")
                        })?;
                        let limit = usize::try_from(limit).map_err(|_| {
                            ApiError::invalid_params("max_subagents is out of range")
                        })?;
                        crate::store::PolicySettings::validate_max_subagents(limit)
                            .map_err(ApiError::invalid_params)?;
                        max_subagents = Some(limit);
                    } else if !allowed.contains_key(key) {
                        return Err(ApiError::invalid_params(format!(
                            "unknown preference {key}"
                        )));
                    }
                }
                let mut current =
                    serde_json::to_value(controller.ui_settings()).map_err(|error| {
                        ApiError::internal(format!("could not read preferences: {error}"))
                    })?;
                if let Value::Object(current) = &mut current {
                    for (key, value) in object {
                        if key != "max_subagents" {
                            current.insert(key.clone(), value.clone());
                        }
                    }
                }
                let settings: crate::store::UiSettings =
                    serde_json::from_value(current).map_err(|error| {
                        ApiError::invalid_params(format!("invalid preferences: {error}"))
                    })?;
                settings.validate().map_err(ApiError::invalid_params)?;
                if let Some(limit) = max_subagents {
                    controller
                        .set_max_subagents(limit)
                        .map_err(ApiError::invalid_params)?;
                }
                controller.set_ui_settings(settings);
                Ok(json!({ "preferences": preferences_json(controller) }))
            }
            "permissions.list" => {
                let requested = params.optional_u64("thread")?;
                let permissions = controller
                    .threads()
                    .iter()
                    .filter(|thread| requested.is_none_or(|id| thread.id.get() == id))
                    .filter(|target| self.caller_can_see_thread(caller, controller, target.id))
                    .filter_map(|thread| controller.permission_for(thread.id))
                    .map(permission_json)
                    .collect::<Vec<_>>();
                Ok(json!({ "permissions": permissions }))
            }
            "permissions.request" => {
                let target = params.required_str("target")?;
                let requested_capability = params.required_str("capability")?;
                let capability = catalog::requestable_capability(requested_capability)
                    .ok_or_else(|| {
                        ApiError::invalid_params(format!(
                            "approval capability {requested_capability} is not supported"
                        ))
                    })?
                    .to_owned();
                let pin_sessions = capability == "sessions.resolve";
                let attempt = self.approval_attempt(
                    caller,
                    capability,
                    target.to_owned(),
                    params.required_str("scope")?.to_owned(),
                    params.required_str("reason")?.to_owned(),
                )?;
                let (request, _) = self
                    .approvals
                    .request_explicit(attempt)
                    .map_err(approval_api_error)?;
                if pin_sessions {
                    controller.refresh_approval_pins();
                }
                Ok(json!({ "request": request }))
            }
            "permissions.requests" => {
                let (owning_thread, requester) = self
                    .approval_identity(caller)
                    .ok_or_else(ApiError::permission_denied)?;
                Ok(json!({
                    "requests": self.approvals.requests_for_identity(owning_thread, &requester)
                }))
            }
            "permissions.status" => {
                let request_id = params.required_str("request_id")?;
                let request = self
                    .approvals
                    .request_record(request_id)
                    .ok_or_else(|| ApiError::not_found("approval request does not exist"))?;
                if !caller.is_owner()
                    && self
                        .approval_identity(caller)
                        .is_none_or(|(thread, requester)| {
                            request.owning_thread != thread || request.requester != requester
                        })
                {
                    return Err(ApiError::not_found("approval request does not exist"));
                }
                Ok(json!({ "request": request }))
            }
            "permissions.pending" => Ok(json!({ "requests": self.approvals.pending() })),
            "permissions.approve" | "permissions.deny" => {
                let request_id = params.required_str("request_id")?;
                let scope = params.required_str("scope")?;
                let Caller::Owner { client } = caller else {
                    return Err(ApiError::permission_denied());
                };
                let session_binding = if spec.id == "permissions.approve" {
                    self.approvals
                        .request_record(request_id)
                        .filter(|request| request.capability == "sessions.resolve")
                        .map(|request| session_approval_binding_for_request(&request, controller))
                } else {
                    None
                };
                let (request, grant) = self
                    .approvals
                    .decide_with_session_binding(
                        request_id,
                        scope,
                        spec.id == "permissions.approve",
                        client,
                        session_binding,
                    )
                    .map_err(approval_api_error)?;
                controller.prune_observed_imports();
                if spec.id == "permissions.approve" {
                    let grant = grant.ok_or_else(|| {
                        ApiError::internal("approved request did not create its grant")
                    })?;
                    Ok(json!({ "request": request, "grant": grant }))
                } else {
                    Ok(json!({ "request": request }))
                }
            }
            "permissions.audit" => Ok(json!({ "events": self.approvals.events() })),
            "permissions.resolve" => {
                let thread = thread_id(&params)?;
                let permission_id = params.required_u64("permission")?;
                let cancel = params.optional_bool("cancel")?.unwrap_or(false);
                let choice = params.optional_u64("choice")?;
                if cancel && choice.is_some() {
                    return Err(ApiError::invalid_params(
                        "use either choice or cancel, not both",
                    ));
                }
                if !cancel && choice.is_none() {
                    return Err(ApiError::invalid_params(
                        "an explicit choice or cancel is required",
                    ));
                }
                let pending = controller
                    .permission_for(thread)
                    .ok_or_else(|| ApiError::not_found("no approval is pending for this thread"))?;
                if pending.id.get() != permission_id {
                    return Err(ApiError::not_found("the approval is no longer pending"));
                }
                let choice = if cancel {
                    None
                } else {
                    Some(
                        usize::try_from(choice.unwrap())
                            .map_err(|_| ApiError::invalid_params("choice is too large"))?,
                    )
                };
                if !controller.resolve_permission(pending.id, choice) {
                    return Err(ApiError::conflict("the approval could not be resolved"));
                }
                Ok(json!({ "resolved": true }))
            }
            "plugins.list" => Ok(json!({
                "plugins": plugin_rows(controller),
                "error": controller.plugin_startup_error()
            })),
            "plugins.inspect" => {
                let source = params.optional_str("source")?;
                let plugin = params.optional_str("plugin")?;
                let digest = params.optional_str("digest")?;
                match (source, plugin) {
                    (Some(source), None) => {
                        let source = local_source(source)?;
                        let package = controller
                            .plugin_inspect_source(&source, digest)
                            .map_err(plugin_error)?;
                        Ok(json!({ "package": package }))
                    }
                    (None, Some(plugin)) => {
                        let summary = controller
                            .plugin_inspect_installed(plugin)
                            .map_err(plugin_error)?;
                        Ok(json!({ "plugin": summary }))
                    }
                    _ => Err(ApiError::invalid_params(
                        "plugins.inspect requires exactly one of source or plugin",
                    )),
                }
            }
            "plugins.install" => {
                let source = local_source(params.required_str("source")?)?;
                let digest = params.optional_str("digest")?;
                let summary = controller
                    .plugin_install(&source, digest)
                    .map_err(plugin_error)?;
                Ok(json!({ "plugin": summary }))
            }
            "plugins.configure" => {
                let plugin = params.required_str("plugin")?;
                let settings = params
                    .get("settings")
                    .and_then(Value::as_object)
                    .ok_or_else(|| ApiError::invalid_params("settings must be an object"))?;
                let settings = settings
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect::<BTreeMap<_, _>>();
                let summary = controller
                    .plugin_configure(plugin, &settings)
                    .map_err(plugin_error)?;
                Ok(json!({ "plugin": summary }))
            }
            "plugins.enable" => {
                let plugin = params.required_str("plugin")?;
                let summary = controller.plugin_enable(plugin).map_err(plugin_error)?;
                Ok(json!({ "plugin": summary }))
            }
            "plugins.disable" => {
                let plugin = params.required_str("plugin")?;
                let summary = controller.plugin_disable(plugin).map_err(plugin_error)?;
                Ok(json!({ "plugin": summary }))
            }
            "plugins.update" => {
                let plugin = params.required_str("plugin")?;
                let source = local_source(params.required_str("source")?)?;
                let digest = params.optional_str("digest")?;
                let accept = params
                    .optional_bool("accept_capabilities")?
                    .unwrap_or(false);
                let summary = controller
                    .plugin_update(plugin, &source, digest, accept)
                    .map_err(plugin_error)?;
                Ok(json!({ "plugin": summary }))
            }
            "plugins.uninstall" => {
                let plugin = params.required_str("plugin")?;
                let summary = controller.plugin_uninstall(plugin).map_err(plugin_error)?;
                Ok(json!({ "plugin": summary, "removed": true }))
            }
            "plugins.invoke" => {
                let plugin = params.required_str("plugin")?;
                let kind = ContributionKind::parse(params.required_str("kind")?)
                    .ok_or_else(|| ApiError::invalid_params("unknown plugin contribution kind"))?;
                let contribution = params.required_str("contribution")?;
                let input = params.get("input").cloned().unwrap_or(Value::Null);
                let timeout = params.optional_u64("timeout_ms")?;
                controller
                    .plugin_invoke(plugin, kind, contribution, input, timeout)
                    .map_err(plugin_error)
            }
            "plugins.health" => {
                let plugin = params.required_str("plugin")?;
                let result = controller.plugin_health(plugin).map_err(plugin_error)?;
                let status = result
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                Ok(json!({ "status": status, "result": result }))
            }
            "plugins.views" => Ok(json!({
                "views": controller.plugin_views().map_err(plugin_error)?
            })),
            "plugins.view.open" => {
                let view = params.required_str("view")?;
                let opened = controller.plugin_open_view(view).map_err(plugin_error)?;
                Ok(json!({ "view": opened }))
            }
            "plugins.view.message" => {
                let view = params.required_str("view")?;
                let message = params.get("message").cloned().unwrap_or(Value::Null);
                let updated = controller
                    .plugin_view_message(view, message)
                    .map_err(plugin_error)?;
                Ok(json!({ "view": updated }))
            }
            "grant.issue" => {
                let caller = params.required_str("caller")?;
                if caller.trim().is_empty() {
                    return Err(ApiError::invalid_params("caller must not be empty"));
                }
                let agent = params.optional_str("agent")?.map(ToOwned::to_owned);
                if let Some(agent) = &agent {
                    let id = parse_agent(agent)?;
                    if controller.agent_settings().is_missing(id) {
                        return Err(ApiError::not_found("ACP connector does not exist"));
                    }
                }
                let allow = params
                    .required_string_array("allow")?
                    .into_iter()
                    .map(ToOwned::to_owned)
                    .collect();
                let label = params.optional_str("label")?.map(ToOwned::to_owned);
                let expires_in = params.optional_u64("expires_in")?;
                if expires_in == Some(0) {
                    return Err(ApiError::invalid_params(
                        "expires_in must be at least one second",
                    ));
                }
                let inject = params.optional_bool("inject")?.unwrap_or(false);
                let grant = self
                    .grants
                    .issue(caller.to_owned(), agent, allow, label, expires_in, inject)
                    .map_err(ApiError::invalid_params)?;
                self.apply_launch_environment(controller);
                Ok(json!({ "grant": grant.summary(), "token": grant.token }))
            }
            "grant.list" => {
                if params.optional_bool("approvals")?.unwrap_or(false) {
                    Ok(json!({ "grants": self.approvals.grants() }))
                } else {
                    Ok(json!({ "grants": self.grants.summaries() }))
                }
            }
            "grant.revoke" => {
                let id = params.required_str("grant")?;
                if self.approvals.grant(id).is_some() {
                    let Caller::Owner { client } = caller else {
                        return Err(ApiError::permission_denied());
                    };
                    let grant = self
                        .approvals
                        .revoke(id, client)
                        .map_err(approval_api_error)?;
                    controller.prune_observed_imports();
                    return Ok(json!({ "grant": grant }));
                }
                let grant = self.grants.revoke(id).map_err(|message| {
                    if message.contains("does not exist") {
                        ApiError::not_found(message)
                    } else {
                        ApiError::store(message)
                    }
                })?;
                self.apply_launch_environment(controller);
                self.revoke_peer_grants(&grant.id);
                Ok(json!({ "grant": grant.summary() }))
            }
            "terminal.policy" => Ok(self.terminal_policy_json()),
            "terminal.set" => {
                let allow = params
                    .required_string_array("allow")?
                    .into_iter()
                    .map(ToOwned::to_owned)
                    .collect();
                self.set_terminal_policy(controller, allow)
                    .map_err(|message| {
                        if message.contains("could not") {
                            ApiError::store(message)
                        } else {
                            ApiError::invalid_params(message)
                        }
                    })?;
                Ok(self.terminal_policy_json())
            }
            _ => Err(ApiError::method_not_found()),
        }
    }

    fn flush_all(&mut self) {
        for peer in &mut self.peers {
            if peer.closed {
                continue;
            }
            write_buffer(peer, false);
            if !peer.closed {
                write_buffer(peer, true);
            }
            let _ = peer.stream.flush();
        }
        self.peers.retain(|peer| !peer.closed);
    }
}

fn write_buffer(peer: &mut Peer, events: bool) {
    let mut written = 0;
    while written
        < if events {
            peer.events.len()
        } else {
            peer.write.len()
        }
    {
        let remaining = if events {
            &peer.events[written..]
        } else {
            &peer.write[written..]
        };
        match peer.stream.write(remaining) {
            Ok(0) => {
                peer.closed = true;
                break;
            }
            Ok(count) => written += count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == ErrorKind::TimedOut => break,
            Err(_) => {
                peer.closed = true;
                break;
            }
        }
    }
    if written > 0 {
        if events {
            peer.events.drain(..written);
        } else {
            peer.write.drain(..written);
        }
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        let ours = std::fs::read(self.profile.lock_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<HostLock>(&bytes).ok())
            .is_some_and(|lock| lock.instance == self.instance);
        if ours {
            cleanup_owned(&self.profile, &self.lock, true);
        } else {
            let _ = std::fs::remove_file(self.profile.socket_path());
        }
    }
}

fn acquire_lock(profile: &Profile) -> Result<File, HostStartError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).mode(0o600);
    let file = options
        .open(profile.lock_path())
        .map_err(|error| HostStartError::Io(format!("could not open the host lock: {error}")))?;
    // SAFETY: flock operates on the open file descriptor and does not access
    // process memory. LOCK_NB keeps a competing starter from waiting.
    let acquired = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if acquired == 0 {
        return Ok(file);
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == ErrorKind::WouldBlock {
        let endpoint =
            read_lock_endpoint(profile).unwrap_or_else(|| profile.endpoint().to_string());
        return Err(HostStartError::AlreadyRunning { endpoint });
    }
    Err(HostStartError::Io(format!(
        "could not lock the host profile: {error}"
    )))
}

fn write_lock(file: &mut File, value: &[u8]) -> std::io::Result<()> {
    file.set_len(0)?;
    file.write_all(value)?;
    file.sync_all()
}

fn read_lock_endpoint(profile: &Profile) -> Option<String> {
    let bytes = std::fs::read(profile.lock_path()).ok()?;
    let lock = serde_json::from_slice::<HostLock>(&bytes).ok()?;
    Some(lock.endpoint)
}

/// Removes resources while the caller still holds the profile lock.
fn cleanup_owned(profile: &Profile, _lock: &File, remove_token: bool) {
    let _ = std::fs::remove_file(profile.socket_path());
    if remove_token {
        let _ = std::fs::remove_file(profile.owner_token_path());
    }
    let _ = std::fs::remove_file(profile.lock_path());
}

fn bind_listener(profile: &Profile) -> Result<UnixListener, HostStartError> {
    let socket = profile.socket_path();
    match UnixListener::bind(&socket) {
        Ok(listener) => listener
            .set_nonblocking(true)
            .map(|()| listener)
            .map_err(|error| {
                HostStartError::Io(format!("could not configure the host socket: {error}"))
            }),
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            if endpoint_reachable(&socket) {
                return Err(HostStartError::AlreadyRunning {
                    endpoint: profile.endpoint(),
                });
            }
            let _ = std::fs::remove_file(&socket);
            let listener = UnixListener::bind(&socket).map_err(|error| {
                HostStartError::Io(format!("could not bind {}: {error}", socket.display()))
            })?;
            listener.set_nonblocking(true).map_err(|error| {
                HostStartError::Io(format!("could not configure the host socket: {error}"))
            })?;
            Ok(listener)
        }
        Err(error) => Err(HostStartError::Io(format!(
            "could not bind {}: {error}",
            socket.display()
        ))),
    }
}

fn endpoint_reachable(path: &std::path::Path) -> bool {
    UnixStream::connect(path).is_ok()
}

fn set_private(path: &std::path::Path) {
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

fn validate_scope(scope: &str) -> Result<(), ApiError> {
    if matches!(
        scope,
        "all"
            | "app"
            | "threads"
            | "selection"
            | "agents"
            | "preferences"
            | "import"
            | "permissions"
            | "session"
            | "diff"
            | "plugins"
            | "terminal"
    ) {
        return Ok(());
    }
    if let Some(id) = scope.strip_prefix("thread:")
        && id
            .parse::<u64>()
            .is_ok_and(|parsed| parsed > 0 && parsed.to_string() == id)
    {
        return Ok(());
    }
    Err(ApiError::invalid_params(format!(
        "unknown event scope {scope}"
    )))
}

fn parse_event_thread_scope(scope: &str) -> Result<Option<ThreadId>, ApiError> {
    let Some(value) = scope.strip_prefix("thread:") else {
        return Ok(None);
    };
    let id = value
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0 && id.to_string() == value)
        .ok_or_else(|| ApiError::invalid_params(format!("invalid thread event scope {scope}")))?;
    Ok(Some(ThreadId::new(id)))
}

fn matches_scopes(subscriptions: &BTreeSet<String>, scopes: &[String]) -> bool {
    if subscriptions.is_empty() {
        return false;
    }
    subscriptions.iter().any(|subscription| {
        subscription == "all"
            || subscription == "app"
            || scopes.iter().any(|scope| scope == subscription)
            || (subscription == "threads"
                && scopes.iter().any(|scope| scope.starts_with("thread:")))
            || (subscription == "session"
                && scopes.iter().any(|scope| scope.starts_with("thread:")))
    })
}

struct Params {
    value: Value,
}

impl Params {
    fn new(value: Value) -> Result<Self, ApiError> {
        if value.is_null() {
            return Ok(Self { value: json!({}) });
        }
        if !value.is_object() {
            return Err(ApiError::invalid_params("params must be an object"));
        }
        Ok(Self { value })
    }

    fn get(&self, key: &str) -> Option<&Value> {
        self.value.get(key)
    }

    /// Rejects parameters that the operation does not declare, matching the
    /// catalog's closed `additionalProperties: false` schemas.
    fn validate(&self, spec: &OperationSpec) -> Result<(), ApiError> {
        let Some(properties) = spec.params.get("properties").and_then(Value::as_object) else {
            return Ok(());
        };
        if let Value::Object(values) = &self.value {
            for key in values.keys() {
                if !properties.contains_key(key) {
                    return Err(ApiError::invalid_params(format!("unknown parameter {key}")));
                }
            }
        }
        Ok(())
    }

    fn required_str(&self, key: &str) -> Result<&str, ApiError> {
        self.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::invalid_params(format!("missing or invalid {key}")))
    }

    fn optional_str(&self, key: &str) -> Result<Option<&str>, ApiError> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value)),
            Some(_) => Err(ApiError::invalid_params(format!("{key} must be a string"))),
        }
    }

    fn required_u64(&self, key: &str) -> Result<u64, ApiError> {
        self.get(key)
            .and_then(Value::as_u64)
            .ok_or_else(|| ApiError::invalid_params(format!("missing or invalid {key}")))
    }

    fn optional_u64(&self, key: &str) -> Result<Option<u64>, ApiError> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
                ApiError::invalid_params(format!("{key} must be a positive integer"))
            }),
            Some(_) => Err(ApiError::invalid_params(format!(
                "{key} must be an integer"
            ))),
        }
    }

    fn optional_bool(&self, key: &str) -> Result<Option<bool>, ApiError> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(ApiError::invalid_params(format!("{key} must be a boolean"))),
        }
    }

    fn required_string_array(&self, key: &str) -> Result<Vec<&str>, ApiError> {
        let values = self
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| ApiError::invalid_params(format!("{key} must be an array")))?;
        values
            .iter()
            .map(|value| {
                value.as_str().ok_or_else(|| {
                    ApiError::invalid_params(format!("{key} entries must be strings"))
                })
            })
            .collect()
    }

    fn optional_string_array(&self, key: &str) -> Result<Option<Vec<String>>, ApiError> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| {
                    value.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                        ApiError::invalid_params(format!("{key} entries must be strings"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            Some(_) => Err(ApiError::invalid_params(format!("{key} must be an array"))),
        }
    }
}

fn approval_api_error(error: ApprovalError) -> ApiError {
    match error {
        ApprovalError::Invalid(message) => ApiError::invalid_params(message),
        ApprovalError::NotFound => ApiError::not_found("approval request or grant does not exist"),
        ApprovalError::WrongScope => {
            ApiError::invalid_params("decision scope does not match the request")
        }
        ApprovalError::Settled => ApiError::conflict("approval request is already settled"),
        ApprovalError::PermissionDenied => ApiError::permission_denied(),
        ApprovalError::Storage(message) => ApiError::store(message),
    }
}

fn local_source(value: &str) -> Result<PathBuf, ApiError> {
    if value.trim().is_empty() {
        return Err(ApiError::invalid_params("source must not be empty"));
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        return Ok(path);
    }
    std::env::current_dir()
        .map(|directory| directory.join(path))
        .map_err(|error| ApiError::internal(format!("could not resolve the package path: {error}")))
}

fn plugin_error(message: String) -> ApiError {
    let lower = message.to_ascii_lowercase();
    if lower.contains("not installed")
        || lower.contains("not running")
        || lower.contains("does not exist")
    {
        ApiError::not_found(message)
    } else if lower.contains("needs review") || lower.contains("accept_capabilities") {
        ApiError::capability_review(message)
    } else if lower.contains("already installed")
        || lower.contains("already has version")
        || lower.contains("already exists")
        || lower.contains("does not match")
        || lower.contains("digest mismatch")
        || lower.contains("invalid")
        || lower.contains("must ")
        || lower.contains("exceeds")
        || lower.contains("unknown")
        || lower.contains("unsupported")
        || lower.contains("no entry for this platform")
    {
        ApiError::invalid_params(message)
    } else if lower.contains("timed out")
        || lower.contains("did not answer")
        || lower.contains("exited")
        || lower.contains("failed")
        || lower.contains("not writable")
        || lower.contains("queue is full")
    {
        ApiError::invalid_state(message)
    } else if lower.contains("could not read")
        || lower.contains("could not write")
        || lower.contains("could not create")
        || lower.contains("could not replace")
        || lower.contains("could not sync")
        || lower.contains("registry")
    {
        ApiError::store(message)
    } else {
        ApiError::invalid_state(message)
    }
}

fn plugin_rows(controller: &Controller) -> Vec<Value> {
    controller
        .plugin_list()
        .unwrap_or_default()
        .into_iter()
        .map(|plugin| serde_json::to_value(plugin).unwrap_or(Value::Null))
        .collect()
}

fn parse_agent(value: &str) -> Result<AgentId, ApiError> {
    AgentId::parse(value).ok_or_else(|| ApiError::invalid_params(format!("unknown agent {value}")))
}

fn check_json(agent: AgentId, command: &str, args: &str, env: &str, timeout: Duration) -> Value {
    match agents::check_fields(command, args, env, timeout) {
        Ok(check) => json!({
            "agent": agent.as_str(),
            "available": true,
            "protocol_version": check.protocol_version,
            "agent_info": check.agent_info,
            "capabilities": check.capabilities,
            "auth_methods": check.auth_methods.iter().map(crate::acp::AuthMethod::name).collect::<Vec<_>>(),
            "error": null
        }),
        Err(error) => json!({
            "agent": agent.as_str(),
            "available": false,
            "protocol_version": null,
            "agent_info": null,
            "capabilities": null,
            "auth_methods": [],
            "error": error.to_string()
        }),
    }
}

fn absolute_workspace(value: &str) -> Result<PathBuf, ApiError> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(ApiError::invalid_params(
            "workspace must be an absolute path",
        ));
    }
    Ok(path)
}

fn lexical_absolute_workspace(value: &str) -> Result<PathBuf, ApiError> {
    let path = absolute_workspace(value)?;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::Normal(part) => normalized.push(part),
            std::path::Component::CurDir | std::path::Component::ParentDir => {
                return Err(ApiError::invalid_params(
                    "workspace must use a canonical absolute path",
                ));
            }
            std::path::Component::Prefix(_) => {
                return Err(ApiError::invalid_params(
                    "workspace must use a canonical absolute path",
                ));
            }
        }
    }
    if normalized.to_str() != Some(value) {
        return Err(ApiError::invalid_params(
            "workspace must use a canonical absolute path",
        ));
    }
    Ok(normalized)
}

fn canonical_workspace_param(value: &str) -> Result<PathBuf, ApiError> {
    let path = absolute_workspace(value)?;
    canonical_workspace(&path).ok_or_else(|| {
        ApiError::invalid_params("workspace must exist and resolve to a canonical path")
    })
}

fn workspace_scope(workspace: &Path) -> Result<String, ApiError> {
    let canonical = canonical_workspace(workspace)
        .ok_or_else(|| ApiError::invalid_params("workspace must be canonical"))?;
    let path = canonical
        .to_str()
        .ok_or_else(|| ApiError::invalid_params("workspace path must be valid Unicode"))?;
    Ok(format!("workspace:{path}"))
}

fn lexical_workspace_scope(workspace: &Path) -> Result<String, ApiError> {
    let path = workspace
        .to_str()
        .ok_or_else(|| ApiError::invalid_params("workspace path must be valid Unicode"))?;
    Ok(format!("workspace:{path}"))
}

fn in_scope_auto_allowed(operation: &str) -> bool {
    matches!(
        operation,
        "threads.list"
            | "threads.resolve"
            | "sessions.resolve"
            | "threads.read"
            | "threads.send"
            | "threads.stop"
            | "subagents.create"
            | "subagents.list"
            | "subagents.connectors"
            | "subagents.read"
            | "subagents.send"
            | "subagents.stop"
            | "session.options"
            | "permissions.list"
            | "events.subscribe"
    )
}

fn same_directory_subchat_access(caller: &Thread, target: &Thread) -> bool {
    // Agent-created chats remain top-level workspace callers; only subchats
    // lose the same-directory shortcut. Creation links do not grant access.
    caller.subagent.is_none() && target.subagent.is_some()
}

fn transcript_gated_operation(operation: &str) -> bool {
    matches!(
        operation,
        "threads.read"
            | "subagents.read"
            | "threads.fork"
            | "queue.list"
            | "queue.edit"
            | "queue.remove"
            | "queue.send_now"
            | "diff.get"
    )
}

fn canonical_workspace(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    canonical.is_absolute().then_some(canonical)
}

fn session_approval_binding_for_request(
    request: &super::approvals::ApprovalRequest,
    controller: &Controller,
) -> SessionApprovalBinding {
    let Some((connector, session_id)) = split_session_target(&request.target) else {
        return SessionApprovalBinding::Unavailable;
    };
    let Some(workspace) = request.scope.strip_prefix("workspace:") else {
        return SessionApprovalBinding::Unavailable;
    };
    let workspace = Path::new(workspace);
    let Some(canonical_path) = canonical_workspace(workspace).filter(|path| path.is_dir()) else {
        return SessionApprovalBinding::Unavailable;
    };
    let Some(session) = controller.observed_import_session(connector, session_id, &canonical_path)
    else {
        return SessionApprovalBinding::Unavailable;
    };
    SessionApprovalBinding::Resolved {
        connector: connector.as_str().to_string(),
        session_id: session_id.to_owned(),
        canonical_workspace: canonical_path,
        metadata: Some(SessionApprovalMetadata {
            title: session.title,
            updated_at: session.updated_at,
        }),
    }
}

fn split_session_target(target: &str) -> Option<(AgentId, &str)> {
    target.match_indices(':').rev().find_map(|(delimiter, _)| {
        let connector = AgentId::parse(&target[..delimiter])?;
        let session_id = target.get(delimiter + 1..)?;
        (!session_id.is_empty()).then_some((connector, session_id))
    })
}

fn canonical_workspace_for_authority(path: &Path) -> Option<PathBuf> {
    if let Some(canonical) = canonical_workspace(path) {
        return Some(canonical);
    }
    let mut existing = path.to_path_buf();
    let mut missing = Vec::new();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            let mut resolved = canonical;
            for component in missing.iter().rev() {
                resolved.push(component);
            }
            return Some(resolved);
        }
        missing.push(existing.file_name()?.to_os_string());
        if !existing.pop() {
            return None;
        }
    }
}

fn thread_id(params: &Params) -> Result<ThreadId, ApiError> {
    Ok(ThreadId::new(params.required_u64("thread")?))
}

fn expect_thread(controller: &Controller, id: ThreadId) -> Result<&Thread, ApiError> {
    controller
        .thread(id)
        .ok_or_else(|| ApiError::not_found("thread does not exist"))
}

fn queue_json(queue: &[crate::domain::QueueEntry]) -> Vec<Value> {
    queue
        .iter()
        .map(|entry| {
            let mut row = json!({ "id": entry.id, "text": entry.text });
            let images = entry.screenshots.len()
                + entry
                    .attachments
                    .iter()
                    .filter(|item| item.image().is_some())
                    .count();
            if images > 0 {
                row["screenshot_count"] = json!(images);
            }
            if !entry.attachments.is_empty() {
                row["attachment_count"] = json!(entry.attachments.len());
            }
            if entry.host {
                row["host"] = json!(true);
            }
            row
        })
        .collect()
}

fn queue_metadata_json(queue: &[crate::domain::QueueEntry]) -> Vec<Value> {
    queue
        .iter()
        .map(|entry| {
            let mut row = json!({ "id": entry.id });
            let images = entry.screenshots.len()
                + entry
                    .attachments
                    .iter()
                    .filter(|item| item.image().is_some())
                    .count();
            if images > 0 {
                row["screenshot_count"] = json!(images);
            }
            if !entry.attachments.is_empty() {
                row["attachment_count"] = json!(entry.attachments.len());
            }
            if entry.host {
                row["host"] = json!(true);
            }
            row
        })
        .collect()
}

fn stop_status(stopped: bool, before: crate::domain::ThreadStatus) -> &'static str {
    match (stopped, before) {
        (_, crate::domain::ThreadStatus::Cancelling) => "cancelling",
        (true, _) => "cancelling",
        (false, _) => "idle",
    }
}

fn thread_summary(controller: &Controller, thread: &Thread) -> Value {
    json!({
        "id": thread.id.get(),
        "title": thread.title,
        "workspace": thread.workspace,
        "agent": thread.agent.as_str(),
        "state": controller.thread_state(thread.id),
        "status": thread.status,
        "queue": queue_metadata_json(&thread.queue),
        "queued": thread.queue.len(),
        "messages": thread.messages.len(),
        "active_turn": thread.active_turn().map(|turn| turn.id.get()),
        "active_segment": thread.active_segment.map(|id| id.get()),
        "session_id": thread.current_segment().and_then(|segment| segment.session_id.clone()),
        "branch": thread.branch,
        "subagent": thread.subagent,
        "handoff": thread.handoff,
        "cli_change_pending": controller.cli_change_pending(thread.id),
        "cli_change_error": controller.cli_change_error(thread.id)
    })
}

fn thread_metadata(controller: &Controller, thread: &Thread) -> Value {
    json!({
        "id": thread.id.get(),
        "title": thread.title,
        "workspace": thread.workspace,
        "agent": thread.agent.as_str(),
        "state": controller.thread_state(thread.id),
        "status": thread.status,
        "updated_at": thread.updated_at,
        "session_id": thread.current_segment().and_then(|segment| segment.session_id.clone())
    })
}

fn thread_read(controller: &Controller, id: ThreadId) -> Result<Value, ApiError> {
    let thread = expect_thread(controller, id)?;
    let anchors = controller.fork_anchors(id);
    let can_compact = controller.can_compact(id);
    // Keep attachment payloads out of local API responses with small frame budgets.
    let queue = queue_json(&thread.queue);
    let thread_data = if thread
        .messages
        .iter()
        .any(|message| !message.screenshots.is_empty() || !message.attachments.is_empty())
        || thread
            .queue
            .iter()
            .any(|entry| !entry.screenshots.is_empty() || !entry.attachments.is_empty())
    {
        let mut metadata = thread.clone();
        metadata.queue.clear();
        for message in &mut metadata.messages {
            message.screenshots.clear();
            message.attachments.clear();
        }
        let mut value = json!(metadata);
        value["queue"] = json!(queue);
        if let Some(messages) = value["messages"].as_array_mut() {
            for (row, message) in messages.iter_mut().zip(&thread.messages) {
                let images = message.images().count();
                if images > 0 {
                    row["screenshot_count"] = json!(images);
                }
                if !message.attachments.is_empty() {
                    row["attachment_count"] = json!(message.attachments.len());
                }
            }
        }
        value
    } else {
        json!(thread)
    };
    Ok(json!({
        "thread": thread_data,
        "state": controller.thread_state(id),
        "queue": queue,
        "anchors": anchors.iter().map(|anchor| json!({
            "id": anchor.id.get(),
            "label": anchor.label
        })).collect::<Vec<_>>(),
        "permission": controller.permission_for(id).map(permission_json),
        "config": config_state_json(&controller.session_config(id), can_compact),
        "diff": controller.diff_snapshot(id).and_then(|diff| serde_json::to_value(diff).ok()),
        "capabilities": {
            "send": true,
            "stop": thread.active_turn().is_some(),
            "compact": can_compact,
            "fork": !anchors.is_empty(),
            "switch_cli": !controller.cli_change_pending(id),
            "reconnect": thread.current_segment().and_then(|segment| segment.session_id.as_ref()).is_some()
        }
    }))
}

fn permission_json(permission: PermissionView) -> Value {
    json!({
        "thread": permission.thread.get(),
        "id": permission.id.get(),
        "title": permission.title,
        "options": permission.options
    })
}

fn config_state_json(state: &crate::app::SessionConfigState, can_compact: bool) -> Value {
    let options = state
        .options
        .iter()
        .map(|option| {
            let control = match &option.control {
                ConfigControl::Select { current, choices } => json!({
                    "kind": "select",
                    "current": current,
                    "choices": choices.iter().map(|choice| json!({
                        "value": choice.value,
                        "label": choice.label,
                        "group": choice.group
                    })).collect::<Vec<_>>()
                }),
                ConfigControl::Boolean { current } => json!({
                    "kind": "boolean",
                    "current": current
                }),
            };
            json!({
                "id": option.id,
                "label": option.label,
                "description": option.description,
                "category": option.category,
                "legacy_mode": option.legacy_mode,
                "legacy_model": option.legacy_model,
                "control": control
            })
        })
        .collect::<Vec<_>>();
    json!({
        "options": options,
        "usage": state.usage.map(|usage| json!({
            "used": usage.used,
            "size": usage.size
        })),
        "can_compact": can_compact
    })
}

fn import_json(state: &crate::app::ImportState) -> Value {
    json!({
        "status": state.status(),
        "agent": state.agent.map(AgentId::as_str),
        "listing_id": state.listing_id,
        "sessions": state.sessions.iter().map(import_session_json).collect::<Vec<_>>(),
        "next_cursor": state.next_cursor,
        "loading": state.loading,
        "unsupported": state.unsupported,
        "error": state.error
    })
}

fn import_session_json(session: &crate::app::ImportSession) -> Value {
    json!({
        "agent": session.agent.as_str(),
        "session_id": session.session_id,
        "workspace": session.workspace,
        "title": session.title,
        "updated_at": session.updated_at,
        "display_title": session.display_title()
    })
}

fn chat_import_scope(key: &ImportCallerKey) -> String {
    format!("import:chat:{}:{}", key.thread.get(), key.credential)
}

fn import_listing_error(error: ImportListingError) -> ApiError {
    match error {
        ImportListingError::Changed => {
            ApiError::conflict("Session listing changed or expired. List sessions again.")
        }
        ImportListingError::NotFound => ApiError::not_found("ACP session does not exist"),
        ImportListingError::Failed(message) => ApiError::from_controller(message),
    }
}

fn import_owner(caller: &Caller) -> Option<ImportOwner> {
    match caller {
        Caller::Owner { .. } => Some(ImportOwner::Owner),
        Caller::Parent { thread, grant } => Some(ImportOwner::Chat(ImportCallerKey {
            thread: *thread,
            credential: grant.clone(),
        })),
        Caller::Agent { .. } => None,
    }
}

fn import_state_for(caller: &Caller, controller: &Controller) -> crate::app::ImportState {
    match import_owner(caller) {
        Some(ImportOwner::Owner) => controller.import_state().clone(),
        Some(ImportOwner::Chat(key)) => controller
            .chat_import_state(&key)
            .cloned()
            .unwrap_or_default(),
        None => crate::app::ImportState::default(),
    }
}

fn import_json_for(server: &mut ApiServer, caller: &Caller, controller: &mut Controller) -> Value {
    let Some(owner) = import_owner(caller) else {
        return import_json(&crate::app::ImportState::default());
    };
    let mut visible_state = import_state_for(caller, controller);
    let visible_sessions = if caller.is_owner() {
        visible_state.sessions.clone()
    } else {
        server.visible_import_sessions(caller, controller, &visible_state.sessions)
    };
    visible_state.listing_id = controller.issue_import_listing(&owner, &visible_sessions);
    visible_state.sessions = visible_sessions;
    if !caller.is_owner() {
        visible_state.next_cursor = None;
        if visible_state.error.is_some() {
            visible_state.error = Some("adapter session listing failed".into());
        }
    }
    import_json(&visible_state)
}

fn sessions_json_for(
    server: &mut ApiServer,
    caller: &Caller,
    controller: &mut Controller,
    started: bool,
) -> Value {
    let mut value = import_json_for(server, caller, controller);
    value["started"] = json!(started);
    value
}

fn agent_rows(controller: &Controller) -> Vec<Value> {
    controller
        .agent_settings()
        .ids()
        .filter_map(|agent| {
            let setting = controller.agent_setting(agent)?;
            let command_path = agents::resolve(&setting.command);
            let cli_path = agents::resolve(agent.cli());
            let (status, detail) = if command_path.is_some() {
                ("ready", "Adapter found on PATH.")
            } else if cli_path.is_some() {
                (
                    "no-adapter",
                    "The agent CLI is installed but its ACP adapter was not found.",
                )
            } else {
                (
                    "missing",
                    "Neither the agent nor its adapter was found on PATH.",
                )
            };
            Some(json!({
                "id": setting.id,
                "name": controller.agent_settings().name(agent),
                "template": agent.template_key(),
                "archived": setting.archived,
                "cli": agent.cli(),
                "command": setting.command,
                "args": setting.args,
                "env": setting.env,
                "enabled": setting.is_enabled(),
                "available": command_path.is_some(),
                "status": status,
                "detail": detail,
                "cli_path": cli_path.map(|path| path.display().to_string()),
                "command_path": command_path.map(|path| path.display().to_string()),
                "managed": controller.managed_status(agent)
            }))
        })
        .collect()
}

fn preferences_json(controller: &Controller) -> Value {
    let mut preferences =
        serde_json::to_value(controller.ui_settings()).unwrap_or_else(|_| json!({}));
    if let Value::Object(preferences) = &mut preferences {
        preferences.insert("max_subagents".into(), json!(controller.max_subagents()));
    }
    preferences
}

fn terminal_policy_json(allow: &[String]) -> Value {
    let allowed = allow.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let entries = catalog::operations()
        .into_iter()
        .map(|operation| {
            let policy_allows = allowed.contains(operation.id);
            let default_deny = operation.owner_only || !policy_allows;
            json!({
                "id": operation.id,
                "group": operation.group,
                "owner_only": operation.owner_only,
                "requestable": catalog::requestable_capability(operation.id).is_some(),
                "allowed": policy_allows && !operation.owner_only,
                "default_deny": default_deny
            })
        })
        .collect::<Vec<_>>();
    let default_deny = entries
        .iter()
        .filter(|entry| entry["default_deny"] == true)
        .cloned()
        .collect::<Vec<_>>();
    let groups = catalog::grantable_groups()
        .into_iter()
        .map(|group| {
            let operations = catalog::grantable_group_operations(group);
            let actions = operations
                .iter()
                .map(|operation| {
                    json!({
                        "id": operation.id,
                        "summary": operation.summary,
                        "checked": allowed.contains(operation.id)
                    })
                })
                .collect::<Vec<_>>();
            let checked = operations
                .iter()
                .filter(|operation| allowed.contains(operation.id))
                .count();
            let total = operations.len();
            json!({
                "id": group,
                "label": catalog::group_label(group),
                "checked": checked == total,
                "mixed": checked > 0 && checked < total,
                "allowed": checked,
                "total": total,
                "actions": actions
            })
        })
        .collect::<Vec<_>>();
    json!({
        "allow": allow,
        "groups": groups,
        "entries": entries,
        "default_deny": default_deny
    })
}

fn capabilities() -> Value {
    json!({
        "async_operations": true,
        "events": true,
        "event_replay": true,
        "event_resync": true,
        "scoped_grants": true,
        "owner_authorization": true,
        "headless_host": true,
        "plugin_operations": true,
        "plugin_views": true,
        "mcp_bridge": true,
        "embedded_webview": false,
        "terminal_policy": true,
        "terminal_policy_ui": true
    })
}

fn host_status(
    endpoint: &str,
    profile: &Profile,
    pid: u32,
    instance: &str,
    started_at: u64,
) -> Value {
    json!({
        "endpoint": endpoint,
        "profile": profile.dir().display().to_string(),
        "pid": pid,
        "instance": instance,
        "started_at": started_at
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_session_target_parses_connector_ids_with_colons() {
        let connector = AgentId::Connector {
            template: crate::agents::ConnectorTemplate::Codex,
            id: 0x1234,
        };
        let target = format!("{}:session:with:colons", connector.as_str());
        assert_eq!(
            split_session_target(&target),
            Some((connector, "session:with:colons"))
        );
    }

    #[test]
    fn session_approval_binding_uses_durable_observations_not_picker_state() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("durable-session-observation-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = std::fs::canonicalize(workspace).unwrap();
        let approvals = ApprovalStore::load(directory.path().join("approvals.json")).unwrap();
        let (request, created) = approvals
            .request(ApprovalAttempt {
                owning_thread: None,
                requester: "test-credential".into(),
                capability: "sessions.resolve".into(),
                target: "opencode:picker-only-session".into(),
                scope: format!("workspace:{}", workspace.display()),
                reason: "Test a picker-only observation.".into(),
            })
            .unwrap();
        assert!(created);

        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand)),
        );
        controller.set_approval_store(approvals);
        controller.set_import_state_for_test(crate::app::ImportState {
            agent: Some(AgentId::OpenCode),
            listing_id: Some("picker-only-listing".into()),
            sessions: vec![ImportSession {
                agent: AgentId::OpenCode,
                session_id: "picker-only-session".into(),
                workspace: workspace.clone(),
                title: Some("Picker only".into()),
                updated_at: None,
            }],
            ..crate::app::ImportState::default()
        });

        assert_eq!(
            session_approval_binding_for_request(&request, &controller),
            SessionApprovalBinding::Unavailable,
            "a transient picker row is not decision evidence"
        );
        controller.close_import();
        assert_eq!(
            session_approval_binding_for_request(&request, &controller),
            SessionApprovalBinding::Unavailable,
            "clearing the picker does not create or change decision evidence"
        );
        controller.shutdown();
    }

    fn chat_caller(server: &ApiServer, thread: ThreadId, agent: AgentId) -> Caller {
        let token = server.parent_grants.token(thread, agent, None).unwrap();
        let (_, grant) = server.parent_grants.authenticate(&token).unwrap();
        Caller::Parent {
            thread,
            grant: grant.id,
        }
    }

    #[test]
    fn approval_bindings_prefer_contributions_and_grant_callers() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("approval-binding-priority-")
            .tempdir_in(root)
            .unwrap();
        let server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let caller = chat_caller(&server, ThreadId::new(41), AgentId::OpenCode);

        let invoke = catalog::operation("plugins.invoke").unwrap();
        let invoke_params = Params::new(json!({
            "plugin": "dev.example.notes",
            "contribution": "lookup",
            "kind": "tool",
            "input": {}
        }))
        .unwrap();
        let invoke_attempt = server
            .operation_approval_attempt(&caller, &invoke, &invoke_params)
            .unwrap();
        assert_eq!(invoke_attempt.target, "dev.example.notes:lookup");
        assert_eq!(invoke_attempt.scope, "contribution");

        let issue = catalog::operation("grant.issue").unwrap();
        let issue_params = Params::new(json!({
            "caller": "release-bot",
            "agent": "opencode",
            "allow": ["threads.list"]
        }))
        .unwrap();
        let issue_attempt = server
            .operation_approval_attempt(&caller, &issue, &issue_params)
            .unwrap();
        assert_eq!(issue_attempt.target, "release-bot");
        assert_eq!(issue_attempt.scope, "agent");
        assert!(server.approvals().pending().is_empty());
    }

    #[test]
    fn same_directory_subagent_stop_requires_exact_approval_from_subchat() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("same-directory-stop-authority-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        server
            .grants
            .set_policy(vec!["subagents.stop".into()])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let top_level = controller.create_thread(AgentId::OpenCode, &workspace);
        let other_parent = controller.create_thread(AgentId::OpenCode, &workspace);
        let connector = controller
            .create_connector(crate::agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();
        let top_level_target = controller
            .create_subagent(other_parent, connector, "Top-level target", None, None)
            .unwrap();
        let top_level_caller = chat_caller(&server, top_level, AgentId::OpenCode);
        let top_level_stop = server
            .dispatch(
                &top_level_caller,
                "subagents.stop",
                json!({"thread":top_level_target.get()}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(top_level_stop["status"], "idle");
        assert!(
            server
                .approvals()
                .requests_for(top_level, "opencode")
                .is_empty()
        );

        let subchat_caller_id = controller
            .create_subagent(top_level, connector, "Subchat caller", None, None)
            .unwrap();
        let subchat_target = controller
            .create_subagent(other_parent, connector, "Subchat target", None, None)
            .unwrap();
        let subchat_caller = chat_caller(&server, subchat_caller_id, connector);
        let pending = server
            .dispatch(
                &subchat_caller,
                "subagents.stop",
                json!({"thread":subchat_target.get()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let request_id = pending.details["request_id"].as_str().unwrap();
        let request = server.approvals().request_record(request_id).unwrap();
        assert_eq!(request.owning_thread, Some(subchat_caller_id));
        assert_eq!(request.capability, "threads.stop");
        assert_eq!(request.target, subchat_target.get().to_string());

        let owner = Caller::Owner {
            client: "owner".into(),
        };
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id":request_id, "scope":"thread"}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(
            server
                .dispatch(
                    &subchat_caller,
                    "subagents.stop",
                    json!({"thread":subchat_target.get()}),
                    &mut controller,
                )
                .unwrap()["status"],
            "idle"
        );
        controller.shutdown();
    }

    #[test]
    fn agent_created_chat_uses_its_own_workspace_authority_and_no_parent_approval() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("agent-created-authority-")
            .tempdir_in(root)
            .unwrap();
        let base = directory.path().join("base");
        let descendant = base.join("nested");
        let outside = directory.path().join("outside");
        for path in [&descendant, &outside] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(&base).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        server
            .grants
            .set_policy(vec!["threads.read".into(), "subagents.stop".into()])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let creator = controller.create_thread(AgentId::OpenCode, &base);
        let agent_created = controller.create_thread(AgentId::OpenCode, &base);
        controller.mark_agent_created(agent_created);
        let descendant_target = controller.create_thread(AgentId::OpenCode, &descendant);
        let outside_target = controller.create_thread(AgentId::OpenCode, &outside);
        let connector = controller
            .create_connector(crate::agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();
        let same_directory_subchat = controller
            .create_subagent(creator, connector, "Same-directory child", None, None)
            .unwrap();
        let creator_caller = chat_caller(&server, creator, AgentId::OpenCode);
        let created_caller = chat_caller(&server, agent_created, AgentId::OpenCode);
        let owner = Caller::Owner {
            client: "owner".into(),
        };

        for target in [descendant_target, same_directory_subchat] {
            assert_eq!(
                server
                    .dispatch(
                        &created_caller,
                        "threads.read",
                        json!({"thread":target.get()}),
                        &mut controller,
                    )
                    .unwrap()["thread"]["id"],
                target.get()
            );
        }
        assert_eq!(
            server
                .dispatch(
                    &created_caller,
                    "subagents.stop",
                    json!({"thread":same_directory_subchat.get()}),
                    &mut controller,
                )
                .unwrap()["status"],
            "idle"
        );
        assert!(
            server
                .approvals()
                .requests_for(agent_created, "opencode")
                .is_empty()
        );

        let parent_pending = server
            .dispatch(
                &creator_caller,
                "threads.read",
                json!({"thread":outside_target.get()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(parent_pending.machine, "permission_request_pending");
        let parent_request_id = parent_pending.details["request_id"].as_str().unwrap();
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id":parent_request_id, "scope":"thread"}),
                &mut controller,
            )
            .unwrap();
        assert!(
            server
                .dispatch(
                    &creator_caller,
                    "threads.read",
                    json!({"thread":outside_target.get()}),
                    &mut controller,
                )
                .is_ok()
        );

        let child_pending = server
            .dispatch(
                &created_caller,
                "threads.read",
                json!({"thread":outside_target.get()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(child_pending.machine, "permission_request_pending");
        let child_request_id = child_pending.details["request_id"].as_str().unwrap();
        assert_ne!(child_request_id, parent_request_id);
        assert_eq!(
            server
                .approvals()
                .request_record(child_request_id)
                .unwrap()
                .owning_thread,
            Some(agent_created)
        );
        controller.shutdown();
    }

    #[test]
    fn workspace_destinations_are_canonicalized_and_must_exist() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("canonical-workspace-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let canonical = std::fs::canonicalize(&workspace).unwrap();

        assert_eq!(
            canonical_workspace_param(canonical.to_str().unwrap()).unwrap(),
            canonical,
        );
        let noncanonical = workspace.join("..").join("workspace");
        assert_eq!(
            canonical_workspace_param(noncanonical.to_str().unwrap()).unwrap(),
            std::fs::canonicalize(&workspace).unwrap(),
        );
        assert!(canonical_workspace_param("relative/workspace").is_err());
        assert!(
            canonical_workspace_param(directory.path().join("missing").to_str().unwrap()).is_err()
        );
    }

    #[test]
    fn repeated_stop_reports_the_cancelling_lifecycle_status() {
        assert_eq!(
            stop_status(false, crate::domain::ThreadStatus::Cancelling),
            "cancelling"
        );
    }

    #[test]
    fn fingerprints_track_transcript_changes_without_serializing_bodies() {
        use crate::domain::{Message, MessageId, MessageKind};

        let mut controller = Controller::load(None, std::sync::Arc::new(crate::agents::launch_for));
        let id = controller.create_thread(AgentId::OpenCode, "/workspace");
        let message = MessageId::new(1);
        controller.test_seed_transcript(
            id,
            vec![Message::new(
                message,
                None,
                MessageKind::Agent,
                "large transcript response ".repeat(8192),
            )],
        );
        let before = Fingerprints::read(&controller);
        assert!(
            !before.threads[&id.get()]
                .metadata
                .to_string()
                .contains("large transcript response")
        );
        controller.test_edit_transcript(id, message, "streamed update");
        let after = Fingerprints::read(&controller);
        assert_eq!(
            before.changes(&after),
            vec![format!("thread:{}", id.get()), "threads".to_owned()]
        );
    }

    #[test]
    fn parent_event_snapshots_filter_threads_selection_and_diffs() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("authority-event-snapshot-")
            .tempdir_in(temp_root)
            .unwrap();
        let base = directory.path().join("base");
        let nested = base.join("nested");
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &base);
        let child = controller.create_thread(AgentId::OpenCode, &nested);
        let foreign = controller.create_thread(AgentId::OpenCode, &outside);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        assert!(controller.select(foreign));

        let scopes = BTreeSet::from(["all".to_owned()]);
        let state = server.snapshot(&caller, &mut controller, &scopes);
        let visible_ids = state["threads"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|thread| thread["id"].as_u64())
            .collect::<BTreeSet<_>>();
        assert_eq!(visible_ids, BTreeSet::from([parent.get(), child.get()]));
        assert_eq!(state["selection"], Value::Null);
        assert!(state.get("diffs").is_none());
        controller.shutdown();
    }

    #[test]
    fn terminal_grant_without_chat_binding_has_no_discovery_workspace() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("terminal-grant-discovery-")
            .tempdir_in(temp_root)
            .unwrap();
        let base = directory.path().join("base");
        let foreign = directory.path().join("foreign");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        server
            .grants
            .set_policy(vec!["threads.list".into()])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let local = controller.create_thread(AgentId::OpenCode, &base);
        let hidden = controller.create_thread(AgentId::Codex, &foreign);
        controller.select(hidden);
        let grant = server
            .grants
            .issue(
                "unbound-terminal-agent".into(),
                Some(AgentId::OpenCode.as_str().into()),
                vec!["threads.list".into()],
                None,
                None,
                false,
            )
            .unwrap();
        let caller = Caller::Agent {
            id: grant.caller,
            grant: grant.id,
            agent: grant.agent,
        };

        let listing = server
            .dispatch(&caller, "threads.list", json!({}), &mut controller)
            .unwrap();
        assert_eq!(listing["threads"], json!([]));
        assert_eq!(listing["selection"], Value::Null);
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        let owner_listing = server
            .dispatch(&owner, "threads.list", json!({}), &mut controller)
            .unwrap();
        let owner_ids = owner_listing["threads"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|thread| thread["id"].as_u64())
            .collect::<BTreeSet<_>>();
        assert_eq!(owner_ids, BTreeSet::from([local.get(), hidden.get()]));
        assert_eq!(owner_listing["selection"], json!(hidden.get()));
        let snapshot = server.snapshot(
            &caller,
            &mut controller,
            &BTreeSet::from(["all".to_owned()]),
        );
        assert_eq!(snapshot["threads"], json!([]));
        assert_eq!(snapshot["selection"], Value::Null);
        let owner_import_rows = controller.import_state().sessions.clone();
        assert!(
            server
                .visible_import_sessions(&caller, &controller, &owner_import_rows)
                .is_empty()
        );
        assert!(
            server
                .event_scopes_for_caller(
                    &caller,
                    &controller,
                    &[format!("thread:{}", hidden.get()), "threads".into()],
                )
                .is_empty()
        );
        assert!(controller.thread(local).is_some());
        controller.shutdown();
    }

    #[test]
    fn parent_summaries_hide_content_and_content_routes_keep_the_transcript_gate() {
        use crate::domain::{IdGenerator, Message, MessageId, MessageKind};

        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("authority-transcript-gate-")
            .tempdir_in(temp_root)
            .unwrap();
        let base = directory.path().join("base");
        let nested = base.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &base);
        let target = controller.create_thread(AgentId::OpenCode, &nested);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        let owner = Caller::Owner {
            client: "owner".into(),
        };

        let mut summary_thread = Thread::new(
            ThreadId::new(999_001),
            "Summary target",
            &nested,
            AgentId::OpenCode,
        );
        summary_thread.status = crate::domain::ThreadStatus::Running;
        let mut ids = IdGenerator::new();
        summary_thread.send(&mut ids, "queued secret text");
        summary_thread.messages.push(Message::new(
            MessageId::new(1),
            None,
            MessageKind::Agent,
            "transcript secret text".into(),
        ));
        let summary = thread_summary(&controller, &summary_thread).to_string();
        assert!(!summary.contains("queued secret text"));
        assert!(!summary.contains("transcript secret text"));
        assert!(summary.contains("\"queued\":1"));
        assert!(!summary.contains("\"text\""));

        for (operation, params, capability) in [
            ("queue.list", json!({"thread":target.get()}), "queue.list"),
            (
                "queue.send_now",
                json!({"thread":target.get(), "entry":1}),
                "queue.send_now",
            ),
            ("diff.get", json!({"thread":target.get()}), "diff.get"),
            (
                "threads.fork",
                json!({"thread":target.get(), "anchor":1}),
                "threads.fork",
            ),
        ] {
            let operation_pending = server
                .dispatch(&caller, operation, params.clone(), &mut controller)
                .unwrap_err();
            assert_eq!(operation_pending.machine, "permission_request_pending");
            let operation_request = server
                .approvals()
                .request_record(operation_pending.details["request_id"].as_str().unwrap())
                .unwrap();
            assert_eq!(operation_request.capability, capability);
            server
                .dispatch(
                    &owner,
                    "permissions.approve",
                    json!({
                        "request_id": operation_request.id,
                        "scope": "thread"
                    }),
                    &mut controller,
                )
                .unwrap();
            let transcript_pending = server
                .dispatch(&caller, operation, params, &mut controller)
                .unwrap_err();
            assert_eq!(transcript_pending.machine, "permission_request_pending");
            let transcript_request = server
                .approvals()
                .request_record(transcript_pending.details["request_id"].as_str().unwrap())
                .unwrap();
            assert_eq!(transcript_request.capability, "threads.read");
            assert_eq!(transcript_request.target, target.get().to_string());
        }
        assert!(transcript_gated_operation("queue.send_now"));
        assert!(!transcript_gated_operation("threads.send"));
        controller.shutdown();
    }

    #[test]
    fn untargeted_permissions_list_obeys_policy_and_newly_allowed_operations_ignore_old_requests() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("permissions-list-authority-")
            .tempdir_in(temp_root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        server
            .grants
            .set_policy(vec![
                "permissions.request".into(),
                "permissions.requests".into(),
                "permissions.status".into(),
            ])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let pending_thread = controller.create_thread(AgentId::OpenCode, &workspace);
        let denied_thread = controller.create_thread(AgentId::OpenCode, &workspace);
        let pending_caller = chat_caller(&server, pending_thread, AgentId::OpenCode);
        let denied_caller = chat_caller(&server, denied_thread, AgentId::OpenCode);

        let pending = server
            .dispatch(
                &pending_caller,
                "permissions.list",
                json!({}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let pending_id = pending.details["request_id"].as_str().unwrap().to_owned();

        let denied = server
            .dispatch(
                &denied_caller,
                "permissions.list",
                json!({}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(denied.machine, "permission_request_pending");
        let denied_id = denied.details["request_id"].as_str().unwrap().to_owned();
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        server
            .dispatch(
                &owner,
                "permissions.deny",
                json!({"request_id":denied_id, "scope":"thread"}),
                &mut controller,
            )
            .unwrap();

        server
            .grants
            .set_policy(vec![
                "permissions.list".into(),
                "permissions.request".into(),
                "permissions.requests".into(),
                "permissions.status".into(),
            ])
            .unwrap();
        for caller in [&pending_caller, &denied_caller] {
            let result = server
                .dispatch(caller, "permissions.list", json!({}), &mut controller)
                .unwrap();
            assert!(result["permissions"].is_array());
        }

        assert_eq!(
            server
                .approvals()
                .request_record(&pending_id)
                .unwrap()
                .status,
            ApprovalStatus::Pending
        );
        assert_eq!(
            server
                .approvals()
                .request_record(&denied_id)
                .unwrap()
                .status,
            ApprovalStatus::Denied
        );
        controller.shutdown();
    }

    #[test]
    fn parent_event_subscriptions_retain_each_still_authorized_scope() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("authority-event-scopes-")
            .tempdir_in(temp_root)
            .unwrap();
        let base = directory.path().join("base");
        let first_workspace = base.join("first");
        let second_workspace = base.join("second");
        let outside = directory.path().join("outside");
        for path in [&first_workspace, &second_workspace, &outside] {
            std::fs::create_dir_all(path).unwrap();
        }
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &base);
        let first = controller.create_thread(AgentId::OpenCode, &first_workspace);
        let second = controller.create_thread(AgentId::OpenCode, &second_workspace);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        let (stream, _client) = UnixStream::pair().unwrap();
        let index = server.peers.len();
        server.peers.push(Peer::new(index as u64, stream));
        server.peers[index].caller = Some(caller);

        let spec = catalog::operation("events.subscribe").unwrap();
        let subscribed = server
            .subscribe(
                index,
                json!({
                    "scopes": [format!("thread:{}", first.get()), format!("thread:{}", second.get())]
                }),
                &mut controller,
                &spec,
            )
            .unwrap();
        assert_eq!(subscribed["scopes"].as_array().unwrap().len(), 2);

        controller.set_workspace(second, &outside).unwrap();
        assert!(server.peer_may_receive_events(index, &controller));
        assert_eq!(
            server.peers[index].subscriptions,
            BTreeSet::from([format!("thread:{}", first.get())])
        );
        controller.shutdown();
    }

    #[test]
    fn parent_event_subscription_reports_pending_when_all_thread_scopes_are_unauthorized() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("authority-event-pending-")
            .tempdir_in(temp_root)
            .unwrap();
        let base = directory.path().join("base");
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &base);
        let target = controller.create_thread(AgentId::OpenCode, &outside);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        let (stream, _client) = UnixStream::pair().unwrap();
        let index = server.peers.len();
        server.peers.push(Peer::new(index as u64, stream));
        server.peers[index].caller = Some(caller);

        let error = server
            .subscribe(
                index,
                json!({"scopes":[format!("thread:{}", target.get())]}),
                &mut controller,
                &catalog::operation("events.subscribe").unwrap(),
            )
            .unwrap_err();
        assert_eq!(error.machine, "permission_request_pending");
        assert_eq!(
            server.approvals().requests_for(parent, "opencode")[0].capability,
            "events.subscribe"
        );
        assert!(server.peers[index].subscriptions.is_empty());
        controller.shutdown();
    }

    #[test]
    fn parent_grants_are_automatic_and_scope_child_lifecycle() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("subagents-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path())).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        let other = controller.create_thread(AgentId::OpenCode, directory.path());
        controller.connect(parent).unwrap();
        controller.connect(other).unwrap();
        let authenticate = |server: &mut ApiServer, id| {
            let token = server
                .parent_grants
                .cached_token(id)
                .expect("automatic grant");
            let (stream, _client) = UnixStream::pair().unwrap();
            let index = server.peers.len();
            server.peers.push(Peer::new(index as u64, stream));
            assert!(
                server
                    .authenticate(index, json!({"token":token}))
                    .0
                    .is_some()
            );
            server.peers[index].caller.clone().unwrap()
        };
        let caller = authenticate(&mut server, parent);
        let outsider = authenticate(&mut server, other);
        let agent = controller
            .create_connector(agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();
        let owner = Caller::Owner {
            client: "test".into(),
        };
        let result = server
            .dispatch(
                &caller,
                "subagents.create",
                json!({"agent":agent, "title":"Review", "model":"reviewer-model"}),
                &mut controller,
            )
            .unwrap();
        assert!(
            server
                .approvals()
                .requests_for(parent, "opencode")
                .is_empty()
        );
        let child = ThreadId::new(result["thread"]["id"].as_u64().unwrap());
        assert_eq!(controller.selection(), Some(other));
        assert_eq!(controller.thread(child).unwrap().agent, agent);
        let child_token = server
            .parent_grants
            .cached_token(child)
            .expect("subchat has its own chat credential");
        assert_ne!(
            child_token,
            server.parent_grants.cached_token(parent).unwrap()
        );
        let id = json!({"thread":child.get()});
        let read_pending = server
            .dispatch(&caller, "subagents.read", id.clone(), &mut controller)
            .unwrap_err();
        assert_eq!(read_pending.machine, "permission_request_pending");
        let request_id = read_pending.details["request_id"].as_str().unwrap();
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id":request_id, "scope":"thread"}),
                &mut controller,
            )
            .unwrap();
        assert!(
            server
                .dispatch(&caller, "subagents.read", id.clone(), &mut controller)
                .is_ok()
        );
        assert!(
            server
                .dispatch(&outsider, "subagents.read", id.clone(), &mut controller)
                .is_err()
        );
        assert!(
            server
                .dispatch(&caller, "threads.list", json!({}), &mut controller)
                .is_ok()
        );
        let owner_send = server
            .dispatch(
                &owner,
                "threads.send",
                json!({"thread":child.get(), "text":"blocked"}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(owner_send.machine, "permission_denied");
        assert!(
            server
                .dispatch(&outsider, "subagents.stop", id.clone(), &mut controller)
                .is_ok()
        );
        assert!(
            server
                .dispatch(&owner, "subagents.stop", id.clone(), &mut controller)
                .is_err()
        );
        assert_eq!(
            server
                .dispatch(&caller, "subagents.stop", id.clone(), &mut controller)
                .unwrap()["status"],
            "idle"
        );
        let all = server
            .dispatch(
                &caller,
                "subagents.stop",
                json!({"all":true}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(all["stopped"], 0);
        assert!(all["results"].as_array().unwrap().is_empty());
        assert_eq!(controller.thread_state(child), "idle");
        assert!(
            server
                .dispatch(
                    &caller,
                    "subagents.send",
                    json!({"thread":child.get(), "text":"blocked"}),
                    &mut controller
                )
                .is_ok()
        );
        assert!(
            server
                .dispatch(&owner, "threads.delete", id, &mut controller)
                .is_ok()
        );
        assert!(controller.delete(parent));
        assert!(server.authorize(&caller, "subagents.list").is_err());
    }

    #[test]
    fn in_scope_subagent_creation_is_allowed_but_out_of_scope_thread_create_pends() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("subagent-create-authority-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        server
            .grants
            .set_policy(vec![
                "subagents.create".into(),
                "subagents.list".into(),
                "subagents.connectors".into(),
                "threads.create".into(),
            ])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &workspace);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        let connector = controller
            .create_connector(crate::agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();

        let created = server
            .dispatch(
                &caller,
                "subagents.create",
                json!({"agent":connector, "title":"Worker"}),
                &mut controller,
            )
            .unwrap();
        assert!(created["thread"]["id"].as_u64().is_some());
        assert!(
            server
                .approvals()
                .requests_for(parent, "opencode")
                .is_empty()
        );

        let agent_created = controller.create_thread(AgentId::OpenCode, &workspace);
        controller.mark_agent_created(agent_created);
        let agent_created_caller = chat_caller(&server, agent_created, AgentId::OpenCode);
        let created_from_agent_chat = server
            .dispatch(
                &agent_created_caller,
                "subagents.create",
                json!({"agent":connector, "title":"Agent-created worker"}),
                &mut controller,
            )
            .unwrap();
        assert!(created_from_agent_chat["thread"]["id"].as_u64().is_some());
        assert!(
            server
                .approvals()
                .requests_for(agent_created, "opencode")
                .is_empty()
        );
        assert!(
            server
                .dispatch(
                    &agent_created_caller,
                    "subagents.list",
                    json!({}),
                    &mut controller
                )
                .is_ok()
        );
        assert!(
            server
                .dispatch(
                    &agent_created_caller,
                    "subagents.connectors",
                    json!({}),
                    &mut controller
                )
                .is_ok()
        );

        let outside_create = server
            .dispatch(
                &caller,
                "threads.create",
                json!({"agent":"opencode", "workspace":outside.to_string_lossy()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(outside_create.machine, "permission_request_pending");
        let request = server
            .approvals()
            .request_record(outside_create.details["request_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(request.capability, "threads.create");
        assert_eq!(
            request.scope,
            format!(
                "workspace:{}",
                std::fs::canonicalize(&outside).unwrap().display()
            )
        );
        controller.shutdown();
    }

    #[test]
    fn chat_authority_uses_strict_workspace_ancestry_and_approval() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("chat-authority-")
            .tempdir_in(temp_root)
            .unwrap();
        let workspaces = directory.path().join("workspaces");
        let base = workspaces.join("base");
        let descendant = base.join("nested");
        let sibling = workspaces.join("sibling");
        let prefix_sibling = workspaces.join("base-extra");
        for path in [&descendant, &sibling, &prefix_sibling] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(&base).unwrap();
        let symlink = base.join("sibling-link");
        std::os::unix::fs::symlink(&sibling, &symlink).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let root = controller.create_thread(AgentId::OpenCode, &base);
        let strict_child = controller.create_thread(AgentId::OpenCode, &descendant);
        let same_dir_sibling = controller.create_thread(AgentId::OpenCode, &base);
        let sibling_thread = controller.create_thread(AgentId::OpenCode, &sibling);
        let ancestor_thread = controller.create_thread(AgentId::OpenCode, &workspaces);
        let prefix_thread = controller.create_thread(AgentId::OpenCode, &prefix_sibling);
        let symlink_thread = controller.create_thread(AgentId::OpenCode, &symlink);
        let root_caller = chat_caller(&server, root, AgentId::OpenCode);
        let owner = Caller::Owner {
            client: "owner".into(),
        };

        let rename_pending = server
            .dispatch(
                &root_caller,
                "threads.rename",
                json!({ "thread": strict_child.get(), "title": "Descendant" }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(rename_pending.machine, "permission_request_pending");
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({
                    "request_id": rename_pending.details["request_id"],
                    "scope": "thread"
                }),
                &mut controller,
            )
            .unwrap();
        server
            .dispatch(
                &root_caller,
                "threads.rename",
                json!({ "thread": strict_child.get(), "title": "Descendant" }),
                &mut controller,
            )
            .unwrap();

        let other_root = controller.create_thread(AgentId::OpenCode, &base);
        let connector = controller
            .create_connector(crate::agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();
        let unlinked_child = controller
            .create_subagent(
                other_root,
                connector,
                "Unlinked same-directory child",
                None,
                None,
            )
            .unwrap();
        let rename_child = server
            .dispatch(
                &root_caller,
                "threads.rename",
                json!({ "thread": unlinked_child.get(), "title": "Allowed by path" }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(rename_child.machine, "permission_request_pending");
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({
                    "request_id": rename_child.details["request_id"],
                    "scope": "thread"
                }),
                &mut controller,
            )
            .unwrap();
        let unlinked_read = server
            .dispatch(
                &root_caller,
                "subagents.read",
                json!({ "thread": unlinked_child.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(unlinked_read.machine, "permission_request_pending");
        let unlinked_read_id = unlinked_read.details["request_id"].as_str().unwrap();
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({ "request_id": unlinked_read_id, "scope": "thread" }),
                &mut controller,
            )
            .unwrap();
        assert!(
            server
                .dispatch(
                    &root_caller,
                    "subagents.read",
                    json!({ "thread": unlinked_child.get() }),
                    &mut controller,
                )
                .is_ok()
        );

        for target in [
            same_dir_sibling,
            sibling_thread,
            ancestor_thread,
            prefix_thread,
            symlink_thread,
        ] {
            let pending = server
                .dispatch(
                    &root_caller,
                    "threads.rename",
                    json!({ "thread": target.get(), "title": "Needs approval" }),
                    &mut controller,
                )
                .unwrap_err();
            assert_eq!(pending.machine, "permission_request_pending");
        }

        let sibling_parent = controller.create_thread(AgentId::OpenCode, &sibling);
        let linked_child = controller
            .create_subagent(
                sibling_parent,
                connector,
                "Linked outside child",
                None,
                None,
            )
            .unwrap();
        let linked_pending = server
            .dispatch(
                &root_caller,
                "subagents.read",
                json!({ "thread": linked_child.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(linked_pending.machine, "permission_request_pending");
        let linked_request = linked_pending.details["request_id"].as_str().unwrap();
        assert_eq!(
            server
                .approvals()
                .request_record(linked_request)
                .unwrap()
                .capability,
            "threads.read"
        );
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({ "request_id": linked_request, "scope": "thread" }),
                &mut controller,
            )
            .unwrap();
        assert!(
            server
                .dispatch(
                    &root_caller,
                    "subagents.read",
                    json!({ "thread": linked_child.get() }),
                    &mut controller,
                )
                .is_ok()
        );

        let read_child = controller
            .create_subagent(root, connector, "Transcript child", None, None)
            .unwrap();
        let alias_pending = server
            .dispatch(
                &root_caller,
                "subagents.read",
                json!({ "thread": read_child.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(alias_pending.machine, "permission_request_pending");
        let alias_request_id = alias_pending.details["request_id"].as_str().unwrap();
        let direct_pending = server
            .dispatch(
                &root_caller,
                "threads.read",
                json!({ "thread": read_child.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(direct_pending.machine, "permission_request_pending");
        assert_eq!(
            direct_pending.details["request_id"].as_str().unwrap(),
            alias_request_id
        );
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({ "request_id": alias_request_id, "scope": "thread" }),
                &mut controller,
            )
            .unwrap();
        assert!(
            server
                .dispatch(
                    &root_caller,
                    "threads.read",
                    json!({ "thread": read_child.get() }),
                    &mut controller,
                )
                .is_ok()
        );

        let child_caller = chat_caller(&server, read_child, connector);
        let parent_pending = server
            .dispatch(
                &child_caller,
                "threads.rename",
                json!({ "thread": root.get(), "title": "Parent access" }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(parent_pending.machine, "permission_request_pending");
        let requests = server
            .dispatch(
                &child_caller,
                "permissions.requests",
                json!({}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(requests["requests"].as_array().unwrap().len(), 1);
        assert_eq!(requests["requests"][0]["owning_thread"], read_child.get());

        server.grants.set_policy(Vec::new()).unwrap();
        let child_requester = connector.as_str();
        let prior_child_requests = server
            .approvals()
            .requests_for(read_child, child_requester.as_ref())
            .len();
        let nested_subchat = server
            .dispatch(
                &child_caller,
                "subagents.create",
                json!({"agent":connector, "title":"Nested"}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(nested_subchat.machine, "invalid_state");
        assert!(nested_subchat.message.to_lowercase().contains("subchat"));
        assert!(nested_subchat.message.to_lowercase().contains("cannot"));
        assert!(nested_subchat.message.to_lowercase().contains("subagent"));
        assert_eq!(
            server
                .approvals()
                .requests_for(read_child, child_requester.as_ref())
                .len(),
            prior_child_requests
        );

        let create_outside = server
            .dispatch(
                &root_caller,
                "threads.create",
                json!({
                    "agent": "opencode",
                    "workspace": sibling.to_string_lossy()
                }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(create_outside.machine, "permission_request_pending");
        assert_eq!(
            server
                .approvals()
                .request_record(create_outside.details["request_id"].as_str().unwrap())
                .unwrap()
                .scope,
            format!(
                "workspace:{}",
                std::fs::canonicalize(&sibling).unwrap().display()
            )
        );

        let create_request_id = create_outside.details["request_id"].as_str().unwrap();
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({
                    "request_id": create_request_id,
                    "scope": format!("workspace:{}", std::fs::canonicalize(&sibling).unwrap().display())
                }),
                &mut controller,
            )
            .unwrap();
        let created = server
            .dispatch(
                &root_caller,
                "threads.create",
                json!({
                    "agent": "opencode",
                    "workspace": sibling.to_string_lossy()
                }),
                &mut controller,
            )
            .unwrap();
        assert_eq!(
            PathBuf::from(created["thread"]["workspace"].as_str().unwrap()),
            std::fs::canonicalize(&sibling).unwrap()
        );
        let create_other_destination = server
            .dispatch(
                &root_caller,
                "threads.create",
                json!({
                    "agent": "opencode",
                    "workspace": prefix_sibling.to_string_lossy()
                }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(
            create_other_destination.machine,
            "permission_request_pending"
        );
        assert_ne!(
            create_other_destination.details["request_id"],
            create_outside.details["request_id"]
        );

        let move_outside = server
            .dispatch(
                &root_caller,
                "workspace.set",
                json!({
                    "thread": strict_child.get(),
                    "workspace": sibling.to_string_lossy()
                }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(move_outside.machine, "permission_request_pending");
        assert_eq!(
            server
                .approvals()
                .request_record(move_outside.details["request_id"].as_str().unwrap())
                .unwrap()
                .scope,
            format!(
                "workspace:{}",
                std::fs::canonicalize(&sibling).unwrap().display()
            )
        );
        let move_scope = format!(
            "workspace:{}",
            std::fs::canonicalize(&sibling).unwrap().display()
        );
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({
                    "request_id": move_outside.details["request_id"],
                    "scope": move_scope
                }),
                &mut controller,
            )
            .unwrap();
        server
            .dispatch(
                &root_caller,
                "workspace.set",
                json!({
                    "thread": strict_child.get(),
                    "workspace": sibling.to_string_lossy()
                }),
                &mut controller,
            )
            .unwrap();
        let move_other_destination = server
            .dispatch(
                &root_caller,
                "workspace.set",
                json!({
                    "thread": strict_child.get(),
                    "workspace": prefix_sibling.to_string_lossy()
                }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(move_other_destination.machine, "permission_request_pending");
        assert_ne!(
            move_other_destination.details["request_id"],
            move_outside.details["request_id"]
        );
        controller.shutdown();
    }

    #[test]
    fn parent_read_waits_for_exact_user_approval_and_resumes_afterward() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("approval-lifecycle-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path())).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        controller.connect(parent).unwrap();
        let target_workspace = directory.path().join("read-target");
        std::fs::create_dir_all(&target_workspace).unwrap();
        let target = controller.create_thread(AgentId::OpenCode, &target_workspace);
        let token = server
            .parent_grants
            .cached_token(parent)
            .expect("parent grant");
        let (stream, _client) = UnixStream::pair().unwrap();
        let index = server.peers.len();
        server.peers.push(Peer::new(index as u64, stream));
        assert!(
            server
                .authenticate(index, json!({"token":token}))
                .0
                .is_some()
        );
        let caller = server.peers[index].caller.clone().unwrap();
        assert!(!server.grants.policy_explicitly_allows("threads.read"));
        let pending_error = server
            .dispatch(
                &caller,
                "threads.read",
                json!({ "thread": target.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(pending_error.machine, "permission_request_pending");
        let pending_id = pending_error.details["request_id"]
            .as_str()
            .expect("request ID")
            .to_owned();
        let duplicate = server
            .dispatch(
                &caller,
                "permissions.request",
                json!({
                    "capability": "threads.read",
                    "target": target.get().to_string(),
                    "scope": "thread",
                    "reason": "A different explanation."
                }),
                &mut controller,
            )
            .unwrap();
        assert_eq!(duplicate["request"]["id"], pending_id);
        assert_eq!(server.approvals().requests_for(parent, "opencode").len(), 1);
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        let audit_before_decision = server.approvals().events();
        let self_approval = server
            .dispatch(
                &caller,
                "permissions.approve",
                json!({ "request_id": pending_id, "scope": "thread" }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(self_approval.machine, "permission_denied");
        assert!(self_approval.message.contains("cannot be requested"));
        assert_eq!(server.approvals().pending().len(), 1);
        assert_eq!(server.approvals().events(), audit_before_decision);
        let approved = server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({ "request_id": pending_id, "scope": "thread" }),
                &mut controller,
            )
            .unwrap();
        assert_eq!(approved["grant"]["status"], "active");
        assert_eq!(
            server
                .dispatch(
                    &caller,
                    "threads.read",
                    json!({ "thread": target.get() }),
                    &mut controller,
                )
                .unwrap()["thread"]["id"],
            target.get()
        );
        let grant_id = approved["grant"]["id"].as_str().unwrap().to_owned();
        assert_eq!(
            server
                .dispatch(
                    &owner,
                    "threads.delete",
                    json!({ "thread": target.get() }),
                    &mut controller,
                )
                .unwrap()["deleted"],
            true
        );
        let invalidated = server.approvals().grant(&grant_id).unwrap();
        assert_eq!(invalidated.status, ApprovalGrantStatus::Invalidated);
        assert!(invalidated.ended_at.is_some());

        let after_delete = server
            .dispatch(
                &caller,
                "threads.read",
                json!({ "thread": target.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(after_delete.machine, "permission_request_pending");
        let replacement_id = after_delete.details["request_id"]
            .as_str()
            .expect("replacement request ID");
        assert_ne!(replacement_id, pending_id);
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({ "request_id": replacement_id, "scope": "thread" }),
                &mut controller,
            )
            .unwrap();
        assert_eq!(
            server
                .dispatch(
                    &caller,
                    "threads.read",
                    json!({ "thread": target.get() }),
                    &mut controller,
                )
                .unwrap_err()
                .machine,
            "not_found"
        );
        controller.shutdown();
    }

    #[test]
    fn profile_allowlist_block_creates_a_request_and_approval_satisfies_it() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("approval-policy-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path())).unwrap();
        server.grants.set_policy(Vec::new()).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        controller.connect(parent).unwrap();
        let target_workspace = directory.path().join("read-target");
        std::fs::create_dir_all(&target_workspace).unwrap();
        let target = controller.create_thread(AgentId::OpenCode, &target_workspace);
        let token = server
            .parent_grants
            .cached_token(parent)
            .expect("parent grant");
        let (stream, _client) = UnixStream::pair().unwrap();
        let index = server.peers.len();
        server.peers.push(Peer::new(index as u64, stream));
        server.authenticate(index, json!({ "token": token }));
        let caller = server.peers[index].caller.clone().unwrap();

        let pending = server
            .dispatch(
                &caller,
                "threads.read",
                json!({ "thread": target.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let request_id = pending.details["request_id"].as_str().unwrap();
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({ "request_id": request_id, "scope": "thread" }),
                &mut controller,
            )
            .unwrap();
        let content = server
            .dispatch(
                &caller,
                "threads.read",
                json!({ "thread": target.get() }),
                &mut controller,
            )
            .unwrap();
        assert_eq!(content["thread"]["id"], target.get());
        controller.shutdown();
    }

    #[test]
    fn explicit_profile_allowlist_allows_parent_read_without_a_request() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("approval-policy-allow-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path())).unwrap();
        server
            .grants
            .set_policy(vec!["threads.read".to_owned()])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        controller.connect(parent).unwrap();
        let target_workspace = directory.path().join("read-target");
        std::fs::create_dir_all(&target_workspace).unwrap();
        let target = controller.create_thread(AgentId::OpenCode, &target_workspace);
        let token = server
            .parent_grants
            .cached_token(parent)
            .expect("parent grant");
        let (stream, _client) = UnixStream::pair().unwrap();
        let index = server.peers.len();
        server.peers.push(Peer::new(index as u64, stream));
        server.authenticate(index, json!({ "token": token }));
        let caller = server.peers[index].caller.clone().unwrap();

        let content = server
            .dispatch(
                &caller,
                "threads.read",
                json!({ "thread": target.get() }),
                &mut controller,
            )
            .unwrap();
        assert_eq!(content["thread"]["id"], target.get());
        assert!(
            server
                .approvals()
                .requests_for(parent, "opencode")
                .is_empty()
        );
        controller.shutdown();
    }

    #[test]
    fn subagent_limit_blocks_extra_children_and_delete_frees_a_slot() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("subagent-limit-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path())).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        controller.connect(parent).unwrap();
        let token = server
            .parent_grants
            .cached_token(parent)
            .expect("automatic grant");
        let (stream, _client) = UnixStream::pair().unwrap();
        let index = server.peers.len();
        server.peers.push(Peer::new(index as u64, stream));
        assert!(
            server
                .authenticate(index, json!({"token":token}))
                .0
                .is_some()
        );
        let caller = server.peers[index].caller.clone().unwrap();
        let owner = Caller::Owner {
            client: "test".into(),
        };
        let agent = controller
            .create_connector(agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();
        let child_count = |controller: &Controller| {
            controller
                .threads()
                .iter()
                .filter(|thread| {
                    thread
                        .subagent
                        .as_ref()
                        .is_some_and(|child| child.parent == parent)
                })
                .count()
        };
        let create = |server: &mut ApiServer, controller: &mut Controller, title: &str| {
            let result = server.dispatch(
                &caller,
                "subagents.create",
                json!({"agent":agent, "title":title}),
                controller,
            );
            let Err(error) = result else {
                return result;
            };
            if error.machine != "permission_request_pending" {
                return Err(error);
            }
            let request_id = error.details["request_id"].as_str().unwrap();
            server.dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id":request_id, "scope":"thread"}),
                controller,
            )?;
            server.dispatch(
                &caller,
                "subagents.create",
                json!({"agent":agent, "title":title}),
                controller,
            )
        };

        let preferences = server
            .dispatch(
                &owner,
                "preferences.set",
                json!({"preferences":{"max_subagents":2}}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(preferences["preferences"]["max_subagents"], 2);

        let first = create(&mut server, &mut controller, "First").unwrap();
        let first = ThreadId::new(first["thread"]["id"].as_u64().unwrap());
        create(&mut server, &mut controller, "Second").unwrap();
        let error = create(&mut server, &mut controller, "Third").unwrap_err();
        assert_eq!(error.code, crate::api::error::codes::INVALID_STATE);
        assert_eq!(error.machine, "invalid_state");
        assert!(
            error
                .message
                .contains("This chat already has 2 subagents (limit 2)."),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("`subagents delete`"),
            "{}",
            error.message
        );
        assert_eq!(
            child_count(&controller),
            2,
            "a refused create adds no child"
        );

        let delete_pending = server
            .dispatch(
                &caller,
                "subagents.delete",
                json!({"thread":first.get()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(delete_pending.machine, "permission_request_pending");
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({
                    "request_id": delete_pending.details["request_id"],
                    "scope": "thread"
                }),
                &mut controller,
            )
            .unwrap();
        server
            .dispatch(
                &caller,
                "subagents.delete",
                json!({"thread":first.get()}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(child_count(&controller), 1);
        let third = create(&mut server, &mut controller, "Third").unwrap();
        assert_eq!(child_count(&controller), 2);
        assert!(
            controller
                .thread(ThreadId::new(third["thread"]["id"].as_u64().unwrap()))
                .is_some()
        );

        let preferences = server
            .dispatch(
                &owner,
                "preferences.set",
                json!({"preferences":{"max_subagents":1}}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(preferences["preferences"]["max_subagents"], 1);
        let error = create(&mut server, &mut controller, "Fourth").unwrap_err();
        assert!(
            error
                .message
                .contains("This chat already has 2 subagents (limit 1)."),
            "{}",
            error.message
        );
        assert_eq!(
            child_count(&controller),
            2,
            "lowering the limit keeps existing children"
        );
    }

    #[test]
    fn only_the_owner_can_change_the_subagent_limit() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("subagent-limit-owner-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path())).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let owner = Caller::Owner {
            client: "test".into(),
        };
        server
            .dispatch(
                &owner,
                "preferences.set",
                json!({"preferences":{"max_subagents":4}}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(controller.max_subagents(), 4);

        let grant = server
            .grants
            .issue(
                "agent-test".into(),
                None,
                vec!["preferences".into()],
                None,
                None,
                false,
            )
            .unwrap();
        let agent = Caller::Agent {
            id: "agent-test".into(),
            grant: grant.id,
            agent: None,
        };
        let error = server
            .dispatch(
                &agent,
                "preferences.set",
                json!({"preferences":{"max_subagents":20, "theme":"ember"}}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(error.code, crate::api::error::codes::PERMISSION_DENIED);
        assert_eq!(error.machine, "permission_denied");
        assert_eq!(
            controller.max_subagents(),
            4,
            "an agent must not change the limit"
        );
        assert_eq!(
            controller.ui_settings().theme,
            "midnight",
            "a denied request must not partially apply other preferences"
        );

        let preferences = server
            .dispatch(
                &owner,
                "preferences.set",
                json!({"preferences":{"max_subagents":20}}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(preferences["preferences"]["max_subagents"], 20);
        assert_eq!(controller.max_subagents(), 20);
    }

    #[test]
    fn control_responses_survive_event_queue_overflow() {
        let (stream, _client) = UnixStream::pair().expect("socket pair");
        let mut peer = Peer::new(1, stream);
        peer.queue_result(json!(7), json!({ "resolved": true }));
        let payload = "x".repeat(4096);
        while peer.events.len() <= MAX_EVENT_QUEUE_BYTES && !peer.closed {
            peer.queue_notification("event", json!({ "payload": payload }));
        }
        assert!(!peer.closed);
        assert!(peer.overflow_event_queue());
        assert!(peer.events.is_empty());
        assert!(peer.resync_pending);
        let control = String::from_utf8_lossy(&peer.write);
        assert!(
            control.contains("\"id\":7") && control.contains("resolved"),
            "the pending response must stay in the reliable queue: {control}"
        );
    }

    #[test]
    fn a_single_diff_response_can_exceed_the_regular_write_budget() {
        let (stream, _client) = UnixStream::pair().expect("socket pair");
        let mut peer = Peer::new(1, stream);
        peer.queue_result(json!(1), json!({ "diff": "x".repeat(MAX_WRITE_BYTES) }));
        assert!(!peer.closed);
        assert!(peer.write.len() > MAX_WRITE_BYTES);
    }
}

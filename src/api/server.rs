//! Private Unix-socket JSON-RPC host bound to authenticated callers.

use super::approvals::{
    ApprovalAttempt, ApprovalError, ApprovalGrantStatus, ApprovalStatus, ApprovalStore,
    LiveSessionState, NATIVE_PERMISSION_CAPABILITY, SessionApprovalBinding,
    SessionApprovalMetadata, live_session_capability,
};
use super::catalog::{self, OperationSpec, in_scope_auto_allowed};
use super::error::ApiError;
use super::grants::{GrantStore, ParentGrants, random_token, set_owner_token, unix_now};
use super::profile::Profile;
use crate::agents::{self, AgentId};
use crate::app::{
    ChildSendOptions, ConfigControl, ConfigSelection, Controller, ImportCallerKey, ImportListingError, ImportOwner,
    ImportSession, PermissionView, SendRejection,
};
use crate::domain::{QueueEntryId, Thread, ThreadId, TurnId};
use crate::skills::{SkillError, normalize_skill_name};
use crate::scripts::{ScriptError, ScriptScope, ScriptStore, ScriptUpdate, ScopedScript};
use crate::store::{PermissionRule, PermissionRules};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

mod local_caller;
mod project_settings;

const MAX_CONNECTIONS: usize = 64;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_WRITE_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVENT_QUEUE_BYTES: usize = 512 * 1024;
// A diff response includes both the body and its lines, plus JSON escaping and line metadata.
const MAX_RESPONSE_BYTES: usize = 16 * crate::git_diff::MAX_DIFF_BYTES;
const EVENT_RETENTION: usize = 256;
const MAX_SCOPES: usize = 64;
const PEER_SEND_LIMIT: usize = 5;
const PEER_SEND_WINDOW: Duration = Duration::from_millis(60_000);

#[derive(Default)]
struct PeerSendAdmissions {
    by_pair: HashMap<(ThreadId, ThreadId), VecDeque<Instant>>,
}

impl PeerSendAdmissions {
    fn retry_after_ms(&mut self, pair: (ThreadId, ThreadId), now: Instant) -> Option<u64> {
        self.prune(now);
        let oldest = self
            .by_pair
            .get(&pair)
            .filter(|admissions| admissions.len() >= PEER_SEND_LIMIT)?
            .front()?;
        let remaining = PEER_SEND_WINDOW.saturating_sub(now.saturating_duration_since(*oldest));
        let nanos = remaining.as_nanos();
        Some(
            nanos
                .saturating_add(999_999)
                .checked_div(1_000_000)
                .unwrap_or_default()
                .try_into()
                .unwrap_or(u64::MAX),
        )
    }

    fn record(&mut self, pair: (ThreadId, ThreadId), now: Instant) {
        self.by_pair.entry(pair).or_default().push_back(now);
    }

    fn prune(&mut self, now: Instant) {
        self.by_pair.retain(|_, admissions| {
            while admissions
                .front()
                .is_some_and(|time| now.saturating_duration_since(*time) >= PEER_SEND_WINDOW)
            {
                admissions.pop_front();
            }
            !admissions.is_empty()
        });
    }
}

mod approvals_ui;
mod import_batch_reply;
mod subagents;
mod turn_subscriptions;
use import_batch_reply::ImportBatchReply;

#[cfg(test)]
mod import_batch_tests;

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
    Local,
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

    fn profile_access(&self) -> bool {
        matches!(self, Self::Owner { .. } | Self::Local)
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

fn mcp_connection_error(message: String) -> ApiError {
    if message.starts_with("The owner must") {
        ApiError::permission_denied_by_rule("active MCP connection", "mcp.connections")
    } else {
        ApiError::invalid_params(message)
    }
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
    import_batch: Option<ImportBatchReply>,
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
            import_batch: None,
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
    skills: String,
    preferences: String,
    import: String,
    chat_imports: BTreeMap<String, String>,
    permissions: BTreeMap<u64, String>,
    configs: BTreeMap<u64, String>,
    diffs: BTreeMap<u64, Option<DiffFingerprint>>,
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
                            "queue": queue_json(thread),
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
            skills: serde_json::to_string(controller.skills()).unwrap_or_default(),
            preferences: serde_json::to_string(&preferences_json(controller)).unwrap_or_default(),
            import: import_json(controller.import_state()).to_string(),
            chat_imports: controller
                .chat_import_states()
                .map(|(key, state)| (chat_import_scope(key), import_json(state).to_string()))
                .collect(),
            permissions,
            configs,
            diffs,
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
        if self.skills != next.skills {
            scopes.push("skills".to_owned());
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
    peer_send_admissions: PeerSendAdmissions,
    turn_subscriptions: BTreeMap<(ThreadId, ThreadId), turn_subscriptions::TurnSubscription>,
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
            peer_send_admissions: PeerSendAdmissions::default(),
            turn_subscriptions: BTreeMap::new(),
            parent_grants: ParentGrants::default(),
            peers: Vec::new(),
            next_peer_id: 1,
            next_seq: 0,
            event_log: VecDeque::new(),
            fingerprints: Fingerprints {
                threads: BTreeMap::new(),
                selection: None,
                agents: String::new(),
                skills: String::new(),
                preferences: String::new(),
                import: String::new(),
                chat_imports: BTreeMap::new(),
                permissions: BTreeMap::new(),
                configs: BTreeMap::new(),
                diffs: BTreeMap::new(),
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
            Caller::Local => Some((None, "terminal:local".into())),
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
        self.approvals
            .ensure_settled(&attempt)
            .map_err(approval_api_error)?;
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
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active) | None) => {
                Err(ApiError::permission_denied())
            }
        }
    }

    fn operation_approval_attempt(
        &self,
        caller: &Caller,
        spec: &OperationSpec,
        params: &Params,
        prepared: &Prepared,
    ) -> Result<ApprovalAttempt, ApiError> {
        let capability = catalog::requestable_capability(spec.id)
            .ok_or_else(|| ApiError::permission_denied_by_rule("approval capability", spec.id))?;
        if spec.group == "scripts" {
            let (target, scope, reason) = self.script_approval_binding(spec, params)?;
            return self.approval_attempt(caller, capability.to_owned(), target, scope, reason);
        }
        let owning_thread = self
            .approval_identity(caller)
            .and_then(|(thread, _)| thread);

        if spec.group == "projects" && params.get("thread").is_none() {
            let workspace = Path::new(params.required_str("workspace")?);
            let scope = workspace_scope(workspace)?;
            let target = owning_thread.map_or_else(|| "profile".to_owned(), |id| id.get().to_string());
            return self.approval_attempt(caller, capability.into(), target, scope,
                format!("Manage project settings in {}.", workspace.display()));
        }
        if spec.group == "skills" {
            let (target, reason) = if spec.id == "skills.list" {
                ("profile".to_owned(), "List profile skills.".to_owned())
            } else {
                let name = params.required_str("name")?;
                let normalized = normalize_skill_name(name).map_err(ApiError::invalid_params)?;
                (
                    normalized.clone(),
                    format!("Access {} on {} in the profile.", spec.id, normalized),
                )
            };
            return self.approval_attempt(
                caller,
                capability.to_owned(),
                target,
                "profile".to_owned(),
                reason,
            );
        }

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
        } else if let Some(destination) = prepared.destination() {
            let target = if capability == "workspace.set" {
                // The moved thread is the binding target for every caller.
                thread_id(params)?.get().to_string()
            } else {
                owning_thread.map_or_else(|| "profile".to_owned(), |id| id.get().to_string())
            };
            (target, destination.scope.clone())
        } else if let Some(caller) = params.get("caller").and_then(Value::as_str) {
            (caller.to_owned(), "agent".to_owned())
        } else if let Some(thread) = params.get("thread").and_then(Value::as_u64) {
            (thread.to_string(), "thread".to_owned())
        } else if let Some(agent) = params.get("agent").and_then(Value::as_str) {
            (agent.to_owned(), "agent".to_owned())
        } else {
            ("profile".to_owned(), "profile".to_owned())
        };

        let reason = format!("Request access to {} on {target}.", spec.id);
        self.approval_attempt(caller, capability.to_owned(), target, scope, reason)
    }

    fn script_approval_binding(
        &self,
        spec: &OperationSpec,
        params: &Params,
    ) -> Result<(String, String, String), ApiError> {
        let store = ScriptStore::new(self.profile.dir());
        match spec.id {
            "scripts.list" => {
                let folder = params
                    .optional_str("folder")?
                    .map(canonical_workspace_param)
                    .transpose()?;
                let scope = match &folder {
                    Some(folder) => workspace_scope(folder)?,
                    None => "profile".to_owned(),
                };
                Ok((
                    "scripts".to_owned(),
                    scope,
                    "List scripts in the requested scope.".to_owned(),
                ))
            }
            "scripts.add" => {
                let name = script_name_param(params)?;
                let scope = script_scope_required(params)?;
                let target = script_target_id(&scope, &name);
                let scope_key = script_scope_key(&scope)?;
                Ok((target, scope_key, format!("Add script “{name}”.")))
            }
            "scripts.edit" => {
                let name = script_name_param(params)?;
                let source = resolve_script_binding(&store, params, &name, false)?;
                let new_name = params
                    .optional_str("new_name")?
                    .map(script_name_param_value)
                    .transpose()?;
                let destination = script_edit_destination(params, &source)?;
                let destination_name = new_name.unwrap_or_else(|| source.script.name.clone());
                let target = match destination.as_ref() {
                    Some(destination) => format!(
                        "script:move:{}",
                        json!([
                            script_target_id(&source.scope, &source.script.name),
                            script_target_id(destination, &destination_name)
                        ])
                    ),
                    None => script_target_id(&source.scope, &source.script.name),
                };
                let scope = script_edit_scope_key(&source.scope, destination.as_ref())?;
                Ok((
                    target,
                    scope,
                    format!("Edit script “{}”.", source.script.name),
                ))
            }
            "scripts.remove" => {
                let name = script_name_param(params)?;
                let target_script = resolve_script_binding(&store, params, &name, false)?;
                Ok((
                    script_target_id(&target_script.scope, &target_script.script.name),
                    script_scope_key(&target_script.scope)?,
                    format!("Remove script “{}”.", target_script.script.name),
                ))
            }
            "scripts.run" => {
                let name = script_name_param(params)?;
                let target_script = resolve_script_binding(&store, params, &name, true)?;
                let workspace = script_run_workspace(params, &target_script)?;
                let target = script_target_id(&target_script.scope, &target_script.script.name);
                let scope = workspace_scope(&workspace)?;
                Ok((
                    target,
                    scope,
                    format!(
                        "Run script “{}” in {}.",
                        target_script.script.name,
                        workspace.display()
                    ),
                ))
            }
            _ => Err(ApiError::permission_denied()),
        }
    }

    fn require_operation_authority(
        &self,
        caller: &Caller,
        spec: &OperationSpec,
        params: &Params,
        prepared: &Prepared,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        if caller.is_owner() {
            return Ok(());
        }
        if matches!(caller, Caller::Local) {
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
        let attempt = self.operation_approval_attempt(caller, spec, params, prepared)?;
        self.approvals
            .ensure_settled(&attempt)
            .map_err(approval_api_error)?;
        let session = self.live_session_state(controller, &attempt);
        if self.approvals.allows_with_session(&attempt, &session) {
            return if spec.owner_only {
                Err(owner_action_required(spec.id))
            } else {
                Ok(())
            };
        }
        if self.inconsistent_approval(&attempt) {
            return Err(ApiError::permission_denied());
        }

        // An independent create always needs its exact destination, so no
        // standing terminal or profile allowance applies to it. An unbound
        // terminal credential never supplies standing for a live session.
        let live = live_session_capability(&attempt.capability);
        let standing_allowed = attempt.capability != "threads.create"
            && !(live && matches!(caller, Caller::Agent { .. }))
            && (spec.group != "scripts" || script_workspace_in_scope(caller, params, &attempt, controller));
        let ask = attempt.owning_thread.is_some_and(|thread| self.chat_requires_approval(controller, thread, spec.id));
        let individually_allowed = match caller {
            Caller::Parent { thread, grant } => {
                self.parent_manual_allows(*thread, grant, spec)
                    || matches!(spec.id, "threads.list" | "sessions.list" | "sessions.state")
                    || matches!(spec.id, "system.version" | "catalog.list" | "host.status")
                    || matches!(spec.id, "mcp.connections.list" | "mcp.connections.search" | "mcp.connections.show")
                    || matches!(spec.id, "skills.list" | "skills.show")
                    || subagents::parent_operation(spec)
            }
            Caller::Agent { grant, .. } => self.grants.get(grant).is_some_and(|grant| {
                // Older standalone grants can also have an operator-maintained
                // terminal allowlist. Chat and local identities use their own rules.
                self.grants.policy_allows(spec.id)
                    && grant.allows(spec.id, spec.group, spec.owner_only, unix_now())
            }),
            Caller::Owner { .. } | Caller::Local => true,
        };
        let configured = matches!(caller, Caller::Parent { thread, .. }
            if self.chat_rule(controller, *thread, spec.id) == PermissionRule::Allow)
            && (matches!(spec.group, "workspace" | "projects")
                || spec.group == "scripts" && attempt.scope.starts_with("workspace:") || matches!(
                spec.id, "skills.list" | "skills.show" | "mcp.connections.list"
            ) || self.profile_operation_allowed(caller, spec.id, controller));
        if standing_allowed && !spec.owner_only && !ask && (individually_allowed || configured) {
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
                // The verified exact pair was checked above, so an active
                // record that still reaches this point is not authority.
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => {
                    return Err(ApiError::permission_denied());
                }
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated) | None) => {}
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
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Invalidated)) => {
                Err(ApiError::permission_request_pending(&request.id))
            }
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active) | None) => {
                Err(ApiError::permission_denied())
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
            Caller::Owner { .. } | Caller::Local => true,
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
        if caller.profile_access() {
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
            Caller::Owner { .. } | Caller::Local => unreachable!(),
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
            Caller::Owner { .. } | Caller::Local => true,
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

    /// `workspace` must be the canonical destination prepared for this dispatch.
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
        if caller.profile_access() {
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
        self.approvals
            .ensure_settled(&attempt)
            .map_err(approval_api_error)?;
        if let Some(request) = self.approvals.request_for_binding(&attempt)
            && request.status == ApprovalStatus::Approved
            && request.grant_status == Some(ApprovalGrantStatus::Active)
            && self.approvals.approved_record_is_consistent(&request)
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
            Caller::Owner { .. } | Caller::Local => true,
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

    /// Read-only evaluation of a chat-authority attempt: an exact active grant
    /// or standing in-scope policy. It never creates, reuses or reopens a
    /// request. An inconsistent record fails closed with `permission_denied`.
    fn chat_authority_covered(
        &self,
        attempt: &ApprovalAttempt,
        operation: &str,
        in_scope: bool,
        controller: &Controller,
    ) -> Result<bool, ApiError> {
        let session = self.live_session_state(controller, attempt);
        if self.approvals.allows_with_session(attempt, &session) {
            return Ok(true);
        }
        if self.inconsistent_approval(attempt) {
            return Err(ApiError::permission_denied());
        }
        // Independent standing authority satisfies the gate before any recorded
        // pending, denied or revoked outcome, and leaves that record unchanged.
        let ask = attempt.owning_thread.is_some_and(|thread| self.chat_requires_approval(controller, thread, operation));
        let own_diff = operation == "diff.get" && attempt.owning_thread.is_some_and(|thread| {
            attempt.target.parse::<u64>() == Ok(thread.get())
        });
        let allowed = attempt.owning_thread.is_some_and(|thread| {
            self.chat_rule(controller, thread, operation) == PermissionRule::Allow
        });
        Ok(in_scope && !ask && (own_diff || in_scope_auto_allowed(operation) || allowed))
    }

    /// Running subchats a bulk Stop may touch: covered by standing workspace
    /// policy or an exact active grant. Everything else is skipped without a
    /// request, so a bulk call reveals nothing about uncovered chats.
    fn bulk_stop_targets(
        &self,
        caller: &Caller,
        caller_thread: ThreadId,
        controller: &Controller,
    ) -> Vec<ThreadId> {
        let Some(capability) = catalog::chat_authority_capability("subagents.stop") else {
            return Vec::new();
        };
        controller
            .threads()
            .iter()
            .filter(|thread| {
                thread.status == crate::domain::ThreadStatus::Running
                    && thread.subagent.is_some()
                    && thread.id != caller_thread
            })
            .filter(|thread| {
                let Ok(attempt) = self.approval_attempt(
                    caller,
                    capability.to_owned(),
                    thread.id.get().to_string(),
                    "thread".to_owned(),
                    format!(
                        "Access subagents.stop on thread {} with scope thread.",
                        thread.id.get()
                    ),
                ) else {
                    return false;
                };
                if self.approvals.ensure_settled(&attempt).is_err() {
                    return false;
                }
                let in_scope = self.caller_can_see_thread(caller, controller, thread.id);
                self.chat_authority_covered(&attempt, "subagents.stop", in_scope, controller)
                    .unwrap_or(false)
            })
            .map(|thread| thread.id)
            .collect()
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
        self.approvals
            .ensure_settled(&attempt)
            .map_err(approval_api_error)?;
        if self.chat_authority_covered(&attempt, operation, in_scope, controller)? {
            return Ok(());
        }
        if let Some(request) = self.approvals.request_for_binding(&attempt) {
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
                _ => {}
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
            (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active) | None) => {
                Err(ApiError::permission_denied())
            }
        }
    }

    fn require_peer_send_authority(
        &self,
        caller: &Caller,
        target: ThreadId,
        operation: &str,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        let Caller::Parent { thread: sender, .. } = caller else {
            return Err(ApiError::invalid_state(
                "peer send requires a caller bound to a chat",
            ));
        };
        let attempt = self.approval_attempt(
            caller,
            "threads.send".to_owned(),
            target.get().to_string(),
            "thread".to_owned(),
            format!("Send a message to thread {}.", target.get()),
        )?;
        self.approvals
            .ensure_settled(&attempt)
            .map_err(approval_api_error)?;
        if self.approvals.allows(&attempt) {
            return Ok(());
        }
        // A settled exact binding is final, so it is checked before the
        // automatic path can admit the send.
        let request = self.approvals.request_for_binding(&attempt);
        if let Some(request) = &request {
            match (request.status, request.grant_status) {
                (ApprovalStatus::Denied, _) => {
                    return Err(ApiError::permission_request_denied(&request.id));
                }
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

        let in_scope = self.caller_can_see_thread(caller, controller, target);
        let connector = controller
            .thread(*sender)
            .map(|thread| thread.agent)
            .ok_or_else(|| ApiError::invalid_state("the sender chat is unavailable"))?;
        let policy = controller
            .agent_setting(connector)
            .map_or(crate::store::PeerSendPolicy::Default, |setting| {
                setting.peer_send
            });
        let auto_allowed = policy == crate::store::PeerSendPolicy::Default
            && in_scope
            && !self.chat_requires_approval(controller, *sender, operation)
            && in_scope_auto_allowed("threads.send");
        // The user already approved messages inside a team. Limits set for the
        // sender itself still win.
        let team_allowed = policy != crate::store::PeerSendPolicy::Deny
            && [operation, "threads.send"].iter().all(|action| {
                self.chat_rule(controller, *sender, action) != PermissionRule::Block
            })
            && self.share_approved_team(*sender, target, controller);
        if auto_allowed || team_allowed {
            return Ok(());
        }

        if let Some(request) = &request {
            match (request.status, request.grant_status) {
                (ApprovalStatus::Pending, _) => {
                    return Err(ApiError::permission_request_pending(&request.id));
                }
                // Reached only when the verified pair does not cover this
                // binding, so an active record is not authority here.
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Active)) => {
                    return Err(ApiError::permission_denied());
                }
                _ => {}
            }
        }

        if policy == crate::store::PeerSendPolicy::Deny {
            let rule = format!("peer_send:{}", connector.as_str());
            return Err(ApiError::permission_denied_by_rule(&rule, "threads.send"));
        }

        let may_auto = policy == crate::store::PeerSendPolicy::Default && in_scope;
        self.require_scoped_chat_authority(
            caller,
            operation,
            "threads.send",
            target.get().to_string(),
            "thread",
            attempt.reason,
            may_auto,
            controller,
        )
    }

    /// Whether an active team approval of their common parent names both chats.
    fn share_approved_team(
        &self,
        first: ThreadId,
        second: ThreadId,
        controller: &Controller,
    ) -> bool {
        let parent = |id| {
            let chat: &Thread = controller.thread(id)?;
            chat.subagent.as_ref().map(|child| child.parent)
        };
        let Some(owner) = parent(first).filter(|owner| parent(second) == Some(*owner)) else {
            return false;
        };
        self.approvals.requests().into_iter().any(|request| {
            request.owning_thread == Some(owner)
                && request.capability == "subagents.team"
                && super::approvals::team_members(&request.target)
                    .is_some_and(|team| team.contains(&first) && team.contains(&second))
                && self.approvals.allows(&ApprovalAttempt {
                    owning_thread: request.owning_thread,
                    requester: request.requester,
                    capability: request.capability,
                    target: request.target,
                    scope: request.scope,
                    reason: request.reason,
                })
        })
    }

    fn peer_send(
        &mut self,
        sender: ThreadId,
        recipient: ThreadId,
        text: &str,
        replace: bool,
        controller: &mut Controller,
    ) -> Result<Value, ApiError> {
        if text.trim().is_empty() {
            return Err(ApiError::invalid_params("text must not be empty"));
        }
        let target = controller
            .thread(recipient)
            .ok_or_else(|| ApiError::not_found("thread does not exist"))?;
        if target.status == crate::domain::ThreadStatus::Cancelling
            || (target.status == crate::domain::ThreadStatus::Idle && target.dispatch_paused)
        {
            controller.record_peer_notice(sender, recipient, "stopped", None, true);
            return Err(ApiError::peer_stopped());
        }

        let (previous_hops, mut chain) = controller
            .peer_lineage(sender)
            .unwrap_or_else(|| (0, vec![sender]));
        let next_hops = previous_hops.saturating_add(1);
        if sender == recipient || next_hops > 4 {
            controller.record_peer_notice(sender, recipient, "loop", None, true);
            return Err(ApiError::peer_loop());
        }
        if chain.last().copied() != Some(sender) {
            chain.push(sender);
        }
        chain.push(recipient);

        let now = Instant::now();
        let pair = (sender, recipient);
        if let Some(retry_after_ms) = self.peer_send_admissions.retry_after_ms(pair, now) {
            controller.record_peer_notice(
                sender,
                recipient,
                "rate_limited",
                Some(retry_after_ms),
                true,
            );
            return Err(ApiError::peer_rate_limited(retry_after_ms));
        }

        let peer_message_id = format!(
            "peer_{}",
            random_token(16, "peer message").map_err(ApiError::internal)?
        );
        let result = controller
            .send_peer_checked(
                sender,
                recipient,
                text.to_owned(),
                peer_message_id,
                next_hops,
                chain,
                replace,
            )
            .map_err(send_rejection_error)?;
        self.peer_send_admissions.record(pair, now);
        let mut sent = json!({
            "status": result.status,
            "queue_entry": result.queue_entry.map(|id| id.get()),
            "peer_message_id": result.peer_message_id,
            "thread": { "id": recipient.get() }
        });
        if replace {
            sent["replaced"] = json!(result.replaced);
        }
        Ok(sent)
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
        if caller.profile_access() {
            return true;
        }
        if matches!(caller, Caller::Parent { thread, .. } if self.chat_rule(controller, *thread, capability) == PermissionRule::Block) {
            return false;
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
        !matches!(caller, Caller::Parent { thread, .. } if self.chat_requires_approval(controller, *thread, "events.subscribe"))
            && in_scope_auto_allowed("events.subscribe")
    }

    fn global_event_authorized(&self, caller: &Caller, manual: bool, controller: &Controller) -> bool {
        if caller.profile_access() {
            return true;
        }
        if matches!(caller, Caller::Parent { thread, .. } if self.chat_rule(controller, *thread, "events.subscribe") == PermissionRule::Block) {
            return false;
        }
        let Some(spec) = catalog::operation("events.subscribe") else {
            return false;
        };
        let Ok(attempt) = self.operation_approval_attempt(
            caller,
            &spec,
            &Params { value: json!({}) },
            &Prepared::None,
        ) else {
            return false;
        };
        if self.approvals.allows(&attempt) {
            return true;
        }
        match caller {
            Caller::Parent { thread, .. } => manual && !self.chat_requires_approval(controller, *thread, "events.subscribe"),
            Caller::Agent { grant, .. } => {
                self.grants.get(grant).is_some_and(|grant| {
                    self.grants.policy_allows("events.subscribe")
                        && grant.allows("events.subscribe", "events", false, unix_now())
                })
            }
            Caller::Owner { .. } | Caller::Local => true,
        }
    }

    /// The dependent transcript gate that runs after the action gate. An exact
    /// `threads.read` approval passes it. A revoked exact read binding stops it
    /// even when standing read authority would apply. Standing authority is
    /// limited to an in-scope chat with an explicit profile read allow, or with
    /// its manual read grant while the profile permits `threads.read`.
    fn require_transcript_access(
        &self,
        caller: &Caller,
        target: ThreadId,
        in_scope: bool,
        controller: &Controller,
    ) -> Result<(), ApiError> {
        if caller.profile_access() {
            return Ok(());
        }
        if matches!(caller, Caller::Parent { thread, .. } if self.chat_rule(controller, *thread, "threads.read") == PermissionRule::Block) {
            return Err(ApiError::permission_denied_by_rule("chat permissions", "threads.read"));
        }
        let reason = format!("Read thread {}.", target.get());
        let attempt = self.approval_attempt(
            caller,
            "threads.read".to_owned(),
            target.get().to_string(),
            "thread".to_owned(),
            reason.clone(),
        )?;
        self.approvals
            .ensure_settled(&attempt)
            .map_err(approval_api_error)?;
        if self.approvals.allows(&attempt) {
            return Ok(());
        }
        if self.inconsistent_approval(&attempt) {
            return Err(ApiError::permission_denied());
        }
        // Independent standing read authority proceeds past a revoked record,
        // as the direct evaluator does. The record itself stays unchanged.
        if in_scope && matches!(caller, Caller::Parent { thread, .. }
            if !self.chat_requires_approval(controller, *thread, "threads.read")
                && (*thread == target || self.transcript_standing_allowed(caller)
                    || self.chat_rule(controller, *thread, "threads.read") == PermissionRule::Allow))
        {
            return Ok(());
        }
        if let Some(request) = self.approvals.request_for_binding(&attempt)
            && matches!(
                (request.status, request.grant_status),
                (ApprovalStatus::Approved, Some(ApprovalGrantStatus::Revoked))
            )
        {
            return Err(ApiError::grant_revoked(
                &request.id,
                request.grant_id.as_deref().unwrap_or(""),
            ));
        }
        self.require_approval(caller, "threads.read", target, reason)
    }

    /// An approved record whose grant row, grant state or back-link disagrees
    /// with it is a historical record. It stays readable and confers no
    /// authority, so an invocation fails closed instead of requesting again.
    fn inconsistent_approval(&self, attempt: &ApprovalAttempt) -> bool {
        self.approvals
            .request_for_binding(attempt)
            .is_some_and(|request| !self.approvals.approved_record_is_consistent(&request))
    }

    /// The chat's current effective session for a live-session attempt. Other
    /// capabilities never read it.
    fn live_session_state(
        &self,
        controller: &Controller,
        attempt: &ApprovalAttempt,
    ) -> LiveSessionState {
        if !live_session_capability(&attempt.capability) {
            return LiveSessionState::Absent;
        }
        attempt
            .target
            .parse::<u64>()
            .ok()
            .filter(|id| *id != 0)
            .map_or(LiveSessionState::Absent, |id| {
                controller.live_session_state(ThreadId::new(id))
            })
    }

    fn transcript_standing_allowed(&self, caller: &Caller) -> bool {
        let Caller::Parent { thread, grant } = caller else {
            return false;
        };
        if self.grants.policy_explicitly_allows("threads.read") {
            return true;
        }
        let Some(read_spec) = catalog::operation("threads.read") else {
            return false;
        };
        self.parent_manual_allows(*thread, grant, &read_spec)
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
        controller.set_limited_readers(self.grants.chats_limiting(&crate::app::READ_ACTIONS));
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

    /// Compatibility view for explicitly issued standalone terminal grants.
    #[must_use]
    pub fn terminal_policy_json(&self) -> Value {
        let mut policy = terminal_policy_json(&self.grants.policy_allow());
        policy["allow_all"] = json!(false);
        policy
    }

    #[must_use]
    pub fn terminal_policy_revision(&self) -> u64 {
        self.terminal_revision
    }

    #[must_use]
    pub fn terminal_policy_allow(&self) -> Vec<String> {
        self.grants.policy_allow()
    }

    pub(crate) fn chat_rule(&self, controller: &Controller, thread: ThreadId, action: &str) -> PermissionRule {
        let local = self.grants.chat_rule(thread, action);
        if local == PermissionRule::Default || controller.thread(thread)
            .is_some_and(|chat| chat.scoped_settings.access.configured)
        {
            controller.inherited_access_rule(thread, action)
        } else {
            local
        }
    }

    fn chat_requires_approval(&self, controller: &Controller, thread: ThreadId, operation: &str) -> bool {
        self.chat_rule(controller, thread, operation) == PermissionRule::Ask
            || catalog::chat_authority_capability(operation)
                .is_some_and(|capability| self.chat_rule(controller, thread, capability) == PermissionRule::Ask)
    }

    fn profile_operation_allowed(&self, caller: &Caller, operation: &str, controller: &Controller) -> bool {
        matches!(caller, Caller::Parent { thread, .. }
            if self.chat_rule(controller, *thread, operation) == PermissionRule::Allow
                && controller.allows_profile_operation(*thread, operation))
    }

    pub(crate) fn chat_rules(&self, controller: &Controller, thread: ThreadId) -> PermissionRules {
        let settings = controller.access_settings(&crate::app::SettingsScope::Agent(thread)).unwrap_or_default();
        if settings.configured { settings.rules } else { self.grants.chat_rules(thread) }
    }

    pub(crate) fn chat_action_standing(&self, controller: &Controller, thread: ThreadId, action: &str) -> bool {
        !self.chat_requires_approval(controller, thread, action)
            && (catalog::standing_chat_action(action)
                || self.chat_rule(controller, thread, action) == PermissionRule::Allow)
    }

    pub(crate) fn set_chat_rule(
        &mut self,
        controller: &mut Controller,
        thread: ThreadId,
        action: &str,
        rule: PermissionRule,
    ) -> Result<(), String> {
        if controller.thread(thread).is_none() {
            return Err("The chat is unavailable.".into());
        }
        let mut rules = self.chat_rules(controller, thread);
        if rule == PermissionRule::Default { rules.remove(action); } else { rules.insert(action.into(), rule); }
        self.apply_chat_rules(controller, thread, &rules)
    }

    pub(crate) fn apply_chat_rules(
        &mut self,
        controller: &mut Controller,
        thread: ThreadId,
        rules: &PermissionRules,
    ) -> Result<(), String> {
        if controller.thread(thread).is_none() {
            return Err("The chat is unavailable.".into());
        }
        crate::store::validate_rules(rules)?;
        let scope = crate::app::SettingsScope::Agent(thread);
        controller.update_settings(&scope, |settings| {
            settings.access.rules = rules.clone();
            settings.access.configured = true;
            Ok(())
        })?;
        self.grants.replace_chat_rules(thread, rules)?;
        self.terminal_revision = self.terminal_revision.saturating_add(1);
        self.publish_terminal_change(controller);
        Ok(())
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
            self.finish_import_batch(index, controller);
            index += 1;
        }
        self.flush_all();
        changed | self.deliver_turn_subscriptions(controller)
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
        let batch_listing = (method == "sessions.import" && params.get("indexes").is_some())
            .then(|| params.get("listing_id").and_then(Value::as_str).map(str::to_owned))
            .flatten();
        if (batch_listing.is_some() || method == "auth") && self.peers[index].import_batch.is_some() {
            self.peers[index].queue_error(id, &ApiError::conflict("A session import is in progress."));
            return;
        }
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
                .authorize(&caller, &method, controller)
                .and_then(|spec| self.subscribe(index, params, controller, &spec)),
            "events.unsubscribe" => self
                .authorize(&caller, &method, controller)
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
        if let Some(listing) = batch_listing && let Ok(result) = outcome {
            self.start_import_batch_reply(index, id, caller, listing, result, controller);
            return;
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
            .and_then(|caller| self.authorize(&caller, "agents.check", controller))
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
        let Some(peer) = self.peers.get_mut(index) else {
            return (None, Some(ApiError::permission_denied()));
        };
        if peer.caller.is_some() {
            return (None, Some(ApiError::permission_denied()));
        }
        let token = params.get("token").and_then(Value::as_str);
        let independent = || local_caller::verified_independent(&peer.stream);
        let caller = if let Some((thread, grant)) = token.and_then(|token| self.parent_grants.authenticate(token)) {
            Caller::Parent { thread, grant: grant.id }
        } else if token == Some(&self.owner_token) && independent() {
            Caller::Owner {
                client: "owner".into(),
            }
        } else if let Some(grant) = token.and_then(|token| self.grants.by_token(token)) {
            if !grant.active(unix_now()) || !independent() {
                return (None, Some(ApiError::permission_denied()));
            }
            Caller::Agent {
                id: grant.caller.clone(),
                grant: grant.id.clone(),
                agent: grant.agent.clone(),
            }
        } else if params.get("token").is_none() && params.get("local").and_then(Value::as_bool) == Some(true)
            && independent()
        {
            Caller::Local
        } else {
            return (None, Some(ApiError::permission_denied()));
        };
        peer.caller = Some(caller.clone());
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
        let parent_scope = !caller.profile_access();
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
                        &Prepared::None,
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
                    &Prepared::None,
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

    fn authorize(&self, caller: &Caller, operation: &str, controller: &Controller) -> Result<OperationSpec, ApiError> {
        let spec = catalog::operation(operation).ok_or_else(ApiError::method_not_found)?;
        if matches!(caller, Caller::Local) {
            return if spec.owner_only { Err(owner_action_required(operation)) } else { Ok(spec) };
        }
        if let Caller::Parent { thread, grant } = caller {
            if self.parent_grants.get(*thread, grant).is_none() {
                return Err(ApiError::no_standing_grant());
            }
            if [Some(spec.id), catalog::chat_authority_capability(spec.id)].into_iter().flatten()
                .any(|action| self.chat_rule(controller, *thread, action) == PermissionRule::Block)
            {
                return Err(ApiError::permission_denied_by_rule("chat permissions", spec.id));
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
        let Ok(_spec) = self.authorize(&caller, "events.subscribe", controller) else {
            return false;
        };
        if matches!(caller, Caller::Parent { .. }) {
            let authorized = subscriptions
                .iter()
                .filter(|scope| {
                    if let Ok(Some(id)) = parse_event_thread_scope(scope) {
                        self.chat_target_authorized(&caller, id, "events.subscribe", controller)
                    } else {
                        self.global_event_authorized(&caller, manual_events, controller)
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
                            || self.global_event_authorized(&caller, false, controller)
                    } else {
                        self.global_event_authorized(&caller, false, controller)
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
        controller.attach_approval_store_if_missing(self.approvals.clone());
        // Ends live-session grants whose session changed since the last update,
        // so audit is current even before this call. A failed write is reported
        // to the affected grant's own call as `store_error`.
        let _ = controller.settle_session_identities();
        let spec = self.authorize(caller, method, controller)?;
        let mut params = Params::new(params)?;
        params.validate(&spec)?;
        if spec.group == "projects" {
            let scope = project_settings::checked_scope(caller, &mut params, controller)?;
            self.require_operation_authority(caller, &spec, &params, &Prepared::None, controller)?;
            return project_settings::dispatch(&spec, &params, &scope, controller);
        }
        // A symlink destination and connector resolve once here. Authorization,
        // the implicit request and execution all use this prepared input.
        let prepared = Prepared::for_operation(spec.id, &params, controller)?;
        if matches!(spec.id, "threads.subscribe" | "threads.unsubscribe") {
            return self.change_turn_subscription(caller, spec.id, &params, controller);
        }
        if matches!(spec.id, "threads.send" | "subagents.send") {
            let _ = thread_id(&params)?;
            if params.required_str("text")?.trim().is_empty() {
                return Err(ApiError::invalid_params("text must not be empty"));
            }
            if matches!(caller, Caller::Agent { .. }) {
                return Err(ApiError::invalid_state(
                    "peer send requires a caller bound to a chat",
                ));
            }
        }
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
            self.require_operation_authority(caller, &spec, &params, &prepared, controller)?;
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
            && (matches!(spec.id, "threads.read" | "threads.resolve")
                || content_gated_operation(spec.id))
        {
            let target = thread_id(&params)?;
            // Unbound terminal credentials have no chat scope, so each content
            // route needs its exact action binding and then its exact read.
            let in_scope = self.caller_can_see_thread(caller, controller, target);
            self.require_chat_target_authority_scoped(
                caller, target, spec.id, "thread", in_scope, controller,
            )?;
            if content_gated_operation(spec.id) {
                self.require_transcript_access(caller, target, in_scope, controller)?;
            }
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
                    prepared,
                );
            };
            if let Prepared::CreateThread { destination, .. } = &prepared {
                let in_scope = controller
                    .thread(*caller_thread)
                    .and_then(|thread| canonical_workspace(&thread.workspace))
                    .is_some_and(|caller| {
                        destination.path != caller && destination.path.starts_with(&caller)
                    });
                self.require_chat_target_authority_scoped(
                    caller,
                    *caller_thread,
                    spec.id,
                    &destination.scope,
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
                if let Some(configuration) = params.get("configuration") {
                    let initial = controller.initial_subagent_settings(*caller_thread, Some(configuration))
                        .map_err(ApiError::invalid_params)?;
                    let workspace = controller.thread(*caller_thread)
                        .ok_or_else(|| ApiError::not_found("Parent chat unavailable"))?
                        .workspace.clone().canonicalize().map_err(|error| ApiError::invalid_params(error.to_string()))?;
                    let scoped = Params::new(json!({"workspace":workspace}))?;
                    for (operation, changed) in [
                        ("projects.mcp", !initial.mcp_enabled.is_empty() || !initial.mcp.entries.is_empty()),
                        ("projects.skills", !initial.skill_enabled.is_empty() || !initial.skills.skills.is_empty()),
                    ] {
                        if changed {
                            let operation = self.authorize(caller, operation, controller)?;
                            if self.chat_rule(controller, *caller_thread, operation.id) == PermissionRule::Block {
                                return Err(ApiError::permission_denied_by_rule("chat permissions", operation.id));
                            }
                            self.require_operation_authority(caller, &operation, &scoped, &Prepared::None, controller)?;
                        }
                    }
                }
            } else if spec.id == "subagents.stop" && params.optional_bool("all")?.unwrap_or(false) {
                // Bulk Stop never requests approval. Dispatch selects the
                // covered running subchats and skips the rest.
            } else if spec.id == "subagents.team" {
                let (target, reason) =
                    subagents::team_request(controller, *caller_thread, &params)?;
                self.require_scoped_chat_authority(
                    caller,
                    spec.id,
                    spec.id,
                    target,
                    "team",
                    reason,
                    false,
                    controller,
                )?;
            } else if spec.id == "permissions.list" && params.get("thread").is_none() {
                // Untargeted listings use the requesting chat's rules.
                self.require_chat_target_authority(caller, *caller_thread, spec.id, controller)?;
            } else if matches!(spec.id, "threads.send" | "subagents.send" | "subagents.edit") {
                let target = thread_id(&params)?;
                let direct_subagent = spec.id != "threads.send"
                    && controller
                        .thread(target)
                        .and_then(|thread| thread.subagent.as_ref())
                        .is_some_and(|child| child.parent == *caller_thread);
                if direct_subagent {
                    // Keeps the standing subagents.send profile allow while the
                    // approval capability stays threads.send. Correcting a sent
                    // message needs no more than sending it.
                    self.require_chat_target_authority(
                        caller,
                        target,
                        "subagents.send",
                        controller,
                    )?;
                } else if spec.id == "subagents.edit" {
                    return Err(ApiError::invalid_state(
                        "subagents.edit requires one of your own child chats",
                    ));
                } else {
                    self.require_peer_send_authority(caller, target, spec.id, controller)?;
                }
            } else if let Some(target) = params
                .get("thread")
                .and_then(Value::as_u64)
                .map(ThreadId::new)
            {
                if let Prepared::MoveThread(destination) = &prepared {
                    let in_scope = self.workspace_path_in_scope(
                        controller,
                        *caller_thread,
                        target,
                        &destination.path,
                    );
                    self.require_chat_target_authority_scoped(
                        caller,
                        target,
                        spec.id,
                        &destination.scope,
                        in_scope,
                        controller,
                    )?;
                } else {
                    self.require_chat_target_authority(caller, target, spec.id, controller)?;
                }
                if transcript_gated_operation(spec.id) {
                    let in_scope = self.caller_can_see_thread(caller, controller, target);
                    self.require_transcript_access(caller, target, in_scope, controller)?;
                }
            }
        }
        self.dispatch_authorized(caller, spec, params, controller, resolved_session, prepared)
    }

    fn dispatch_authorized(
        &mut self,
        caller: &Caller,
        spec: OperationSpec,
        params: Params,
        controller: &mut Controller,
        resolved_session: Option<ImportSession>,
        prepared: Prepared,
    ) -> Result<Value, ApiError> {
        if spec.id == "subagents.send" {
            let Caller::Parent { thread: sender, .. } = caller else {
                return Err(ApiError::invalid_state(
                    "peer send requires a caller bound to a chat",
                ));
            };
            let recipient = thread_id(&params)?;
            let text = params.required_str("text")?;
            let replace = params.optional_bool("replace")?.unwrap_or(false);
            let urgent = params.optional_bool("urgent")?.unwrap_or(false);
            let target = expect_thread(controller, recipient)?;
            let is_direct_child = target
                .subagent
                .as_ref()
                .is_some_and(|child| child.parent == *sender);
            if target.subagent.is_none() {
                return Err(ApiError::invalid_state(
                    "subagents.send requires a subchat target",
                ));
            }
            if is_direct_child {
                let (peer_hops, chain) =
                    if let Some((hops, mut chain)) = controller.peer_lineage(*sender) {
                        let next_hops = hops.saturating_add(1);
                        if next_hops > 4 {
                            controller.record_peer_notice(*sender, recipient, "loop", None, true);
                            return Err(ApiError::peer_loop());
                        }
                        if chain.last().copied() != Some(*sender) {
                            chain.push(*sender);
                        }
                        chain.push(recipient);
                        (Some(next_hops), chain)
                    } else {
                        (None, Vec::new())
                    };
                let result = controller
                    .send_subagent_from(
                        *sender,
                        recipient,
                        text.to_owned(),
                        peer_hops,
                        chain,
                        ChildSendOptions { replace, urgent },
                    )
                    .map_err(send_rejection_error)?;
                let mut sent = json!({
                    "status": match result.queue_entry {
                        Some(_) if result.steering => "steering",
                        Some(_) => "queued",
                        None => "started",
                    },
                    "thread": thread_summary(controller, expect_thread(controller, recipient)?)
                });
                if let Some(entry) = result.queue_entry {
                    sent["queue_entry"] = json!(entry.get());
                }
                if replace {
                    sent["replaced"] = json!(result.replaced);
                }
                return Ok(sent);
            }
            if urgent {
                return Err(ApiError::invalid_state(
                    "an urgent message requires one of your own child chats",
                ));
            }
            return self.peer_send(*sender, recipient, text, replace, controller);
        }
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
                    .map(|target| thread_summary_for_caller(self, caller, controller, target))
                    .collect::<Vec<_>>();
                return Ok(json!({ "threads": threads }));
            }
            let bulk_stop = (spec.id == "subagents.stop"
                && params.optional_bool("all")?.unwrap_or(false))
            .then(|| self.bulk_stop_targets(caller, *thread, controller));
            return subagents::dispatch(controller, *thread, spec.id, &params, bulk_stop);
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
                    .map(|thread| thread_summary_for_caller(self, caller, controller, thread))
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
                Ok(json!({ "thread": thread_metadata_for_caller(
                    self,
                    caller,
                    controller,
                    expect_thread(controller, id)?
                ) }))
            }
            "threads.create" => {
                let Prepared::CreateThread { agent, destination } = prepared else {
                    return Err(ApiError::internal("threads.create was not prepared"));
                };
                let id = controller.create_thread(agent, destination.path);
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
                let value = thread_read(controller, id)?;
                if let Caller::Parent { thread, .. } = caller {
                    controller.note_child_read(*thread, id, None);
                }
                Ok(value)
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
                if !controller.delete_checked(id).map_err(ApiError::store)? {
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
                let replace = params.optional_bool("replace")?.unwrap_or(false);
                if let Caller::Parent { thread: sender, .. } = caller {
                    return self.peer_send(*sender, id, text, replace, controller);
                }
                if replace {
                    return Err(ApiError::invalid_params(
                        "replace requires a caller bound to a chat",
                    ));
                }
                let was_idle =
                    expect_thread(controller, id)?.status == crate::domain::ThreadStatus::Idle;
                match controller.send_checked(id, text) {
                    Ok(true) => {}
                    Ok(false) => return Err(send_rejection_error(SendRejection::Rejected)),
                    Err(error) => return Err(send_rejection_error(error)),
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
                let stopped = match caller {
                    Caller::Owner { .. } => controller.stop_checked(id),
                    Caller::Parent { thread, .. } => controller.stop_by_agent(id, Some(*thread)),
                    Caller::Agent { .. } | Caller::Local => controller.stop_by_agent(id, None),
                }
                .map_err(ApiError::store)?;
                Ok(json!({ "status": stop_status(stopped, before) }))
            }
            "threads.compact" => {
                let id = thread_id(&params)?;
                controller.compact(id).map_err(ApiError::from_controller)?;
                Ok(json!({ "status": "started" }))
            }
            "queue.list" => {
                let id = thread_id(&params)?;
                Ok(json!({ "queue": queue_json(expect_thread(controller, id)?) }))
            }
            "queue.edit" => {
                let id = thread_id(&params)?;
                let entry = QueueEntryId::new(params.required_u64("entry")?);
                if expect_thread(controller, id)?
                    .queued_peer
                    .get(&entry)
                    .is_some_and(|metadata| metadata.peer.is_some())
                {
                    return Err(ApiError::invalid_state(
                        "peer queue entries cannot be edited",
                    ));
                }
                let text = params.required_str("text")?;
                if text.trim().is_empty() {
                    return Err(ApiError::invalid_params("text must not be empty"));
                }
                if !controller.edit_queue(id, entry, text) {
                    return Err(ApiError::not_found("queue entry does not exist"));
                }
                Ok(json!({ "queue": queue_json(expect_thread(controller, id)?) }))
            }
            "queue.remove" => {
                let id = thread_id(&params)?;
                let entry = QueueEntryId::new(params.required_u64("entry")?);
                if expect_thread(controller, id)?
                    .queued_peer
                    .get(&entry)
                    .is_some_and(|metadata| metadata.peer.is_some())
                {
                    return Err(ApiError::invalid_state(
                        "peer queue entries cannot be removed",
                    ));
                }
                if !controller.remove_queue(id, entry) {
                    return Err(ApiError::not_found("queue entry does not exist"));
                }
                Ok(json!({
                    "removed": true,
                    "queue": queue_json(expect_thread(controller, id)?)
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
                if expect_thread(controller, id)?
                    .queued_peer
                    .get(&entry)
                    .is_some_and(|metadata| metadata.peer.is_some())
                {
                    return Err(ApiError::invalid_state(
                        "peer queue entries cannot be sent now",
                    ));
                }
                if !controller.send_now(id, entry) {
                    return Err(ApiError::invalid_state("the queue entry was not accepted"));
                }
                Ok(json!({
                    "status": "accepted",
                    "queue": queue_json(expect_thread(controller, id)?)
                }))
            }
            "workspace.set" => {
                let id = thread_id(&params)?;
                let Prepared::MoveThread(destination) = prepared else {
                    return Err(ApiError::internal("workspace.set was not prepared"));
                };
                controller
                    .set_workspace(id, destination.path)
                    .map_err(ApiError::from_controller)?;
                // The diff is protected content. Non-owners fetch it through
                // diff.get after their own gates.
                let diff = if caller.is_owner() {
                    controller
                        .diff_snapshot(id)
                        .and_then(|diff| serde_json::to_value(diff).ok())
                } else {
                    None
                };
                Ok(json!({
                    "thread": thread_summary(controller, expect_thread(controller, id)?),
                    "diff": diff
                }))
            }
            "diff.get" => {
                let id = thread_id(&params)?;
                expect_thread(controller, id)?;
                Ok(json!({
                    "diff": controller.full_diff(id).and_then(|diff| serde_json::to_value(diff).ok())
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
                    Caller::Owner { .. } | Caller::Local if more => controller.import_more(),
                    Caller::Owner { .. } | Caller::Local => controller.start_import(agent),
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
                let mut value = import_session_json(&session);
                value["thread"] = linked_session_thread(self, caller, controller, &session);
                Ok(json!({ "session": value }))
            }
            "sessions.import" => {
                let listing_id = params.required_str("listing_id")?;
                if listing_id.is_empty() {
                    return Err(ApiError::invalid_params("listing_id must not be empty"));
                }
                let single = params.get("index").is_some();
                let batch = params.get("indexes").is_some();
                if single && batch {
                    return Err(ApiError::invalid_params(
                        "provide either index or indexes, not both",
                    ));
                }
                if !single && !batch {
                    return Err(ApiError::invalid_params("missing or invalid index"));
                }
                let indexes = if batch {
                    let values =
                        params
                            .get("indexes")
                            .and_then(Value::as_array)
                            .ok_or_else(|| {
                                ApiError::invalid_params("indexes must be an array of indexes")
                            })?;
                    if values.is_empty() {
                        return Err(ApiError::invalid_params(
                            "indexes must contain at least one index",
                        ));
                    }
                    let mut parsed = Vec::with_capacity(values.len());
                    for value in values {
                        let raw = value.as_u64().ok_or_else(|| {
                            ApiError::invalid_params("indexes must contain non-negative integers")
                        })?;
                        let index = usize::try_from(raw)
                            .map_err(|_| ApiError::invalid_params("index is too large"))?;
                        if parsed.contains(&index) {
                            return Err(ApiError::invalid_params(format!(
                                "duplicate index {index}"
                            )));
                        }
                        parsed.push(index);
                    }
                    Some(parsed)
                } else {
                    None
                };
                let single_index = if indexes.is_some() {
                    None
                } else {
                    Some(
                        usize::try_from(params.required_u64("index")?)
                            .map_err(|_| ApiError::invalid_params("index is too large"))?,
                    )
                };
                let owner = import_owner(caller).ok_or_else(|| {
                    ApiError::conflict("Session listing changed or expired. List sessions again.")
                })?;
                let state = import_state_for(caller, controller);
                let visible = if caller.is_owner() {
                    state.sessions.clone()
                } else {
                    self.visible_import_sessions(caller, controller, &state.sessions)
                };
                if let Some(indexes) = indexes {
                    let outcomes = controller
                        .import_listing_batch(
                            &owner,
                            listing_id,
                            &indexes,
                            &visible,
                            !caller.is_owner(),
                        )
                        .map_err(import_listing_error)?;
                    let mut results = Vec::with_capacity(outcomes.len());
                    let mut imported = 0usize;
                    let mut failed = 0usize;
                    for outcome in outcomes {
                        match outcome.result {
                            Ok(id) => {
                                imported += 1;
                                results.push(json!({
                                    "index": outcome.index,
                                    "ok": true,
                                    "thread": thread_summary(
                                        controller,
                                        expect_thread(controller, id)?,
                                    ),
                                }));
                            }
                            Err(error) => {
                                failed += 1;
                                results.push(json!({
                                    "index": outcome.index,
                                    "ok": false,
                                    "error": error,
                                }));
                            }
                        }
                    }
                    return Ok(json!({
                        "results": results,
                        "imported": imported,
                        "failed": failed
                    }));
                }
                let index = single_index.expect("single import has an index");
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
                if let Some(steering) = params.optional_bool("steering")? {
                    setting.steering = steering;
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
                if let Some(peer_send) = params.optional_str("peer_send")? {
                    setting.peer_send = match peer_send {
                        "default" => crate::store::PeerSendPolicy::Default,
                        "approval" => crate::store::PeerSendPolicy::Approval,
                        "deny" => crate::store::PeerSendPolicy::Deny,
                        _ => {
                            return Err(ApiError::invalid_params(
                                "peer_send must be default, approval or deny",
                            ));
                        }
                    };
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
            "skills.list" => {
                let scoped = if let Caller::Parent { thread, .. } = caller {
                    controller.skills_for_scope(&crate::app::SettingsScope::Agent(*thread))
                } else { controller.skills().clone() };
                let skills = if caller.is_owner() {
                    controller
                        .skills()
                        .skills
                        .iter()
                        .map(crate::skills::Skill::summary_json)
                        .collect::<Vec<_>>()
                } else {
                    scoped.enabled_summaries_json()
                };
                Ok(json!({ "skills": skills }))
            }
            "skills.show" => {
                let name = params.required_str("name")?;
                let name = normalize_skill_name(name).map_err(ApiError::invalid_params)?;
                let scoped = if let Caller::Parent { thread, .. } = caller {
                    controller.skills_for_scope(&crate::app::SettingsScope::Agent(*thread))
                } else { controller.skills().clone() };
                let skill = scoped
                    .skill(&name)
                    .ok_or_else(|| ApiError::not_found("skill does not exist"))?;
                if !caller.is_owner() && !skill.enabled {
                    return Err(ApiError::not_found("skill does not exist"));
                }
                Ok(json!({ "skill": skill.json(), "content": skill.body }))
            }
            "skills.add" => {
                let name = params.required_str("name")?;
                let description = params.required_str("description")?;
                let body = params.required_str("body")?;
                let enabled = params.optional_bool("enabled")?.unwrap_or(true);
                let skill = controller
                    .skill_add(name, description, body, enabled)
                    .map_err(skill_api_error)?;
                Ok(json!({ "skill": skill.summary_json() }))
            }
            "skills.edit" => {
                let name = params.required_str("name")?;
                let new_name = params.optional_str("new_name")?;
                let description = params.optional_str("description")?;
                let body = params.optional_str("body")?;
                if new_name.is_none() && description.is_none() && body.is_none() {
                    return Err(ApiError::invalid_params(
                        "skills.edit requires at least one field to update",
                    ));
                }
                let skill = controller
                    .skill_edit(name, new_name, description, body)
                    .map_err(skill_api_error)?;
                Ok(json!({ "skill": skill.summary_json() }))
            }
            "skills.enable" | "skills.disable" => {
                let name = params.required_str("name")?;
                let enabled = spec.id == "skills.enable";
                let skill = controller
                    .skill_set_enabled(name, enabled)
                    .map_err(skill_api_error)?;
                Ok(json!({ "skill": skill.summary_json() }))
            }
            "skills.delete" => {
                let name = params.required_str("name")?;
                let skill = controller.skill_remove(name).map_err(skill_api_error)?;
                Ok(json!({ "deleted": true, "name": skill.name }))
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
                let target = if capability.starts_with("skills.") && capability != "skills.list" {
                    normalize_skill_name(target).map_err(ApiError::invalid_params)?
                } else {
                    target.to_owned()
                };
                let attempt = self.approval_attempt(
                    caller,
                    capability,
                    target,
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
                if self
                    .approvals
                    .request_record(request_id)
                    .is_some_and(|request| request.capability == NATIVE_PERMISSION_CAPABILITY)
                {
                    let approve = spec.id == "permissions.approve";
                    let (request, grant) = controller
                        .decide_adapter_permission(request_id, scope, approve, client)
                        .map_err(approval_api_error)?;
                    controller.prune_observed_imports();
                    return if approve {
                        let grant = grant.ok_or_else(|| {
                            ApiError::internal("approved request did not create its grant")
                        })?;
                        Ok(json!({ "request": request, "grant": grant }))
                    } else {
                        Ok(json!({ "request": request }))
                    };
                }
                let session_binding = if spec.id == "permissions.approve" {
                    self.approvals
                        .request_record(request_id)
                        .filter(|request| request.capability == "sessions.resolve")
                        .map(|request| session_approval_binding_for_request(&request, controller))
                } else {
                    None
                };
                // A live-session approval captures the chat's current session,
                // or is refused while the target has none.
                let live_session = if spec.id == "permissions.approve" {
                    self.approvals
                        .request_record(request_id)
                        .filter(|request| live_session_capability(&request.capability))
                        .and_then(|request| {
                            request.target.parse::<u64>().ok().filter(|id| *id != 0)
                        })
                        .and_then(
                            |id| match controller.live_session_state(ThreadId::new(id)) {
                                LiveSessionState::Bound(identity) => Some(identity),
                                LiveSessionState::Absent | LiveSessionState::Unbound => None,
                            },
                        )
                } else {
                    None
                };
                // The grant must not outlive the chat state that names its
                // session. Refusals are checked first, then the chat commits,
                // then the approval is stored.
                if live_session.is_some() {
                    self.approvals
                        .check_decision(request_id, scope, true, client, true)
                        .map_err(approval_api_error)?;
                    controller.persist_now().map_err(ApiError::store)?;
                }
                let (request, grant) = self
                    .approvals
                    .decide_with_bindings(
                        request_id,
                        scope,
                        spec.id == "permissions.approve",
                        client,
                        session_binding,
                        live_session,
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
                let Caller::Owner { client } = caller else {
                    return Err(ApiError::permission_denied());
                };
                let pending = match controller.permission_for(thread) {
                    Some(pending) => pending,
                    None if controller.permission_was_resolved(thread, permission_id) => {
                        return Err(ApiError::conflict("approval request is already settled"));
                    }
                    None => {
                        return Err(ApiError::not_found(
                            "no approval is pending for this thread",
                        ));
                    }
                };
                if pending.id.get() != permission_id {
                    if controller.permission_was_resolved(thread, permission_id) {
                        return Err(ApiError::conflict("approval request is already settled"));
                    }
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
                controller
                    .resolve_permission_for(pending.id, choice, client)
                    .map_err(approval_api_error)?;
                Ok(json!({ "resolved": true }))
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
            "mcp.connections.list" | "mcp.connections.search" | "mcp.connections.show" => {
                let registry = controller.mcp_connections().map_err(ApiError::store)?;
                let entries = if let Caller::Parent { thread, .. } = caller {
                    controller.mcp_for_scope(&crate::app::SettingsScope::Agent(*thread), &registry)
                } else { registry.entries };
                let descriptions = |connection: &crate::mcp::connections::Connection, detail: bool| {
                    let mut row = json!({
                        "id": connection.id,
                        "name": connection.input.name,
                        "short_description": connection.input.short_description,
                        "enabled_for_all": connection.input.enabled_for_all,
                    });
                    if detail {
                        row["long_description"] = json!(connection.input.long_description);
                    }
                    row
                };
                if spec.id == "mcp.connections.show" {
                    let id = params.required_str("id")?;
                    let connection = entries.iter().find(|entry| entry.id == id)
                        .ok_or_else(|| ApiError::not_found("MCP connection not found"))?;
                    return Ok(json!({ "connection": descriptions(connection, true) }));
                }
                let query = if spec.id == "mcp.connections.search" {
                    Some(params.optional_str("query")?.unwrap_or("").trim().to_lowercase())
                } else {
                    None
                };
                let connections = entries.iter().filter(|connection| {
                    if let Some(query) = query.as_deref() {
                        [&connection.id, &connection.input.name, &connection.input.short_description]
                            .iter().any(|text| text.to_lowercase().contains(query))
                    } else {
                        caller.is_owner() || connection.input.enabled_for_all
                    }
                }).map(|connection| descriptions(connection, false)).collect::<Vec<_>>();
                Ok(json!({ "connections": connections }))
            }
            "mcp.connections.add" | "mcp.connections.edit" => {
                let id = params.optional_str("id")?;
                let mut value = params.get("connection").cloned().unwrap_or_default();
                if let Some(id) = id {
                    let registry = controller.mcp_connections().map_err(ApiError::store)?;
                    let existing = registry.get(id).ok_or_else(|| ApiError::not_found("MCP connection not found"))?;
                    let mut merged = json!(existing.input);
                    merged.as_object_mut().expect("MCP input is a JSON object")
                        .extend(value.as_object().cloned().unwrap_or_default());
                    value = merged;
                }
                let input = serde_json::from_value(value)
                    .map_err(|error| ApiError::invalid_params(error.to_string()))?;
                let manage_active = caller.is_owner() || self.profile_operation_allowed(caller, spec.id, controller);
                let saved = controller.save_mcp_connection(id, input, manage_active).map_err(mcp_connection_error)?;
                Ok(json!({ "connection": { "id": saved.id, "name": saved.input.name } }))
            }
            "mcp.connections.remove" => {
                let manage_active = caller.is_owner() || self.profile_operation_allowed(caller, spec.id, controller);
                controller.remove_mcp_connection(params.required_str("id")?, manage_active)
                    .map_err(mcp_connection_error)?;
                Ok(json!({ "removed": true }))
            }
            "scripts.list" => {
                let folder = params
                    .optional_str("folder")?
                    .map(canonical_workspace_param)
                    .transpose()?;
                let store = ScriptStore::new(self.profile.dir());
                let scripts = store.list(folder.as_deref()).map_err(script_api_error)?;
                Ok(json!({
                    "scripts": scripts.iter().map(script_summary_json).collect::<Vec<_>>()
                }))
            }
            "scripts.add" => {
                let name = script_name_param(&params)?;
                let scope = script_scope_required(&params)?;
                let command = params.required_str("command")?;
                let description = params.optional_str("description")?.unwrap_or("");
                let store = ScriptStore::new(self.profile.dir());
                let entry = store
                    .add(&scope, &name, description, command)
                    .map_err(script_api_error)?;
                controller.note_script_change();
                Ok(json!({ "script": script_json(&entry) }))
            }
            "scripts.edit" => {
                let name = script_name_param(&params)?;
                let store = ScriptStore::new(self.profile.dir());
                let target = resolve_script_for_handler(&store, &params, &name, false)?;
                let new_name = params
                    .optional_str("new_name")?
                    .map(script_name_param_value)
                    .transpose()?;
                let new_scope = script_edit_destination(&params, &target)?;
                let update = ScriptUpdate {
                    new_name,
                    description: params.optional_str("description")?.map(ToOwned::to_owned),
                    command: params.optional_str("command")?.map(ToOwned::to_owned),
                    new_scope,
                };
                let entry = store
                    .edit(&target.scope, &target.script.name, update)
                    .map_err(script_api_error)?;
                controller.note_script_change();
                Ok(json!({ "script": script_json(&entry) }))
            }
            "scripts.remove" => {
                let name = script_name_param(&params)?;
                let store = ScriptStore::new(self.profile.dir());
                let target = resolve_script_for_handler(&store, &params, &name, false)?;
                let removed = store
                    .remove(&target.scope, &target.script.name)
                    .map_err(script_api_error)?;
                controller.note_script_change();
                Ok(json!({
                    "removed": true,
                    "script": script_json(&removed)
                }))
            }
            "scripts.run" => {
                let name = script_name_param(&params)?;
                let store = ScriptStore::new(self.profile.dir());
                let target = resolve_script_for_handler(&store, &params, &name, true)?;
                let workspace = script_run_workspace(&params, &target)?;
                if !workspace.is_dir() {
                    return Err(ApiError::invalid_params(
                        "workspace must be an existing directory",
                    ));
                }
                if let ScriptScope::Folder(folder) = &target.scope
                    && *folder != workspace
                {
                    return Err(ApiError::invalid_params(
                        "folder scripts only run in their exact folder",
                    ));
                }
                controller
                    .run_script_in_terminal(&workspace, &target.script.command)
                    .map_err(|error| ApiError::invalid_state(error.message()))?;
                Ok(json!({
                    "ran": true,
                    "script": script_json(&target),
                    "workspace": workspace.display().to_string()
                }))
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

#[cfg(test)]
impl ApiServer {
    /// Runs one call through the production dispatcher, including its settlement
    /// and authorization gates.
    pub(crate) fn dispatch_for_test(
        &mut self,
        caller: &Caller,
        method: &str,
        params: Value,
        controller: &mut Controller,
    ) -> Result<Value, ApiError> {
        self.dispatch(caller, method, params, controller)
    }

    /// A terminal credential that may call `operations`, as an agent holds it.
    pub(crate) fn terminal_caller_for_test(&mut self, operations: &[&str]) -> Caller {
        let grant = self
            .grants
            .issue(
                "session-approval-agent".into(),
                Some(AgentId::Codex.as_str().into()),
                operations
                    .iter()
                    .map(|operation| (*operation).to_owned())
                    .collect(),
                None,
                None,
                false,
            )
            .expect("terminal grant");
        Caller::Agent {
            id: grant.id.clone(),
            grant: grant.id,
            agent: None,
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
            | "skills"
            | "preferences"
            | "import"
            | "permissions"
            | "session"
            | "diff"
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
        ApprovalError::InvalidState(message) => ApiError::invalid_state(message),
        ApprovalError::NotFound => ApiError::not_found("approval request or grant does not exist"),
        ApprovalError::WrongScope => {
            ApiError::invalid_params("decision scope does not match the request")
        }
        ApprovalError::Settled => ApiError::conflict("approval request is already settled"),
        ApprovalError::PermissionDenied => ApiError::permission_denied(),
        ApprovalError::Storage(message) => ApiError::store(message),
    }
}

fn skill_api_error(error: SkillError) -> ApiError {
    match error {
        SkillError::Invalid(message) => ApiError::invalid_params(message),
        SkillError::NotFound(message) => ApiError::not_found(message),
        SkillError::Conflict(message) => ApiError::conflict(message),
    }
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

fn script_name_param(params: &Params) -> Result<String, ApiError> {
    let name = params.required_str("name")?;
    script_name_param_value(name)
}

fn script_name_param_value(name: &str) -> Result<String, ApiError> {
    crate::scripts::validate_name(name).map_err(script_api_error)
}

fn parse_script_scope(scope: &str, folder: Option<&str>) -> Result<ScriptScope, ApiError> {
    match scope {
        "global" => Ok(ScriptScope::Global),
        "folder" => {
            let folder = folder.ok_or_else(|| {
                ApiError::invalid_params("folder is required for folder script scope")
            })?;
            Ok(ScriptScope::Folder(canonical_workspace_param(folder)?))
        }
        other => Err(ApiError::invalid_params(format!(
            "scope must be global or folder, got {other}"
        ))),
    }
}

fn script_scope_required(params: &Params) -> Result<ScriptScope, ApiError> {
    let scope = params.required_str("scope")?;
    parse_script_scope(scope, params.optional_str("folder")?)
}

fn script_lookup_folder(
    params: &Params,
    use_workspace_lookup: bool,
) -> Result<Option<PathBuf>, ApiError> {
    if let Some(folder) = params.optional_str("folder")? {
        return canonical_workspace_param(folder).map(Some);
    }
    if use_workspace_lookup && let Some(workspace) = params.optional_str("workspace")? {
        return canonical_workspace_param(workspace).map(Some);
    }
    Ok(None)
}

fn resolve_script_binding(
    store: &ScriptStore,
    params: &Params,
    name: &str,
    use_workspace_lookup: bool,
) -> Result<ScopedScript, ApiError> {
    let placeholder = |scope| ScopedScript {
        script: crate::scripts::Script {
            name: name.to_owned(),
            description: String::new(),
            command: String::new(),
        },
        scope,
    };
    if let Some(scope) = params.optional_str("scope")? {
        let scope = parse_script_scope(scope, params.optional_str("folder")?)?;
        return Ok(placeholder(scope));
    }
    let folder = script_lookup_folder(params, use_workspace_lookup)?;
    Ok(store.resolve(name, folder.as_deref()).unwrap_or_else(|_| {
        placeholder(folder.map_or(ScriptScope::Global, ScriptScope::Folder))
    }))
}

fn resolve_script_for_handler(
    store: &ScriptStore,
    params: &Params,
    name: &str,
    use_workspace_lookup: bool,
) -> Result<ScopedScript, ApiError> {
    if let Some(scope) = params.optional_str("scope")? {
        let scope = parse_script_scope(scope, params.optional_str("folder")?)?;
        return store.get(&scope, name).map_err(script_api_error);
    }
    let folder = script_lookup_folder(params, use_workspace_lookup)?;
    store
        .resolve(name, folder.as_deref())
        .map_err(script_api_error)
}

fn script_edit_destination(
    params: &Params,
    source: &ScopedScript,
) -> Result<Option<ScriptScope>, ApiError> {
    let new_folder = params.optional_str("new_folder")?;
    match params.optional_str("new_scope")? {
        Some("global") => Ok(Some(ScriptScope::Global)),
        Some("folder") => {
            let folder = match new_folder {
                Some(folder) => canonical_workspace_param(folder)?,
                None => source
                    .scope
                    .folder()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| {
                        ApiError::invalid_params(
                            "new_folder is required when moving a script to folder scope",
                        )
                    })?,
            };
            Ok(Some(ScriptScope::Folder(folder)))
        }
        Some(other) => Err(ApiError::invalid_params(format!(
            "new_scope must be global or folder, got {other}"
        ))),
        None => match new_folder {
            Some(folder) => match &source.scope {
                ScriptScope::Folder(_) => {
                    Ok(Some(ScriptScope::Folder(canonical_workspace_param(folder)?)))
                }
                ScriptScope::Global => Err(ApiError::invalid_params(
                    "new_folder requires new_scope folder",
                )),
            },
            None => Ok(None),
        },
    }
}

fn script_run_workspace(
    params: &Params,
    target: &ScopedScript,
) -> Result<PathBuf, ApiError> {
    if let Some(workspace) = params.optional_str("workspace")? {
        return canonical_workspace_param(workspace);
    }
    if let ScriptScope::Folder(folder) = &target.scope {
        return Ok(folder.clone());
    }
    if let Some(folder) = params.optional_str("folder")? {
        return canonical_workspace_param(folder);
    }
    Err(ApiError::invalid_params(
        "workspace is required to run a global script",
    ))
}

fn script_scope_key(scope: &ScriptScope) -> Result<String, ApiError> {
    match scope {
        ScriptScope::Global => Ok("profile".to_owned()),
        ScriptScope::Folder(folder) => workspace_scope(folder),
    }
}

fn script_edit_scope_key(
    source: &ScriptScope,
    destination: Option<&ScriptScope>,
) -> Result<String, ApiError> {
    match destination {
        Some(ScriptScope::Folder(folder)) => workspace_scope(folder),
        _ => script_scope_key(source),
    }
}

fn script_target_id(scope: &ScriptScope, name: &str) -> String {
    let name = name.trim().to_lowercase();
    match scope {
        ScriptScope::Global => format!("script:global:{name}"),
        ScriptScope::Folder(folder) => {
            let folder = folder.to_string_lossy();
            format!("script:folder:{}:{folder}:{name}", folder.len())
        }
    }
}

fn script_workspace_in_scope(
    caller: &Caller,
    params: &Params,
    attempt: &ApprovalAttempt,
    controller: &Controller,
) -> bool {
    let mut paths = ["folder", "new_folder", "workspace"]
        .into_iter()
        .filter_map(|field| params.get(field).and_then(Value::as_str))
        .chain(attempt.scope.strip_prefix("workspace:"))
        .peekable();
    if paths.peek().is_none() {
        return true;
    }
    let Caller::Parent { thread, .. } = caller else { return false };
    let Some(workspace) = controller.thread(*thread).and_then(|thread| canonical_workspace(&thread.workspace)) else {
        return false;
    };
    paths.all(|path| canonical_workspace(Path::new(path)).as_ref() == Some(&workspace))
}

fn script_summary_json(entry: &ScopedScript) -> Value {
    json!({
        "name": entry.script.name,
        "description": entry.script.description,
        "scope": entry.scope.label(),
        "folder": entry.scope.folder().map(|folder| folder.display().to_string())
    })
}

fn script_json(entry: &ScopedScript) -> Value {
    let mut value = script_summary_json(entry);
    value["command"] = json!(entry.script.command);
    value
}

fn script_api_error(error: ScriptError) -> ApiError {
    match error {
        ScriptError::InvalidInput(message) => ApiError::invalid_params(message),
        ScriptError::NotFound(message) => ApiError::not_found(message),
        ScriptError::Conflict(message) => ApiError::conflict(message),
        other => ApiError::store(other.to_string()),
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

/// The destination of a `workspace.set` or `threads.create` dispatch, resolved
/// once. Scope formatting, ancestry checks and the mutation all use this path.
#[derive(Clone)]
struct Destination {
    path: PathBuf,
    scope: String,
}

impl Destination {
    fn resolve(value: &str) -> Result<Self, ApiError> {
        let path = canonical_workspace_param(value)?;
        if !path.is_dir() {
            return Err(ApiError::invalid_params(
                "workspace must be an existing directory",
            ));
        }
        let scope = workspace_scope(&path)?;
        Ok(Self { path, scope })
    }
}

/// Input an operation resolves once per dispatch, before authorization. An
/// implicit request and the execution that follows it reuse these values.
#[derive(Clone)]
enum Prepared {
    None,
    /// `workspace.set`: the destination for the moved thread.
    MoveThread(Destination),
    /// `threads.create`: a connector available for new threads and its destination.
    CreateThread {
        agent: AgentId,
        destination: Destination,
    },
}

impl Prepared {
    fn for_operation(
        operation: &str,
        params: &Params,
        controller: &Controller,
    ) -> Result<Self, ApiError> {
        match operation {
            "workspace.set" => Ok(Self::MoveThread(Destination::resolve(
                params.required_str("workspace")?,
            )?)),
            "threads.create" => {
                let agent = parse_agent(params.required_str("agent")?)?;
                let destination = Destination::resolve(params.required_str("workspace")?)?;
                if !controller.agent_settings().available_for_new(agent) {
                    return Err(ApiError::invalid_state(
                        "ACP connector is unavailable for new threads",
                    ));
                }
                Ok(Self::CreateThread { agent, destination })
            }
            _ => Ok(Self::None),
        }
    }

    fn destination(&self) -> Option<&Destination> {
        match self {
            Self::None => None,
            Self::MoveThread(destination) | Self::CreateThread { destination, .. } => {
                Some(destination)
            }
        }
    }
}

/// Formats the `workspace:` scope for a canonical directory. Callers pass the
/// path resolved for the dispatch, so this never resolves it again.
fn workspace_scope(canonical: &Path) -> Result<String, ApiError> {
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


fn same_directory_subchat_access(caller: &Thread, target: &Thread) -> bool {
    // Agent-created chats remain top-level workspace callers; only subchats
    // lose the same-directory shortcut. Creation links do not grant access.
    caller.subagent.is_none() && target.subagent.is_some()
}

fn transcript_gated_operation(operation: &str) -> bool {
    matches!(operation, "threads.read" | "subagents.read") || content_gated_operation(operation)
}

/// Routes that expose or change chat content. Each one needs the action gate
/// on its exact target and then the dependent `threads.read` gate.
fn content_gated_operation(operation: &str) -> bool {
    matches!(
        operation,
        "queue.list"
            | "queue.edit"
            | "queue.remove"
            | "queue.send_now"
            | "diff.get"
            | "diff.refresh"
            | "threads.fork"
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
    let id = params.required_u64("thread")?;
    if id == 0 {
        return Err(ApiError::invalid_params("thread ID must be positive"));
    }
    Ok(ThreadId::new(id))
}

fn expect_thread(controller: &Controller, id: ThreadId) -> Result<&Thread, ApiError> {
    controller
        .thread(id)
        .ok_or_else(|| ApiError::not_found("thread does not exist"))
}

fn queue_json(thread: &Thread) -> Vec<Value> {
    thread
        .queue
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
            if entry.steer.is_some() {
                row["delivery"] = json!("steering");
            } else if entry.steer_error.is_some() {
                row["delivery"] = json!("unclear");
            }
            if let Some(metadata) = thread.queued_peer.get(&entry.id) {
                if let Some(origin) = &metadata.origin {
                    row["origin"] = json!(origin);
                }
                if let Some(peer) = &metadata.peer {
                    row["peer"] = json!(peer);
                }
            }
            row
        })
        .collect()
}

fn queue_metadata_json(thread: &Thread) -> Vec<Value> {
    thread
        .queue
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
            if entry.steer.is_some() {
                row["delivery"] = json!("steering");
            } else if entry.steer_error.is_some() {
                row["delivery"] = json!("unclear");
            }
            if let Some(metadata) = thread.queued_peer.get(&entry.id) {
                if let Some(origin) = &metadata.origin {
                    row["origin"] = json!(origin);
                }
                if let Some(peer) = &metadata.peer {
                    row["peer"] = json!(peer);
                }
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

fn send_rejection_error(error: SendRejection) -> ApiError {
    match error {
        SendRejection::Rejected => ApiError::invalid_state("the thread cannot accept a prompt now"),
        SendRejection::ScreenshotUnavailable(message) => ApiError::invalid_state(message),
        error @ (SendRejection::MissingConnector | SendRejection::SteeringUnavailable(_)) => {
            ApiError::invalid_state(error.to_string())
        }
        SendRejection::StoreFailed(message) => ApiError::store(message),
    }
}

fn thread_summary(controller: &Controller, thread: &Thread) -> Value {
    json!({
        "id": thread.id.get(),
        "title": thread.title,
        "workspace": thread.workspace,
        "agent": thread.agent.as_str(),
        "role": thread.subagent.as_ref().map(|_| thread.title.as_str()),
        "parent": Value::Null,
        "model": thread_model(controller, thread),
        "state": controller.thread_state(thread.id),
        "status": thread.status,
        "queue": queue_metadata_json(thread),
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
        "role": thread.subagent.as_ref().map(|_| thread.title.as_str()),
        "parent": Value::Null,
        "model": thread_model(controller, thread),
        "state": controller.thread_state(thread.id),
        "status": thread.status,
        "updated_at": thread.updated_at,
        "session_id": thread.current_segment().and_then(|segment| segment.session_id.clone())
    })
}

fn thread_model(controller: &Controller, thread: &Thread) -> Option<String> {
    controller
        .session_config(thread.id)
        .options
        .into_iter()
        .find(|option| option.category == "model")
        .and_then(|option| match option.control {
            ConfigControl::Select { current, .. } => Some(current),
            ConfigControl::Boolean { .. } => None,
        })
        .or_else(|| {
            thread
                .subagent
                .as_ref()
                .and_then(|child| child.model.clone())
        })
}

fn parent_thread_if_visible(
    server: &ApiServer,
    caller: &Caller,
    controller: &Controller,
    thread: &Thread,
) -> Option<u64> {
    thread.subagent.as_ref().and_then(|child| {
        server
            .caller_can_see_thread(caller, controller, child.parent)
            .then_some(child.parent.get())
    })
}

fn thread_summary_for_caller(
    server: &ApiServer,
    caller: &Caller,
    controller: &Controller,
    thread: &Thread,
) -> Value {
    let mut value = thread_summary(controller, thread);
    value["parent"] = parent_thread_if_visible(server, caller, controller, thread)
        .map_or(Value::Null, |id| json!(id));
    value
}

fn thread_metadata_for_caller(
    server: &ApiServer,
    caller: &Caller,
    controller: &Controller,
    thread: &Thread,
) -> Value {
    let mut value = thread_metadata(controller, thread);
    value["parent"] = parent_thread_if_visible(server, caller, controller, thread)
        .map_or(Value::Null, |id| json!(id));
    value
}

fn linked_session_thread(
    server: &ApiServer,
    caller: &Caller,
    controller: &Controller,
    session: &ImportSession,
) -> Value {
    let workspace = canonical_workspace(&session.workspace);
    let matching = controller
        .threads()
        .iter()
        .filter(|thread| {
            canonical_workspace(&thread.workspace) == workspace
                && thread.segments.iter().any(|segment| {
                    segment.agent == session.agent
                        && segment.session_id.as_deref() == Some(session.session_id.as_str())
                })
        })
        .collect::<Vec<_>>();
    if let [thread] = matching.as_slice()
        && server.caller_can_see_thread(caller, controller, thread.id)
    {
        return thread_metadata_for_caller(server, caller, controller, thread);
    }
    Value::Null
}

/// One transcript message without its attachment payloads.
fn message_json(message: &crate::domain::Message) -> Value {
    let mut bare = message.clone();
    bare.screenshots.clear();
    bare.attachments.clear();
    let mut row = json!(bare);
    let images = message.images().count();
    if images > 0 {
        row["screenshot_count"] = json!(images);
    }
    if !message.attachments.is_empty() {
        row["attachment_count"] = json!(message.attachments.len());
    }
    row
}

fn thread_read(controller: &Controller, id: ThreadId) -> Result<Value, ApiError> {
    let thread = expect_thread(controller, id)?;
    let anchors = controller.fork_anchors(id);
    let can_compact = controller.can_compact(id);
    // Keep attachment payloads out of local API responses with small frame budgets.
    let queue = queue_json(thread);
    let mut metadata = thread.clone();
    metadata.queue.clear();
    metadata.queued_peer.clear();
    let mut thread_data = json!(metadata);
    thread_data["queue"] = json!(queue);
    if thread
        .messages
        .iter()
        .any(|message| !message.screenshots.is_empty() || !message.attachments.is_empty())
        || thread
            .queue
            .iter()
            .any(|entry| !entry.screenshots.is_empty() || !entry.attachments.is_empty())
    {
        thread_data["messages"] = thread.messages.iter().map(message_json).collect();
    }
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
        "request_id": permission.request_id,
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
        ImportListingError::Invalid(message) => ApiError::invalid_params(message),
        ImportListingError::Failed(message) => ApiError::from_controller(message),
    }
}

fn import_owner(caller: &Caller) -> Option<ImportOwner> {
    match caller {
        Caller::Owner { .. } | Caller::Local => Some(ImportOwner::Owner),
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
    let visible_sessions = if caller.profile_access() {
        visible_state.sessions.clone()
    } else {
        server.visible_import_sessions(caller, controller, &visible_state.sessions)
    };
    visible_state.listing_id = controller.issue_import_listing(&owner, &visible_sessions);
    visible_state.sessions = visible_sessions;
    if !caller.profile_access() {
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
                "peer_send": setting.peer_send,
                "enabled": setting.is_enabled(),
                "steering": setting.steering,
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
        "mcp_bridge": true,
        "embedded_webview": false,
        "terminal_policy": true,
        "terminal_policy_ui": false,
        "chat_permission_presets": true,
        "independent_local_agents": true,
        "skills": true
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
    fn peer_send_pair_window_expires_at_exactly_sixty_seconds() {
        let sender = ThreadId::new(1);
        let recipient = ThreadId::new(2);
        let pair = (sender, recipient);
        let now = Instant::now();
        let mut admissions = PeerSendAdmissions::default();

        for offset in 0..PEER_SEND_LIMIT {
            admissions.record(pair, now + Duration::from_secs(offset as u64));
        }
        assert_eq!(
            admissions.retry_after_ms(pair, now + Duration::from_millis(59_999)),
            Some(1),
            "the sixth admission is blocked until the oldest accepted send expires"
        );
        assert_eq!(
            admissions.retry_after_ms((recipient, sender), now + Duration::from_millis(59_999)),
            None,
            "the reverse ordered pair has an independent limit"
        );
        assert_eq!(
            admissions.retry_after_ms(pair, now + PEER_SEND_WINDOW),
            None,
            "an admission exactly 60 seconds old no longer consumes a slot"
        );
    }

    #[test]
    fn coalesced_peer_notice_advances_the_refresh_fingerprint() {
        let directory = tempfile::tempdir().unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let sender = controller.create_thread(AgentId::OpenCode, directory.path());
        let recipient = controller.create_thread(AgentId::Codex, directory.path());
        let before = Fingerprints::read(&controller);

        controller.record_peer_notice(sender, recipient, "stopped", None, false);
        let first = Fingerprints::read(&controller);
        assert!(
            before
                .changes(&first)
                .contains(&format!("thread:{}", sender.get()))
        );
        controller.record_peer_notice(sender, recipient, "stopped", None, false);
        let second = Fingerprints::read(&controller);

        assert!(
            first
                .changes(&second)
                .contains(&format!("thread:{}", sender.get())),
            "a coalesced notice update must signal a refresh even when the message count stays fixed"
        );
        assert_eq!(
            controller
                .thread(sender)
                .unwrap()
                .messages
                .last()
                .unwrap()
                .peer_notice
                .as_ref()
                .unwrap()
                .count,
            2
        );
        controller.shutdown();
    }

    /// Direct exact-grant consumers must fail closed while the approval
    /// finalization of a removed target is unsettled. The request record for
    /// the holder still reads `active`, so each path must check the gate first.
    #[cfg(unix)]
    #[test]
    fn unsettled_deletion_fails_closed_on_every_direct_exact_path() {
        use std::os::unix::fs::PermissionsExt;

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("unsettled-deletion-authority-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let profile_dir = directory.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let server = ApiServer::start(&Profile::new(&profile_dir)).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let sender = controller.create_thread(AgentId::OpenCode, &workspace);
        let removed = controller.create_thread(AgentId::Codex, &workspace);
        let other = controller.create_thread(AgentId::Codex, &workspace);
        let token = server
            .parent_grants
            .token(sender, AgentId::OpenCode, None)
            .unwrap();
        let (thread, grant) = server.parent_grants.authenticate(&token).unwrap();
        let caller = Caller::Parent {
            thread,
            grant: grant.id,
        };

        let seed = |capability: &str, target: ThreadId| {
            let attempt = server
                .approval_attempt(
                    &caller,
                    capability.into(),
                    target.get().to_string(),
                    "thread".into(),
                    "Exact grant for the deletion gate.".into(),
                )
                .unwrap();
            let (request, _) = server.approvals.request(attempt).unwrap();
            let (_, grant) = server
                .approvals
                .decide(&request.id, "thread", true, "test-owner")
                .unwrap();
            assert!(grant.is_some(), "approved {capability}");
        };
        seed("threads.send", removed);
        seed("threads.read", removed);
        seed("threads.read", other);

        server
            .approvals
            .prepare_target_deletion(&[removed])
            .unwrap();
        let mode = std::fs::metadata(&profile_dir)
            .unwrap()
            .permissions()
            .mode();
        std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let settle = server.approvals.settle_pending_deletions(|_| false);
        assert!(settle.is_err(), "finalization cannot write");

        let reason = "Direct exact-grant check.".to_owned();
        let read = catalog::operation("threads.read").unwrap();
        let params = Params {
            value: json!({"thread": removed.get()}),
        };
        let blocked = [
            (
                "direct approval",
                server.require_approval(&caller, "threads.read", removed, reason.clone()),
            ),
            (
                "scoped chat evaluator",
                server.require_scoped_chat_authority(
                    &caller,
                    "threads.read",
                    "threads.read",
                    removed.get().to_string(),
                    "thread",
                    reason.clone(),
                    true,
                    &mut controller,
                ),
            ),
            (
                "generic operation evaluator",
                server.require_operation_authority(
                    &caller,
                    &read,
                    &params,
                    &Prepared::None,
                    &mut controller,
                ),
            ),
            (
                "peer send",
                server.require_peer_send_authority(&caller, removed, "threads.send", &mut controller),
            ),
        ];
        for (label, result) in blocked {
            let error = result.expect_err(label);
            assert_eq!(error.machine, "store_error", "{label}");
            assert_eq!(error.code, -32008, "{label}");
            assert!(
                !error.message.contains(&removed.get().to_string()),
                "{label} discloses the target"
            );
        }
        assert!(
            server
                .require_approval(&caller, "threads.read", other, reason.clone())
                .is_ok(),
            "an unaffected grant keeps working while settlement is blocked"
        );

        std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(mode)).unwrap();
        server
            .approvals
            .settle_pending_deletions(|_| false)
            .expect("settlement recovers");
        let error = server
            .require_approval(&caller, "threads.read", removed, reason.clone())
            .expect_err("the invalidated grant needs a fresh request");
        assert_eq!(error.machine, "permission_request_pending");
        assert!(
            server
                .require_approval(&caller, "threads.read", other, reason)
                .is_ok()
        );
        controller.shutdown();
    }

    #[test]
    fn active_peer_approval_overrides_connector_deny_and_revocation_is_final() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("peer-send-approval-policy-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        let child_workspace = workspace.join("child");
        std::fs::create_dir_all(&child_workspace).unwrap();
        let server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let sender = controller.create_thread(AgentId::OpenCode, &workspace);
        let recipient = controller.create_thread(AgentId::OpenCode, &child_workspace);
        controller.upsert_agent_setting(crate::store::AgentSetting {
            id: AgentId::OpenCode.as_str().into_owned(),
            peer_send: crate::store::PeerSendPolicy::Deny,
            ..crate::store::AgentSetting::default()
        });
        let token = server
            .parent_grants
            .token(sender, AgentId::OpenCode, None)
            .unwrap();
        let (thread, grant) = server.parent_grants.authenticate(&token).unwrap();
        let caller = Caller::Parent {
            thread,
            grant: grant.id,
        };
        let attempt = server
            .approval_attempt(
                &caller,
                "threads.send".into(),
                recipient.get().to_string(),
                "thread".into(),
                "Test peer send approval.".into(),
            )
            .unwrap();
        let (request, created) = server.approvals.request(attempt).unwrap();
        assert!(created);
        let (_, approval_grant) = server
            .approvals
            .decide(&request.id, "thread", true, "test-owner")
            .unwrap();
        let approval_grant = approval_grant.unwrap();
        server
            .require_peer_send_authority(&caller, recipient, "threads.send", &mut controller)
            .expect("an exact active approval overrides connector deny");

        server
            .approvals
            .revoke(&approval_grant.id, "test-owner")
            .unwrap();
        let error = server
            .require_peer_send_authority(&caller, recipient, "threads.send", &mut controller)
            .expect_err("revocation must stop the exact send");
        assert_eq!(error.machine, "grant_revoked");
    }

    #[test]
    fn an_approved_team_messages_inside_itself_only() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("subagent-team-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        let stranger = controller.create_thread(AgentId::OpenCode, directory.path());
        let connector = controller
            .create_connector(agents::ConnectorTemplate::Codex, "Worker".into())
            .unwrap();
        let [first, second, third] = ["First", "Second", "Third"].map(|title| {
            controller
                .create_subagent(parent, connector, title, None, None)
                .unwrap()
        });
        let caller = |server: &ApiServer, thread, agent| {
            let token = server.parent_grants.token(thread, agent, None).unwrap();
            let (thread, grant) = server.parent_grants.authenticate(&token).unwrap();
            Caller::Parent {
                thread,
                grant: grant.id,
            }
        };
        let owner = caller(&server, parent, AgentId::OpenCode);
        let member = caller(&server, first, connector);
        let mut team = |server: &mut ApiServer, controller: &mut Controller, ids: &[ThreadId]| {
            server.dispatch(&owner, "subagents.team", json!({ "threads": ids }), controller)
        };
        for (ids, code) in [
            (&[first, first][..], "invalid_argument"),
            (&[first, stranger][..], "invalid_state"),
        ] {
            let error = team(&mut server, &mut controller, ids).unwrap_err();
            assert_eq!(error.machine, code);
        }
        assert!(server.approvals.requests().is_empty(), "a refused team asks nothing");

        let pending = team(&mut server, &mut controller, &[second, first]).unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let send = |server: &ApiServer, controller: &mut Controller, target| {
            server
                .require_peer_send_authority(&member, target, "threads.send", controller)
                .map_err(|error| error.machine)
        };
        let waiting = Err("permission_request_pending");
        assert_eq!(send(&server, &mut controller, second), waiting, "not approved yet");
        let request = pending.details["request_id"].as_str().unwrap();
        let (request, grant) = server
            .approvals
            .decide(request, "team", true, "test-owner")
            .unwrap();
        assert_eq!(request.target, format!("{},{}", first.get(), second.get()));
        assert!(request.reason.contains("\"First\""), "{}", request.reason);
        assert_eq!(
            team(&mut server, &mut controller, &[first, second]).unwrap(),
            json!({ "team": [first, second], "status": "active" })
        );

        assert_eq!(send(&server, &mut controller, second), Ok(()));
        assert_eq!(send(&server, &mut controller, third), waiting, "not a member");
        let mut setting = controller.agent_setting(connector).unwrap().clone();
        setting.peer_send = crate::store::PeerSendPolicy::Deny;
        controller.upsert_agent_setting(setting.clone());
        assert_eq!(send(&server, &mut controller, second), Err("permission_request_pending"));
        setting.peer_send = crate::store::PeerSendPolicy::Approval;
        controller.upsert_agent_setting(setting);
        assert_eq!(send(&server, &mut controller, second), Ok(()));
        let read = server
            .dispatch(
                &member,
                "threads.read",
                json!({ "thread": second.get() }),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(read.machine, "permission_request_pending", "no transcript access");

        server
            .approvals
            .revoke(&grant.unwrap().id, "test-owner")
            .unwrap();
        assert_eq!(send(&server, &mut controller, second), waiting, "revoked");
        controller.shutdown();
    }

    #[test]
    fn fresh_peer_send_to_missing_target_is_authorized_before_generic_not_found() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("peer-send-missing-target-")
            .tempdir_in(root)
            .unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let sender = controller.create_thread(AgentId::OpenCode, directory.path());
        let missing = ThreadId::new(sender.get().saturating_add(100));
        let token = server
            .parent_grants
            .token(sender, AgentId::OpenCode, None)
            .unwrap();
        let (thread, grant) = server.parent_grants.authenticate(&token).unwrap();
        let caller = Caller::Parent {
            thread,
            grant: grant.id,
        };
        let params = json!({ "thread": missing.get(), "text": "fresh send" });

        let pending = server
            .dispatch(&caller, "threads.send", params.clone(), &mut controller)
            .unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let request_id = pending.details["request_id"].as_str().unwrap();
        server
            .approvals
            .decide(request_id, "thread", true, "test-owner")
            .unwrap();

        let missing_error = server
            .dispatch(&caller, "threads.send", params, &mut controller)
            .unwrap_err();
        assert_eq!(missing_error.machine, "not_found");
        assert_eq!(
            missing_error.code,
            ApiError::not_found("thread does not exist").code
        );
        assert_eq!(missing_error.message, "thread does not exist");
        assert_eq!(missing_error.details, json!({}));
    }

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
    fn approval_bindings_prefer_grant_callers() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("approval-binding-priority-")
            .tempdir_in(root)
            .unwrap();
        let server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let caller = chat_caller(&server, ThreadId::new(41), AgentId::OpenCode);

        let issue = catalog::operation("grant.issue").unwrap();
        let issue_params = Params::new(json!({
            "caller": "release-bot",
            "agent": "opencode",
            "allow": ["threads.list"]
        }))
        .unwrap();
        let issue_attempt = server
            .operation_approval_attempt(&caller, &issue, &issue_params, &Prepared::None)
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
        assert_eq!(top_level_stop["thread"], top_level_target.get());
        assert_eq!(top_level_stop["stopped"], 0);
        assert_eq!(
            top_level_stop["results"],
            json!([{
                "thread": top_level_target.get(),
                "title": "Top-level target",
                "status_before": "idle",
                "status_after": "idle"
            }])
        );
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
    fn bulk_stop_selects_only_covered_running_subchats_without_requests() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("bulk-stop-authority-")
            .tempdir_in(root)
            .unwrap();
        let base = directory.path().join("base");
        let nested = base.join("nested");
        let outside = directory.path().join("outside");
        for path in [&nested, &outside] {
            std::fs::create_dir_all(path).unwrap();
        }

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
        let caller_thread = controller.create_thread(AgentId::OpenCode, &base);
        let base_peer = controller.create_thread(AgentId::OpenCode, &base);
        let nested_peer = controller.create_thread(AgentId::OpenCode, &nested);
        let outside_peer = controller.create_thread(AgentId::OpenCode, &outside);
        let connector = controller
            .create_connector(crate::agents::ConnectorTemplate::Codex, "Reviewer".into())
            .unwrap();
        let child = |controller: &mut Controller, parent, title| {
            controller
                .create_subagent(parent, connector, title, None, None)
                .unwrap()
        };
        let direct = child(&mut controller, caller_thread, "Direct");
        let same_directory = child(&mut controller, base_peer, "Same directory");
        let descendant = child(&mut controller, nested_peer, "Descendant");
        let idle_descendant = child(&mut controller, nested_peer, "Idle descendant");
        let unrelated = child(&mut controller, outside_peer, "Unrelated");
        let approved = child(&mut controller, outside_peer, "Approved outside");

        let caller = chat_caller(&server, caller_thread, AgentId::OpenCode);
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        // Exact grant for one outside target through the named route.
        let pending = server
            .dispatch(
                &caller,
                "subagents.stop",
                json!({"thread":approved.get()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let request_id = pending.details["request_id"].as_str().unwrap().to_owned();
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id":request_id, "scope":"thread"}),
                &mut controller,
            )
            .unwrap();
        let requests_before = server.approvals().requests().len();
        let events_before = server.approvals().events().len();

        for id in [direct, same_directory, descendant, unrelated, approved] {
            controller.test_mark_running(id);
        }
        let stop_all = |server: &mut ApiServer, controller: &mut Controller| {
            server
                .dispatch(&caller, "subagents.stop", json!({"all":true}), controller)
                .unwrap()
        };
        let first = stop_all(&mut server, &mut controller);
        let mut stopped = first["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|result| {
                assert_eq!(result["status_before"], "running");
                assert_eq!(result["status_after"], "cancelling");
                result["thread"].as_u64().unwrap()
            })
            .collect::<Vec<_>>();
        stopped.sort_unstable();
        let mut expected = [direct, same_directory, descendant, approved]
            .map(ThreadId::get)
            .to_vec();
        expected.sort_unstable();
        assert_eq!(stopped, expected);
        assert_eq!(first["stopped"], 4);
        assert_eq!(controller.thread_state(unrelated), "running");
        assert_eq!(controller.thread_state(idle_descendant), "idle");

        // The bulk call created no request or audit event, and repeats find
        // only the still-running unrelated chat, which stays skipped.
        let repeat = stop_all(&mut server, &mut controller);
        assert_eq!(repeat["stopped"], 0);
        assert!(repeat["results"].as_array().unwrap().is_empty());
        assert_eq!(server.approvals().requests().len(), requests_before);
        assert_eq!(server.approvals().events().len(), events_before);
        assert_eq!(controller.thread_state(unrelated), "running");

        // The named route for the uncovered target still requests approval.
        let named = server
            .dispatch(
                &caller,
                "subagents.stop",
                json!({"thread":unrelated.get()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(named.machine, "permission_request_pending");
        assert_eq!(controller.thread_state(unrelated), "running");

        // Owner callers stay outside the subagent group.
        assert!(
            server
                .dispatch(
                    &owner,
                    "subagents.stop",
                    json!({"all":true}),
                    &mut controller
                )
                .is_err()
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
    fn prepared_destination_and_connector_are_resolved_once_per_dispatch() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("prepared-destination-")
            .tempdir_in(root)
            .unwrap();
        let server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        let alias = directory.path().join("alias");
        let regular = directory.path().join("regular");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(&regular, b"").unwrap();
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let first_canonical = std::fs::canonicalize(&first).unwrap();
        let second_canonical = std::fs::canonicalize(&second).unwrap();
        let caller = chat_caller(&server, ThreadId::new(41), AgentId::OpenCode);

        // Resolve the alias once, then retarget it. The prepared value must
        // keep naming the first directory for scope, ancestry and mutation.
        let move_params = Params::new(json!({
            "thread": 41,
            "workspace": alias.to_str().unwrap(),
        }))
        .unwrap();
        let Ok(Prepared::MoveThread(destination)) =
            Prepared::for_operation("workspace.set", &move_params, &controller)
        else {
            panic!("workspace.set must prepare a destination");
        };
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&second, &alias).unwrap();
        assert_eq!(destination.path, first_canonical);
        assert_eq!(
            destination.scope,
            format!("workspace:{}", first_canonical.display())
        );
        assert_eq!(
            Destination::resolve(alias.to_str().unwrap()).unwrap().path,
            second_canonical,
            "a fresh resolution of the retargeted alias names the second directory"
        );

        let prepared = Prepared::MoveThread(destination.clone());
        let spec = catalog::operation("workspace.set").unwrap();
        let attempt = server
            .operation_approval_attempt(&caller, &spec, &move_params, &prepared)
            .unwrap();
        assert_eq!(attempt.target, "41");
        assert_eq!(attempt.scope, destination.scope);

        // Connector preflight runs on the same single preparation step.
        let create = |agent: &str, workspace: &Path| {
            Prepared::for_operation(
                "threads.create",
                &Params::new(json!({
                    "agent": agent,
                    "workspace": workspace.to_str().unwrap(),
                }))
                .unwrap(),
                &controller,
            )
        };
        let Ok(Prepared::CreateThread { agent, destination }) = create("opencode", &second) else {
            panic!("an available connector and directory must prepare a create");
        };
        assert_eq!(agent, AgentId::OpenCode);
        assert_eq!(destination.path, second_canonical);
        for (agent, workspace, code, machine) in [
            ("not-a-connector", &second, -32602, "invalid_argument"),
            ("custom:0000000000000001", &second, -32005, "invalid_state"),
            ("opencode", &regular, -32602, "invalid_argument"),
        ] {
            let error = create(agent, workspace)
                .err()
                .expect("invalid create input must be rejected before authorization");
            assert_eq!((error.code, error.machine), (code, machine), "{agent}");
        }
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
        controller.require_approvals();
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

    /// Creating a chat schedules its own diff job. Drain it so later snapshot
    /// comparisons show only what the gated calls changed.
    fn settle_diff(controller: &mut Controller, thread: ThreadId) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            controller.poll();
            if controller
                .diff_snapshot(thread)
                .is_some_and(|diff| !diff.loading)
            {
                return diff_json(controller, thread);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "initial diff job did not settle"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn diff_json(controller: &Controller, thread: ThreadId) -> Value {
        serde_json::to_value(controller.diff_snapshot(thread)).unwrap()
    }

    #[test]
    fn diff_refresh_schedules_no_job_until_action_and_read_gates_pass() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("content-refresh-chat-")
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
        controller.require_approvals();
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &base);
        let target = controller.create_thread(AgentId::OpenCode, &nested);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        let params = json!({"thread": target.get()});
        let settled = settle_diff(&mut controller, target);

        let action = server
            .dispatch(&caller, "diff.refresh", params.clone(), &mut controller)
            .unwrap_err();
        assert_eq!(action.machine, "permission_request_pending");
        let action_id = action.details["request_id"].as_str().unwrap().to_owned();
        assert_eq!(
            server
                .approvals()
                .request_record(&action_id)
                .unwrap()
                .capability,
            "diff.refresh"
        );
        assert_eq!(diff_json(&controller, target), settled);

        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id": action_id, "scope": "thread"}),
                &mut controller,
            )
            .unwrap();
        let read = server
            .dispatch(&caller, "diff.refresh", params.clone(), &mut controller)
            .unwrap_err();
        assert_eq!(read.machine, "permission_request_pending");
        let read_id = read.details["request_id"].as_str().unwrap().to_owned();
        assert_eq!(
            server
                .approvals()
                .request_record(&read_id)
                .unwrap()
                .capability,
            "threads.read"
        );
        assert_eq!(
            diff_json(&controller, target),
            settled,
            "a blocked refresh must not schedule a diff job"
        );

        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id": read_id, "scope": "thread"}),
                &mut controller,
            )
            .unwrap();
        let refreshed = server
            .dispatch(&caller, "diff.refresh", params, &mut controller)
            .unwrap();
        assert_eq!(refreshed["loading"], json!(true));
        assert!(
            controller
                .diff_snapshot(target)
                .is_some_and(|diff| diff.loading)
        );
        controller.shutdown();
    }

    #[test]
    fn unbound_refresh_needs_exact_gates_and_non_owner_move_returns_null_diff() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("content-refresh-unbound-")
            .tempdir_in(temp_root)
            .unwrap();
        let base = directory.path().join("base");
        let moved_to = directory.path().join("moved");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&moved_to).unwrap();
        let moved_to = std::fs::canonicalize(&moved_to).unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        // Standing profile allowances must not satisfy the content gates.
        server
            .grants
            .set_policy(vec![
                "diff.refresh".into(),
                "threads.read".into(),
                "workspace.set".into(),
            ])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let refresh_target = controller.create_thread(AgentId::OpenCode, &base);
        let move_target = controller.create_thread(AgentId::OpenCode, &base);
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        let reader = server
            .grants
            .issue(
                "terminal-refresher".into(),
                Some(AgentId::OpenCode.as_str().into()),
                vec!["diff.refresh".into(), "threads.read".into()],
                None,
                None,
                false,
            )
            .unwrap();
        let reader = Caller::Agent {
            id: reader.caller,
            grant: reader.id,
            agent: reader.agent,
        };
        let mover = server
            .grants
            .issue(
                "terminal-mover-content".into(),
                Some(AgentId::OpenCode.as_str().into()),
                vec!["workspace.set".into()],
                None,
                None,
                false,
            )
            .unwrap();
        let mover = Caller::Agent {
            id: mover.caller,
            grant: mover.id,
            agent: mover.agent,
        };
        let params = json!({"thread": refresh_target.get()});
        let settled = settle_diff(&mut controller, refresh_target);

        let action = server
            .dispatch(&reader, "diff.refresh", params.clone(), &mut controller)
            .unwrap_err();
        assert_eq!(action.machine, "permission_request_pending");
        let action_id = action.details["request_id"].as_str().unwrap().to_owned();
        let request = server.approvals().request_record(&action_id).unwrap();
        assert_eq!(request.capability, "diff.refresh");
        assert_eq!(request.owning_thread, None);
        assert_eq!(diff_json(&controller, refresh_target), settled);
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id": action_id, "scope": "thread"}),
                &mut controller,
            )
            .unwrap();
        let read = server
            .dispatch(&reader, "diff.refresh", params.clone(), &mut controller)
            .unwrap_err();
        let read_id = read.details["request_id"].as_str().unwrap().to_owned();
        assert_eq!(
            server
                .approvals()
                .request_record(&read_id)
                .unwrap()
                .capability,
            "threads.read"
        );
        assert_eq!(diff_json(&controller, refresh_target), settled);
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id": read_id, "scope": "thread"}),
                &mut controller,
            )
            .unwrap();
        let refreshed = server
            .dispatch(&reader, "diff.refresh", params, &mut controller)
            .unwrap();
        assert_eq!(refreshed["loading"], json!(true));

        // A move by a non-owner returns no diff, while the owner keeps it.
        controller.refresh_diff(move_target);
        let moved = server
            .dispatch(
                &mover,
                "workspace.set",
                json!({"thread": move_target.get(), "workspace": moved_to.display().to_string()}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(moved.get("diff"), Some(&Value::Null));
        assert_eq!(moved["thread"]["id"], json!(move_target.get()));
        assert!(controller.diff_snapshot(move_target).is_some());
        let owner_moved = server
            .dispatch(
                &owner,
                "workspace.set",
                json!({"thread": move_target.get(), "workspace": moved_to.display().to_string()}),
                &mut controller,
            )
            .unwrap();
        assert!(owner_moved["diff"].is_object());
        controller.shutdown();
    }

    #[test]
    fn owner_revocation_refuses_damaged_active_grants_and_keeps_the_genuine_pair() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("grant-revoke-integrity-")
            .tempdir_in(temp_root)
            .unwrap();
        let profile = Profile::new(directory.path().join("profile"));
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        let attempt = |target: &str| ApprovalAttempt {
            owning_thread: Some(ThreadId::new(10)),
            requester: "opencode".into(),
            capability: "threads.read".into(),
            target: target.into(),
            scope: "thread".into(),
            reason: "Read the requested thread.".into(),
        };

        // Two genuine pairs. The first is damaged on disk; the second is the control.
        let server = ApiServer::start(&profile).unwrap();
        let mut genuine = Vec::new();
        for target in ["20", "22"] {
            let (request, _) = server.approvals.request(attempt(target)).unwrap();
            let (_, grant) = server
                .approvals
                .decide(&request.id, "thread", true, "owner")
                .unwrap();
            genuine.push(grant.unwrap().id);
        }
        let path = server.approvals().path();
        drop(server);

        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let rows = value["grants"].as_array_mut().unwrap();
        let row = |id: &str| {
            rows.iter()
                .find(|row| row["id"] == json!(id))
                .unwrap()
                .clone()
        };
        // The malformed row names the first request, whose back-link still names
        // the genuine grant. The orphan row names no request at all.
        let mut malformed = row(&genuine[0]);
        malformed["id"] = json!("approval-grant-malformed");
        let mut orphan = row(&genuine[1]);
        orphan["id"] = json!("approval-grant-orphan");
        orphan["request_id"] = json!("approval-missing");
        rows.push(malformed);
        rows.push(orphan);
        std::fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();

        let mut server = ApiServer::start(&profile).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let intact = std::fs::read(&path).unwrap();
        let events = server.approvals().events().len();

        for (id, machine) in [
            ("approval-grant-malformed", "invalid_state"),
            ("approval-grant-orphan", "invalid_state"),
            ("approval-grant-absent", "not_found"),
        ] {
            let error = server
                .dispatch(
                    &owner,
                    "grant.revoke",
                    json!({ "grant": id }),
                    &mut controller,
                )
                .unwrap_err();
            assert_eq!(error.machine, machine, "{id}");
        }
        assert_eq!(std::fs::read(&path).unwrap(), intact);
        assert_eq!(server.approvals().events().len(), events);
        assert_eq!(
            server
                .approvals()
                .grant("approval-grant-malformed")
                .unwrap()
                .status,
            ApprovalGrantStatus::Active
        );
        assert_eq!(
            server
                .approvals()
                .grant("approval-grant-orphan")
                .unwrap()
                .status,
            ApprovalGrantStatus::Active
        );
        assert!(server.approvals().allows(&attempt("20")));
        assert!(server.approvals().allows(&attempt("22")));

        server
            .dispatch(
                &owner,
                "grant.revoke",
                json!({ "grant": genuine[0] }),
                &mut controller,
            )
            .unwrap();
        let revoked = server.approvals().grant(&genuine[0]).unwrap();
        assert_eq!(revoked.status, ApprovalGrantStatus::Revoked);
        assert!(!server.approvals().allows(&attempt("20")));
        assert!(server.approvals().allows(&attempt("22")));
        // A repeat is idempotent and writes no second revocation event.
        server
            .dispatch(
                &owner,
                "grant.revoke",
                json!({ "grant": genuine[0] }),
                &mut controller,
            )
            .unwrap();
        let revocations = server
            .approvals()
            .events()
            .iter()
            .filter(|event| {
                event.event == crate::api::approvals::ApprovalEventKind::Revoked
                    && event.grant_id.as_deref() == Some(genuine[0].as_str())
            })
            .count();
        assert_eq!(revocations, 1);
        assert_eq!(
            server
                .approvals()
                .grant("approval-grant-malformed")
                .unwrap()
                .status,
            ApprovalGrantStatus::Active
        );
        controller.shutdown();
    }

    #[test]
    fn revoked_exact_read_blocks_the_transcript_gate_despite_explicit_read_allow() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("content-revoked-read-")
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
        controller.require_approvals();
        server.apply_launch_environment(&mut controller);
        let parent = controller.create_thread(AgentId::OpenCode, &base);
        let target = controller.create_thread(AgentId::OpenCode, &nested);
        let caller = chat_caller(&server, parent, AgentId::OpenCode);
        let owner = Caller::Owner {
            client: "owner".into(),
        };
        let params = json!({"thread": target.get()});
        let approve = |server: &mut ApiServer, controller: &mut Controller, id: &str| {
            server
                .dispatch(
                    &owner,
                    "permissions.approve",
                    json!({"request_id": id, "scope": "thread"}),
                    controller,
                )
                .unwrap();
        };

        let action = server
            .dispatch(&caller, "diff.get", params.clone(), &mut controller)
            .unwrap_err();
        approve(
            &mut server,
            &mut controller,
            action.details["request_id"].as_str().unwrap(),
        );
        let read = server
            .dispatch(&caller, "diff.get", params.clone(), &mut controller)
            .unwrap_err();
        let read_id = read.details["request_id"].as_str().unwrap().to_owned();
        approve(&mut server, &mut controller, &read_id);
        server
            .dispatch(&caller, "diff.get", params.clone(), &mut controller)
            .expect("the exact read approval passes the transcript gate");

        let grant_id = server
            .approvals()
            .request_record(&read_id)
            .unwrap()
            .grant_id
            .unwrap();
        server.approvals().revoke(&grant_id, "test-owner").unwrap();
        let revoked = server
            .dispatch(&caller, "diff.get", params.clone(), &mut controller)
            .unwrap_err();
        assert_eq!(revoked.machine, "grant_revoked");
        assert_eq!(revoked.details["request_id"], json!(read_id));
        let history = server.approvals().request_record(&read_id).unwrap();
        let events_before = server.approvals().events().len();

        // Sufficient standing read authority proceeds past the revoked record
        // without changing its history or opening a new request.
        server
            .grants
            .set_policy(vec!["threads.read".into()])
            .unwrap();
        server
            .dispatch(&caller, "diff.get", params, &mut controller)
            .expect("standing read authority passes the transcript gate");
        assert_eq!(
            server.approvals().request_record(&read_id).unwrap(),
            history
        );
        assert_eq!(server.approvals().events().len(), events_before);
        assert_eq!(server.approvals().requests().len(), 2);
        controller.shutdown();
    }

    #[test]
    fn untargeted_permissions_list_obeys_chat_rules_and_newly_allowed_operations_ignore_old_requests() {
        let temp_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("permissions-list-authority-")
            .tempdir_in(temp_root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let pending_thread = controller.create_thread(AgentId::OpenCode, &workspace);
        let denied_thread = controller.create_thread(AgentId::OpenCode, &workspace);
        let pending_caller = chat_caller(&server, pending_thread, AgentId::OpenCode);
        let denied_caller = chat_caller(&server, denied_thread, AgentId::OpenCode);

        for thread in [pending_thread, denied_thread] {
            server.set_chat_rule(&mut controller, thread, "permissions.list", PermissionRule::Ask).unwrap();
        }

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

        for thread in [pending_thread, denied_thread] {
            server.set_chat_rule(&mut controller, thread, "permissions.list", PermissionRule::Default).unwrap();
        }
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
    fn project_operations_follow_folder_authority_and_do_not_create_duplicate_requests() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::tempdir_in(scratch).unwrap();
        let profile = Profile::new(directory.path().join("profile"));
        let workspace = directory.path().join("workspace");
        let other = directory.path().join("other");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let mut server = ApiServer::start(&profile).unwrap();
        let mut controller = Controller::load(Some(profile.store()), std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)));
        controller.require_approvals();
        let thread = controller.create_thread(AgentId::OpenCode, &workspace);
        let caller = chat_caller(&server, thread, AgentId::OpenCode);
        let operation = "projects.skills";
        let params = json!({"workspace":workspace, "action":"add", "entry":{
            "name":"project-review","description":"Review the workspace","body":"# Review","enabled":true
        }});
        let pending = server.dispatch(&caller, operation, params.clone(), &mut controller).unwrap_err();
        assert_eq!(pending.machine, "permission_request_pending");
        let owner = Caller::Owner { client: "test".into() };
        server.dispatch(&owner, "projects.access", json!({
            "workspace": workspace, "access": { "rules": { "projects.skills":"allow" } }
        }), &mut controller).unwrap();
        server.dispatch(&caller, operation, params.clone(), &mut controller).unwrap();
        assert_eq!(server.approvals().requests().len(), 1);
        let list = server.dispatch(&caller, operation, json!({"workspace":workspace, "action":"list"}), &mut controller).unwrap();
        assert_eq!(list["entries"][0]["name"], "project-review");
        let mut outside = params;
        outside["workspace"] = json!(other);
        let denied = server.dispatch(&caller, operation, outside, &mut controller).unwrap_err();
        assert_eq!(denied.machine, "permission_denied");
        controller.shutdown();
    }

    #[test]
    fn global_allow_all_covers_active_profile_mcp_connections() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::tempdir_in(scratch).unwrap();
        let profile = Profile::new(directory.path().join("profile"));
        let mut server = ApiServer::start(&profile).unwrap();
        let mut controller = Controller::load(
            Some(profile.store()),
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        controller.require_approvals();
        let thread = controller.create_thread(AgentId::OpenCode, directory.path());
        let caller = chat_caller(&server, thread, AgentId::OpenCode);
        let folder = crate::app::SettingsScope::Folder(directory.path().into());
        controller.update_settings(&folder, |settings| {
            settings.access.allow_all = Some(true);
            Ok(())
        }).unwrap();
        let params = json!({ "connection": {
            "name": "Workspace browser",
            "short_description": "Inspect local test pages",
            "config": { "command": "sh", "args": ["-c", "exit 0"] },
            "enabled_for_all": true
        }});
        let err = server.dispatch(&caller, "mcp.connections.add", params.clone(), &mut controller).unwrap_err();
        assert_eq!(err.machine, "permission_request_pending");

        controller.update_settings(&crate::app::SettingsScope::Global, |settings| {
            settings.access.allow_all = Some(true);
            Ok(())
        }).unwrap();
        let added = server.dispatch(&caller, "mcp.connections.add", params, &mut controller).unwrap();
        let id = added["connection"]["id"].as_str().unwrap();
        let listed = server.dispatch(&caller, "mcp.connections.list", json!({}), &mut controller).unwrap();
        assert_eq!(listed["connections"][0]["enabled_for_all"], true);
        server.dispatch(&caller, "mcp.connections.edit", json!({
            "id": id, "connection": { "enabled_for_all": false }
        }), &mut controller).unwrap();
        server.dispatch(&caller, "mcp.connections.remove", json!({ "id": id }), &mut controller).unwrap();
        assert_eq!(server.approvals().requests().len(), 1);
        controller.shutdown();
    }

    #[test]
    fn chat_rules_apply_across_groups_and_local_access_stays_non_owner() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new().prefix("chat-policy-").tempdir_in(root).unwrap();
        let profile = Profile::new(directory.path().join("profile"));
        let mut server = ApiServer::start(&profile).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let workspace = directory.path().join("project");
        let outside = directory.path().join("other");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let thread = controller.create_thread(AgentId::OpenCode, &workspace);
        let target = controller.create_thread(AgentId::OpenCode, &outside);
        let caller = chat_caller(&server, thread, AgentId::OpenCode);
        let args = json!({ "thread": target.get() });

        let error = server.dispatch(&caller, "threads.read", args.clone(), &mut controller).unwrap_err();
        assert_eq!(error.machine, "permission_request_pending");
        assert!(server.dispatch(&Caller::Local, "threads.read", args.clone(), &mut controller).is_ok());
        assert!(server.dispatch(&Caller::Local, "terminal.set", json!({ "allow": [] }), &mut controller).is_err());

        assert!(server.dispatch(&caller, "threads.read", json!({ "thread": thread.get() }), &mut controller).is_ok());
        let rules = PermissionRules::from([
            ("threads.read".into(), PermissionRule::Block),
            ("diff.get".into(), PermissionRule::Ask),
        ]);
        server.apply_chat_rules(&mut controller, thread, &rules).unwrap();
        let error = server.dispatch(&caller, "threads.read", args, &mut controller).unwrap_err();
        assert_eq!(error.machine, "permission_denied");
        let error = server.dispatch(&caller, "diff.get", json!({ "thread": thread.get() }), &mut controller).unwrap_err();
        assert_eq!(error.machine, "permission_request_pending");

        let persisted = GrantStore::load(profile.grants_path()).unwrap();
        assert_eq!(persisted.chat_rules(thread), rules);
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
        controller.require_approvals();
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
        let sent = server
            .dispatch(
                &caller,
                "subagents.send",
                json!({"thread":child.get(), "text":"draft"}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(sent["status"], "queued");
        let edit = json!({"thread":child.get(), "entry":sent["queue_entry"], "text":"final"});
        assert_eq!(
            server
                .dispatch(&outsider, "subagents.edit", edit.clone(), &mut controller)
                .unwrap_err()
                .machine,
            "invalid_state",
            "only the owning parent edits, without an approval path"
        );
        server
            .dispatch(&caller, "subagents.edit", edit, &mut controller)
            .unwrap();
        assert_eq!(controller.thread(child).unwrap().queue.last().unwrap().text, "final");
        assert!(
            server
                .dispatch(&owner, "threads.delete", id, &mut controller)
                .is_ok()
        );
        assert!(controller.delete(parent));
        assert!(server.authorize(&caller, "subagents.list", &controller).is_err());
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
    fn session_configure_defaults_to_canonical_workspace_authority_under_chat_rules() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("session-configure-authority-")
            .tempdir_in(root)
            .unwrap();
        let base = directory.path().join("base");
        let nested = base.join("nested");
        let outside = directory.path().join("outside");
        for path in [&nested, &outside] {
            std::fs::create_dir_all(path).unwrap();
        }
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let chat = controller.create_thread(AgentId::OpenCode, &base);
        let child = controller.create_thread(AgentId::OpenCode, &nested);
        let foreign = controller.create_thread(AgentId::OpenCode, &outside);
        let caller = chat_caller(&server, chat, AgentId::OpenCode);
        let params =
            |thread: ThreadId| json!({"thread": thread.get(), "option": "model", "value": "none"});

        server.set_chat_rule(&mut controller, chat, "session.configure", PermissionRule::Ask).unwrap();
        let uncovered = server
            .dispatch(&caller, "session.configure", params(chat), &mut controller)
            .unwrap_err();
        assert_eq!(uncovered.machine, "permission_request_pending");

        // A default rule passes in-scope authority. The fake session offers
        // no option, so validation rejects the supplied value.
        server.set_chat_rule(&mut controller, chat, "session.configure", PermissionRule::Default).unwrap();
        for target in [chat, child] {
            let error = server
                .dispatch(
                    &caller,
                    "session.configure",
                    params(target),
                    &mut controller,
                )
                .unwrap_err();
            assert_eq!(error.machine, "invalid_argument");
        }
        // Policy never widens scope: the outside chat still pends.
        let outside_error = server
            .dispatch(
                &caller,
                "session.configure",
                params(foreign),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(outside_error.machine, "permission_request_pending");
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
        controller.require_approvals();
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

    #[cfg(unix)]
    #[test]
    fn unbound_creates_and_moves_bind_their_exact_canonical_destination() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("unbound-destination-authority-")
            .tempdir_in(root)
            .unwrap();
        let base = directory.path().join("base");
        let destination = directory.path().join("destination");
        let alias = directory.path().join("alias");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        let destination = std::fs::canonicalize(&destination).unwrap();
        let destination_scope = format!("workspace:{}", destination.display());
        std::os::unix::fs::symlink(&destination, &alias).unwrap();

        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        // The create's own allowance is standing authority; the move has none.
        server
            .grants
            .set_policy(vec!["threads.create".into()])
            .unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let moved = controller.create_thread(AgentId::OpenCode, &base);
        let creator = server
            .grants
            .issue(
                "terminal-creator".into(),
                Some(AgentId::OpenCode.as_str().into()),
                vec!["threads.create".into()],
                None,
                None,
                false,
            )
            .unwrap();
        let mover = server
            .grants
            .issue(
                "terminal-mover".into(),
                Some(AgentId::OpenCode.as_str().into()),
                vec!["workspace.set".into()],
                None,
                None,
                false,
            )
            .unwrap();
        let creator = Caller::Agent {
            id: creator.caller,
            grant: creator.id,
            agent: creator.agent,
        };
        let mover = Caller::Agent {
            id: mover.caller,
            grant: mover.id,
            agent: mover.agent,
        };
        let owner = Caller::Owner {
            client: "owner".into(),
        };

        let create = server
            .dispatch(
                &creator,
                "threads.create",
                json!({"agent":"opencode", "workspace": alias.to_string_lossy()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(create.machine, "permission_request_pending");
        let create_request = server
            .approvals()
            .request_record(create.details["request_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(create_request.target, "profile");
        assert_eq!(create_request.scope, destination_scope);
        assert!(create_request.owning_thread.is_none());
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id": create_request.id, "scope": destination_scope}),
                &mut controller,
            )
            .unwrap();
        let created = server
            .dispatch(
                &creator,
                "threads.create",
                json!({"agent":"opencode", "workspace": alias.to_string_lossy()}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(
            PathBuf::from(created["thread"]["workspace"].as_str().unwrap()),
            destination
        );

        let moving = server
            .dispatch(
                &mover,
                "workspace.set",
                json!({"thread": moved.get(), "workspace": alias.to_string_lossy()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(moving.machine, "permission_request_pending");
        let move_request = server
            .approvals()
            .request_record(moving.details["request_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(move_request.target, moved.get().to_string());
        assert_eq!(move_request.scope, destination_scope);
        let direct = server
            .dispatch(
                &mover,
                "workspace.set",
                json!({"thread": moved.get(), "workspace": destination.to_string_lossy()}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(
            direct.details["request_id"], move_request.id,
            "the alias and its canonical path share one binding"
        );
        server
            .dispatch(
                &owner,
                "permissions.approve",
                json!({"request_id": move_request.id, "scope": destination_scope}),
                &mut controller,
            )
            .unwrap();
        server
            .dispatch(
                &mover,
                "workspace.set",
                json!({"thread": moved.get(), "workspace": alias.to_string_lossy()}),
                &mut controller,
            )
            .unwrap();
        assert_eq!(
            controller.thread(moved).unwrap().workspace.clone(),
            destination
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
        controller.require_approvals();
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
        controller.require_approvals();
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
        controller.require_approvals();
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

    struct ReadFixture {
        server: ApiServer,
        controller: Controller,
        caller: Caller,
        target: ThreadId,
        profile_dir: PathBuf,
        _directory: tempfile::TempDir,
    }

    /// A chat or terminal caller that targets a descendant chat, so a bound
    /// caller is in scope. Standing read authority is granted only when asked.
    fn read_fixture(parent: bool, standing: bool) -> ReadFixture {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("threads-read-gate-")
            .tempdir_in(root)
            .unwrap();
        let workspace = directory.path().join("workspace");
        let child = workspace.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let profile_dir = directory.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let mut server = ApiServer::start(&Profile::new(&profile_dir)).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        let sender = controller.create_thread(AgentId::OpenCode, &workspace);
        let target = controller.create_thread(AgentId::Codex, &child);

        let mut policy = vec!["queue.list".to_owned()];
        if standing {
            policy.push("threads.read".to_owned());
        }
        server.grants.set_policy(policy.clone()).unwrap();
        let caller = if parent {
            let token = server
                .parent_grants
                .token(sender, AgentId::OpenCode, None)
                .unwrap();
            let (thread, grant) = server.parent_grants.authenticate(&token).unwrap();
            Caller::Parent {
                thread,
                grant: grant.id,
            }
        } else {
            let grant = server
                .grants
                .issue(
                    "threads-read-unbound".into(),
                    None,
                    policy,
                    None,
                    None,
                    false,
                )
                .unwrap();
            Caller::Agent {
                id: "threads-read-unbound".into(),
                grant: grant.id,
                agent: None,
            }
        };
        ReadFixture {
            server,
            controller,
            caller,
            target,
            profile_dir,
            _directory: directory,
        }
    }

    /// Writes one approved `threads.read` record with no grant state, the
    /// shape recorded before grant state existed, and reloads the store.
    fn seed_legacy_read_without_grant(
        server: &mut ApiServer,
        profile_dir: &Path,
        attempt: &ApprovalAttempt,
    ) -> String {
        let id = "approval-legacy-unit-read".to_owned();
        let file = json!({
            "version": 1,
            "requests": [{
                "id": id,
                "owning_thread": attempt.owning_thread.map(|thread| thread.get()),
                "requester": attempt.requester,
                "capability": "threads.read",
                "target": attempt.target,
                "scope": attempt.scope,
                "reason": "legacy approved read without grant state",
                "status": "approved",
                "created_at": 1_700_000_000_u64,
                "decided_at": 1_700_000_001_u64,
                "grant_id": null,
                "grant_status": null
            }],
            "grants": [],
            "events": [],
            "session_bindings": {}
        });
        let path = profile_dir.join("approvals.json");
        std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
        server.approvals = ApprovalStore::load(&path).unwrap();
        id
    }

    /// Dispatch-level parity for an approved `threads.read` record without
    /// grant state. Both routes must fail closed for a bound or unbound caller,
    /// with or without standing read authority, and must neither create a
    /// request nor change the historical record.
    #[test]
    fn legacy_approved_read_without_grant_state_fails_closed_on_both_routes() {
        for parent in [true, false] {
            for standing in [true, false] {
                for queue_route in [false, true] {
                    let context =
                        format!("parent={parent} standing={standing} queue_route={queue_route}");
                    let mut fixture = read_fixture(parent, standing);
                    let target = fixture.target;
                    let attempt = fixture
                        .server
                        .approval_attempt(
                            &fixture.caller,
                            "threads.read".into(),
                            target.get().to_string(),
                            "thread".into(),
                            "Read the legacy target.".into(),
                        )
                        .unwrap();
                    let legacy_id = seed_legacy_read_without_grant(
                        &mut fixture.server,
                        &fixture.profile_dir,
                        &attempt,
                    );
                    let method = if queue_route {
                        let action = fixture
                            .server
                            .approval_attempt(
                                &fixture.caller,
                                "queue.list".into(),
                                target.get().to_string(),
                                "thread".into(),
                                "Queue the legacy target.".into(),
                            )
                            .unwrap();
                        let (request, _) = fixture.server.approvals.request(action).unwrap();
                        let (_, grant) = fixture
                            .server
                            .approvals
                            .decide(&request.id, "thread", true, "test-owner")
                            .unwrap();
                        assert!(grant.is_some(), "{context}: queue action approved");
                        "queue.list"
                    } else {
                        "threads.read"
                    };

                    let requests_before = fixture.server.approvals.requests();
                    let grants_before = fixture.server.approvals.grants();
                    let error = fixture
                        .server
                        .dispatch(
                            &fixture.caller,
                            method,
                            json!({ "thread": target.get() }),
                            &mut fixture.controller,
                        )
                        .expect_err(&context);
                    assert_eq!(error.machine, "permission_denied", "{context}: {error:?}");
                    assert_eq!(
                        fixture.server.approvals.requests(),
                        requests_before,
                        "{context}: no request is created or reopened"
                    );
                    assert_eq!(
                        fixture.server.approvals.grants(),
                        grants_before,
                        "{context}: no grant changes"
                    );
                    let historical = fixture.server.approvals.request_record(&legacy_id).unwrap();
                    assert_eq!(historical.status, ApprovalStatus::Approved, "{context}");
                    assert_eq!(historical.grant_status, None, "{context}");
                    fixture.controller.shutdown();
                }
            }
        }
    }

    /// The fail-closed rule covers only approved records without grant state.
    /// A pending exact read on the direct route still reuses its request.
    #[test]
    fn pending_exact_read_request_is_reused_by_direct_read() {
        let mut fixture = read_fixture(false, false);
        let params = json!({ "thread": fixture.target.get() });
        let first = fixture
            .server
            .dispatch(
                &fixture.caller,
                "threads.read",
                params.clone(),
                &mut fixture.controller,
            )
            .expect_err("the first direct read is pending");
        assert_eq!(fixture.server.approvals.requests().len(), 1);
        assert_eq!(fixture.server.approvals.pending().len(), 1);

        let second = fixture
            .server
            .dispatch(
                &fixture.caller,
                "threads.read",
                params,
                &mut fixture.controller,
            )
            .expect_err("the retry is still pending");
        assert_eq!(
            format!("{second:?}"),
            format!("{first:?}"),
            "the retry names the same pending request"
        );
        assert_eq!(fixture.server.approvals.requests().len(), 1);
        fixture.controller.shutdown();
    }
}

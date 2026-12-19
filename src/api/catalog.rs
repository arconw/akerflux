//! The stable application operation catalog shared by the CLI, local IPC and
//! later extension surfaces.

use serde::Serialize;
use serde_json::{Value, json};

/// The application operation surface version. It only changes when an existing
/// command's meaning or shape changes incompatibly.
pub const API_VERSION: u32 = 1;
pub const PROTOCOL: &str = "jsonrpc-2.0";

/// One discoverable command. Schemas are JSON Schema fragments so a client can
/// validate and document calls without a copy of this crate.
#[derive(Clone, Debug, Serialize)]
pub struct OperationSpec {
    pub id: &'static str,
    pub group: &'static str,
    pub summary: &'static str,
    pub params: Value,
    pub result: Value,
    #[serde(rename = "async")]
    pub asynchronous: bool,
    pub owner_only: bool,
}

fn empty_params() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn params(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn result(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": true
    })
}

fn spec(
    id: &'static str,
    group: &'static str,
    summary: &'static str,
    params: Value,
    result: Value,
    asynchronous: bool,
    owner_only: bool,
) -> OperationSpec {
    OperationSpec {
        id,
        group,
        summary,
        params,
        result,
        asynchronous,
        owner_only,
    }
}

fn int() -> Value {
    json!({ "type": "integer", "minimum": 1 })
}

fn string() -> Value {
    json!({ "type": "string" })
}

fn boolean() -> Value {
    json!({ "type": "boolean" })
}

fn object() -> Value {
    json!({ "type": "object" })
}

/// Every operation accepted by the local dispatcher, in stable group order.
#[must_use]
pub fn operations() -> Vec<OperationSpec> {
    vec![
        spec(
            "system.version",
            "system",
            "Report the application, API and event versions plus supported capabilities.",
            empty_params(),
            result(
                json!({
                    "app_version": string(),
                    "api_version": int(),
                    "protocol": string(),
                    "instance": string(),
                    "endpoint": string(),
                    "profile": string(),
                    "caller": object(),
                    "capabilities": object()
                }),
                &[
                    "app_version",
                    "api_version",
                    "protocol",
                    "instance",
                    "endpoint",
                    "profile",
                    "caller",
                    "capabilities",
                ],
            ),
            false,
            false,
        ),
        spec(
            "catalog.list",
            "system",
            "List stable command IDs, groups, schemas and capability flags.",
            params(json!({ "group": string() }), &[]),
            result(
                json!({
                    "version": int(),
                    "protocol": string(),
                    "operations": json!({ "type": "array" }),
                    "groups": json!({ "type": "array" }),
                    "errors": json!({ "type": "array" }),
                    "events": object(),
                    "capabilities": object()
                }),
                &[
                    "version",
                    "protocol",
                    "operations",
                    "groups",
                    "errors",
                    "events",
                    "capabilities",
                ],
            ),
            false,
            false,
        ),
        spec(
            "host.status",
            "system",
            "Report the running host endpoint, profile and process identity.",
            empty_params(),
            result(
                json!({
                    "endpoint": string(),
                    "profile": string(),
                    "pid": int(),
                    "instance": string(),
                    "started_at": int()
                }),
                &["endpoint", "profile", "pid", "instance"],
            ),
            false,
            true,
        ),
        spec(
            "host.stop",
            "system",
            "Ask the owning host to save and exit.",
            empty_params(),
            result(json!({ "stopping": boolean() }), &["stopping"]),
            false,
            true,
        ),
        spec(
            "threads.list",
            "threads",
            "List locally known threads and the current selection.",
            empty_params(),
            result(
                json!({
                    "threads": json!({ "type": "array" }),
                    "selection": json!({ "type": ["integer", "null"] })
                }),
                &["threads", "selection"],
            ),
            false,
            false,
        ),
        spec(
            "threads.resolve",
            "threads",
            "Resolve a thread ID to metadata without reading its transcript; out-of-scope targets require approval before existence is checked.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "thread": object() }), &["thread"]),
            false,
            false,
        ),
        spec(
            "threads.create",
            "threads",
            "Create and select a thread with an explicit agent and workspace.",
            params(
                json!({ "agent": string(), "workspace": string() }),
                &["agent", "workspace"],
            ),
            result(json!({ "thread": object() }), &["thread"]),
            false,
            false,
        ),
        spec(
            "threads.select",
            "threads",
            "Select an existing thread.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "selection": int() }), &["selection"]),
            false,
            false,
        ),
        spec(
            "threads.read",
            "threads",
            "Read one thread, its transcript, queue, session options, diff and pending approval; out-of-scope targets require approval before existence is checked.",
            params(json!({ "thread": int() }), &["thread"]),
            result(
                json!({
                    "thread": object(),
                    "state": string(),
                    "queue": json!({ "type": "array" }),
                    "anchors": json!({ "type": "array" }),
                    "permission": json!({ "type": ["object", "null"] }),
                    "config": object(),
                    "diff": json!({ "type": ["object", "null"] }),
                    "capabilities": object()
                }),
                &[
                    "thread",
                    "state",
                    "queue",
                    "anchors",
                    "config",
                    "capabilities",
                ],
            ),
            false,
            false,
        ),
        spec(
            "threads.rename",
            "threads",
            "Rename a thread locally.",
            params(
                json!({ "thread": int(), "title": string() }),
                &["thread", "title"],
            ),
            result(json!({ "thread": object() }), &["thread"]),
            false,
            false,
        ),
        spec(
            "threads.edit",
            "threads",
            "Apply a title and optionally prepare a different agent binding.",
            params(
                json!({
                    "thread": int(),
                    "title": string(),
                    "agent": string(),
                    "carry_context": boolean()
                }),
                &["thread", "title"],
            ),
            result(
                json!({
                    "thread": object(),
                    "cli_change_pending": boolean(),
                    "error": json!({ "type": ["string", "null"] })
                }),
                &["thread", "cli_change_pending"],
            ),
            true,
            false,
        ),
        spec(
            "threads.switch",
            "threads",
            "Prepare a new agent binding for an idle thread.",
            params(
                json!({
                    "thread": int(),
                    "agent": string(),
                    "carry_context": boolean()
                }),
                &["thread", "agent"],
            ),
            result(
                json!({
                    "thread": object(),
                    "cli_change_pending": boolean(),
                    "error": json!({ "type": ["string", "null"] })
                }),
                &["thread", "cli_change_pending"],
            ),
            true,
            false,
        ),
        spec(
            "threads.fork",
            "threads",
            "Create an independent thread anchored at a completed turn.",
            params(
                json!({
                    "thread": int(),
                    "title": string(),
                    "agent": string(),
                    "anchor": int()
                }),
                &["thread", "anchor"],
            ),
            result(json!({ "thread": object() }), &["thread"]),
            false,
            false,
        ),
        spec(
            "threads.delete",
            "threads",
            "Delete a thread and stop its adapters.",
            params(json!({ "thread": int() }), &["thread"]),
            result(
                json!({
                    "deleted": boolean(),
                    "selection": json!({ "type": ["integer", "null"] })
                }),
                &["deleted"],
            ),
            false,
            false,
        ),
        spec(
            "threads.send",
            "threads",
            "Send a prompt to a thread or append it to the thread queue. A chat caller gets a peer receipt with status, queue_entry, peer_message_id and thread.id; the receipt grants no transcript access.",
            params(
                json!({ "thread": int(), "text": string() }),
                &["thread", "text"],
            ),
            result(
                json!({
                    "status": string(),
                    "queue_entry": json!({ "type": ["integer", "null"] }),
                    "peer_message_id": json!({ "type": ["string", "null"] }),
                    "thread": object()
                }),
                &["status", "thread"],
            ),
            true,
            false,
        ),
        spec(
            "threads.subscribe",
            "threads",
            "Receive metadata-only completion updates from an authorized peer chat.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "subscribed": boolean() }), &["subscribed"]),
            false,
            false,
        ),
        spec(
            "threads.unsubscribe",
            "threads",
            "Stop receiving completion updates from an addressed peer chat.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "subscribed": boolean() }), &["subscribed"]),
            false,
            false,
        ),
        spec(
            "threads.stop",
            "threads",
            "Stop the active turn and pause automatic queue dispatch.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "status": string() }), &["status"]),
            true,
            false,
        ),
        spec(
            "threads.compact",
            "threads",
            "Run the adapter-advertised compact command when available.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "status": string() }), &["status"]),
            true,
            false,
        ),
        spec(
            "queue.list",
            "queue",
            "List queued prompts for a thread.",
            params(json!({ "thread": int() }), &["thread"]),
            result(json!({ "queue": json!({ "type": "array" }) }), &["queue"]),
            false,
            false,
        ),
        spec(
            "queue.edit",
            "queue",
            "Replace the text of one queued prompt.",
            params(
                json!({ "thread": int(), "entry": int(), "text": string() }),
                &["thread", "entry", "text"],
            ),
            result(json!({ "queue": json!({ "type": "array" }) }), &["queue"]),
            false,
            false,
        ),
        spec(
            "queue.remove",
            "queue",
            "Remove one queued prompt.",
            params(
                json!({ "thread": int(), "entry": int() }),
                &["thread", "entry"],
            ),
            result(
                json!({
                    "removed": boolean(),
                    "queue": json!({ "type": "array" })
                }),
                &["removed", "queue"],
            ),
            false,
            false,
        ),
        spec(
            "queue.send_now",
            "queue",
            "Promote a queued prompt and start it after the active turn.",
            params(
                json!({ "thread": int(), "entry": int() }),
                &["thread", "entry"],
            ),
            result(
                json!({
                    "status": string(),
                    "queue": json!({ "type": "array" })
                }),
                &["status", "queue"],
            ),
            true,
            false,
        ),
        spec(
            "workspace.set",
            "workspace",
            "Set an absolute workspace before the first prompt.",
            params(
                json!({ "thread": int(), "workspace": string() }),
                &["thread", "workspace"],
            ),
            result(
                json!({
                    "thread": object(),
                    "diff": json!({ "type": ["object", "null"] })
                }),
                &["thread"],
            ),
            false,
            false,
        ),
        spec(
            "diff.get",
            "workspace",
            "Return the latest workspace diff snapshot.",
            params(json!({ "thread": int() }), &["thread"]),
            result(
                json!({ "diff": json!({ "type": ["object", "null"] }) }),
                &["diff"],
            ),
            false,
            false,
        ),
        spec(
            "diff.refresh",
            "workspace",
            "Start a read-only workspace diff refresh.",
            params(json!({ "thread": int() }), &["thread"]),
            result(
                json!({
                    "diff": json!({ "type": ["object", "null"] }),
                    "loading": boolean()
                }),
                &["loading"],
            ),
            true,
            false,
        ),
        spec(
            "subagents.connectors",
            "subagents",
            "List enabled connectors that can start a subagent chat.",
            empty_params(),
            result(json!({"connectors": {"type": "array"}}), &["connectors"]),
            false,
            false,
        ),
        spec(
            "subagents.list",
            "subagents",
            "List the caller's subagent chats.",
            empty_params(),
            result(json!({"threads": {"type": "array"}}), &["threads"]),
            false,
            false,
        ),
        spec(
            "subagents.create",
            "subagents",
            "Start a child chat with an enabled connector and optional model and reasoning effort IDs.",
            params(
                json!({"agent": string(), "title": string(), "model": string(), "effort": string()}),
                &["agent", "title"],
            ),
            result(json!({"thread": object()}), &["thread"]),
            true,
            false,
        ),
        spec(
            "subagents.read",
            "subagents",
            "Read a child chat's transcript and advertised session options.",
            params(json!({"thread": int()}), &["thread"]),
            result(json!({"thread": object()}), &["thread"]),
            false,
            false,
        ),
        spec(
            "subagents.send",
            "subagents",
            "Send a prompt to a child chat or add it to the queue.",
            params(
                json!({"thread": int(), "text": string()}),
                &["thread", "text"],
            ),
            result(json!({"thread": object()}), &["thread"]),
            true,
            false,
        ),
        spec(
            "subagents.stop",
            "subagents",
            "Stop one child turn, or with all, every running subchat your workspace policy or an exact approval already covers. Bulk Stop skips other chats without a request. Children stay alive and can be resumed with a later prompt.",
            params(json!({ "thread": int(), "all": boolean() }), &[]),
            result(
                json!({
                    "thread": int(),
                    "status": string(),
                    "stopped": int(),
                    "results": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "thread": int(),
                                "title": string(),
                                "status_before": string(),
                                "status_after": string()
                            },
                            "required": ["thread", "title", "status_before", "status_after"],
                            "additionalProperties": false
                        }
                    }
                }),
                &[],
            ),
            true,
            false,
        ),
        spec(
            "subagents.delete",
            "subagents",
            "Stop and delete one of the caller's child chats.",
            params(json!({"thread": int()}), &["thread"]),
            result(json!({"deleted": boolean()}), &["deleted"]),
            false,
            false,
        ),
        spec(
            "sessions.list",
            "sessions",
            "List adapter sessions for import, or request the next page. Returns the caller's opaque listing_id for this generation; pass it with an index to sessions.import.",
            params(json!({ "agent": string(), "more": boolean() }), &["agent"]),
            result(
                json!({
                    "started": boolean(),
                    "status": string(),
                    "agent": json!({ "type": ["string", "null"] }),
                    "listing_id": json!({ "type": ["string", "null"] }),
                    "sessions": json!({ "type": "array" }),
                    "next_cursor": json!({ "type": ["string", "null"] }),
                    "loading": boolean(),
                    "unsupported": boolean(),
                    "error": json!({ "type": ["string", "null"] })
                }),
                &[
                    "started",
                    "status",
                    "listing_id",
                    "sessions",
                    "loading",
                    "unsupported",
                ],
            ),
            true,
            false,
        ),
        spec(
            "sessions.state",
            "sessions",
            "Read the authenticated caller's latest import listing state without starting another listing. Returns its listing_id, or null when no current listing exists.",
            empty_params(),
            result(
                json!({
                    "status": string(),
                    "agent": json!({ "type": ["string", "null"] }),
                    "listing_id": json!({ "type": ["string", "null"] }),
                    "sessions": json!({ "type": "array" }),
                    "next_cursor": json!({ "type": ["string", "null"] }),
                    "loading": boolean(),
                    "unsupported": boolean(),
                    "error": json!({ "type": ["string", "null"] })
                }),
                &["status", "listing_id", "sessions", "loading", "unsupported"],
            ),
            false,
            false,
        ),
        spec(
            "sessions.resolve",
            "sessions",
            "Resolve an ACP session ID to metadata without selecting a chat or reading its transcript; out-of-scope targets require approval before existence is checked.",
            params(
                json!({
                    "agent": string(),
                    "session_id": string(),
                    "workspace": string()
                }),
                &["agent", "session_id", "workspace"],
            ),
            result(json!({ "session": object() }), &["session"]),
            false,
            false,
        ),
        spec(
            "sessions.import",
            "sessions",
            "Materialize one adapter row by index, or several rows by indexes, using the listing ID that issued them. CLI: sessions import INDEX... --listing-id ID. An expired, replaced, closed or foreign listing ID returns conflict (-32003, exit 5) with 'Session listing changed or expired. List sessions again.' and changes nothing. A well-formed index absent from the current listing returns not_found (-32002, exit 5); malformed, repeated or empty indexes return invalid_argument (-32602, exit 2). A batch validates once, imports in request order and reports per-row results; exit 5 when any row failed.",
            params(
                json!({
                    "index": json!({ "type": "integer", "minimum": 0 }),
                    "indexes": json!({
                        "type": "array",
                        "minItems": 1,
                        "uniqueItems": true,
                        "items": { "type": "integer", "minimum": 0 }
                    }),
                    "listing_id": string()
                }),
                &["listing_id"],
            ),
            result(
                json!({
                    "thread": object(),
                    "import": object(),
                    "results": json!({ "type": "array" }),
                    "imported": json!({ "type": "integer" }),
                    "failed": json!({ "type": "integer" })
                }),
                &[],
            ),
            false,
            false,
        ),
        spec(
            "sessions.reconnect",
            "sessions",
            "Reopen a bound ACP session for an idle thread.",
            params(json!({ "thread": int() }), &["thread"]),
            result(
                json!({ "thread": object(), "status": string() }),
                &["thread", "status"],
            ),
            true,
            false,
        ),
        spec(
            "agents.list",
            "agents",
            "List configured adapters, availability and launch fields.",
            empty_params(),
            result(
                json!({
                    "agents": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": string(),
                                "peer_send": {"type":"string", "enum":["default", "approval", "deny"]}
                            }
                        }
                    }
                }),
                &["agents"],
            ),
            false,
            false,
        ),
        spec(
            "agents.config",
            "agents",
            "Update one adapter's enabled state, steering opt-in and launch fields.",
            params(
                json!({
                    "agent": string(),
                    "enabled": boolean(),
                    "steering": boolean(),
                    "command": string(),
                    "args": string(),
                    "env": string(),
                    "peer_send": json!({"type":"string", "enum":["default", "approval", "deny"]})
                }),
                &["agent"],
            ),
            result(
                json!({
                    "agent": {
                        "type": "object",
                        "properties": {
                            "id": string(),
                            "peer_send": {"type":"string", "enum":["default", "approval", "deny"]}
                        }
                    }
                }),
                &["agent"],
            ),
            false,
            true,
        ),
        spec(
            "agents.check",
            "agents",
            "Run a bounded ACP initialize handshake for an adapter on a worker.",
            params(
                json!({
                    "agent": string(),
                    "timeout_ms": json!({ "type": "integer", "minimum": 1 })
                }),
                &["agent"],
            ),
            result(
                json!({
                    "agent": string(),
                    "available": boolean(),
                    "protocol_version": json!({ "type": ["integer", "null"] }),
                    "agent_info": json!({ "type": ["object", "null"] }),
                    "capabilities": json!({ "type": ["object", "null"] }),
                    "auth_methods": json!({ "type": "array" }),
                    "error": json!({ "type": ["string", "null"] })
                }),
                &["agent", "available"],
            ),
            true,
            false,
        ),
        spec(
            "agents.catalog",
            "agents",
            "Report the pinned managed packages supported by this OS and architecture.",
            empty_params(),
            result(
                json!({ "target": string(), "agents": json!({ "type": "array" }) }),
                &["target", "agents"],
            ),
            false,
            false,
        ),
        spec(
            "agents.install",
            "agents",
            "Start a verified managed installation and ACP check on a worker.",
            params(json!({ "agent": string() }), &["agent"]),
            result(json!({ "install": object() }), &["install"]),
            true,
            false,
        ),
        spec(
            "agents.install.status",
            "agents",
            "Report managed installation progress, selection and the last check.",
            params(json!({ "agent": string() }), &["agent"]),
            result(json!({ "install": object() }), &["install"]),
            false,
            false,
        ),
        spec(
            "agents.install.cancel",
            "agents",
            "Cancel a running managed installation without changing the selected launch.",
            params(json!({ "agent": string() }), &["agent"]),
            result(json!({ "install": object() }), &["install"]),
            false,
            false,
        ),
        spec(
            "skills.list",
            "skills",
            "List profile skills as metadata; non-owner callers see enabled skills only and bodies are omitted.",
            empty_params(),
            result(json!({ "skills": json!({ "type": "array" }) }), &["skills"]),
            false,
            false,
        ),
        spec(
            "skills.show",
            "skills",
            "Expand one skill by exact normalized name and return its Markdown body; disabled skills stay hidden from non-owners.",
            params(json!({ "name": string() }), &["name"]),
            result(
                json!({
                    "skill": object(),
                    "content": string()
                }),
                &["skill", "content"],
            ),
            false,
            false,
        ),
        spec(
            "skills.add",
            "skills",
            "Add a validated unique profile skill enabled by default.",
            params(
                json!({
                    "name": string(),
                    "description": string(),
                    "body": string(),
                    "enabled": boolean()
                }),
                &["name", "description", "body"],
            ),
            result(json!({ "skill": object() }), &["skill"]),
            false,
            false,
        ),
        spec(
            "skills.edit",
            "skills",
            "Update one skill's optional new name, description or Markdown body.",
            params(
                json!({
                    "name": string(),
                    "new_name": string(),
                    "description": string(),
                    "body": string()
                }),
                &["name"],
            ),
            result(json!({ "skill": object() }), &["skill"]),
            false,
            false,
        ),
        spec(
            "skills.enable",
            "skills",
            "Enable one profile skill for agents.",
            params(json!({ "name": string() }), &["name"]),
            result(json!({ "skill": object() }), &["skill"]),
            false,
            false,
        ),
        spec(
            "skills.disable",
            "skills",
            "Disable one profile skill without deleting it.",
            params(json!({ "name": string() }), &["name"]),
            result(json!({ "skill": object() }), &["skill"]),
            false,
            false,
        ),
        spec(
            "skills.delete",
            "skills",
            "Delete one profile skill.",
            params(json!({ "name": string() }), &["name"]),
            result(
                json!({ "deleted": boolean(), "name": string() }),
                &["deleted", "name"],
            ),
            false,
            false,
        ),
        spec(
            "session.options",
            "session",
            "Report live adapter options, usage and compact availability.",
            params(json!({ "thread": int() }), &["thread"]),
            result(
                json!({
                    "options": json!({ "type": "array" }),
                    "usage": json!({ "type": ["object", "null"] }),
                    "can_compact": boolean()
                }),
                &["options", "can_compact"],
            ),
            false,
            false,
        ),
        spec(
            "session.configure",
            "session",
            "Submit a live adapter option change by stable option ID.",
            params(
                json!({
                    "thread": int(),
                    "option": string(),
                    "value": json!({ "type": ["string", "boolean"] })
                }),
                &["thread", "option", "value"],
            ),
            result(
                json!({ "options": json!({ "type": "array" }) }),
                &["options"],
            ),
            true,
            false,
        ),
        spec(
            "preferences.get",
            "preferences",
            "Read persisted application preferences.",
            empty_params(),
            result(json!({ "preferences": object() }), &["preferences"]),
            false,
            false,
        ),
        spec(
            "preferences.set",
            "preferences",
            "Replace one or more validated application preferences.",
            params(json!({ "preferences": object() }), &["preferences"]),
            result(json!({ "preferences": object() }), &["preferences"]),
            false,
            false,
        ),
        spec(
            "events.subscribe",
            "events",
            "Subscribe to ordered scoped change events, with replay or resync.",
            params(
                json!({
                    "scopes": json!({ "type": "array", "items": string() }),
                    "last_seq": json!({ "type": "integer", "minimum": 0 }),
                    "instance": string()
                }),
                &[],
            ),
            result(
                json!({
                    "subscribed": boolean(),
                    "seq": json!({ "type": "integer", "minimum": 0 }),
                    "instance": string(),
                    "resync": boolean(),
                    "replay": json!({ "type": "array" }),
                    "state": json!({ "type": ["object", "null"] })
                }),
                &["subscribed", "seq", "instance", "resync", "replay"],
            ),
            false,
            false,
        ),
        spec(
            "events.unsubscribe",
            "events",
            "Stop event delivery for this connection.",
            empty_params(),
            result(json!({ "subscribed": boolean() }), &["subscribed"]),
            false,
            false,
        ),
        spec(
            "permissions.list",
            "permissions",
            "List pending adapter approvals without deciding them.",
            params(json!({ "thread": int() }), &[]),
            result(
                json!({ "permissions": json!({ "type": "array" }) }),
                &["permissions"],
            ),
            false,
            false,
        ),
        spec(
            "permissions.resolve",
            "permissions",
            "Resolve or cancel one pending approval as the authorized owner.",
            params(
                json!({
                    "thread": int(),
                    "permission": int(),
                    "choice": json!({ "type": "integer", "minimum": 0 }),
                    "cancel": boolean()
                }),
                &["thread", "permission"],
            ),
            result(json!({ "resolved": boolean() }), &["resolved"]),
            false,
            true,
        ),
        spec(
            "permissions.request",
            "permissions",
            "Submit or reuse an approval request for one exact authenticated scope.",
            params(
                json!({
                    "capability": string(),
                    "target": string(),
                    "scope": string(),
                    "reason": string()
                }),
                &["capability", "target", "scope", "reason"],
            ),
            result(json!({ "request": object() }), &["request"]),
            false,
            false,
        ),
        spec(
            "permissions.requests",
            "permissions",
            "List approval requests belonging to the authenticated identity, including requests from an unbound terminal credential.",
            empty_params(),
            result(
                json!({ "requests": json!({ "type": "array" }) }),
                &["requests"],
            ),
            false,
            false,
        ),
        spec(
            "permissions.status",
            "permissions",
            "Read one approval request if it belongs to the authenticated caller or owner.",
            params(json!({ "request_id": string() }), &["request_id"]),
            result(json!({ "request": object() }), &["request"]),
            false,
            false,
        ),
        spec(
            "permissions.pending",
            "permissions",
            "List all pending approval requests, including requests from credentials not bound to a chat.",
            empty_params(),
            result(
                json!({ "requests": json!({ "type": "array" }) }),
                &["requests"],
            ),
            false,
            true,
        ),
        spec(
            "permissions.approve",
            "permissions",
            "Approve one request at its exact requested scope and issue its grant.",
            params(
                json!({ "request_id": string(), "scope": string() }),
                &["request_id", "scope"],
            ),
            result(
                json!({ "request": object(), "grant": object() }),
                &["request", "grant"],
            ),
            false,
            true,
        ),
        spec(
            "permissions.deny",
            "permissions",
            "Record a final denial for one pending approval request.",
            params(
                json!({ "request_id": string(), "scope": string() }),
                &["request_id", "scope"],
            ),
            result(json!({ "request": object() }), &["request"]),
            false,
            true,
        ),
        spec(
            "permissions.audit",
            "permissions",
            "List approval lifecycle audit events in recorded order.",
            empty_params(),
            result(json!({ "events": json!({ "type": "array" }) }), &["events"]),
            false,
            true,
        ),
        spec(
            "plugins.list",
            "plugins",
            "List installed plugins, versions, runtime state, capabilities and contributions.",
            empty_params(),
            result(
                json!({
                    "plugins": json!({ "type": "array" }),
                    "error": json!({ "type": ["string", "null"] })
                }),
                &["plugins"],
            ),
            false,
            false,
        ),
        spec(
            "plugins.inspect",
            "plugins",
            "Inspect an installed plugin or validate a local package without installing it.",
            params(
                json!({
                    "source": string(),
                    "plugin": string(),
                    "digest": string()
                }),
                &[],
            ),
            result(json!({ "plugin": object(), "package": object() }), &[]),
            false,
            false,
        ),
        spec(
            "plugins.install",
            "plugins",
            "Validate and install a local package without enabling it.",
            params(
                json!({ "source": string(), "digest": string() }),
                &["source"],
            ),
            result(json!({ "plugin": object() }), &["plugin"]),
            false,
            true,
        ),
        spec(
            "plugins.configure",
            "plugins",
            "Validate and persist typed plugin settings.",
            params(
                json!({ "plugin": string(), "settings": object() }),
                &["plugin", "settings"],
            ),
            result(json!({ "plugin": object() }), &["plugin"]),
            false,
            true,
        ),
        spec(
            "plugins.enable",
            "plugins",
            "Start a plugin, negotiate the protocol and run its health check.",
            params(json!({ "plugin": string() }), &["plugin"]),
            result(json!({ "plugin": object() }), &["plugin"]),
            false,
            true,
        ),
        spec(
            "plugins.disable",
            "plugins",
            "Stop a plugin and revoke its live registrations and subscriptions.",
            params(json!({ "plugin": string() }), &["plugin"]),
            result(json!({ "plugin": object() }), &["plugin"]),
            false,
            true,
        ),
        spec(
            "plugins.update",
            "plugins",
            "Stage a package update and roll back the current version on startup or health failure.",
            params(
                json!({
                    "plugin": string(),
                    "source": string(),
                    "digest": string(),
                    "accept_capabilities": boolean()
                }),
                &["plugin", "source"],
            ),
            result(json!({ "plugin": object() }), &["plugin"]),
            false,
            true,
        ),
        spec(
            "plugins.uninstall",
            "plugins",
            "Stop and remove a plugin, its package files and plugin data.",
            params(json!({ "plugin": string() }), &["plugin"]),
            result(
                json!({ "plugin": object(), "removed": boolean() }),
                &["plugin", "removed"],
            ),
            false,
            true,
        ),
        spec(
            "plugins.invoke",
            "plugins",
            "Invoke a registered plugin command, query, update or exported tool by stable ID.",
            params(
                json!({
                    "plugin": string(),
                    "kind": string(),
                    "contribution": string(),
                    "input": json!({}),
                    "timeout_ms": json!({ "type": "integer", "minimum": 1 })
                }),
                &["plugin", "kind", "contribution"],
            ),
            result(json!({ "output": json!({}) }), &["output"]),
            true,
            true,
        ),
        spec(
            "plugins.health",
            "plugins",
            "Run a bounded live health check against a running plugin.",
            params(json!({ "plugin": string() }), &["plugin"]),
            result(
                json!({ "status": string(), "result": object() }),
                &["status"],
            ),
            false,
            true,
        ),
        spec(
            "plugins.views",
            "plugins",
            "List live contributed views with their stable registration IDs.",
            empty_params(),
            result(json!({ "views": json!({ "type": "array" }) }), &["views"]),
            false,
            false,
        ),
        spec(
            "plugins.view.open",
            "plugins",
            "Open a live panel view or external URL surface owned by a plugin.",
            params(json!({ "view": string() }), &["view"]),
            result(json!({ "view": object() }), &["view"]),
            false,
            true,
        ),
        spec(
            "plugins.view.message",
            "plugins",
            "Deliver one scoped message to a live panel view and return its update.",
            params(json!({ "view": string(), "message": json!({}) }), &["view"]),
            result(json!({ "view": object() }), &["view"]),
            false,
            true,
        ),
        spec(
            "grant.issue",
            "grants",
            "Issue a revocable scoped terminal grant to an agent caller.",
            params(
                json!({
                    "caller": string(),
                    "agent": string(),
                    "allow": json!({ "type": "array", "items": string() }),
                    "label": string(),
                    "expires_in": json!({ "type": "integer", "minimum": 1 }),
                    "inject": boolean()
                }),
                &["caller", "allow"],
            ),
            result(
                json!({ "grant": object(), "token": string() }),
                &["grant", "token"],
            ),
            false,
            true,
        ),
        spec(
            "grant.list",
            "grants",
            "List persisted terminal grants, or approval grants when requested.",
            params(json!({ "approvals": boolean() }), &[]),
            result(json!({ "grants": json!({ "type": "array" }) }), &["grants"]),
            false,
            true,
        ),
        spec(
            "grant.revoke",
            "grants",
            "Revoke a terminal grant immediately.",
            params(json!({ "grant": string() }), &["grant"]),
            result(json!({ "grant": object() }), &["grant"]),
            false,
            true,
        ),
        spec(
            "terminal.policy",
            "terminal",
            "Report the persisted agent terminal command policy, groups and action states.",
            empty_params(),
            result(
                json!({
                    "allow_all": boolean(),
                    "allow": json!({ "type": "array", "items": string() }),
                    "groups": json!({ "type": "array" }),
                    "entries": json!({ "type": "array" }),
                    "default_deny": json!({ "type": "array" })
                }),
                &["allow", "groups"],
            ),
            false,
            true,
        ),
        spec(
            "terminal.set",
            "terminal",
            "Replace the agent terminal command policy with exact actions or expanded groups.",
            params(
                json!({
                    "allow": json!({ "type": "array", "items": string() })
                }),
                &["allow"],
            ),
            result(
                json!({
                    "allow_all": boolean(),
                    "allow": json!({ "type": "array", "items": string() }),
                    "groups": json!({ "type": "array" })
                }),
                &["allow", "groups"],
            ),
            false,
            true,
        ),
        spec(
            "mcp.connections.list",
            "mcp",
            "List MCP connections available to this chat.",
            empty_params(),
            result(json!({"connections": json!({"type": "array"})}), &["connections"]),
            false,
            false,
        ),
        spec(
            "mcp.connections.search",
            "mcp",
            "Find profile MCP connections by name or short description.",
            params(json!({"query": string()}), &[]),
            result(json!({"connections": json!({"type": "array"})}), &["connections"]),
            false,
            false,
        ),
        spec(
            "mcp.connections.show",
            "mcp",
            "Read a profile MCP connection’s detailed description by ID.",
            params(json!({"id": string()}), &["id"]),
            result(json!({"connection": object()}), &["connection"]),
            false,
            false,
        ),
        spec(
            "mcp.connections.add",
            "mcp",
            "Register an MCP connection in the shared profile.",
            params(json!({"connection": object()}), &["connection"]),
            result(json!({"connection": object()}), &["connection"]),
            false,
            false,
        ),
        spec(
            "mcp.connections.edit",
            "mcp",
            "Edit a shared MCP connection by ID.",
            params(json!({"id": string(), "connection": object()}), &["id", "connection"]),
            result(json!({"connection": object()}), &["connection"]),
            false,
            false,
        ),
        spec(
            "mcp.connections.remove",
            "mcp",
            "Remove a shared MCP connection by ID.",
            params(json!({"id": string()}), &["id"]),
            result(json!({"removed": boolean()}), &["removed"]),
            false,
            false,
        ),
        spec(
            "scripts.list",
            "scripts",
            "List global scripts and, when given a canonical folder, scripts stored for that exact folder.",
            params(json!({ "folder": string() }), &[]),
            result(
                json!({ "scripts": json!({ "type": "array" }) }),
                &["scripts"],
            ),
            false,
            false,
        ),
        spec(
            "scripts.add",
            "scripts",
            "Add a named human-managed shell script to the global profile or one exact canonical folder.",
            params(
                json!({
                    "name": string(),
                    "description": string(),
                    "command": string(),
                    "scope": string(),
                    "folder": string()
                }),
                &["name", "command", "scope"],
            ),
            result(json!({ "script": object() }), &["script"]),
            false,
            false,
        ),
        spec(
            "scripts.edit",
            "scripts",
            "Edit a script by exact name and scope, optionally renaming it or moving it to another scope.",
            params(
                json!({
                    "name": string(),
                    "scope": string(),
                    "folder": string(),
                    "new_name": string(),
                    "description": string(),
                    "command": string(),
                    "new_scope": string(),
                    "new_folder": string()
                }),
                &["name"],
            ),
            result(json!({ "script": object() }), &["script"]),
            false,
            false,
        ),
        spec(
            "scripts.remove",
            "scripts",
            "Remove a script from its global or exact folder scope.",
            params(
                json!({
                    "name": string(),
                    "scope": string(),
                    "folder": string()
                }),
                &["name"],
            ),
            result(
                json!({ "removed": boolean(), "script": object() }),
                &["removed", "script"],
            ),
            false,
            false,
        ),
        spec(
            "scripts.run",
            "scripts",
            "Send the selected script command verbatim plus a newline to the desktop terminal for the canonical workspace. A host without a writable desktop terminal returns invalid_state.",
            params(
                json!({
                    "name": string(),
                    "scope": string(),
                    "folder": string(),
                    "workspace": string()
                }),
                &["name"],
            ),
            result(
                json!({
                    "ran": boolean(),
                    "script": object(),
                    "workspace": string()
                }),
                &["ran", "script", "workspace"],
            ),
            false,
            false,
        ),
    ]
}

/// Look up one operation by its stable ID.
#[must_use]
pub fn operation(id: &str) -> Option<OperationSpec> {
    operations()
        .into_iter()
        .find(|operation| operation.id == id)
}

/// Maps per-chat control routes and their child-chat aliases to the canonical
/// capability that an exact-scope chat approval can grant.
#[must_use]
pub fn chat_authority_capability(id: &str) -> Option<&'static str> {
    let capability = match id {
        "threads.create" | "threads.select" | "threads.read" | "threads.resolve"
        | "threads.rename" | "threads.edit" | "threads.switch" | "threads.fork"
        | "threads.delete" | "threads.send" | "threads.stop" | "threads.compact" | "queue.list"
        | "queue.edit" | "queue.remove" | "queue.send_now" | "workspace.set" | "diff.get"
        | "diff.refresh" | "session.options" | "session.configure" | "sessions.reconnect"
        | "permissions.list" | "threads.subscribe" => id,
        "subagents.create" => id,
        "subagents.read" => "threads.read",
        "subagents.send" => "threads.send",
        "subagents.stop" => "threads.stop",
        "subagents.delete" => "threads.delete",
        "events.subscribe" => "events.subscribe",
        _ => return None,
    };
    operation(capability)
        .filter(|operation| !operation.owner_only)
        .map(|operation| operation.id)
}

/// Maps every dispatcher operation that may be requested to the stable
/// capability key used by the shared approval store. Child-chat aliases keep
/// the same canonical binding as their direct-thread equivalents.
#[must_use]
pub fn requestable_capability(id: &str) -> Option<&'static str> {
    if matches!(
        id,
        "permissions.request"
            | "permissions.requests"
            | "permissions.status"
            | "permissions.approve"
            | "permissions.deny"
            | "permissions.resolve"
            | "threads.unsubscribe"
    ) {
        return None;
    }
    chat_authority_capability(id).or_else(|| operation(id).map(|spec| spec.id))
}

/// The target and scope shape an approval binding may take. Explicit requests,
/// implicit requests, pending decisions and grant matching all check against
/// the shapes their canonical capability declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingShape {
    /// A canonical positive thread ID with scope `thread`.
    Thread,
    /// The `profile` target with scope `profile`.
    Profile,
    /// An exact normalized skill name with scope `profile`.
    Skill,
    /// A named script or script listing with scope `profile`.
    ProfileScript,
    /// A named script or script listing with an exact workspace scope.
    WorkspaceScript,
    /// A connector or caller key with scope `agent`.
    Agent,
    /// A plugin ID or source with scope `plugin`.
    Plugin,
    /// A `plugin:contribution` key with scope `contribution`.
    Contribution,
    /// A view key with scope `view`.
    View,
    /// An ACP `connector:session_id` key with a lexical workspace scope.
    Session,
    /// A canonical thread ID moved to a canonical workspace scope.
    MoveThread,
    /// `profile` for an unbound credential, or the caller's own thread ID
    /// when chat-bound, with a canonical workspace scope.
    CreateInWorkspace,
}

impl BindingShape {
    /// The scope name this shape uses. Every workspace destination shares
    /// `workspace`, so callers distinguish them by capability.
    #[must_use]
    pub const fn scope_kind(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Profile | Self::Skill | Self::ProfileScript => "profile",
            Self::Agent => "agent",
            Self::Plugin => "plugin",
            Self::Contribution => "contribution",
            Self::View => "view",
            Self::Session | Self::MoveThread | Self::CreateInWorkspace | Self::WorkspaceScript => "workspace",
        }
    }
}

/// The shapes a requestable canonical capability accepts. An empty list means
/// the capability cannot be requested. Aliases such as `subagents.read` are
/// resolved by [`requestable_capability`] before lookup.
#[must_use]
pub fn binding_shapes(capability: &str) -> &'static [BindingShape] {
    use BindingShape::{
        Agent, Contribution, CreateInWorkspace, MoveThread, Plugin, Profile, ProfileScript,
        Session, Skill, Thread, View, WorkspaceScript,
    };
    match capability {
        "threads.create" => &[CreateInWorkspace],
        "workspace.set" => &[MoveThread],
        "sessions.resolve" => &[Session],
        "skills.list" => &[Profile],
        "skills.show" | "skills.add" | "skills.edit" | "skills.enable" | "skills.disable"
        | "skills.delete" => &[Skill],
        "scripts.list" | "scripts.add" | "scripts.edit" | "scripts.remove" => {
            &[ProfileScript, WorkspaceScript]
        }
        "scripts.run" => &[WorkspaceScript],
        "mcp.connections.list" | "mcp.connections.search" | "mcp.connections.show"
        | "mcp.connections.add" | "mcp.connections.edit" | "mcp.connections.remove" => &[Profile],
        "events.subscribe" | "permissions.list" => &[Thread, Profile],
        "subagents.create" => &[Thread, Agent],
        "threads.resolve" | "threads.select" | "threads.read" | "threads.rename"
        | "threads.edit" | "threads.switch" | "threads.fork" | "threads.delete"
        | "threads.send" | "threads.stop" | "threads.compact" | "queue.list" | "queue.edit"
        | "queue.remove" | "queue.send_now" | "diff.get" | "diff.refresh" | "session.options"
        | "session.configure" | "sessions.reconnect" | "threads.subscribe" | "acp.permission" => {
            &[Thread]
        }
        "sessions.list"
        | "agents.config"
        | "agents.check"
        | "agents.install"
        | "agents.install.status"
        | "agents.install.cancel"
        | "grant.issue" => &[Agent],
        "plugins.inspect" | "plugins.install" | "plugins.configure" | "plugins.enable"
        | "plugins.disable" | "plugins.update" | "plugins.uninstall" | "plugins.health" => {
            &[Plugin]
        }
        "plugins.invoke" => &[Contribution, Plugin],
        "plugins.view.open" | "plugins.view.message" => &[View],
        "system.version"
        | "catalog.list"
        | "host.status"
        | "host.stop"
        | "threads.list"
        | "subagents.connectors"
        | "subagents.list"
        | "sessions.state"
        | "sessions.import"
        | "agents.list"
        | "agents.catalog"
        | "preferences.get"
        | "preferences.set"
        | "events.unsubscribe"
        | "permissions.pending"
        | "permissions.audit"
        | "plugins.list"
        | "plugins.views"
        | "grant.list"
        | "grant.revoke"
        | "terminal.policy"
        | "terminal.set" => &[Profile],
        _ => &[],
    }
}

/// Stable group names in catalog order.
#[must_use]
pub fn groups() -> Vec<&'static str> {
    let mut groups = Vec::new();
    for operation in operations() {
        if !groups.contains(&operation.group) {
            groups.push(operation.group);
        }
    }
    groups
}

/// Non-owner operations that an owner may include in an agent terminal
/// policy. Owner-only lifecycle, approval and grant operations never appear
/// here, so a policy cannot promote its own authority.
#[must_use]
pub fn grantable_operations() -> Vec<OperationSpec> {
    operations()
        .into_iter()
        .filter(|operation| !operation.owner_only)
        .collect()
}

/// Catalog order groups that contain at least one grantable operation.
#[must_use]
pub fn grantable_groups() -> Vec<&'static str> {
    let mut groups = Vec::new();
    for operation in grantable_operations() {
        if !groups.contains(&operation.group) {
            groups.push(operation.group);
        }
    }
    groups
}

/// Grantable operations in one group, in catalog order.
#[must_use]
pub fn grantable_group_operations(group: &str) -> Vec<OperationSpec> {
    grantable_operations()
        .into_iter()
        .filter(|operation| operation.group == group)
        .collect()
}

#[must_use]
pub fn grantable_operation(id: &str) -> Option<OperationSpec> {
    grantable_operations()
        .into_iter()
        .find(|operation| operation.id == id)
}

pub(crate) fn in_scope_auto_allowed(operation: &str) -> bool {
    matches!(
        operation,
        "threads.list"
            | "threads.resolve"
            | "sessions.resolve"
            | "threads.read"
            | "threads.send"
            | "threads.subscribe"
            | "threads.stop"
            | "subagents.create"
            | "subagents.list"
            | "subagents.connectors"
            | "subagents.read"
            | "subagents.send"
            | "subagents.stop"
            | "session.options"
            | "session.configure"
            | "permissions.list"
            | "events.subscribe"
    )
}

pub(crate) fn standing_chat_action(action: &str) -> bool {
    action != "threads.read"
        && (in_scope_auto_allowed(action) || matches!(action, "sessions.list" | "sessions.state" | "diff.get"))
}

/// Human-facing labels for the Settings policy tree.
#[must_use]
pub fn group_label(group: &str) -> &'static str {
    match group {
        "system" => "System",
        "threads" => "Chats and sessions",
        "queue" => "Queue and turns",
        "workspace" => "Workspace and diff",
        "sessions" => "Session import",
        "agents" => "Agents",
        "skills" => "Skills",
        "session" => "Live session options",
        "preferences" => "App preferences",
        "events" => "Events",
        "permissions" => "Approvals",
        "plugins" => "Plugins",
        "scripts" => "Scripts",
        "mcp" => "MCP connections",
        _ => "Other",
    }
}

/// The catalog response used by `catalog.list` and the CLI catalog command.
#[must_use]
pub fn catalog_json(group: Option<&str>) -> Value {
    let operations = operations()
        .into_iter()
        .filter(|operation| group.is_none_or(|group| operation.group == group))
        .map(|operation| {
            let requestable = requestable_capability(operation.id).is_some();
            json!({
                "id": operation.id,
                "group": operation.group,
                "summary": operation.summary,
                "params": operation.params,
                "result": operation.result,
                "async": operation.asynchronous,
                "owner_only": operation.owner_only,
                "requestable": requestable
            })
        })
        .collect::<Vec<_>>();
    json!({
        "version": API_VERSION,
        "protocol": PROTOCOL,
        "operations": operations,
        "groups": groups(),
        "errors": error_codes(),
        "events": {
            "method": "event",
            "framing": "jsonrpc-notification",
            "scopes": ["app", "threads", "selection", "session", "agents", "skills", "preferences", "import", "permissions", "diff", "plugins", "terminal", "thread:<id>"],
            "kinds": ["changed", "resync_required", "grant_revoked"],
            "non_replayable_kinds": ["grant_revoked"],
            "replay": true,
            "resync": true,
            "sequence": "monotonic per host instance",
            "queue_bound_bytes": 524288
        },
        "capabilities": {
            "async_operations": true,
            "events": true,
            "event_replay": true,
            "event_resync": true,
            "scoped_grants": true,
            "owner_authorization": true,
            "headless_host": true,
            "error_codes": true,
            "plugin_operations": true,
            "plugin_views": true,
            "mcp_bridge": true,
            "embedded_webview": false,
            "terminal_policy": true,
            "terminal_policy_ui": false,
            "chat_permission_presets": true,
            "independent_local_agents": cfg!(any(target_os = "linux", target_os = "macos")),
            "managed_agents": true,
            "skills": true
        }
    })
}

/// Stable machine-readable failures exposed through the catalog.
#[must_use]
pub fn error_codes() -> Vec<Value> {
    use crate::api::error::codes;
    vec![
        json!({ "code": codes::PARSE_ERROR, "machine": "parse_error", "summary": "The JSON-RPC frame is not valid JSON." }),
        json!({ "code": codes::INVALID_REQUEST, "machine": "invalid_request", "summary": "The JSON-RPC envelope is invalid." }),
        json!({ "code": codes::METHOD_NOT_FOUND, "machine": "method_not_found", "summary": "The operation ID is unknown." }),
        json!({ "code": codes::INVALID_PARAMS, "machine": "invalid_argument", "summary": "An argument, path, agent or value is invalid, including a malformed session listing ID or index; CLI exit 2." }),
        json!({ "code": codes::INTERNAL_ERROR, "machine": "internal_error", "summary": "The operation failed unexpectedly." }),
        json!({ "code": codes::PERMISSION_DENIED, "machine": "permission_denied", "summary": "The caller is not authorized for this operation." }),
        json!({ "code": codes::NOT_FOUND, "machine": "not_found", "summary": "The requested thread, entry, grant or approval does not exist; a well-formed session index absent from its current listing returns not_found (-32002, CLI exit 5)." }),
        json!({ "code": codes::CONFLICT, "machine": "conflict", "summary": "An expired, replaced, closed or foreign session listing ID returns conflict (-32003, CLI exit 5) with 'Session listing changed or expired. List sessions again.'; no selection or chat changes." }),
        json!({ "code": codes::UNSUPPORTED, "machine": "unsupported", "summary": "The adapter does not support the requested capability." }),
        json!({ "code": codes::INVALID_STATE, "machine": "invalid_state", "summary": "The application state does not allow the operation." }),
        json!({ "code": codes::RESYNC_REQUIRED, "machine": "resync_required", "summary": "The event stream fell behind and needs a full snapshot." }),
        json!({ "code": codes::STORE_ERROR, "machine": "store_error", "summary": "Persisted state could not be read or written." }),
        json!({ "code": codes::HOOK_DENIED, "machine": "hook_denied", "summary": "A plugin pre-action hook denied the operation." }),
        json!({ "code": codes::CAPABILITY_REVIEW, "machine": "capability_review_required", "summary": "An update adds capabilities that must be accepted." }),
        json!({ "code": codes::PERMISSION_REQUEST_PENDING, "machine": "permission_request_pending", "summary": "The requested exact scope is waiting for a user decision." }),
        json!({ "code": codes::PERMISSION_REQUEST_DENIED, "machine": "permission_request_denied", "summary": "The user denied this exact requester and scope binding." }),
        json!({ "code": codes::GRANT_REVOKED, "machine": "grant_revoked", "summary": "The exact-scope approval grant was revoked." }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_requestable_operation_declares_a_binding_shape() {
        for operation in operations() {
            match requestable_capability(operation.id) {
                Some(capability) => assert!(
                    !binding_shapes(capability).is_empty(),
                    "{} requests {capability} without a declared binding shape",
                    operation.id
                ),
                None => assert!(
                    matches!(
                        operation.id,
                        "permissions.request"
                            | "permissions.requests"
                            | "permissions.status"
                            | "permissions.approve"
                            | "permissions.deny"
                            | "permissions.resolve"
                            | "threads.unsubscribe"
                    ),
                    "{} is not requestable",
                    operation.id
                ),
            }
        }
    }

    #[test]
    fn aliases_share_their_canonical_binding_shape() {
        for (alias, canonical) in [
            ("subagents.read", "threads.read"),
            ("subagents.send", "threads.send"),
            ("subagents.stop", "threads.stop"),
            ("subagents.delete", "threads.delete"),
        ] {
            assert_eq!(requestable_capability(alias), Some(canonical));
            assert_eq!(binding_shapes(canonical), &[BindingShape::Thread]);
        }
    }

    #[test]
    fn destination_and_profile_routes_keep_their_exact_shapes() {
        assert_eq!(binding_shapes("workspace.set"), &[BindingShape::MoveThread]);
        assert_eq!(
            binding_shapes("threads.create"),
            &[BindingShape::CreateInWorkspace]
        );
        assert_eq!(binding_shapes("terminal.set"), &[BindingShape::Profile]);
        assert_eq!(binding_shapes("agents.config"), &[BindingShape::Agent]);
        assert_eq!(
            binding_shapes("plugins.invoke"),
            &[BindingShape::Contribution, BindingShape::Plugin]
        );
        assert_eq!(
            binding_shapes("events.subscribe"),
            &[BindingShape::Thread, BindingShape::Profile],
            "per-thread and profile event subscriptions are both legitimate"
        );
        assert!(binding_shapes("permissions.approve").is_empty());
        assert!(binding_shapes("not.an.operation").is_empty());
    }
}

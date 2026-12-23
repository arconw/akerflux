---
name: akerflux
description: Operate a running Akerflux desktop or headless host through the akerflux CLI. Use when a task needs Akerflux threads, transcripts, queues, workspace diffs, adapter sessions, agents, MCP connections, chat scripts, or scoped change events, especially when AKERFLUX_GRANT is present or the project contains .agents/skills/akerflux. Discover operation IDs from the live catalog instead of guessing them.
---

# Akerflux

Akerflux exposes its typed application operations through the `akerflux` CLI.
When explicitly asked to use subagents, run `akerflux skill show subagents` before creating any.
An ACP-launched agent receives a scoped terminal grant in the environment.
Use that inherited authority; never try to become the owner.

When referring to workspace code in a chat reply, use a Markdown link such as
`[src/main.rs:42](/absolute/workspace/path/src/main.rs:42)`. Akerflux opens
File Diff and highlights that one-based line. For paths containing spaces, use
angle brackets around the destination, as in
`[notes.md:7](</workspace/Project Notes/notes.md:7>)`.

Use `akerflux --json mcp list` for MCP connections available to this chat.
Use `akerflux --json mcp show ID` for a detailed description, or
`akerflux --json mcp search QUERY` when asked to find another connection.
Use `mcp add FILE`, `mcp edit ID FILE` and `mcp remove ID` for shared entries.
Global Allow all or an explicit shared MCP permission lets a chat manage active
connections and change the global switch.

Use the `projects` operation group for folder and chat configuration. The
`akerflux projects mcp FILE` and `akerflux projects skills FILE` commands
read JSON parameters with an absolute `workspace`, an `action` and an
optional `thread`. Inspect the catalog and list entries before editing.

## Start with discovery

An operation-wide terminal grant or profile allow names commands; it does not
bind an unbound credential to a chat, workspace or target. An unbound credential
therefore receives a successful empty filtered result from thread and session
lists, even when the command is allowed. The empty list means the authorized
set has no visible rows; it is not a permission denial.

Run these before acting:

```sh
akerflux --help
akerflux --json version
akerflux --json catalog
```

`version` proves the host is reachable and reports its instance. `catalog`
returns the exact operation IDs, groups, parameter schemas, result schemas,
`async` flags and `owner_only` flags. Use only IDs that appear there; do not
invent command names.

The CLI selects the host with `--profile <dir>` or `AKERFLUX_PROFILE`, falling
back to the default desktop profile. An ACP launch sets both
`AKERFLUX_PROFILE` and `AKERFLUX_ENDPOINT`; the CLI uses the profile directory.
Machine output always uses:

```sh
akerflux --json <command> [arguments]
```

With `--json`, each stdout line is one JSON value. Diagnostics go to stderr.
Do not scrape human-formatted output when the JSON form is available.

## Authority

- Keep `AKERFLUX_GRANT` private. Do not print it, write it to files or pass it
  to unrelated processes.
- Never pass `--owner`, read `owner.token`, or start a competing host.
- Grant issuance, approval resolution and MCP policy require
  the owner. If one is requestable, approval records
  permission but does not let you execute it; the owner must run it separately.
- `permissions.approve`, `permissions.deny` and `permissions.resolve` are
  owner decisions and cannot be requested.
- ACP-launched MCP inherits the same authenticated chat identity as the CLI.
  MCP uses an inherited grant regardless of caller marker and fails closed if
  the grant is missing. Never try another route to get broader authority.
- Akerflux chat Permissions apply to CLI and MCP calls. An independent local
  agent uses its local profile's agent access.
- The desktop chat controls the adapter's own mode, reasoning, permissions and
  sandbox. This CLI authority covers only Akerflux application operations.

## Common read workflow

```sh
akerflux --json threads list
akerflux --json threads resolve 3
akerflux --json threads read 3
akerflux --json queue list 3
akerflux --json workspace diff 3
akerflux --json session options 3
akerflux --json permissions list 3
```

Profile skills are listed by name and description in your prompt when enabled.
Expand a body only when needed:

```sh
akerflux --json skills list
akerflux skill show NAME
```

`skill show NAME` requires the enabled skill; disabled skills are hidden.
`akerflux skill show` and `akerflux skill show subagents` remain available
offline.

`threads list` and `threads resolve` return metadata filtered to the
authenticated chat's workspace authority. `threads resolve` takes a stable
thread ID and does not return transcript content. Session lists and state are
filtered the same way, including later pages; resolve one imported ACP session
with its full identity tuple:

```sh
akerflux --json sessions resolve opencode SESSION_ID /absolute/workspace/path
```

Resolving an ACP session returns metadata and never selects a chat. Import uses
the `listing_id` and index returned by that caller's latest `sessions.list` or
`sessions.state`; pass both as `akerflux sessions import INDEX --listing-id ID`.
Each chat credential has a separate listing, stable across CLI connections. The
owner manual picker is separate from all chat listings. A thread or session lookup outside the chat's
authority returns `permission_request_pending` before checking whether the
target exists. Thread and session metadata do not authorize a transcript read;
`threads read` passes the separate transcript gate and returns the transcript,
queue, anchors, session configuration, permission request and diff snapshot.
Use the stable IDs and exact session tuple from visible metadata, not display
titles or row positions.

## Permitted mutation workflow

Check the catalog for the exact ID, then call it with explicit arguments:

```sh
akerflux --json threads rename 3 "New title"
akerflux --json threads send 3 "Summarize the failing tests"
akerflux --json queue edit 3 1 "Updated queued prompt"
akerflux --json workspace set 3 /absolute/path/to/project
akerflux --json threads select 3
```

`threads send` starts a turn or appends to the queue and returns `status` and
the updated thread. Mutations are durable and visible to the desktop at once.

For an addressed peer message, use the same command with the recipient's
authorized thread ID:

```sh
akerflux --json threads send THREAD_ID "Please review the failing test"
```

The host checks workspace authority and the exact `threads.send` target. A
pending request stores no text and enqueues nothing; wait for the owner, then
retry the command explicitly. An accepted peer result contains `status`
(`started` or `queued`), `queue_entry`, `peer_message_id`, and only
`thread.id`. It grants no transcript access. Read the outgoing receipt through
your own authorized `threads read`; the recipient transcript stays behind its
separate read gate. Busy recipients receive the message in FIFO order. Add `--replace` after the
text to drop your own messages still queued there; `replaced` lists them. Stop
drops undelivered peer entries and preserves the existing user-message
handoff; deletion drops remaining entries. Receipts settle as delivered or
dropped, and host notices are transcript records that never start turns.

The owner may set a sender connector's `peer_send` mode with
`akerflux --json --owner agents config CONNECTOR_ID --peer-send default|approval|deny`.
An exact grant wins. `default` uses workspace authority and chat rules,
`approval` requests each uncovered send, and `deny` returns a
rule-naming error. A per-pair burst is limited to five accepted sends in 60
seconds; loop or stopped-recipient rejections include a reason and create no
receipt. A direct owned-child `subagents send` remains explicit delegation;
peer messages never auto-forward a child reply.

## Async work and events

When the catalog marks an operation `async`, the immediate result may only say
that work started. Follow progress with a bounded poll or an event stream.

Bounded polling:

1. For ACP sessions, start one `sessions list` call, then poll `sessions
   state` until `loading` is false. Repeating `sessions list` for the same
   connector joins an active bounded scan without restarting it; use the
   read-only state operation to check its progress. Other work can read its
   current state once with `threads read`, `queue list` or `sessions state`.
   Keep the returned listing ID with every displayed row index. Another
   caller's list, refresh or import does not replace your listing.
2. Wait between checks. Do not spin in a tight loop.
3. Stop when the thread is `idle` or no longer `running`, the queue drains, the
   requested import appears, or the task times out.
4. Report the final state and any error from the operation result.

Event stream:

```sh
akerflux --json events watch --scope thread:3 --last-seq 0
```

Use the current `seq` and `instance` from `version`/`events.subscribe` when
resuming. If a subscription returns `"resync": true`, use its `state` snapshot,
discard stale assumptions and restart from the returned sequence. Run a
blocking watch with a bounded timeout and close it when the task finishes.

## Chat scripts

Akerflux stores named multiline shell commands in global profile scope or an
exact canonical folder scope. Each command requires the matching script
permission. A chat may need approval for the specific target:

```sh
akerflux --json scripts list
akerflux --json scripts list --folder /absolute/canonical/workspace
akerflux --json scripts add --name build --scope global --command "cargo build"
akerflux --json scripts add --name test --scope folder --folder /abs/workspace --command "cargo test"
akerflux --json scripts edit build --command "cargo fmt"
akerflux --json scripts remove build
akerflux --json scripts run test --folder /abs/workspace
```

Folder paths must be canonical absolute directories. Names are unique
case-insensitively per scope; an ambiguous name across global and folder scope
needs `--scope`. `scripts.run` sends the stored command verbatim plus a newline
to the desktop terminal for the canonical workspace. A headless host or build
without a writable desktop terminal returns `invalid_state`; do not expect or
start another shell.

## Permission and failure handling

For an unbound terminal credential, an explicit threads.read, threads.resolve
or sessions.resolve allow still requires exact target approval. The request is
bound to the authenticated credential and has owning_thread: null; approval
does not reveal other rows or replace the separate transcript gate. After the
owner decides, retry the same exact target. The same authority filter applies
to list results, targeted metadata resolution and event resync snapshots.

Global import agent, revision and seq fields are synchronization metadata and
do not grant row access. Visible summaries may include message counts and
active_turn; transcript and other protected content remain behind their
separate gates.

When importing, submit the exact `listing_id` and index together. The ID is
generation-bound; if the listing was replaced, closed, expired, or belongs to
another caller, retry listing and polling, then use the new ID. The CLI reports
that case as `conflict` (-32003, exit 5) with `Session listing changed or
expired. List sessions again.` and does not change selection or chats. A
well-formed index absent from the current view is `not_found` (-32002, exit 5);
malformed ID or index arguments are `invalid_argument` (-32602, exit 2).

An approved session lookup is bound durably in `approvals.json` to the exact
connector, session ID, canonical workspace and metadata row observed at the
owner's decision. Other callers' listing activity does not affect that binding.
A missing or unresolvable selector returns `not_found` without invalidating a
resolved grant; a verified retarget invalidates it and needs a fresh approval.

For any requestable capability, an operation requiring approval returns
`permission_request_pending` with a `request_id` and no protected result. Wait
for the owner to decide, then retry the same operation. A matching approval
grant allows that exact capability, target and scope unless a chat rule blocks
it. An approved owner-only operation still returns `permission_denied`
with a message that the owner must execute it separately.

Use `akerflux --json permissions requests` to list requests for this chat and
`akerflux --json permissions status REQUEST_ID` to inspect a known request. An
implicit retry after denial returns `permission_request_denied`; after
revocation it returns `grant_revoked`. These outcomes are final unless an
explicit `permissions request` reopens the denied or revoked binding with a
new request ID:

```sh
akerflux --json permissions request --capability threads.read --target 3 --scope thread --reason "Read thread 3"
```

MCP policy controls tool discovery only. A supported operation called
directly through MCP still reaches the host evaluator and may return
`permission_request_pending`; `mcp policy` shows the resolved exposed tools.
Import-listing events and resync state are filtered to the authenticated
caller, just like list and state responses.
The catalog reports which operations are requestable and owner-only.

Stable failures look like:

```json
{"error":{"code":"permission_denied","message":"permission denied"}}
```

Exit status `4` covers permission denials and approval requests. Exit `2` is an
argument or usage error, `3` is a host startup or transport failure, and `5` is an
operation failure. A missing standing grant is generic; explicit configured
policy denials name the rule. Report the decision and wait for the owner. Do
not retry with owner credentials.

Exit `3` is a host startup or transport failure, not an authorization result. It
covers a failed initial connection or an interrupted event stream. The socket
codes below describe the initial connection:

- `host_unavailable`: the selected socket is missing or refused. Check the
  selected profile and host, then ask the operator to check them.
- `host_access_denied`: the operating system denied access to the endpoint
  (for example `os error 13`). The host may still be running. Report the
  endpoint and the OS error to the operator, and stay in your current
  authorization context.
- `host_connection_failed`: any other initial connection failure. Report the
  endpoint and the OS error to the operator.

Exit `3` alone does not establish that the host is stopped. Locally generated
connection and stream-read failures carry no `rpc_code`. `permission_denied` with
exit `4` can come from a local guard that rejects `--owner` before any
connection, a credential failure while reading the owner token, or a host
authorization decision. A permission denial
alone does not show whether the command reached the host. Never pass `--owner`,
read `owner.token`, start a host or change socket permissions to work around a
transport failure, and never retry with owner authority. Do not start a host
yourself from an agent context.

## Installing this skill

Install the bundled skill into a project so OpenCode or Codex can discover it:

```sh
akerflux skill install /path/to/project
```

This writes `/path/to/project/.agents/skills/akerflux/SKILL.md`. Both OpenCode
and Codex discover project skills under `.agents/skills`. Re-run with `--force`
to refresh an existing copy. `akerflux skill show` prints the bundled content.

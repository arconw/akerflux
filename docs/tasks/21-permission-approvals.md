# 21 Permission approvals

**Status** approval lifecycle and backend entry points implemented. See [issue #19](https://github.com/arconw/akerflux/issues/19).

## Lifecycle and entry points

CLI calls, ACP tools, chat operations, and MCP tools reach the same host evaluator and profile-local approval store. ACP-launched MCP inherits the authenticated chat credential; it never authenticates as the profile owner. A blocked request is keyed by authenticated requester, capability, target, and scope. Chat requests also bind the owning chat; a standalone terminal-grant requester binds to that grant identity. Reason text is audited but does not split a request.

The host reuses one pending request for a binding. Only the owner can approve or deny; approval creates an exact-scope grant and does not transfer owner identity. Approval and adapter permission decisions (`permissions.approve`, `permissions.deny`, and `permissions.resolve`) are never requestable by agents. A grant allows the requested operation on retry, except other owner-only operations, which remain blocked with an owner-action-required denial so the owner can execute them separately. Revocation takes effect immediately. Deleting a target thread invalidates active grants bound to that thread. A live-session grant also ends when its chat's effective session changes (see [Live sessions](#live-sessions)).

Request, decision, grant, revocation, and invalidation records persist in `<profile>/approvals.json` with timestamped audit events. An implicit retry after denial or revocation returns the settled error. An explicit `permissions request` reopens a denied or revoked binding with a new request ID and preserves the old record. Revoking an active grant that does not pair with its request (`invalid_state`) changes no record and leaves the grant's valid request untouched.

An explicit terminal profile allow entry can authorize the listed non-owner operation; an omitted entry is requestable. An exact approval grant also satisfies the operation despite a profile allowlist miss. MCP uses an inherited grant whenever one is present regardless of caller marker; without a grant it fails closed unless the operator explicitly starts it with `--owner`. MCP policy controls tool and resource discovery only: listed operations are sent to the host evaluator, and a supported operation called directly outside the list is also sent to the host. `mcp policy` prints the resolved operation list. Terminal policy reports the profile's default-deny entries; the operation catalog marks requestability and owner-only status. Workspace authority, transcript access, terminal grants, and owner identity remain separate gates.

## Native ACP tool permissions

A native ACP `session/request_permission` prompt is stored as an `acp.permission` request bound to the owning chat, its thread scope, the exact live adapter session and turn, the worker request, and the adapter's trusted offered choices. The public request names the agent/connector requester and the tool title as its reason; the private adapter binding stays out of public request, grant, and audit payloads. Existing `permissions.list` and `permissions.resolve` remain compatible, and adapter prompts include the shared `request_id`.

Only a live matching adapter request can be decided. Owner CLI `permissions.approve` selects `allow_once`. `permissions.deny` selects `reject_once` when offered and otherwise cancels the ACP request. A persistent adapter choice requires an explicit selection. Approval creates the normal request, grant, and audit records. Denial creates no grant. Duplicate decisions return `conflict`. A stale record after disconnect or restart stays readable in the store and audit, and a decision returns `invalid_state` without answering an adapter. A storage failure sends no adapter decision. An approved native grant applies to the exact request.

## Error contract

| Condition | JSON-RPC code | CLI exit |
| --- | --- | --- |
| Approval pending (`permission_request_pending`, includes `request_id`, no content) | `-32011` | `4` |
| Denied request (`permission_request_denied`) | `-32012` | `4` |
| Revoked grant (`grant_revoked`) | `-32013` | `4` |
| Permission denied (`permission_denied`); missing standing authority is generic, while an explicit policy denial names its rule | `-32001` | `4` |
| Invalid scope or arguments (`invalid_argument`) | `-32602` | `2` |
| Settled decision (`conflict`) | `-32003` | `5` |
| Missing target after approval (`not_found`) | `-32002` | `5` |

## Binding shapes

Each requestable capability declares the target and scope shapes it accepts (`binding_shapes` in `src/api/catalog.rs`). Explicit requests, implicit requests, pending decisions and grant matching all check the same shape. Aliases use their canonical capability.

| Shape | Target | Scope | Routes |
| --- | --- | --- | --- |
| Thread | canonical thread ID | `thread` | thread, queue, diff and session-option routes; `subagents.create` (chat-bound) |
| Profile | `profile` | `profile` | `terminal.set` and profile-wide reads, including `threads.list` |
| Agent | connector or caller key | `agent` | `agents.*` connector routes, `sessions.list`, `grant.issue`; `subagents.create` (unbound) |
| Plugin | plugin ID or source | `plugin` | `plugins.*` lifecycle |
| Contribution | `plugin:contribution` | `contribution` | `plugins.invoke` |
| View | view key | `view` | `plugins.view.*` |
| Session | `connector:session_id` | lexical `workspace:` path | `sessions.resolve` |
| Move | canonical thread ID | canonical `workspace:` path | `workspace.set` |
| Create | `profile` when unbound, caller thread ID when chat-bound | canonical `workspace:` path | `threads.create` |

`events.subscribe` accepts the thread or profile shape, and `permissions.list` accepts the thread or profile shape. A route with no declared shape cannot be requested.

- An unbound `threads.create` needs an exact destination decision even when a terminal grant or the profile allowlist names it.
- `threads.create` checks its connector before any implicit request is recorded, on every call. A malformed ID returns `invalid_argument`; an unavailable connector returns `invalid_state`. Neither creates a request, grant, audit event or chat change.
- `workspace.set` binds the thread it names. A grant for one thread and path covers neither another thread nor the same thread at another path.
- A symlink destination is resolved once per dispatch. Scope, ancestry and the mutation all use that canonical path. If the alias later resolves elsewhere, the retry needs a new binding.
- Move and create destinations must be existing canonical directories for explicit requests and pending decisions. A regular file, or a missing path, returns `invalid_argument`. A pending record whose directory is now missing or a file stays readable, but neither approval nor denial changes it. A settled record still returns `conflict` first. Session discovery keeps its lexical destination.
- A decision validates its pending binding with the same rules as request creation, after the settled check. An under-bound pending record cannot be approved or denied into authority.
- Stored records load with their historical shape, including a destination that no longer exists. A record authorizes only when it matches a current binding exactly, so historical under-bound grants stay inert.

## Live sessions

`session.options`, `session.configure` and `sessions.reconnect` bind an exact grant to the chat's effective ACP session at the owner's decision: the active segment, its connector, the adapter session ID and a per-segment binding counter. The public scope stays `thread`. The identity is stored privately with the approval and never appears in request, grant or audit payloads.

- The identity survives worker restarts, turn generations, option updates, temporary worker unavailability and reopening the same bound session after a restart. It ends on a switch to another segment, a confirmed unbinding, or any replacement, including one that reuses the adapter's session ID.
- Confirmed unbinding includes startup discarding a bound session that never completed a turn, because the adapter cannot reopen it. Connecting or prompting a live unturned session only marks a pending replacement: the bound identity stays effective through a failed or deferred worker launch, and ends when the new session becomes ready, even if the adapter repeats the same session ID.
- When the identity ends, each active grant bound to it becomes `invalidated` with `ended_at` and one `invalidated` audit event (actor `system:session_binding_changed`). This runs after each controller update and before each API call, so owner status and audit show it before any retry. The retry then creates or reuses one pending request for the replacement. The chat records the change before any grant ends, so a restart never finds an invalidation for a session the chat still holds.
- A live-session request may pend while its target is unbound or absent. Such a target gets the same response as a hidden one. Approving it while the chat has no bound session returns `invalid_state` and leaves the request pending. Denial settles it.
- An unbound terminal credential's broad allow never authorizes these routes. A bound chat may use its explicit profile entry; an in-scope auto-allowed route also keeps its profile allow.
- An active live-session grant without a captured identity, written before this rule, ends on settlement and never attaches to a session.
- An approved record authorizes only when its request and grant agree on state, IDs, requester, capability, target, scope and back-links. Any other approved record stays readable for audit and returns `permission_denied`. A grant row without its request stays readable and authorizes nothing.
- If the chat write that records a session change fails, the affected grant fails closed with `store_error`. The chat still holds its original session, so a restart keeps the grant with no invalidation. If the approval write fails after the chat write commits, the grant fails closed with `store_error` until a later settlement succeeds. A restart then settles it once.
- Settlement ends only verified request and grant pairs. A contradictory or mismatched row stays unchanged and fences nothing.
- The owner's first approval of a live-session request writes the chat before the grant. If that write fails, the call returns `store_error` and the request stays pending with no grant or audit event. Retrying the same decision creates one grant.
- Deleting a chat ends only the verified grants of that chat. Damaged rows for it stay unchanged, never hold the deletion journal open, and never invalidate.

## Out of scope

- GUI approval flow; it is design-gated.
- Chat authority policy itself, tracked by [#17](https://github.com/arconw/akerflux/issues/17); approvals do not widen that separate gate.

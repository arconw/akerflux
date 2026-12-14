# 21 Permission approvals

**Status** approval lifecycle and backend entry points implemented. See [issue #19](https://github.com/arconw/akerflux/issues/19).

## Lifecycle and entry points

CLI calls, ACP tools, chat operations, and MCP tools reach the same host evaluator and profile-local approval store. ACP-launched MCP inherits the authenticated chat credential; it never authenticates as the profile owner. A blocked request is keyed by authenticated requester, capability, target, and scope. Chat requests also bind the owning chat; a standalone terminal-grant requester binds to that grant identity. Reason text is audited but does not split a request.

The host reuses one pending request for a binding. Only the owner can approve or deny; approval creates an exact-scope grant and does not transfer owner identity. Approval and adapter permission decisions (`permissions.approve`, `permissions.deny`, and `permissions.resolve`) are never requestable by agents. A grant allows the requested operation on retry, except other owner-only operations, which remain blocked with an owner-action-required denial so the owner can execute them separately. Revocation takes effect immediately. Deleting a target thread invalidates active grants bound to that thread.

Request, decision, grant, revocation, and invalidation records persist in `<profile>/approvals.json` with timestamped audit events. An implicit retry after denial or revocation returns the settled error. An explicit `permissions request` reopens a denied or revoked binding with a new request ID and preserves the old record.

An explicit terminal profile allow entry can authorize the listed non-owner operation; an omitted entry is requestable. An exact approval grant also satisfies the operation despite a profile allowlist miss. MCP uses an inherited grant whenever one is present regardless of caller marker; without a grant it fails closed unless the operator explicitly starts it with `--owner`. MCP policy controls tool and resource discovery only: listed operations are sent to the host evaluator, and a supported operation called directly outside the list is also sent to the host. `mcp policy` prints the resolved operation list. Terminal policy reports the profile's default-deny entries; the operation catalog marks requestability and owner-only status. Workspace authority, transcript access, terminal grants, and owner identity remain separate gates.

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

## Out of scope

- GUI approval flow; it is design-gated.
- Chat authority policy itself, tracked by [#17](https://github.com/arconw/akerflux/issues/17); approvals do not widen that separate gate.

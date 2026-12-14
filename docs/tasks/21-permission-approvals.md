# 21 Permission approvals

**Status** approval lifecycle implemented. See [issue #19](https://github.com/arconw/akerflux/issues/19).

## Lifecycle

A blocked agent `threads.read` creates or reuses one request keyed by owning chat, authenticated requester, capability, target, and scope. The reason is recorded but does not split requests. Only the owner can approve or deny, and the requester cannot approve its own request. Approval creates a grant for that exact capability, target, and scope; revocation takes effect immediately.

Deleting a target thread invalidates every active grant bound to it. Timestamped request, decision, revocation, and invalidation events are audited. Requests, grants, and audit records persist across restarts in `<profile>/approvals.json`.

An implicit retry reuses a denial or revoked binding and returns its settled error. An explicit `permissions request` for a denied or revoked binding creates a new request ID and leaves the earlier record intact. An explicit profile allow entry for `threads.read` skips the prompt; an absent allowlist or one that omits it requires approval.

## Error contract

| Condition | JSON-RPC code | CLI exit |
| --- | --- | --- |
| Approval pending (`permission_request_pending`, includes `request_id`, no content) | `-32011` | `4` |
| Denied request (`permission_request_denied`) | `-32012` | `4` |
| Revoked grant (`grant_revoked`) | `-32013` | `4` |
| Permission denied (`permission_denied`); no standing grant is generic, while a profile allowlist miss names its rule | `-32001` | `4` |
| Invalid scope or arguments (`invalid_argument`) | `-32602` | `2` |
| Settled decision (`conflict`) | `-32003` | `5` |
| Missing target after approval (`not_found`) | `-32002` | `5` |

## Out of scope

- GUI approval flow; it is design-gated.
- Requestability for every capability and requests for owner-only operations; these belong to the entry-points task.
- Chat authority, tracked by [#17](https://github.com/arconw/akerflux/issues/17).

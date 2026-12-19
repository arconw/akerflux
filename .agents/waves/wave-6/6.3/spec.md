# Wave 6.3 — Grant lifetime and settled decisions

Start from the accepted Wave 6.2 working tree at HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740` and tracked diff SHA-256 `061144387b87f610f966d1969acdbfc601b6734064bbc110ceed7764e5c9509f`, before the Wave 6.3 design build. Keep the uncommitted accepted product and tests. [#19](https://github.com/arconw/akerflux/issues/19) · [#17](https://github.com/arconw/akerflux/issues/17) · [Wave 6.2 acceptance](../6.2/verdict.md#final-acceptance) · [Design](../../../../design/src/pages/issues/issue-19-approval-surface.html)

The Wave 6.3 test baseline after the design build is tracked diff SHA-256 `459f1f6766fd4e01c04e02b8d09f364c232f4c64ae1016ec2774a65e771ec2f8`. The only expected changes to Wave 6.2 test behavior are the ordinary revoked-read standing controls identified in the briefs.

## Live session approval

- **6.3a.** Exact grants for `session.options`, `session.configure`, and `sessions.reconnect` carry the target chat's effective ACP session identity at the owner's approval. Keep the public thread ID target and `thread` scope. The persisted private binding distinguishes the active segment, connector, adapter session ID, and a replacement of the same tuple within a segment. Preserve identity on reload and reopening of the same bound session. Worker restarts, turn generations, option updates, and temporary worker unavailability alone preserve it. An unrelated segment, confirmed unbinding, or replacement of the effective session ends the old identity. A failed or still-preparing connector switch preserves the existing binding until the replacement takes effect.
- **6.3b.** A request may pend while the target is unbound or absent, with the same agent-visible response as a hidden target. The owner can deny it. Approving a pending live-session request when it has no bound session returns `invalid_state` with the request unchanged. The owner can approve it once a session is bound. Settled decisions still return `conflict`. Old live-session grants missing the private binding stay readable and cannot be attached to a session on first use. End a legacy active grant through the same invalidation lifecycle and require fresh approval when standing authority is absent.
- **6.3c.** At an effective session change, end the affected active grants with `invalidated`, `ended_at`, and one audit event per grant. Owner status and audit must expose the result even before an agent retries. Any subsequent call checks the current binding before reading config, enqueueing an adapter command, or reopening a session. An uncovered call creates or reuses one fresh request ID for the replacement. Restart preserves the old grant and its audit history, and an earlier identity never becomes usable again after a committed replacement. After approval of the fresh request, an explicit retry can proceed. Thread-lifetime grants such as `threads.read`, `threads.send`, and queue controls keep their existing thread scope. `sessions.resolve` keeps its Wave 5 observed-row pinning, lexical selector, and metadata disclosure rules.
- **6.3d.** Make the current binding authoritative across controller updates, desktop actions, host routes, and host restart. When chat and approval storage can commit separately, fail closed for the affected binding before publishing authority. A missing durable binding or failed invalidation gives the affected call `store_error`, with no new request, protected response or adapter side effect. Retry settlement and reconcile on startup. A durable replacement whose audit write was interrupted must still fence the old grant and settle it exactly once. An abandoned replacement whose original binding is still authoritative must preserve that original grant. Preserve the existing recoverable target-deletion fence and avoid blocking unrelated grants on a settlement error.

## Common decision order

Apply the order to normal invocation after authenticating the caller and validating the public binding. Preserve separate action, transcript, target, connector, and owner gates. Inspect target existence only after the appropriate authorization. Chat scope and valid explicit policy can supply standing access where the route allows it. An unbound terminal credential's broad allow supplies no target authority for the live-session routes or the accepted exact target routes. An absent profile allowlist supplies no explicit grant.

| State for the exact binding | Invocation result |
| --- | --- |
| Affected deletion or session settlement failed | Return `store_error` and preserve the pending settlement. |
| Internally inconsistent approval state | Return `permission_denied` and preserve the history. |
| Valid active exact grant | Satisfy this gate, subject to all remaining gates. |
| Independently sufficient standing authority | Satisfy this gate. A pending, denied, revoked, or invalidated record remains unchanged. |
| Pending, denied, or revoked and uncovered | Return `permission_request_pending`, `permission_request_denied`, or `grant_revoked` with the existing IDs. |
| No record or an invalidated grant and uncovered | Create or reuse one pending request. |

The dependent transcript gate uses the accepted Wave 6.2 standing requirements as its independent authority. With sufficient standing transcript authority it can now proceed past revoked history, like the direct evaluator. A missing or malformed historical grant still fails closed. For addressed peer send, retain the accepted Wave 5 B1 settled denial and revocation precedence, including after default standing access returns. Leave scope and guard behavior for metadata, projection, event resync, owner-only execution, and the accepted peer queue rules in force. `permissions.status` continues to report recorded outcomes. Deliberate `permissions.request` reopening retains its explicit behavior for denied and revoked records.

## Persisted record integrity

**6.3e.** An active grant used as authority must be linked in both directions to its approved request. Request status, grant status, IDs, requester, capability, target and scope must agree, the binding must have a current valid shape, and a session-bound grant must also have a valid current private binding. Use the current matching request and guard all consumers of active state. A standalone grant row, an approved row without its matching grant, and `Approved` with missing grant state and a contradictory active row remain readable for audit. They confer no authority and implicit invocation leaves them unchanged. Continue to load structurally valid legacy records and keep the accepted `Approved` with no grant denial. Settling one inconsistent binding must leave unrelated valid grants usable. The legacy live-session approval in 6.3b is a historically valid request/grant pair with an absent private binding and follows its defined invalidation path.

```mermaid
flowchart LR
    Change[Session binding changes] --> Fence[Fence previous identity]
    Fence --> Durable[Persist invalidation and audit]
    Durable --> Retry[Evaluate retry against current binding]
    Retry -->|Uncovered| Pending[Request a new exact decision]
    Retry -->|Authorized| Execute[Run after remaining gates]
```

Wave 6.4 owns the default in-scope allow for `session.configure`. Wave 7 owns native ACP permission integration and the shared approval GUI. [Remaining work](../../wave-5/plan.md)

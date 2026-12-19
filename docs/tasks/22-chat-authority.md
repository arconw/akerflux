# 22 Chat authority

**Status** backend implemented. See [issue #17](https://github.com/arconw/akerflux/issues/17).

## Authority

Every ACP chat credential is bound to the authenticated chat that launched it, including subchats. Parent links do not grant access. Workspace checks canonicalize absolute paths and use component-wise ancestry, so symlinks resolve and a path prefix such as `/work/repo2` is not a descendant of `/work/repo`.

| Caller kind | Target kind | Same directory | Strict descendant | Sibling | Ancestor | Parent-linked child |
| --- | --- | --- | --- | --- | --- | --- |
| Top-level chat | Top-level chat | Self only; another top-level chat needs approval | Allowed | Approval | Approval | A link adds no access |
| Top-level chat | Subchat | Allowed, linked or unlinked | Allowed | Approval | Approval | A link adds no access |
| Subchat | Top-level chat | Self only | Allowed | Approval | Approval | A link adds no access |
| Subchat | Subchat | Self only | Allowed | Approval | Approval | A link adds no access |

Parent links establish no authority. A top-level chat may control a same-directory subchat whether or not it is linked to that chat; a subchat does not gain same-directory access to another chat. All other access follows canonical workspace ancestry and exact approvals.

An approval binds the requesting chat and agent identity, canonical capability, target thread, and scope. Ordinary target access uses `thread`; destination effects use `workspace:<canonical absolute path>`. The latter applies to `threads.create` and `workspace.set`, so approval for one destination cannot authorize another. Workspace scopes must name an existing canonical absolute directory; missing, regular-file and relative destinations are rejected, and route inputs are canonicalized before scope creation and storage.

In-scope access without a prompt is limited to metadata lists, transcript reads that pass the separate transcript gate, messaging, stop/cancel, session options, status reads, scoped events, and `subagents.create`. Top-level `threads.create`, rename, edit, fork, delete, workspace changes, queue changes, reconnect, switch/select, and subagent deletion still require approval when in scope. The profile allowlist is checked before an in-scope automatic path; a missed allowlist entry creates an approval request for an approvable capability. An exact approval can satisfy that request, but cannot bypass out-of-scope authority or the transcript and owner gates. Thread and subagent lists expose metadata only, including queue counts without queue text. Subchat and agent-created callers use the same authority path as other chats; `subagents.list` and `subagents.connectors` have no caller-type denial, and the profile allowlist still applies. In-scope `subagents.create` auto-allows only when the profile permits it. A subchat's fixed depth limit returns `invalid_state` without an approval request, while an agent-created top-level chat may create children in its own workspace authority. The CLI `subagents wait` uses per-thread `events.subscribe` authority, including its profile allowlist check; an unauthorized-only subscription returns its approval error.

`queue.send_now` keeps the transcript gate because it acts on previously queued text the caller did not supply in that call. `threads.send` uses text supplied by the caller in the current request, so it remains eligible for in-scope automatic access.

## Content routes

`queue.list`, `queue.edit`, `queue.remove`, `queue.send_now`, `diff.get`, `diff.refresh` and `threads.fork` run two gates in this order, for chat callers and unbound terminal credentials alike:

1. **Action.** The operation on the exact target chat, using the caller's chat authority. An unbound credential has no workspace authority, so a capability-wide profile or terminal allow still needs an exact action approval for the target.
2. **Transcript.** `threads.read` for the same target and requester. An in-scope chat may use an explicit `threads.read` profile entry, or its manual read grant while the profile permits `threads.read`. Every other caller, including an out-of-scope chat and an unbound credential, needs an exact `threads.read` approval. Standing read authority satisfies this gate even after an exact read grant was revoked, and the revoked record stays unchanged. Without standing authority, a revoked exact read grant blocks this gate. An approved `threads.read` record with no grant state is a settled denial on both the direct and content routes, with or without standing authority; it neither authorizes nor opens a new request.

An uncovered gate creates or reuses one pending request with `scope: "thread"`. A missing target gets the same result as a hidden one. Before both gates pass, no response contains protected content, entry or anchor existence, queue change, cancelled turn, scheduled diff job or fork. Action and read approvals are independent: neither satisfies the other.

`workspace.set` is not a content route, but a non-owner success returns `diff: null`. Agents read the protected snapshot with `diff.get` after its gates. Owner responses are unchanged.

## Policy precedence

Owner-only operations remain owner-only. `Caller::Parent` chat-control routes check the profile allowlist before any in-scope automatic access; an exact approval grant can override an allowlist miss for its binding. Standing authority satisfies a gate before a pending, denied or revoked record, and that record is left unchanged. The addressed peer-send settlement order is unchanged. The transcript gate follows [Content routes](#content-routes) and neither a profile allow nor a manual read grant widens it beyond the chat's scope. Neither one widens workspace authority. Terminal-grant checks for `Caller::Agent` are unchanged outside content routes. Agent-created chats use their own chat credential and receive workspace rules for their chat type, without inheriting the creating chat's approvals or authority. A top-level same-directory caller stopping another chat's subagent remains the issuer; the notice is attributed to the agent (“Stopped by agent”), not to the child owner.

## Out of scope

- GUI changes; these remain design-gated.
- Changes to the terminal authority model or owner-only operations.

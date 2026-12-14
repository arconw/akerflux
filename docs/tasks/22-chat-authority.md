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

An approval binds the requesting chat and agent identity, canonical capability, target thread, and scope. Ordinary target access uses `thread`; destination effects use `workspace:<canonical absolute path>`. The latter applies to `threads.create` and `workspace.set`, so approval for one destination cannot authorize another. Workspace scopes must name an existing canonical absolute path; missing and relative destinations are rejected, and route inputs are canonicalized before scope creation and storage.

In-scope access without a prompt is limited to metadata lists, transcript reads that pass the separate transcript gate, messaging, stop/cancel, session options, status reads, scoped events, and `subagents.create`. Top-level `threads.create`, rename, edit, fork, delete, workspace changes, queue changes, reconnect, switch/select, and subagent deletion still require approval when in scope. The profile allowlist is checked before an in-scope automatic path; a missed allowlist entry creates an approval request for an approvable capability. An exact approval can satisfy that request, but cannot bypass out-of-scope authority or the transcript and owner gates. Thread and subagent lists expose metadata only, including queue counts without queue text. Subchat and agent-created callers use the same authority path as other chats; `subagents.list` and `subagents.connectors` have no caller-type denial, and the profile allowlist still applies. In-scope `subagents.create` auto-allows only when the profile permits it. A subchat's fixed depth limit returns `invalid_state` without an approval request, while an agent-created top-level chat may create children in its own workspace authority. The CLI `subagents wait` uses per-thread `events.subscribe` authority, including its profile allowlist check; an unauthorized-only subscription returns its approval error.

`queue.send_now` keeps the transcript gate because it acts on previously queued text the caller did not supply in that call. `threads.send` uses text supplied by the caller in the current request, so it remains eligible for in-scope automatic access.

## Policy precedence

Owner-only operations remain owner-only. `Caller::Parent` chat-control routes check the profile allowlist before any in-scope automatic access; an exact approval grant can override an allowlist miss for its binding. A profile allow or manual read grant can satisfy the separate transcript gate, and a `threads.read` approval can satisfy it after approval. Neither one widens workspace authority. Ordinary terminal-grant checks for `Caller::Agent` are unchanged. Agent-created chats use their own chat credential and receive workspace rules for their chat type, without inheriting the creating chat's approvals or authority. A top-level same-directory caller stopping another chat's subagent remains the issuer; the notice is attributed to the agent (“Stopped by agent”), not to the child owner.

## Out of scope

- GUI changes; these remain design-gated.
- Changes to the terminal authority model or owner-only operations.

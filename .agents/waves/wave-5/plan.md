# Carry-over plan from the Wave 3–4 audit

## Order and commit boundaries

1. **Wave 5 A:** Complete the four #8 discovery checks already in the [fix list](verdict.md), then collect a delta review and independent results on the same complete frozen revision. Wave 5 B remains the separate #7 peer-send work.
2. **Wave 6:** Land exact approval binding, target and content gates, and grant invalidation first. Then complete #17's default controls and #14's Stop attribution and bulk authority. This changes the earlier Wave 6 plan by moving the approval GUI to Wave 7. The audit found authorization gaps and a second native ACP lifecycle. A GUI built against either incomplete lifecycle would expose inconsistent decisions and audit records.
3. **Wave 7:** Finish native ACP and MCP entry points, then implement the shared #19/#17 approval GUI against the approved design. Close #19 and #17 only when their backend and GUI criteria pass.
4. **Wave 8:** Deliver #13 child interaction backend, then its approved UI. Reuse the trusted origin from Wave 5 B. Land #7's approved peer message and queue presentation in 8.4 and close #7 after UI acceptance.
5. **Wave 9:** Deliver #16 script storage and CRUD, then authorized terminal execution, then the UI after the design gate is satisfied.

**Wave 5 A commit boundary.** Include only #8 discovery and read behavior, the unbound targeted read/resolve model needed by A, and the scoped discovery snapshot regression. Exclude #7 peer send, the generalized approval registry, mutation and queue authorization changes, live-session grant invalidation beyond session lookup, native ACP and MCP integration, #14 Stop changes, all approval GUI, #13, and #16. Keep unrelated formatting out. Ship the task and skill updates with each wave. The git manager stages product changes and tests according to the accepted scope. Wave records stay separate.

## Gap register

Every inconsistency in the [Wave 3–4 audit](audit-3-4.md) is committed work. Land each fix in its assigned wave and in the order below. A **non-blocking** gap can remain open when its parent issue closes and still must land in its assigned wave. Review the fix and record its verification in the wave report before marking the gap delivered.

### [#19 Permission approvals][19]

| Gap | Closure | Wave |
|---|---|---|
| Capability-specific scope and target validation, including exact `workspace.set` target and destination | Blocking | 6.1 |
| Revoked-history precedence and invalidation on a changed live-session binding | Blocking | 6.3 |
| Requestable catalogue entries whose approved route still refuses a valid caller | Blocking | 7.1 |
| Rejection by an internal approval boundary is reported as a user-configured rule | Blocking | 7.1 |
| Native ACP tool requests use a separate transient lifecycle | Blocking | 7.2 |
| MCP cached tool names and resource responses lose route or request metadata | Blocking | 7.1 |
| Shared owner prompt, decision, grant, audit and policy GUI | Blocking | 7.3, shared with #17 |
| Document settled-state precedence, configured-rule naming, and explicit allow versus an absent allowlist | Non-blocking | 6.1–6.3 docs |
| Decision-request exit-code refinement, additional fail-closed and binding-precedence tests, catalog naming follow-up, and clone-per-mutation cost | Non-blocking | 7, after entry-point blockers |

### [#17 Chat authority][17]

| Gap | Closure | Wave |
|---|---|---|
| Generic terminal routes bypass the separate transcript gate on content and queue actions | Blocking | 6.2 |
| `session.configure` misses default in-scope option authority | Blocking | 6.4 |
| Independent `threads.create` can auto-allow on a terminal capability allow; the subordinate-create exception needs an explicit spec entry | Blocking | 6.1 and 6.4 |
| Shared in-app out-of-scope request, decision and revocation flow | Blocking | 7.3, using #19's approved design |

### [#14 Explicit stop][14]

| Gap | Closure | Wave |
|---|---|---|
| `threads.stop` uses user attribution for an agent, and legitimate agent-created owners can miss notices | Blocking | 6.5 |
| `--all` uses parent links instead of effective stop authority, can fail the batch on an ineligible target, and single Stop lacks the full outcome | Blocking | 6.6 |

### [#8 Discovery and reads][8]

| Gap | Closure | Wave |
|---|---|---|
| Host-blocking session drain needs bounded asynchronous progress | Blocking | 5.A1 |
| Session lookup approval can follow a retargeted alias | Blocking | 5.A2 |
| Authorized alias import and same-directory subchat lookup need a reachable independent test | Blocking | 5.A3 |
| Unbound exact approval and metadata-only disclosure need end-to-end coverage across lists, lookup and event resync | Blocking | 5.A4 |

### [#13 Child interaction][13]

| Gap | Closure | Wave |
|---|---|---|
| User-started child turns and accepted option changes need durable origin and orchestrator notices | Blocking | 8.1 |
| Child composer, confirmation and model/effort/mode controls | Blocking | 8.2, approved design |

### [#16 Chat scripts][16]

| Gap | Closure | Wave |
|---|---|---|
| Versioned global/folder stores and scoped CRUD | Blocking | 9.1 |
| Agent CLI/API commands and terminal-authorized execution | Blocking | 9.2 |
| Manage dialog, bulk-delete confirmation, Run popup and terminal focus | Blocking | 9.3, design approval required |

## Blocking microtask contracts

CLI success is exit `0`. `permission_request_pending` (`-32011`), `permission_request_denied` (`-32012`), `grant_revoked` (`-32013`) and `permission_denied` (`-32001`) use exit `4`. `invalid_argument` (`-32602`) uses exit `2`. `not_found` (`-32002`), `conflict` (`-32003`), `invalid_state` (`-32005`) and `store_error` (`-32008`) use exit `5`. Pending carries a request ID and zero protected output. Later waves preserve this contract. Reviewer notes are deterministic. Tester notes use isolated public fixtures, with Slint or controlled synchronization where specified.

### 5.A1 — Bounded discovery paging

**Contract.** `sessions.list` starts an asynchronous scan. An authorized duplicate start for the same active bounded scan returns `started: false` and the caller-filtered current state with its original budget. Poll the read-only `sessions.state` until `loading: false`. A completed scan covers authorized rows after hidden-only adapter pages. A cap, stalled cursor or adapter failure gives `status: "error"`, a generic incomplete-listing message, `loading: false` and `next_cursor: null`. The state query itself exits `0`. Raw adapter cursors and hidden-row counts stay private. [#8][8] · [Decision](decisions.md#a1-follow-up-listing-retries-and-polling)

- **Coder:** Move draining out of request dispatch and bound the whole scan while retaining the visible-row filter.
- **Reviewer:** Verify finite completion, no dispatch stall and no hidden-page continuation or data leak.
- **Tester:** Use controlled multi-page and non-advancing fixtures and prove a concurrent host request still completes.

### 5.A2 — Exact session lookup approval

**Contract.** A valid inaccessible or missing lexical selector returns the same pending result. The owner decision pins the canonical connector/session/workspace tuple. A missing target after approval returns `not_found`. Retargeting an alias invalidates the old grant and a read that still needs permission returns a fresh pending request. It returns zero replacement metadata. [#8][8] · [#19][19] · [Decision](decisions.md#a2-session-approval-identity-and-existence-privacy)

- **Coder:** Keep lexical request identity and canonical approved identity separate and audit invalidation.
- **Reviewer:** Check the preapproval filesystem boundary, exact match at use, and missing-target decisions.
- **Tester:** Compare normalized pending payloads and exercise post-approval absence and an alias change between approval and retry.

### 5.A3 — Canonical discovery and import

**Contract.** A visible session alias imports to the same existing chat ID and session binding. New imports store canonical workspaces. A known authorized same-directory subchat session resolves to metadata under standing policy. Foreign rows remain hidden and targeted requests pend. An ambiguous authorized import fails cleanly with `invalid_state` and leaves selection intact. [#8][8] · [Decision](decisions.md#a3-canonical-visibility-and-import)

- **Coder:** Use the same canonical tuple for filter, resolve and import and preserve filtered indexes.
- **Reviewer:** Check same-directory role rules, duplicate detection and selection side effects.
- **Tester:** Require the authorized alias row, import it unconditionally and assert the resulting chat ID, binding and canonical path.

### 5.A4 — Scoped discovery and unbound retries

**Contract.** Owners see all rows. Chat-bound callers see authorized metadata only, including in event resync. Unbound lists succeed empty, even after an exact grant. The three targeted read/resolve routes reuse pending with `owning_thread: null` despite capability-wide allows and succeed on exact approved retry. `threads.read` keeps its own content gate. [#8][8] · [#19][19] · [Decision](decisions.md#a4-unbound-credentials-and-targeted-approvals)

- **Coder:** Apply the existing exact credential binding to A's three routes and restrict discovery payloads at every A surface.
- **Reviewer:** Check foreign titles, queue text, diffs, selection and transcripts across list, resolve and resync.
- **Tester:** Seed distinct protected content and verify all three explicit-allow cases, unchanged policy on retry and an independently scoped second target.

### 6.1 — Exact scope and destination registry

**Contract.** Explicit requests and invocation share the capability's validated scope and target. `workspace.set` binds both the target chat and canonical destination. Independent agent `threads.create` requires exact destination approval even with a capability-wide allow. Invalid pending scope or target is `invalid_argument`. Re-deciding a settled request is `conflict`. Legacy records remain auditable and under-bound grants cannot execute. [#19][19] · [#17][17]

- **Coder:** Define capability-specific validators and route-derived target bindings and preserve audit records through migration.
- **Reviewer:** Compare explicit, implicit and retry bindings for each changed operation, including aliases and every caller type.
- **Tester:** Approve one thread and destination, then verify neither a different thread nor a different destination can reuse it.

### 6.2 — Content gates on equivalent routes

**Contract.** Queue content, `queue.send_now`, diffs and forks pass the independent transcript gate across agent caller types, alongside their own target and action authorization. A valid missing grant produces pending for the missing capability and zero protected output or mutation. Closing that grant request leaves unrelated gates in force. [#17][17] · [#19][19]

- **Coder:** Apply both gates before content and mutation on generic terminal routes and their equivalents.
- **Reviewer:** Check queue-return payloads and action entry points for content or side effects before both authorizations.
- **Tester:** Approve an action without the read gate and verify the queue remains unchanged, then approve the read gate and retry once.

### 6.3 — Grant lifetime and settled precedence

**Contract.** A changed security-relevant live-session binding invalidates its active grant immediately, sets `ended_at` and audits the event. Unchanged thread-scoped grants remain valid. Revocation removes the exact grant. Later independent standing authorization may permit the operation through all remaining gates while the revocation stays in history. Without independent access, a revoked retry returns `grant_revoked` and an invalidated current binding requires fresh approval. [#19][19] · [#17][17]

- **Coder:** Version live-session bindings and apply the same historical-decision precedence on generic and chat-scoped routes.
- **Reviewer:** Check reconnect, replacement, race and storage-failure behavior, including the thread deletion regression.
- **Tester:** Replace a live session, then exercise old grant rejection, audit and fresh approval; separately verify later sufficient policy without reopening the revoked record.

### 6.4 — Default chat controls and the spawn exception

**Contract.** In-scope `session.configure` proceeds under standing policy. A policy miss or out-of-scope operation pends. Eligible in-scope `subagents.create` proceeds under standing policy; subchat create returns `invalid_state` with no request. `threads.create` remains approval-only as in 6.1. Document this clarification in the #17 contract. [#17][17]

- **Coder:** Restore in-scope live option changes and retain the depth-1 check before approval creation.
- **Reviewer:** Check the exact default list and confirm the spawn exception conveys zero authority over existing chats.
- **Tester:** Exercise an authorized option change and spawn, an out-of-scope request, an independent create pending, and a depth error with no request.

### 6.5 — Stop issuer and owner notices

**Contract.** Agent Stop via `threads.stop` and `subagents.stop` cancels one target and reports `agent` separately from lifecycle. A different owner receives one coalescible notice, including eligible agent-created owners. The issuing owner receives zero duplicate notices. Idle or cancelling repeats succeed with current status and preserve the queue. An unauthorized targeted attempt follows the approval contract. [#14][14] · [#17][17]

- **Coder:** Carry the authenticated issuer through settlement and share the agent stop path across aliases.
- **Reviewer:** Check attribution across immediate next turns and distinguish user, owner-agent and non-owner-agent stops.
- **Tester:** Exercise both routes with controlled cancellation, owner/issuer combinations and duplicate calls.

### 6.6 — Authority-scoped CLI Stop all

**Contract.** `subagents stop --all` affects running subagents authorized by #17 and policy or by an exact active approval. Unapproved and idle/cancelling targets remain untouched and absent from results. Success returns `stopped` and `results` with `thread`, `title`, `status_before` and `status_after`. A single stop retains `thread` and `status` and supplies the same count and result details. An empty bulk result is success with zero stopped. The #18 user action stays direct-child scoped. [#14][14] · [#17][17]

- **Coder:** Use one authority-filtered selection and stop path and preserve resume, queue and result invariants.
- **Reviewer:** Verify bulk selection excludes foreign results and failures, and describe the #14 authority in the catalog and skill.
- **Tester:** Mix same-directory, descendant, approved outside, unapproved outside, idle and cancelling targets; verify exact results, issuer notices and same-session resume.

### 7.1 — Requestable routes and MCP lifecycle errors

**Contract.** A valid supported operation can request and use its exact approval through each applicable route. A genuinely impossible caller state returns `invalid_state` before any request. Owner-only actions can request but agent execution returns `permission_denied` requiring the owner. Decision operations remain owner-only and non-requestable. Error messages name a policy rule only when user-configured policy caused the denial. A missing standing grant gets generic wording, and owner or execution boundaries identify the applicable restriction. MCP discovery omissions preserve callable supported identities and the structured host error, including `request_id`. [#19][19]

- **Coder:** Align catalogue, CLI and MCP route resolution with the host evaluator and preserve structured lifecycle failures on resources and tools.
- **Reviewer:** Check cached names, unknown operations, explicitly disabled transport modes, caller identity, and owner decision exclusions.
- **Tester:** Compare CLI and MCP for the same omitted supported operation and prove the same request ID, exact retry, named configured refusal and owner-only boundary.

### 7.2 — Native ACP permission lifecycle

**Contract.** A valid native ACP tool permission uses the same durable request, exact grant, decision and audit records as other ingress paths. Bind it to the real adapter session and offered choices. An owner CLI decision exposes the normal management result and resolves the waiting adapter once. Approve selects the matching offered allow outcome, deny returns the adapter's deny or cancellation outcome, and a stale adapter request cannot cause execution. A duplicate owner decision returns `conflict`. [#19][19]

- **Coder:** Route native ACP intake and resolution through the shared store while retaining the adapter protocol and explicit owner decision boundary.
- **Reviewer:** Check session and turn identity, stale decisions, one-time choices and exact audit provenance across cancel and restart.
- **Tester:** Drive an actual fixture `session/request_permission`, inspect and decide it through the public CLI, and verify one adapter outcome, audit record and scoped grant lifecycle.

### 7.3 — Shared approval GUI

**Contract.** The approved chat slot shows requester, capability, target, fixed scope, and reason with explicit Approve and Deny. Settings lists unbound pending requests, grants, audit history and effective policy. Deny returns the settled denial, revocation is immediate on the next authorization check, and stale choices give visible conflict feedback. Bound chats show pending status in the sidebar. Preserve the adapter-specific choice presentation from the approved design. [#19][19] · [#17][17] · [Approved design](../../../design/src/pages/issues/issue-19-approval-surface.html)

- **Coder:** Bind the approved chat and Settings surfaces to the common lifecycle and keep all decision actions owner-only.
- **Reviewer:** Check unbound versus chat-bound placement, history, fixed scope, stale selection and one shared backend.
- **Tester:** Click the Slint controls and verify the matching CLI pending, approve, deny, audit and revoke states for both requester types.

### 8.1 — Child turn and option provenance

**Contract.** Confirmed user Send starts or queues a child turn and preserves the same session on resume. Completion identifies user initiation in one orchestrator update. An accepted user model, effort or mode change produces one coalescible old→new update with the issue's conflict guidance. CLI edits and failed or unchanged edits emit zero user-change updates. Invalid values retain `invalid_argument`; blocked agent operations follow #19. [#13][13]

- **Coder:** Carry trusted user origin through queueing and option acknowledgement, using the existing host update path.
- **Reviewer:** Check optimistic option updates, stale acknowledgements, queue pause and separate CLI origin.
- **Tester:** Use controlled completion and option acknowledgements and count exact notices while the orchestrator is busy.

### 8.2 — Child composer and confirmation

**Contract.** The child composer and model, effort and mode controls follow the approved design. Every user Send opens confirmation naming the orchestrator. Cancel preserves the draft and sends zero messages. Confirm queues or submits the bound draft exactly once. Failure remains visible and the draft stays available. [#13][13] · [Approved design](../../../design/src/pages/issues/issue-13-child-interaction.html)

- **Coder:** Connect all child Send entry points to one confirmation and document both owner notices in the subagents skill.
- **Reviewer:** Check keyboard shortcuts, target changes during confirmation, and normal child Stop and resume behavior.
- **Tester:** Exercise Cancel and Send through the actual Slint controls, including keyboard Send and a stopped child.

### 9.1 — Script storage and scoped CRUD

**Contract.** Persist versioned human-readable global and exact-folder script stores. Both scopes support create, edit, single removal and batch removal. Names are case-insensitively unique within scope. Invalid fields and ambiguous names return `invalid_argument`, missing scripts return `not_found`, and a corrupt store reports `store_error` for operations requiring it while other app state and the unaffected scope remain usable. [#16][16]

- **Coder:** Implement shared storage and validation for the UI and CLI with recoverable missing or corrupt data.
- **Reviewer:** Verify exact folder matching, collision rules, atomic persistence and preservation of unaffected records.
- **Tester:** Reopen a fixture profile and exercise both scopes, duplicates, malformed files and batch removal.

### 9.2 — Script CLI and terminal execution

**Contract.** Add `scripts list|add|edit|remove|run`. Lists show name and description for global and exact-current-folder scripts. `edit`, `remove` and `run` accept `--scope global|folder` to distinguish equal names; ambiguity without scope returns `invalid_argument`. A permitted run sends the stored text verbatim plus a trailing newline to the active chat workspace terminal. Blocked requests follow #19 before a write or execution. Missing workspace, unavailable terminal or exited shell returns `invalid_state` and sends no text. [#16][16] · [#19][19]

- **Coder:** Reuse the terminal policy and approval gates and document scoped script commands in the Akerflux skill.
- **Reviewer:** Check exact workspace, live policy and script binding before PTY delivery, with no latent rerun after failure.
- **Tester:** Use a benign shell fixture and verify exact submitted bytes, current workspace, one run, and zero activity on blocked or invalid-state paths.

### 9.3 — Script management and Run UI

**Contract.** After Arcon approves the #16 page, show Manage in active chats and Run only when an applicable script exists. The popup focuses its case-insensitive name/description filter, shows the empty state and closes on Escape or click outside. Confirming bulk delete removes the selected scripts. Successful Run opens and focuses the workspace terminal; runtime errors display the existing explicit failure. [#16][16] · [Design source](../../../design/src/pages/issues/issue-16-chat-scripts.html)

- **Coder:** Implement the approved modal, popup and confirmation using the same store and execution paths as the CLI.
- **Reviewer:** Verify focus, filtering, scope visibility and cancellation without writes or execution.
- **Tester:** Exercise the Slint controls and verify selected deletion, hidden Run, focus, filtering, and terminal handoff with a fixture.

[8]: https://github.com/arconw/akerflux/issues/8
[13]: https://github.com/arconw/akerflux/issues/13
[14]: https://github.com/arconw/akerflux/issues/14
[16]: https://github.com/arconw/akerflux/issues/16
[17]: https://github.com/arconw/akerflux/issues/17
[19]: https://github.com/arconw/akerflux/issues/19

## Remaining issue slots

| Wave and order | Issue | Gate and parallel work |
|---|---|---|
| 7.4 | [#15 Searchable model selector](https://github.com/arconw/akerflux/issues/15) | Design approved. Start in a separate worktree now and land before #13 reuses the composer selectors. |
| 7.5 | [#12 Git and File Diff tabs](https://github.com/arconw/akerflux/issues/12) | Design approved. Start in a separate worktree now and merge after #15 to resolve shared UI edits in order. |
| 7.6 | [#5 Stale connection error](https://github.com/arconw/akerflux/issues/5) | [Design approved](../../../design/src/pages/issues/issue-5-stale-connection-notice.html). Start in a separate worktree now. Store the notice per thread and bind it to its connector when known. Prefix the connector name and place the notice above the transcript so it pushes content down. Every notice has a close control. A fresh occurrence of the same error creates a new notice. A successful prompt or session load on the bound connector clears the recovered thread's notice and relevant stale status. Transcript errors stay in history. Hide the notice after **20 cumulative seconds** starting on its first visible frame with the thread selected and window focused. Pause on loss of either condition and resume with the remaining time. |
| 8.3 | [#1 Terminal rework, part 2](https://github.com/arconw/akerflux/issues/1) | Design approved. Start in a separate worktree now. Closure requires a real-display pass for selection, clipboard, key handling and rendering. |
| 8.4 | [#7 Peer-send presentation](https://github.com/arconw/akerflux/issues/7) | Design approved. Requires the Wave 5 B provenance, queue and notice records and the Wave 7.3 approval surface. Pair the recipient transcript and queue work with #13's presentation. [Backend contract](spec-b.md) |
| 10.1 | [#6 Pushed notices and peer subscriptions](https://github.com/arconw/akerflux/issues/6) | Peer subscriptions depend on Wave 5 B's #7 provenance. Skill copy can start independently. Serialize host subscription changes after the earlier API waves. |
| 10.2 | [#2 Steering, part 2](https://github.com/arconw/akerflux/issues/2) | Start adapter research in a separate worktree now. Implementation requires proof of in-turn steering on a supported adapter and approval of the queue action design. |

**Start now without editing `src/api/server.rs`.** Run #15, #12, #5 and #1 implementation, #6 skill copy, and #2 adapter research in parallel worktrees.

Wave 6 keeps its existing scope and order. The model picker lands before child integration, and the terminal follow-up lands before scripts build on it.
Peer subscriptions follow provenance and the earlier API work. Steering follows adapter evidence and design approval.

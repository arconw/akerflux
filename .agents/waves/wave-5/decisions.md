# Wave 5 decisions

Frozen A baseline: HEAD `c2b7707`, `git diff ac28f65 | sha256sum` `b8782ba2…`, `discovery_reads_spec` `829176d5…`, `chat_authority_spec` `b49ec5bd…`. The original M1–M3 observations were rechecked against the current source.

## A1. Session pagination

**Decision.** Drain adapter pages server-side and return either a complete filtered result with `next_cursor: null` or a continuation backed by another authorized row.

**Basis.** [#8, Read by default within authority](https://github.com/arconw/akerflux/issues/8) and the approved [discovery design](../../../design/src/pages/issues/issue-8-discovery.html) scope session listing to visible rows. #8 is silent about whether the client must paginate, so aggregation is accepted. The original M1 cursor leak is resolved. [The current drain](../../../src/api/server.rs#L987) waits inside the host request and follows cursors without a total bound. A slow or non-advancing adapter can stall unrelated host work and conflicts with the asynchronous session-list and state contract.

**Supersedes.** The raw adapter `more` marker and the synchronous drain. A complete filtered listing with a null continuation is acceptable. A client-visible intermediate page is optional. If the drain reaches its bound before exhaustion, report a generic incomplete-listing error and a null continuation. The response must allow the caller to distinguish failure from successful exhaustion without exposing adapter cursors or hidden-row counts.

**Coder.** Keep page fetching asynchronous and bounded. Handle a repeated or failed cursor without stalling the host. Preserve the visibility filter, including for `sessions.state`, and only expose a continuation supported by a visible row. Terminate an incomplete scan with the generic error above.

**Tester.** Accept the aggregated result with a null continuation. Prove that results cover all eligible rows in the fixture, including rows after hidden-only pages, and that hidden-only tails do not produce continuations. Use a controlled adapter fixture to verify host responsiveness and finite completion when paging stalls or fails to advance.

### A1 follow-up. Listing retries and polling

**Decision.** An authorized repeat `sessions.list` for the same connector and active bounded scan joins it and returns its current caller-filtered state, and clients poll `sessions.state` for completion.

**Basis.** [#8](https://github.com/arconw/akerflux/issues/8) requires authority-filtered session discovery and leaves retry semantics open. Restarting an identical in-flight scan discards progress and renews its budget. The existing read-only `sessions.state` route makes completion observable without starting work.

**Supersedes.** Unconditionally replacing an active bounded scan on a same-connector retry and the skill's suggestion to use `sessions list` for polling.

**Coder.** After authorization, a `sessions.list` with `more` omitted or `false` joins the active bounded scan for the same connector, returns `started: false` and `loading: true`, and reapplies row filtering for that caller. Keep the generation, pending pages, accumulated rows, deadline and page budget. Do not start a worker, enqueue a page, or join an owner manual scan. A list call may start a fresh scan after completion. Preserve owner manual paging and the unbound empty response. Add a controlled regression proving there is one scan and that the original scan settles. Document the one-start pattern and read-only polling in `docs/tasks/23-discovery-reads.md` and `.agents/skills/akerflux/SKILL.md`.

**Tester.** Start once in the independent helper and poll `sessions.state` until `loading: false`. Check terminal `status` and `error`, including bounded scan failure. Exercise a duplicate start while an adapter page is held and verify the original scan completes. Keep the tester-owned spec separate from the coder's regression. Recheck the previously ignored approved unbound `sessions.resolve` case with the corrected helper. Acceptance requires working independent coverage for that branch.

**Freeze.** The incoming checkpoint matched HEAD `6e04298`, tracked diff `06fd5356070f6daa…`, independent spec `acc5e16a…`, and task doc `3336cb5a…`. During this review the spec changed to `fada399b…` and the helper began polling state after one start. Before the evidence window, finish the join fix, both docs, and the tester's spec update. Recompute the complete fingerprint, including separate hashes for the untracked task doc and spec. Reviewer and tester then verify the same revision and record matching before and after fingerprints. The delta review can investigate any failures that remain after the helper correction. Re-freeze and rerun affected evidence after any product, doc, or spec change. Wave 5 A scope stays as recorded.

## A2. Session approval identity and existence privacy

**Decision.** An out-of-scope lookup uses the normalized lexical absolute path for the pending request, with canonical filesystem validation at approval and a pinned canonical session tuple for subsequent use.

**Basis.** The [approved #8 design](../../../design/src/pages/issues/issue-8-discovery.html) requires identical pending behavior for inaccessible existing and missing targets. The original M2 preapproval existence leak is resolved. [#17, Access requests](https://github.com/arconw/akerflux/issues/17) scopes approval to the exact requester, target and capability. [#19, Grants](https://github.com/arconw/akerflux/issues/19) invalidates a grant on target or scope change. [The current dispatch](../../../src/api/server.rs#L2194) checks the lexical approval and then resolves the workspace again. The same approved selector can therefore follow a symlink to a different canonical target.

**Supersedes.** Predecision filesystem validation of out-of-scope lookups and treating a lexical selector as the durable grant target. The lexical selector is adequate for pending identity. For a valid selector that has no target when approved, the read resolves to `not_found` and the decision grants zero future access to a replacement. Syntax errors retain their existing argument errors.

**Coder.** Preserve pending privacy and bind or record the unavailable target at approval. Invalidate an existing grant if its canonical binding changes. Keep this rule specific to read-only session resolution. Destination-bearing mutations still use their canonical destination contract.

**Tester.** Compare full normalized pending errors, including the missing-workspace case. Verify post-decision `not_found` for a missing target and verify that changing an approved alias cannot yield the metadata of a different session.

## Delta ruling on caller listings and durable session approvals

**Decision.** Give each authenticated caller an independent listing and fence its indexes by generation, and resolve approved session metadata from the durable exact binding in `approvals.json` independently of picker activity.

**Basis.** [#8](https://github.com/arconw/akerflux/issues/8) limits discovery to the caller's authority, the [discovery contract](../../../docs/tasks/23-discovery-reads.md) resolves import indexes against the filtered rows, and [#19](https://github.com/arconw/akerflux/issues/19) invalidates an exact grant when its target or scope changes. A shared generation fence alone would still let a second caller cancel the first scan or invalidate its usable indexes. The delta reviewer traced both failures to shared import state. On product `937830e3…` and spec `c1e4dddc…`, two of seven repeat runs reportedly failed at the same `sessions.import` call with exit `2`. [Delta review](reviewer.md#a-delta-review-revision-6e04298-static)

**Supersedes.** The single global scan, cross-caller bounded joins, index-only IPC imports, and comparing an approval against whatever happens to be in the import picker. The A1 join and polling semantics still apply within one caller. A2 retains the lexical pending selector and the canonical decision-time target.

**Coder — listing and join.** Key a listing to the authenticated chat and its credential across CLI connections. Keep the owner manual listing separate from all chat listings and preserve desktop picker behavior. Starts, paging, worker events, completion and close operate only on the owning listing. A new connector can replace only the initiating caller's listing. An authorized duplicate start for the same caller and connector joins the still-running bounded scan with `started: false` and `loading: true`. It keeps the original generation, deadline and page budget. Other callers cannot join or cancel it. `sessions.state` stays the caller's read-only polling route. Keep the owner manual `more` path and the unbound empty response. Scope import event and resync payloads to the same caller view.

**Coder — import indexes.** `sessions.list` and `sessions.state` return an opaque `listing_id` for the caller's current generation, or null when there is none. IPC `sessions.import` requires `{ "listing_id": string, "index": nonnegative integer }`, exposed as `akerflux sessions import INDEX --listing-id ID`. An issued index maps to one canonical tuple for that generation. New pages may append authorized rows. If visibility changes would shift an issued index, retire that view instead of reusing the index. Check current authority and the exact tuple before import. An expired, replaced, closed or foreign listing ID returns `conflict` (`-32003`, exit `5`) with `Session listing changed or expired. List sessions again.` and makes no selection or chat change. A well-formed index absent from a current view returns `not_found` (`-32002`, exit `5`). Malformed arguments retain `invalid_argument` (`-32602`, exit `2`). Document the API, CLI and renewal behavior in the catalog, task doc and Akerflux skill.

**Coder — durable approval.** At approval, pin the connector, session ID and canonical workspace plus the verified metadata-only row in the existing private `ApprovalFile.session_bindings` entry in `approvals.json`, keyed by request ID. Obtain positive evidence from an exact adapter row retained by tuple outside the transient picker, so clearing or replacing a view has no effect on a decision. For an approved retry, read the pinned binding from `approvals.json` and canonicalize the original lexical selector again. A matching tuple returns its exact metadata even after unrelated listings or imports. A verified retarget invalidates the grant once, audits `invalidated`, and requires fresh approval. A scan reset, absent row in a scan, or unresolvable selector is insufficient to invalidate a resolved grant. If the selector is currently unavailable, return `not_found` without mutating that grant. Keep A2's decision-time unavailable case closed to later arrivals and require a fresh approval when that target becomes available. Preserve existing approval records. An older pinned tuple without saved metadata may use an independently observed exact row, with `not_found` and the grant intact if no exact row is known. A cache or snapshot confers no authority and must not broaden discovery.

**Reviewer and tester — two required regressions.** Use controlled adapter barriers and exact public responses. The tester owns the independent spec, and the coder may add separate product regressions.

1. Approve an exact session for chat A. While chat B holds a replacement scan open, then after B imports and closes its own listing, retry A's lookup. In both cases require exit `0`, the original tuple, the same active grant ID, and no new request or invalidation audit event. Retain the real alias-retarget negative case.
2. Hold an owner's manual listing at a controlled page boundary. Let two chat callers list different fixture rows while the owner advances with `--more`, and verify independent progress. Import the original chat row by its saved ID and index after the other chat refreshes. Then replace the first chat's own listing and repeat the old import. Require `conflict`, exit `5`, and unchanged selection and chat count. Verify the owner's original continuation still completes.

**Wave.** Both majors remain Wave 5 A blockers under #8. Keep Wave 6 in its existing order and scope. Freeze the corrected revision and require passing independent regressions and a delta review on the same product and spec fingerprints before committing A or closing #8.

**Retarget evidence clarification.** Repointing an alias identifies a different directory. A verified session retarget also requires an adapter observation of the exact connector, session ID and new canonical workspace. Without that row, retry returns `not_found` (`-32002`, exit `5`), keeps the original grant active and writes no invalidation event. After the adapter lists that tuple, retry invalidates the old grant once and returns a fresh pending request with zero replacement metadata. The last failing assertion expected invalidation before observing the row. The tester is correcting both branches. The product contract is unchanged. [Coder handoff](coder.md#durable-session-retarget-finding--tester-handoff) · [Test run](tester.md#freeze-4c29d7bf-run-2-spec-961fed3b)

### T4 coverage decision

**Decision.** Require the tester to exercise same-generation retirement through the existing owner `sessions.import` route.

**Basis.** `workspace.set` rejects a workspace move after the first message. Session visibility can still shrink when an unbound adapter row becomes attached to a same-directory top-level peer. An unbound row is checked against workspace authority. Once the owner imports it, the new top-level chat binding is checked against chat authority. A same-directory peer falls outside that authority. #8 requires filtered discovery, and the index contract requires retiring a view whose issued prefix changes. [Workspace check](../../../src/app/controller.rs#L1256) · [Visibility check](../../../src/api/server.rs#L871) · [Import binding](../../../src/app/controller/import.rs#L545)

**Supersedes.** The workspace-move setup and the conclusion that the prefix-change branch is unreachable through the public API. The replacement, successful-import replay and foreign-ID cases remain valid coverage of their own boundaries.

**Tester.** Use the existing `list-pages` fixture with both rows in chat A's workspace and session IDs distinct from A's bound session. Save A's listing ID and the index of the first unbound row. Using a separate owner listing, import that exact row into a new top-level chat in the same workspace. Assert the owner import succeeds. Take the selection and chat-count baseline after the owner import. Without refreshing A's list, call `sessions.import` as A with the original ID and index. Expect `conflict` (`-32003`, exit `5`) with the existing listing-change message and unchanged selection and chat count. The other row remains eligible, so the test detects accidental index reuse. This is a tester-owned harness change. Use the existing fixture and public routes.

**Coder and reviewer.** The coder has no product or fixture-hook change for T4. The reviewer checks that the owner import changes the issued prefix within A's original generation and that T2 still proves independent owner continuation after the launcher fix.

### A2 decision on session observation provenance

**Decision.** Choose **(b)**. A row is approval evidence when the host records its exact canonical tuple while processing an accepted adapter page. An approval with no retained observation pins `Unavailable`, even if a picker holds the row.

**Basis.** [#19's exact grant](https://github.com/arconw/akerflux/issues/19) and A2 bind the decision to a verified target independent of picker timing. Copying picker rows during request or approval leaves two identical adapter histories with different outcomes depending on whether a view was closed first. An observation captured at ingestion can outlive that view. It is separate from the durable binding written to `approvals.json` when the owner approves. [Observation ingestion](../../../src/app/controller/import.rs#L675) · [Picker promotion](../../../src/app/controller/import.rs#L133)

**Supersedes.** Treating request-time, decision-time or picker-close promotion of a live row as deferred evidence capture. The confirmed-retarget and decision-time `Unavailable` behavior remains as recorded above.

**Coder.** Remove approval-evidence promotion from the owner and chat picker states, including `pin_live_approval_observations` and close or replacement paths that copy picker rows. Capture canonical metadata-only observations in `apply_import` after validating the worker generation and canonical workspace. Keep a bounded recent set for observations that precede requests, and protect exact observations still needed by pending or active approvals from unrelated eviction. Request creation may pin an already-recorded observation. Decision and retarget paths read only those observations and the stored approval binding. Preserve bounded retention, and update the task doc. In the coder-owned controller or handler test, inject a picker-only row without an adapter event and prove that approval still pins `Unavailable`.

**Tester.** Replace `picker_cannot_supply_decision_evidence` with a public regression that lists an exact adapter row first, replaces or clears that picker before creating the request, and proves the approved retry resolves the same metadata. A normal adapter listing supplies genuine evidence and therefore cannot model a synthetic picker-only row. Keep the existing unavailable-target and observed-versus-unobserved retarget cases. The tester needs no new fixture mode. Re-freeze for acceptance after the product fix and independent test update.

**Response lookup confirmation.** The response-only `live_import_session` fallback is approved as implemented. Once `sessions.resolve` has authorized the exact tuple, a live row may supply metadata for an owner or an in-scope caller. If that is the only row and the picker closes, the lookup may return `not_found`. Approval-time binding, grant retry and retarget checks still use only recorded observations and the stored binding. The response fallback confers no authority and writes no approval evidence. This applies ruling (b) to the reviewer's open question. [Authority gate](../../../src/api/server.rs#L2372) · [Response lookup](../../../src/api/server.rs#L2876)

## A3. Canonical visibility and import

**Decision.** The same canonical connector, session ID and workspace tuple determines session visibility, lookup and import, and importing a valid alias of an existing chat reuses that chat.

**Basis.** [#8, Read by default within authority](https://github.com/arconw/akerflux/issues/8) and [#17, Default authority](https://github.com/arconw/akerflux/issues/17) cover in-scope targets, including a top-level caller's access to known same-directory subchats. The [approved discovery design](../../../design/src/pages/issues/issue-8-discovery.html) uses the caller's filtered import indexes. The original M3 raw-comparison finding is resolved in import code. The tester's alias scenario currently succeeds even if it skips import entirely.

**Supersedes.** Raw path equality, an own-binding-only rule for a known authorized same-directory subchat, and accepting an unchanged chat count when no import ran. A foreign same-directory chat remains behind target approval.

**Coder.** Keep canonical comparison on both sides and canonical storage when creating a chat from import. Confirm that an authorized alias is visible and importable, that a known authorized subchat session can be resolved, and that a collision cannot select or expose an unauthorized chat. Change product code only where a case fails.

**Tester.** Require the alias row in a fixture with an established authorized tuple, import it unconditionally and assert the returned chat ID, session binding and unchanged chat count. Verify canonical storage for a new import and cover the authorized same-directory subchat lookup.

## A4. Unbound credentials and targeted approvals

**Decision.** Owners see unfiltered discovery, chat-bound callers see authority-filtered metadata, and authenticated credentials without a chat receive a successful empty filtered list and use exact targeted approvals with `owning_thread: null`.

**Basis.** [#8, Outside authority](https://github.com/arconw/akerflux/issues/8) requires explicit approval for outside access, [#19, Request flow and grants](https://github.com/arconw/akerflux/issues/19) requires a visible, exact request, and Arcon explicitly ruled that an unbound targeted request belongs in the owner's pending list. An operation-wide terminal allow permits use of a command. It does not supply workspace or target authority. An empty authorized set is a successful list, so #8's named-rule requirement for a denied attempt does not apply to it. An explicit `threads.read`, `threads.resolve` or `sessions.resolve` allow on an unbound terminal credential still requires exact target approval.

**Explicit-allow precedence.** The #19 rule that explicit policy allows skip the prompt applies when the policy covers the operation and its target. A profile entry or terminal grant that names only the capability satisfies the operation-level policy check. The separate target check still follows [#17](https://github.com/arconw/akerflux/issues/17). For an unbound credential, a valid targeted `threads.read`, `threads.resolve` or `sessions.resolve` therefore creates or reuses one pending request until the owner approves the exact binding. An active exact grant lets that request proceed. A different target or capability requires its own access check. Authorized list commands return exit 0 with empty rows, null selection where applicable and null continuation. The credential continues to have an empty discovery list after approval for a particular target. Genuine configured policy denials still name the rule.

**Supersedes.** Profile-wide discovery for terminal grants, the earlier rejection of unbound targeted requests, and any reading of the #19 explicit-allow ruling that treats a capability-only allow as a target grant. The empty list is the successful result for an empty authority set, so m1 does not require adding a refusal response.

**Coder.** Preserve the empty-list and targeted request behavior. Explain the two authorization checks in the CLI skill and task contract. Verify both kinds of capability-wide allows and ensure an exact approval takes effect on retry for the same credential. Fix any route that keeps a matching active grant pending or exposes rows through a broad allow. Keep transcript authorization separate from discovery, and apply the metadata filter to list, resolve and event resync results.

**Tester.** Retain coverage of owner and non-owner views, unbound empty lists and targeted approval, foreign title and content sentinels, and independent transcript authorization. Exercise a capability named in both the profile allowlist and the terminal grant across `threads.read`, `threads.resolve` and `sessions.resolve`. Assert exit 4 with the stable pending request ID on repetition, `owning_thread: null` in owner pending, success after exact approval with the configuration unchanged, and a fresh approval requirement for another target. Assert exit 0 and empty thread and session lists before and after the approval.

### A4 follow-up. Approved unbound session lookup evidence

**Decision.** Independent proof of successful approved unbound `sessions.resolve` remains required before committing and closing #8.

**Basis.** [#8's outside-authority approval](https://github.com/arconw/akerflux/issues/8) and [#19's exact grant](https://github.com/arconw/akerflux/issues/19) require that approval grants usable access to an existing target. Thread lookup evidence leaves the session tuple and unbound retry untested. The `api_cli` test exercises unbound thread operations, and the coder's session alias test uses a chat-bound credential. The ignored independent test loads `opencode` and resolves `codex`, so the owner failure does not establish a product defect. [Tester report](tester.md) · [API CLI test](../../../tests/api_cli.rs#L663) · [Independent case](../../../tests/discovery_reads_spec.rs#L1456)

**Supersedes.** The proposed waiver based on the coder's `api_cli` coverage. The A4 behavior is unchanged.

**Coder and tester.** The tester uses the existing Codex `list-alias` fixture, waits for the exact owner-visible row, and reuses the same tuple throughout the approval flow. The coder leaves the independent spec with the tester and investigates a failure only once the owner control establishes that the exact target is loaded. See the [fix list](verdict.md#a-8-discovery-and-reads--changes-required).

## A5. Global import and transport metadata

**Decision.** Keep global `revision` and `seq` as synchronization metadata, and keep the import `agent` field as adapter metadata for this wave.

**Basis.** [#8, Read by default within authority](https://github.com/arconw/akerflux/issues/8) and the [approved discovery design](../../../design/src/pages/issues/issue-8-discovery.html) limit disclosed rows and content. They are silent on profile-level synchronization counters and the adapter identifier for the shared import job. These fields can signal timing or adapter selection. They do not carry a foreign row, title, transcript, queue body, diff or hidden-row count.

**Supersedes.** Treating m2 as an unresolved acceptance requirement. Per-caller import job metadata can be handled separately if needed.

**Coder.** No change for these three fields. Keep protected records and selection filtered on the associated responses.

**Tester.** Allow these fields to change with host activity. Assert the row and content boundary without relying on fixed revision or sequence values.

## A6. Counts on authorized rows

**Decision.** Visible summaries may include message counts and active-turn activity metadata, including counts where supplied and the active-turn ID.

**Basis.** The [approved discovery design](../../../design/src/pages/issues/issue-8-discovery.html) explicitly shows message counts and `active_turn` on visible rows. [#17, Default authority](https://github.com/arconw/akerflux/issues/17) permits status reads while retaining a separate transcript gate. Counts and turn IDs convey activity without containing message content.

**Supersedes.** The unresolved classification in m3. Aggregate counts that reveal hidden rows remain outside discovery.

**Coder.** No change to the authorized summary fields.

**Tester.** Allow counts and turn status on visible rows. Keep the sentinel checks for transcript, queue text, diff content and foreign titles.

## A7. Design and evidence

**Decision.** Wave 5 remains backend-only after Arcon's six design approvals, and A can be accepted only with reviewer and independent tester evidence for the same complete frozen revision.

**Basis.** [Wave records](../README.md) require a spec-based decision, and the [Architect acceptance criteria](../../prompts/architect.md) require evidence for each criterion on one revision. The approved #19 page satisfies #17's approval-flow design prerequisite. #8's metadata contract is usable through CLI and API independently of that GUI.

**Supersedes.** Treating the design gate as awaiting approval, accepting a shared HEAD as proof of the same dirty tree, and using the coder's earlier 8-test run as evidence for the tester's 13-test file. The tester's full normalized pending comparison settles that part of m4. The pagination and canonical-import coverage gaps are ruled on in A1 and A3.

**Coder.** Keep GUI changes outside A and file the delta with the complete revision fingerprint when ready. Refresh the task doc where the above rulings change the contract.

**Tester.** Update the independent spec for the rulings above and file its exact command, result, test hash and complete frozen fingerprint. B remains #7 peer send and has not started.

## Audit reversal 1. Unbound request eligibility

**Decision.** An authenticated unbound terminal credential can request an exact target under its own identity, with `owning_thread: null` and an empty discovery list.

**Basis.** [#19's request and grant criteria](https://github.com/arconw/akerflux/issues/19) require a visible request for an uncovered, supported attempt. [#8](https://github.com/arconw/akerflux/issues/8) and #17 still restrict discovery to the caller's authority. The approved focused behavior is A4.

**Supersedes.** My original Wave 3 #19 CLI contract sentence, “Unbound credentials cannot submit requests.” The unbound terminal credential is a requester. It gains no workspace-derived authority.

**Coder.** Preserve the owner-visible null owning chat and exact credential grant on A's targeted discovery routes. Keep the general requestability work in the carry-over plan.

**Tester.** Verify stable pending, successful exact retry, and empty lists under the same unbound credential.

## Audit reversal 2. Native ACP lifecycle delivery

**Decision.** The native ACP entry point remains open under #19 until adapter permission requests and decisions use the durable approval lifecycle.

**Basis.** [#19's shared-surface criterion](https://github.com/arconw/akerflux/issues/19) covers native tool permissions. The shipped adapter handler creates a transient `PendingPermission`, and the controller resolves it straight to the adapter. The shared store is absent from that path. [Audit](audit-3-4.md)

**Supersedes.** My Wave 4 acceptance claim that native ACP was delivered through the shared evaluator. The committed CLI, chat and MCP work remains delivered within its verified scope.

**Coder.** Implement native ACP as 7.2 in the [carry-over plan](plan.md), keeping it outside Wave 5 A.

**Tester.** Exercise a real ACP fixture request through the public owner decision and audit interfaces. MCP-only tests do not establish native ACP coverage.

## B peer-send contract

| Decision | Basis and what it supersedes | Coder and tester handoff |
|---|---|---|
| Wave 5 B ships the backend. Wave 8.4 ships the approved #7 presentation and closes the issue. | #7's sender-marking criterion includes a visible transcript distinction. The approved sketch also draws queue, delivery, drop and throttle states. Backend provenance is needed before #13 and #6 can use it. This assigns the approved presentation its own slot. [#7](https://github.com/arconw/akerflux/issues/7) · [Approved design](../../../design/src/pages/issues/issue-7-peer-send.html) | In B, persist the typed origin, notices and receipts and exercise the CLI/API. In 8.4, bind the peer card and existing notice surfaces to those records and verify them through Slint. The approval prompt is owned by Wave 7.3. |
| Reuse `threads.send` with its named target and supplied text. Expose one correlation ID and the actual `started` or `queued` outcome. Publish terminal `delivered` or `dropped` on the sender receipt. | #7 requires explicit addressing and an audit in both chats. The mockup leaves these names provisional. Its asynchronous outcomes become receipt states. The expanded issue criterion keeps transcript authorization separate from any send. [Expanded #7 criteria](https://github.com/arconw/akerflux/issues/7#issuecomment-7669732285) | Use the exact fields and errors in [spec-b.md](spec-b.md). Preserve owner results. Prove a successful send supplies neither read access nor target metadata beyond its ID, and that queued work settles once. |
| Apply #17 and #19 through the existing host evaluator. A bound chat supplies actor identity, and a terminal grant without a chat cannot submit a peer send. | A peer send requires a real sender transcript and cannot impersonate the user. This replaces any reading of the original default-access bullet as profile-wide send or read authority. Keep the owner child gate until #13. [#17](https://github.com/arconw/akerflux/issues/17) · [#19](https://github.com/arconw/akerflux/issues/19) | Use canonical ancestry and same-directory rules, with exact approval outside them. Verify role, capability and target fences, including subchat requests and unbound `invalid_state` with no request. |
| The owner can set sender connector peer policy to `default`, `approval` or `deny`. Existing exact active approval takes precedence. | #7's expanded criteria require a named configured denial and per-agent or connector control. Treat a global or connector automatic-access miss as requestable and reserve hard refusal for an explicit connector `deny` rule on uncovered sends. This extends the existing owner connector config with no new settings page in B. [Expanded #7 criteria](https://github.com/arconw/akerflux/issues/7#issuecomment-7669732285) | Persist the mode under `agents.config --peer-send` and expose it in agent results. Independently test `peer_send:<CONNECTOR_ID>` naming, omission and approval precedence. |
| Rate-limit ordered pairs to five accepted sends in a rolling 60 seconds and cap host-tracked chains at four peer hops. | #7 requires a loop guard and the design leaves values open. The pair limit preserves independent conversations. The depth limit permits explicit replies while terminating longer chains, including multi-chat cycles. This replaces the sketch placeholders. [#7](https://github.com/arconw/akerflux/issues/7) · [Approved design](../../../design/src/pages/issues/issue-7-peer-send.html) | Use monotonic time, TTL cleanup, admission counting and `rate_limited` (`-32014`, exit `5`). Test the exact boundary with a controlled clock, and test the public burst, reverse or unrelated pairs, self-send and fifth-hop rejection independently. |
| Drop undelivered peers on Stop or deletion and persist coalesced drop or throttle notices with no agent wake-up. | #7 names busy and stopped/deleted handling. #4 preserves explicit resume and #2 part 1 preserves user handoff. The prior stop-lock removal supersedes references to a permanent `stopped` flag. The sketch's dropped and throttled notices become host transcript entries. [Expanded #7 criteria](https://github.com/arconw/akerflux/issues/7#issuecomment-7669732285) · [Queue contract](../../../docs/tasks/20-queue-delivery.md) | Only admit peers through normal FIFO. Stop selects user work for its existing handoff and drops peers before that handoff. Preserve direct-parent delegation as an explicit resume path, with inherited loop lineage. Test mixed queues, Stop/delete, replay, and the exact `stopped`, `deleted`, `rate_limited` and `loop` reasons. |
| Persist host-derived origin and distinguish peer prompts, sender receipts and user notices. | #7 requires both transcripts and role isolation. #13 uses the same trusted origin for user-initiated child turns. A completed turn or a notice must never create a peer send. [Expanded #7 criteria](https://github.com/arconw/akerflux/issues/7#issuecomment-7669732285) · [#13](https://github.com/arconw/akerflux/issues/13) | Snapshot sender ID, title, role and connector, correlate the receipt, and coalesce host notices for 60 seconds per pair and reason in each surviving transcript. Verify through authorized reads after reload, alongside zero automatic forwarding. |

### B tester coverage resolutions

These rulings resolve the seven questions in the [tester plan](b/tester.md#ambiguities--fixture-needs-to-confirm-with-the-architect-or-coder). The existing authority and transcript gates apply to all reads. [B contract](spec-b.md)

| Item | Decision and coder surface | Tester assertion |
|---|---|---|
| 1. Receipts and queue | Sender uses `akerflux --json threads read SENDER_ID` with self-read authority. Expose `thread.messages[*].peer` on the outgoing receipt. Recipient or owner uses `queue list RECIPIENT_ID`, or the top-level `queue` from an authorized `threads read RECIPIENT_ID`. Both queue reads expose `queue[*].peer` and `queue[*].origin`. Delivered prompts expose `thread.messages[*].peer` and `.origin`. Incoming prompt and queue origins name the agent. The outgoing receipt is a host record. Events only signal refresh. | Match `peer.id` to the send result's `peer_message_id`. Assert outgoing receipt progress, incoming origin and queue position, and no new read access to the recipient. |
| 2. Loop fixture | Reuse the coder-owned ACP fixture `--mode prompt-marker --marker-file PATH --prompt-release-file PATH` and the tester's chat-authenticated launcher. The marker reports actual prompt arrival and the release file holds that turn. Use a separate marker and release per chat. No production hook or autonomous fixture forwarding is needed. | Arrange authorized A→B→C→A→B, with an exact grant for any out-of-scope leg. Wait for each inbound peer prompt marker before explicitly issuing the next send with that chat's credential. Release earlier turns before receiving anew. Require a fifth B→C attempt to return `invalid_state`, `reason: "loop"`, and leave no queue entry or prompt. |
| 3. Exact rate boundary | The coder uses a controlled monotonic clock in a unit test. The host exposes no clock control. | Assert five admissions, sixth `rate_limited` with `0 < retry_after_ms <= 60000`, `limit: 5`, `window_ms: 60000`, no queue entry on rejection, and independence of the reverse and another pair. The coder's test owns expiry at exactly 60,000 ms. |
| 4. Notices | An authorized `threads read THREAD_ID` exposes host notice data under `thread.messages[*].peer_notice`. Expose `sender_thread`, `recipient_thread`, `reason`, `count` and nullable `retry_after_ms` there. The retry time is the latest included throttle result and is null for other reasons. | Find the notice by the pair and reason. Verify one coalesced row, incremented count, the retry field and zero new turns or queue entries caused by the notice. |
| 5. Connector policy | `agents config CONNECTOR_ID --peer-send MODE` returns `agent.peer_send`. `agents list` returns `agents[*].peer_send`, keyed by each row's `id`. Expose a string in both shapes, with `default` for old settings. | Set each mode, read the matching list row, omit the flag in a subsequent config and verify the mode persists. |
| 6. Deleted recipient | Owner `threads delete RECIPIENT_ID` settles already-admitted queued sends as `dropped` with `peer.reason: "deleted"` on the sender receipt and a sender notice. Those records persist through restart. There is no public tombstone route. A fresh send follows #17/#19 before lookup. If it reaches lookup for a missing ID, it returns generic `not_found`. Prior delivery history does not authorize disclosure. | Queue an admitted send, delete the recipient and confirm the exact receipt and sender notice before and after restart. For a fresh unknown ID, check the normal authority gate and generic `not_found` whenever lookup is authorized. Do not expect fresh-send `reason: "deleted"` after restart. |
| 7. Restart once | A graceful owner `host stop` followed by `host start` on the same profile is sufficient independent coverage. The coder persists the same ID, origin, queue position and receipt, and keeps normal paused recovery. No new reconciliation route is needed. | Before shutdown capture the queued ID and receipt. After restart assert one matching queued entry and one still-queued sender receipt, with no peer prompt yet. Explicitly resume the recipient by ordinary Send. Require the entry to leave the queue, exactly one incoming prompt with the same `peer.id` and origin, and the original outgoing receipt to reach `delivered` in place with the matching turn ID. The coder's regression covers replay of internal events. |

### B completion rulings

| Decision | Basis and follow-up |
|---|---|
| The exact binding's revoked or denied settlement takes precedence over default automatic send. | The B1 contract preserves settled outcomes for an exact send. An allowlist or policy change can grant standing access for uncovered bindings. The developer checks settlement before the automatic return and the tester verifies the settled errors after standing access is restored. |
| Automatic peer-send authority depends on a live thread. A fresh missing or deleted target follows ordinary approval and lookup. | The public contract grants generic `not_found` after authorized lookup and reserves `deleted` for already-admitted receipts. This supersedes tombstone-based scope. Remove the dependency from authority and assert pending parity for hidden, missing and deleted targets before authorized lookup. |
| Commit peer admission and dispatch state before exposing success or submitting the recipient prompt to the adapter. | B2 promises a durable receipt and consistent replay. The wire contract requires `store_error` and zero admitted records when admission persistence fails. The developer saves the matched recipient queue or turn and sender receipt in one snapshot. Admission failure keeps the original state, creates no adapter work, and spends no rate slot. A failure during later dispatch preserves the admitted queue and receipt for retry or recovery. The reviewer checks both paths against autosave and the tester verifies the failure behavior. |
| An authorized Stop during a Send now cancellation drops undelivered peer entries and preserves the selected handoff. | B2 distinguishes ordinary Send now from an explicit Stop. The caller can be the user or a parent with `subagents.stop` authority. The existing repeat-Stop contract preserves the selected work, cancellation intent and dispatch state. The tester verifies one cancel, one handoff and zero peer prompts on both Stop entry points. |
| A successful Stop or deletion that drops admitted peers commits the queue removal, sender settlement and notices together. | B2 requires dropped peers to stay dropped on resume and stores a durable receipt for deletion. An earlier snapshot that can restore the queue after an acknowledged drop violates those guarantees. Use one chat snapshot for the affected states, including recursive recipient removal, with an API store error on write failure. Verify the stored state before relying on autosave or graceful shutdown. |
| A failed turn can dispatch an existing non-peer handoff. Other queued work stays paused. | The failure outcome sets the pause before selecting work, and both Send now and Stop exclude peers from their priority handoff. This includes failed compaction. Preserve the existing behavior and verify that explicit resume reaches the durable peer-dispatch path. |
| A deletion that fails and leaves a chat live preserves its approval status and records zero target-deleted audit events for that attempt. | The approval lifecycle ties invalidation to deletion. The current early approval write can outlive a failed chat commit. Verify independent store failures, unchanged active grants on an aborted deletion, and exactly one invalidation event per affected active grant after a successful retry. [Approval lifecycle](../../../docs/tasks/21-permission-approvals.md) · [B2 criteria](b/completion-spec.md#b2-completion-rulings) |
| Deletion that affects queued peers or active target grants uses a durable, recoverable transition before API success. | A process interruption can lose the in-memory restore token after publishing invalidations and before removing the chat on disk. A deletion with active grants and no peer queue has the same risk if it waits for autosave. Match the durable audit to committed chat removal, verify both interruption points and retry finalization without duplicate audit events. Keep the existing persistence behavior when a deletion affects neither queued peers nor active grants. |
| An affected exact approval remains unavailable while delete finalization cannot write. The matching authenticated caller receives the store error. | The in-memory settlement gate must also cover active request fallbacks in every exact-approval evaluator. Requests without that binding continue through ordinary authority, which protects target existence. A retry of Delete can return `not_found` after recovering the already committed removal. The crash fixture must cover queued receipts as well as grant-only deletion. The before-commit fixture can also establish recovery after failed intent cleanup when review confirms the same durable state. |
| Showing a Stop or Delete write failure in the desktop is a follow-up. | B2e specifies the API error, and the backend restores the chat when the peer-drop commit fails. The current desktop ignores the boolean outcome. The follow-up can surface the error through the existing desktop error presentation. |

[Wave 5 B completion specification](b/completion-spec.md)

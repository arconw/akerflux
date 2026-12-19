# Wave 5 verdict

## A. #8 Discovery and reads — ACCEPTED

**Frozen revision.** HEAD `6e04298`, tracked diff SHA-256 `2006aebc5cf13343833b46e0be15917832bcaec01fcab3a80a4a66ff12cb110d`, independent spec SHA-256 `f2c3490f5490066d19e345213bfb24dc07dfcaa1e34a52e1ba988916888daac3`, and task doc SHA-256 `e4a48f09c7c92341f58c44d5f8d29b3a98d17cb27b41c982eaab1bf41b4ca7ad`. The reviewer approved this product and spec with zero must-fix findings. The tester's focused listing-ID case passed 3/3 and the full independent suite passed 26/26, exit `0`, with zero ignored and matching before/after fingerprints. The earlier failed run overlapped compilation and a spec edit, so the clean frozen runs settle the evidence hold. The orchestrator also reports two green runs each of `chat_authority_spec` (26), `api_cli` (18), `permissions_spec` (9), and lib (206 passed, 1 ignored), with zero leaked launcher loops. The current hashes and `git diff --check` were verified. [Final delta review](reviewer.md#a-final-delta-review-4-revision-6e04298-static-narrow) · [Tester report](tester.md)

**Accepted scope.** Authority-filtered thread and ACP session discovery, independent transcript authorization, exact targeted approval and existence privacy, per-caller bounded listings and generation-fenced imports, canonical import reuse, and durable session approval evidence. The response-only picker lookup is approved after exact authorization. [Decision record](decisions.md#a2-decision-on-session-observation-provenance)

### Commit handoff

Stage exactly these 17 paths from the accepted revision. Add the two untracked deliverables explicitly. Verify the staged path list against this manifest and preserve the reviewed contents. The full working-tree fingerprint includes three formatting-only diffs outside the manifest.

```text
.agents/skills/akerflux/SKILL.md
docs/architecture.md
docs/tasks/23-discovery-reads.md
src/api/approvals.rs
src/api/catalog.rs
src/api/server.rs
src/app/controller.rs
src/app/controller/import.rs
src/app/controller/threads.rs
src/app/mod.rs
src/app/opencode_sessions.rs
src/bin/acp-fixture.rs
src/cli/mod.rs
src/ui.rs
tests/api_cli.rs
tests/chat_authority_spec.rs
tests/discovery_reads_spec.rs
```

`src/ui.rs` contains the host bridge changes required by the API. Exclude formatting-only changes in `src/api/client.rs`, `src/ui/tests.rs` and `src/ui/voice.rs`. Exclude `design/`, `.agents/prompts/`, `.agents/waves/`, `.ctx/`, and every path outside the manifest. Use explicit path staging. Do not stage a workspace-wide diff.

Commit message

```text
Scope chat and ACP session discovery to caller authority

Closes #8
```

Close #8 when the commit lands. Post this comment with the pushed commit hash in place of `<commit>` and close the issue if GitHub has not already closed it through the commit footer.

> Delivered in `<commit>`. Thread and ACP session discovery now returns metadata within the caller's authority. Transcript reads have a separate authorization check. Session listings run independently per caller, and imports reject stale or foreign listing IDs. An approved session lookup stays bound to its exact canonical target across other listing activity. The independent discovery suite passed all 26 tests, and all three focused listing-ID repeats passed on the reviewed revision.

**Open work.** Wave 5 B #7 peer send remains open and follows the A commit. The [carry-over plan](plan.md) remains in force for #19, #17, #14, #13, #16 and the scheduled remaining issues. The Wave 5 A entries for #8 are delivered by this commit. Reviewer hygiene items can wait. A future discovery doc edit can align the architecture summary with the task doc's authorized same-directory subchat lookup rule.

## Earlier A evidence hold

The tester filed green T1–T4 evidence and later reported 26/26 on product `2006aebc…` and spec `79504363…`. On that pair, `listing_ids_are_fenced_across_callers_and_replays` also failed in one of three reported runs. The failing run took 49.9 s versus about 30 s. The failure is undiagnosed and a focused repeat is in progress. Hold Wave 5 A's commit and #8 closure until the focused result, full independent suite and delta review are clean on one frozen product/spec pair. [Tester report](tester.md) · [Reviewer report](reviewer.md)

The response-only `live_import_session` lookup is approved. The reviewer also required the observation regression to demonstrate that the picker lost the row before the request. The spec advanced to `f2c3490f…` during this check. It now replaces the picker with an empty listing and asserts that it has no rows. Include this version in the next frozen evidence. [Response lookup confirmation](decisions.md#a2-decision-on-session-observation-provenance) · [Corrected regression](../../../tests/discovery_reads_spec.rs#L2531)

## Earlier A delta — CHANGES REQUIRED

**Hold commit and closure.** On HEAD `6e04298`, product diff `937830e3…` and spec `c1e4dddc…`, the tester recorded 17 passed with the approved unbound session case enabled. That closes the earlier A4 coverage gap on the reviewed revision. The delta reviewer found two blocking state-isolation defects. Two of seven reported repeats failed at `sessions.import` with exit `2` in `canonical_import_stores_canonical_workspace`, consistent with the shared-state index finding. [Tester report](tester.md) · [Delta review](reviewer.md#a-delta-review-revision-6e04298-static)

1. **Coder, blocking:** Use the durable exact session approval binding and metadata in `approvals.json`. Prove another caller's scan and import cannot invalidate a valid grant.
2. **Coder, blocking:** Isolate caller listings and fence index-based imports with `listing_id`. Prove a chat cannot interrupt the owner's manual listing, that another chat cannot change a delivered index, and that reuse of a replaced listing fails with `conflict`, exit `5`, without side effects.
3. **Tester and reviewer:** Keep the approved unbound session test enabled. Add and verify both controlled regressions, retain the alias-retarget negative case, and file independent and delta evidence against one new complete frozen revision. [Ruling and exact contract](decisions.md#delta-ruling-on-caller-listings-and-durable-session-approvals)

**Wave disposition.** Both fixes stay in Wave 5 A. #8 stays open until A is accepted. Wave 5 B and Wave 6 retain their existing boundaries.

## Prior A fix list

Verified HEAD `c2b7707`, `git diff ac28f65` SHA-256 `b8782ba2…`, `discovery_reads_spec` SHA-256 `829176d5…`, and `chat_authority_spec` SHA-256 `b49ec5bd…`. `git diff --check` passes. The independent tester reports 13/13, exit 0. The reviewer rechecked all four identifiers and confirmed that the original M1–M3 symptoms are resolved. The delta review independently identified the unbounded drain. Its terminal-grant policy question is settled in [A4](decisions.md#a4-unbound-credentials-and-targeted-approvals).

### Fix list

1. **Coder, blocking:** Keep session pagination off the host request's blocking path and bound adapter paging. Preserve visible-only continuation behavior. Join a duplicate start of the active bounded scan and document state polling. The tester updates the independent polling helper before the freeze. See [A1](decisions.md#a1-session-pagination) and the [freeze follow-up](decisions.md#a1-follow-up-listing-retries-and-polling).
2. **Coder, blocking:** Bind an approved session lookup to the canonical target and preserve pending existence privacy. A retargeted alias must not reuse approval to expose another session. See [A2](decisions.md#a2-session-approval-identity-and-existence-privacy).
3. **Coder and tester, required evidence:** Verify authorized canonical alias import and same-directory subchat lookup. The independent test must perform the import and prove it reuses the expected chat. See [A3](decisions.md#a3-canonical-visibility-and-import).
4. **Coder and tester, required evidence:** Document the unbound credential boundary and cover explicit `threads.resolve` and `sessions.resolve` terminal allows followed by exact approval. Preserve empty discovery lists. See [A4](decisions.md#a4-unbound-credentials-and-targeted-approvals).
5. **Reviewer and tester, required evidence:** File a delta review and independent rerun after the fixes on the same complete frozen revision, including the tester-owned untracked spec file in the fingerprint. See [A7](decisions.md#a7-design-and-evidence).

**Commit and close:** #8 remains open and A is not ready to commit. The design approval stands and A remains backend-only. The reported pre-existing formatting and strict Clippy warnings can wait.

## B. #7 Peer send — ACCEPTED

Backend work starts on A commit `a365419`. The approved presentation follows in Wave 8.4 and #7 remains open for it. [B contract](spec-b.md)

### Independent test acceptance

**Test artifact approved. Wave 5 B requires changes.** The 43-case independent suite follows the completion specification. The tester recorded 41 passed and 2 failed, with 0 ignored. Both failures reach the intended B1 assertions. Local hashes match the report's frozen HEAD, tracked diff, independent suite and task document. [Tester evidence](b/tester.md#completion-brief-test-corrections-and-frozen-run) · [Completion specification](b/completion-spec.md)

1. Make exact revoked or denied peer-send settlements precede default automatic access. Both post-settlement sends currently succeed.
2. Derive automatic peer-send scope from a live thread. A fresh deleted ID currently returns `not_found` before the applicable approval flow.
3. Use the existing profile allow for direct owned-child `subagents.send`, with the canonical `threads.send` approval capability. Both authority regressions reach a fixture marker only after successful creation and delegation. The new route checks the profile under `threads.send` and the marker never arrives. [Developer brief](b/developer-brief.md)

Recheck the focused cases, the full peer-send and chat-authority suites, and review on the fixed frozen revision. The independent suite checks a four-hop peer chain and the separate direct-child route. The reviewer must also trace hop inheritance when direct delegation starts during a peer turn. The exact rate-window boundary has unit coverage, and the fixture does not exercise a custom connector's policy.

### B2c and B2d test acceptance

**Test artifact approved with nits. Wave 5 B requires changes.** The updated independent suite recorded 43 passed and 3 failed, with 0 ignored. HEAD, tracked diff, task doc and spec SHA-256 `7ae8988982983c736eef207b656bdd19436c7a4b97199133b12b39970ecd39a9` match the report. The three scenarios exercise the busy-target admission rollback, an accepted peer held across failed dispatch and explicit Stop during a Send now cancellation. The two timeout failures precede the downstream assertions, which require a passing run after the fixes. [Tester evidence](b/tester.md#b2cb2d-architect-ruling-tests) · [B2 criteria](b/completion-spec.md#b2-completion-rulings)

The store fixture relies on directory permissions enforced for an unprivileged host. Cover idle admission and successful retry or recovery after a failed queued dispatch with deterministic product tests or a review trace that includes their persistence order. Review the final results on a common frozen revision.

### Parent Stop and B2e test acceptance

**Test artifact approved with nits. Wave 5 B requires changes.** The 54-case suite recorded 49 passed and 5 failed, with 0 ignored. The spec SHA-256 `7e32ae029a5dff050eed24eff47c65615e413c754d8b63e08ce9054b2996cddc`, tracked diff and HEAD match the report. The parent test reaches Stop with the selected handoff and a single cancellation in flight. The in-process tests observe the backing snapshot before autosave or shutdown. The CLI fault fixture verifies that the profile directory rejects writes before checking the error response. [Tester evidence](b/tester.md#b2d-parent-stop-and-b2e-durable-stopdelete-ruling-tests)

The failing run stops in the direct deletion and Stop assertions before reaching the cascade and forced-delete branches of their combined tests. The final passing run must reach those branches. The graceful restart test verifies recovery. The in-process snapshot tests and effect-order review establish the commit boundary.

### Delete approval consistency test acceptance

**Test artifact approved. Wave 5 B requires changes.** The four new cases isolate the chat and approval directories and cover direct deletion and parent cascade under each write fault. The focused run recorded two passes for approval-store faults and two failures for chat-store faults. The latter expose two direct and four cascaded false target-deletion events while the Delete API returns `store_error`. The updated HEAD, tracked diff, task doc and spec SHA-256 `de089dcf6b45e5394b74e94b5d1e10fa94f9d4befac88a05fcb60fd3934dbcdf` match the report. [Tester evidence](b/tester.md#b2e-delete-approval-consistency-ruling-tests)

The failing branches stop at the audit assertion. The final frozen revision must pass the focused cases, including the later grant, queue and successful retry assertions, and the full 58-case suite.

### Interrupted deletion test artifact

**Changes required for the proposed crash fixture.** The preload variant stops at the first qualifying chat-directory write or a later profile-directory mutation inferred from file metadata. Those events depend on the storage implementation and can change independently of the two durability boundaries. It adds a Linux dynamic-loader and runtime C compiler dependency to the independent suite. Keep the public test that checks an empty peer queue with active grants immediately after Delete succeeds. Use the private deletion phases or a test-only checkpoint to capture and reopen the actual state at the two cuts. The preload results may be recorded as diagnostic evidence. [Developer brief](b/developer-brief.md) · [Tester brief](b/tester-brief.md)

**Revised independent artifact approved.** The preload hook and its eight tests were removed. The focused run confirms the remaining API test fails because an acknowledged Delete leaves the recipient in the persisted snapshot when it has active grants and an empty peer queue. The full suite recorded 58 passed and one failed, with 0 ignored. The spec SHA-256 `588dbcbb13b7be4ba4372b00cc27617711028e400f569a444ab6ab6bcc3d2ab0` and tracked diff `834dad1a345592c3d0075a0cf71be32c21c5f5040ad210feeb04db8a86b05ed1` match the report. The red assertion precedes the cascade branch. Acceptance requires a passing run for both branches and the developer's deterministic crash recovery evidence. [Tester evidence](b/tester.md)

### Authority during deletion recovery test acceptance

**Test artifact approved with nits. Wave 5 B requires changes.** The two focused cases recorded one pass and one failure on the matching frozen product and spec SHA-256 `75cc45be38da6ead704e8d01227142775366584e53e66bccd9a8ebc59b9137c0`. The failure collects six routes that reach `not_found` through an affected exact grant. The test verifies no new work or disclosure, unaffected grants, owner retry and one invalidation event per affected grant after recovery. The privacy comparison should normalize only the randomized scratch path. Replacing the complete error message can hide an existence hint. [Tester evidence](b/tester.md#b2e-authority-during-recovery-tests)

The public transcript test reaches the scoped chat evaluator before the direct transcript approval fallback. Verify the direct fallback through deterministic host coverage or a review trace to the shared evaluator. The synthesized snapshot exercises recovery. The developer's commit-boundary tests establish writer order. Final evidence requires a passing run of the focused cases and the full independent suite.

**Revised test artifact approved.** Spec SHA-256 `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6` matches the tester report. The privacy comparison now preserves the error message around the temporary filename. The child process receives the fixture grant through its environment, and the launcher captures the ephemeral parent grant with private permissions before promptly removing the file. The focused run still passes privacy and reproduces the six authority errors. The unbound credential regression passes with the same environment-based credential transfer. [Tester evidence](b/tester.md#recovery-test-nits-addressed)

### Final Wave 5 B acceptance

**ACCEPTED** for the #7 backend. The reviewer approved with zero findings. The independent tester reported 61 of 61 peer-send tests and 224 library tests passed, with one library test ignored. The orchestrator matched the reviewer and tester revision to the checkout fingerprints below. The local developer logs also report these totals, successful Clippy with warnings, and one legacy assertion failure in `terminal_skill`. The library run includes both queued-peer interruption points and direct exact-approval coverage. [Completion specification](b/completion-spec.md) · [Peer send task](../../../docs/tasks/24-peer-send.md)

| Frozen input | Revision or SHA-256 |
|---|---|
| HEAD | `a3654196832dc652871d742aaa5c1cd36f7e3740` |
| Tracked diff | `f8c936eff989737f8d3d6f7556068d7d21b6eeaacdee9280fa1967b40f09da35` |
| Independent test suite | `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6` |
| Deletion recovery unit tests | `d8a9b90b8b922a319640103e95bb3953c7a3d46abfaf61406921f22aa68201fa` |
| Task document | `fb33d71db8e91fb3ee6ffe140d4cc7bd429cdb8bbf361863f427a036dac05fcd` |

Accepted behavior includes exact peer-send authority and separate transcript access, FIFO delivery with durable provenance and receipts, explicit Stop and deletion of queued peers, recovery across both deletion commit boundaries, binding-specific storage errors during finalization, and the pair and hop guards.

**Open work.** Issue #7 stays open for the approved Wave 8.4 transcript, queue and notice presentation. Desktop Stop/Delete storage-error feedback and the stale `terminal_skill` expectation for unrestricted unbound discovery are separate follow-ups. The public fixture did not exercise a custom connector's peer policy. The final chat-authority regression passed all 26 tests, including the previously intermittent canonical alias import. [Carry-over plan](plan.md)

**Next issue.** Start Wave 6.1 for [#19 Permission approvals](https://github.com/arconw/akerflux/issues/19). Audit existing capability-specific scope and target validation first, especially the target chat and canonical destination of `workspace.set` and the destination approval for independent `threads.create`. Carry the accepted peer-specific exact settlement precedence into the Wave 6.3 review. [Wave 6.1 contract](plan.md#61--exact-scope-and-destination-registry)

# Wave 5 reviewer report

Reviewer role: read-only static review. No cargo run; no edits to the tree.

## A. #8 Discovery and reads

**Verdict: CHANGES REQUIRED**

### Scope and tree state

- Base: `ac28f65`. HEAD is now `c2b7707`, a design-only commit (27 files under `design/`). It touches no `src/` or `tests/` file, so the reviewed source is unchanged from the base.
- Working-tree changes reviewed: `src/api/catalog.rs`, `src/api/approvals.rs`, `src/api/server.rs`, `src/app/controller/import.rs`, `src/cli/mod.rs`, `.agents/skills/akerflux/SKILL.md`, `docs/architecture.md`, `docs/tasks/23-discovery-reads.md` (new), `tests/chat_authority_spec.rs`.
- `tests/chat_authority_spec.rs` grew after my first read (202 → 226 added lines, sha256 `b49ec5bd…`). The findings below on tests are against the new version.
- `tests/discovery_reads_spec.rs` (untracked, sha256 `829176d5…`) is not in the changed list. Not reviewed.
- Source-change hash at review: `git diff ac28f65 | sha256sum` = `b8782ba2…`.

### Findings

**Major**

**M1. Pagination cursor leaks the existence of hidden sessions.**
- Evidence: `src/api/server.rs:3858` (`import_json_for`): `next_cursor` is replaced with `"more"` when the global import state has one. The sessions array is filtered by `visible_import_indexes`; the cursor is not.
- Scenario: a chat whose visible list is empty still sees `next_cursor: "more"` when foreign adapter pages exist. That reveals that sessions it cannot see exist.
- Spec: "Session listing and state apply the same row filter on every page" (`docs/tasks/23-discovery-reads.md`).
- Fix direction: for chat callers, either fill the visible page by draining adapter pages server-side until the visible page is full or the list is exhausted, or suppress the marker unless a visible row follows. Architect to choose.

**M2. Existence oracle on out-of-scope `sessions.resolve` through the workspace argument.**
- Evidence: `src/api/server.rs:2104-2118` (parent path) and `:661-671` (generic `operation_approval_attempt`). `canonical_workspace_param` and `is_dir()` run before the authority check. A missing directory returns `invalid_params` ("workspace must be an existing directory"); an existing out-of-scope directory returns `permission_request_pending`.
- Scenario: a chat probes arbitrary host paths to learn whether directories exist.
- Spec: "targeted out-of-scope resolution producing an identical pending for existing and missing targets" (issue #8 / task doc).
- Status: the tester's new test (`tests/chat_authority_spec.rs:1455-1462`, "missing out-of-scope workspace") expects an identical pending. It fails against the current code. The spec is ahead of the code.
- Fix direction: run the authority check before the filesystem check, or return the same out-of-scope pending for a missing workspace. Note that `validate_scope` (`src/api/approvals.rs`, `validate_target`) requires an existing canonical workspace for the approval scope, so the missing-workspace case needs an architect ruling on the scope shape.

**M3. Import matching compares raw strings; resolution compares canonical paths.**
- Evidence: `src/app/controller/import.rs:143`, `:154`, `:229` compare `thread.workspace == session.workspace` exactly. `:432` stores the adapter's raw `cwd`. `sessions.resolve` and `session_visible_to_parent` (`src/api/server.rs:861-889`) canonicalise both sides.
- Scenario: the adapter reports a non-canonical path (a symlink, or `/var` vs `/private/var` on macOS). `sessions.import` finds no existing chat and creates a second one bound to the same ACP session. The collision guard (`import.rs:138-152`) counts exact matches only, so it misses the duplicate.
- Foreign selection is not possible: visibility requires every canonical match to be in scope. The failure is duplicate bindings.
- Spec: "Duplicate local chat bindings for the same ACP session are rejected" and "exact agent, ID, and canonical workspace tuple".
- Fix direction: canonicalise both sides in import matching and in the collision count, and store the canonical workspace on import.

**Minor / questions**

**m1. Terminal agent callers see unfiltered discovery.** (Architect to confirm.)
- Evidence: `visible_thread` returns `true` for non-Parent callers (`src/api/server.rs:1883`). `threads.list` uses `_ => true` (`:2316`). `visible_import_indexes` returns every row for non-Parent callers (`:915-925`).
- Effect: terminal grants see every chat's title and workspace, gated only by the grant allow list.
- Question: #8 talks about "workspace authority". Is the terminal grant meant to be profile-wide? The task doc does not say.

**m2. Global fields for chat callers.** (Nit.)
- `import_json` `agent` (`src/api/server.rs:3813`) reports the global import agent.
- `revision` and `seq` (`:1359`, `:1416`, `:1897`) are global counters that move with foreign activity. They reveal activity, not rows.
- Fix or accept.

**m3. Transcript counts on visible rows.** (Question.)
- `thread_summary` returns `messages` (`src/api/server.rs:3675`) and `active_turn` for visible threads. Both derive from the transcript. The docs permit queue counts; they do not mention message counts.

**m4. Test adequacy.**
- `error_keys` (`tests/chat_authority_spec.rs`, both the old and new helpers) compares key names only. The "identical pending" claim is not checked for message, detail, or binding fields.
- The missing-workspace case (M2) and the non-canonical duplicate (M3) are not covered by a passing test.
- The `next_cursor` marker (M1) has no test.
- `parent_event_snapshots_filter_threads_selection_and_diffs` (server.rs unit test) covers the snapshot filter.

### Checks that pass by reading

- `threads.resolve` returns metadata only (`thread_metadata`, no messages). It is not in `transcript_gated_operation` (`src/api/server.rs:3575-3587`), and `threads.read` keeps its own capability and gate.
- Approval for one capability does not satisfy another, so metadata access does not satisfy the transcript gate.
- Out-of-scope thread targets pend before any existence check (`require_scoped_chat_authority` → `request()`). In-scope missing targets also pend, because `chat_target_in_scope` is false for them.
- `sessions.resolve` never selects a chat. A same-directory lookup is prompt-free only for the caller's own segments (`session_target_in_scope`).
- `threads.list` and the snapshot `selection` are filtered. Snapshots omit diffs for chat callers.
- `sessions.import` uses the filtered index. The collision error fires only when every matching chat is in scope, so it reveals nothing foreign.

### Verdict split

- **Must fix before commit:** M1, M3. M2 must be fixed or explicitly accepted by the architect (the spec test already requires the fix).
- **Can wait:** m1–m4 (m1 pending the architect's answer).

### Open questions for the architect

1. M1: drain pages server-side, or suppress the marker?
2. M2: authority before filesystem check, or a shared pending shape for a missing workspace? If the latter, what scope does it use?
3. m1: is the terminal grant meant to see all chat metadata?
4. m3: are message and active-turn counts allowed in discovery payloads?

---

## A (re-review): frozen tree

**Verdict: CHANGES REQUIRED** (one new major defect, one behaviour decision the architect must make; M1–M3 are fixed in the way you described, with a caveat on M1).

### Fingerprint

Checked before review; all match the frozen values.
- HEAD `c2b7707`.
- `git diff ac28f65 | sha256sum` = `b8782ba2…`.
- `tests/discovery_reads_spec.rs` = `829176d5…`.
- `tests/chat_authority_spec.rs` = `b49ec5bd…`.

Static pass only; cargo not run. The "13/13" count is from the tester; I confirmed by reading that `discovery_reads_spec.rs` has 13 test functions. I did not run them.

### Claims

**M1. Drain pages, no continuation marker: implemented, with a new defect.**
- Verified: chat callers drain before the listing is built. `sessions.list` calls `drain_import_pages` at `src/api/server.rs:2680-2682`; `sessions.state` at `:2686-2688`. Chat callers get `next_cursor: null`: `import_json_for` clears it at `:4020` and `:4025-4026`. The marker is gone.
- New defect (major, must fix): `drain_import_pages` (`src/api/server.rs:987-1000`) loops while `next_cursor.is_some()` and `import_more()` succeeds. There is no page cap and no deadline. The page source is the ACP adapter, which the chat's own agent controls. An agent that returns an endless cursor chain, or the same cursor with already-seen sessions, keeps the dispatch thread inside this loop, and the loop holds `&mut Controller`. That stalls the whole host, not only the caller. The import worker's per-page `IMPORT_TIMEOUT` (`src/app/controller/import.rs:~380`) bounds each page, not the number of pages.
- Fix direction: cap the number of pages drained per request (and report partial), and bound the total time. Do not drain on the dispatch thread without both limits. The architect should also decide whether a capped result must say "incomplete" without revealing hidden rows.

**M2. Workspace oracle on `sessions.resolve`: implemented.**
- Verified: the authority check runs before the filesystem check. In dispatch, `require_session_resolve_authority` (`src/api/server.rs:2196-2198`) runs before `canonical_workspace_param` and `is_dir()` (`:2200-2208`).
- The approval scope is lexical. `lexical_absolute_workspace` (`src/api/server.rs:3633`) and `lexical_workspace_scope` (`:3676`) do no filesystem access. `validate_scope` for `sessions.resolve` checks the lexical form only (`src/api/approvals.rs:66-77`). So a missing out-of-scope path and an existing one create the same pending.
- Test: `workspace_oracle_missing_vs_out_of_scope` (`tests/discovery_reads_spec.rs:987-1030`) compares normalised payloads for both. An in-scope missing path returns `invalid_argument`, which the test pins. That reveals only in-scope absence, which the spec allows.
- Caveat (see new finding below): the `Caller::Agent` branch is not covered by this fix.

**M3. Canonical import: implemented.**
- Verified: `session.workspace` is reassigned to its canonical form before matching (`src/app/controller/import.rs:139-141`). Matching compares canonical forms on both sides (`:153`, `:164`). The dedupe in `apply_import` uses `same_workspace`, which canonicalises both sides (`:239`, `:455`). Visibility compares canonical forms (`src/api/server.rs:862-869`).
- Test: `canonical_import_does_not_duplicate` (`tests/discovery_reads_spec.rs:1033-1140`) uses a real symlink and checks the thread count and that the binding is not duplicated. It would catch the pre-fix behaviour.
- Residual (minor): `canonical_workspace(&thread.workspace)` returns `None` for a chat whose directory no longer exists, so that chat is not matched and a duplicate can still be created. Edge case.

### Minor items, re-checked

**m1. Terminal agent callers: changed, and now a new major.**
- The implementation chose "terminal grants see no discovery". `caller_can_see_thread` returns `false` for `Caller::Agent` (`src/api/server.rs:916-921`). `visible_import_indexes` returns `false` for it (`:971`). `import_json_for` returns an empty payload for it (`:~3985`).
- New block (major): `src/api/server.rs:2211-2217` runs for `Caller::Agent` with `threads.read` or `threads.resolve` and passes `in_scope = caller_can_see_thread(...) = false`. That block does not exist at the base (`ac28f65`). It makes a terminal grant that explicitly allows `threads.read` or `threads.resolve` pend on every call until an approval exists. The grant's allow list is ignored for those two operations.
- Same for `sessions.resolve`: `require_session_resolve_authority` returns `in_scope = false` for `Caller::Agent` (`src/api/server.rs:1084-1113`), so an explicitly allowed terminal grant always pends.
- Silent empty result: `threads list` and `sessions state` return empty for a terminal grant with an explicit `threads.list` allow. The test `unbound_credential_is_scoped_to_its_requests` (`tests/discovery_reads_spec.rs:1142+`) pins that empty result. #8 asks for "a message that says which policy blocks it". A silent empty list does not meet that, and #19 says no supported grant should be silently denied.
- **Architect decision (must decide before commit):** (a) terminal grants get workspace-independent discovery governed by their allow list, or (b) terminal grants get no discovery, and the response says so explicitly and their `threads.read` / `threads.resolve` / `sessions.resolve` either honour the grant or return a named denial. The current code does neither (b) cleanly nor (a).

**m2. Global fields for chat callers: still open (minor).**
- `import_json_for` leaves `agent` unchanged for chat callers (`src/api/server.rs:~3995`).
- `revision` and `seq` are global (`:1446`, `:1507`, `:1987`).

**m3. Transcript counts: still open (question).**
- `thread_summary` still returns `messages` (`src/api/server.rs:3831`) for visible threads.

**m4. Test adequacy.**
- Fixed: `normalize_error` (`tests/discovery_reads_spec.rs:483-490`) compares the full error payload, removing only `request_id` and `grant_id`. That closes my key-only complaint.
- Gaps (can wait, except where noted):
  - `pagination_pages_only_visible_rows` (`:921-980`) has an `if` on the cursor that is never taken, because chat callers always get `null`. Only the `else` branch runs.
  - Nothing tests an endless adapter page chain, so the M1 defect is untested (must add with the fix).
  - Nothing tests a terminal grant with an explicit `threads.read`, `threads.resolve` or `sessions.resolve` allow (follows the architect decision above).

### Verdict split

- **Must fix before commit:** the unbounded drain (M1 defect) and the add-on test for it.
- **Must decide, then fix, before commit:** terminal-grant behaviour for `threads.list`, `threads.read`, `threads.resolve`, `sessions.resolve` and `sessions.state` (m1).
- **Can wait:** m2, m3, and the m4 gaps other than the two above.

### Open questions for the architect

1. M1 drain: on hitting the page or time cap, return partial results (with a marker that reveals nothing hidden) or fail?
2. m1: which of option (a) or (b) above applies to terminal grants?
3. m3: are transcript-derived counts (`messages`, `active_turn`) allowed in discovery payloads?

---

## A delta review: revision 6e04298 (static)

**Verdict: CHANGES REQUIRED.** The bounded listing (A1) meets its page-cap, deadline, and finite-paging requirements. The binding (A2) is not bypassable by an alias retarget. But the binding check and the listing lifecycle share one global import state, so one caller's activity can invalidate another caller's approved grant, and a chat can stop the owner's manual listing.

### Fingerprints (checked)

- HEAD `6e04298`.
- `git diff 6e04298 | sha256sum` begins `937830e3…`, which matches `937830e31aa1d082`.
- `tests/discovery_reads_spec.rs` begins `c1e4dddc…`, which matches. It has 17 `#[test]` functions.
- `docs/tasks/23-discovery-reads.md` begins `3146f609…`, which matches.

Static pass only; cargo not run.

### A1. Bounded listing

**Verified:**
- Cap and deadline are enforced in the worker, not the request path. Chat `sessions.list` starts a bounded worker and returns (`src/api/server.rs:2698-2716`). Chat `sessions.state` does no paging (`:2717`). The old dispatch-thread drain is gone; `drain_import_pages` has no references in `src/`.
- Page cap: `import_pages` (`src/app/controller/import.rs`, `import_pages` ~ lines 412-500) checks `pages_fetched >= max_pages` both before a request and after each page, then sends a `Problem` ("Session listing is incomplete."). Test `bounded_paging_caps_page_count` covers it.
- Deadline: `import_timeout` (~line 505) returns the remaining budget, capped at `IMPORT_TIMEOUT`, and errors once the budget is spent. It applies to initialize, to page requests, and to the post-page check. It also applies to the OpenCode `SessionServer` path, which takes the timeout in `page` (`src/app/opencode_sessions.rs`).
- Repeated cursor: `seen_cursors` plus a check of `next` against the current and previously seen cursors (import.rs ~ lines 430-445). Test `bounded_paging_stops_on_repeated_cursor` covers it.
- Failed page: a bounded failure becomes "incomplete", not a silent truncation (`import.rs` ~ lines 440-446).
- No intermediate cursor: bounded `Page` events send `next_cursor: None` (`import.rs` ~ line 457). Chat `sessions.state` reports `loading` between pages through the event's `loading` flag, and `next_cursor` stays null.

**Join (`src/app/controller/import.rs` `bounded_import_is_active`, ~line 105; `server.rs:2701-2706`):**
- Join is limited to a bounded worker for the same agent. It starts no second worker and queues nothing, so it cannot double-page.
- A repeated `sessions.list` from a chat that finds an active bounded worker returns the current, filtered state and `started: false`.
- Owner manual paging is not joinable. `more` from a chat is ignored (`server.rs:2707`).
- Filtering happens per caller, so a join cannot expose another caller's hidden rows.
- Gap: no test drives a repeated `sessions.list` against a delayed listing. The join is covered only by code reading.

**Stuck-loading risk (minor):** if the bounded worker panics before sending a `Problem`, `loading` stays `true` and every later chat `sessions.list` joins that dead listing. The owner's manual `start_import` can recover it; a chat cannot.

### A2. Canonical session binding

**Verified:**
- The binding is stored separately from the public request. `session_bindings` (`src/api/approvals.rs`, `ApprovalFile`) is keyed by request ID, and the public `request_record` has no binding field. Test `session_resolution_binding_is_persisted_separately_from_request_metadata` covers this.
- Retarget invalidates. `require_session_resolve_authority` (`src/api/server.rs:1068-1113`) re-derives the current binding for an approved, active grant. On mismatch it calls `invalidate_grant`, which sets `Invalidated`, sets `ended_at`, and appends an audit event (`src/api/approvals.rs`, `invalidate_grant`). Then it falls through to a new request, so no replacement is authorised. Test `approved_session_alias_cannot_be_retargeted` (`tests/chat_authority_spec.rs:1739`) covers it. It asserts `grant_status: invalidated` and `status: invalidated` on the grant.
- No bypass by scope change: the scope is part of the binding key, so a different workspace is a different request.
- No bypass by reconnect: the grant key is `agent:session_id` plus owning thread, so reconnect cannot reuse a grant for a different session.
- Terminal grants: the generic `require_operation_authority` runs first for `Caller::Agent` and can return Ok on an approval. The sessions-resolve check still runs afterwards and can reject (dispatch at `server.rs:~2191-2200`), so the terminal path is not a bypass.

**Major, must fix. The binding check uses the shared, mutable import state.**
- `session_approval_binding` (`src/api/server.rs:~3790-3815`) returns `Resolved` only if the session is present in `controller.import_state().sessions` right now.
- That state is shared by every caller and every agent, and it is reset in three places:
  - `start_import_with_paging` sets `sessions` to empty and runs `stop_import_worker` (`src/app/controller/import.rs:44-80`).
  - `select_import_with_origin` calls `close_import`, which stops the worker and sets `ImportState::default()` (`import.rs:154-162, 247-250`).
  - Each new listing starts from an empty `sessions` list.
- Consequence: while a listing is in progress, or after another chat imports a session, a `Resolved` binding compares as `Unavailable`. The mismatch branch then invalidates a valid grant permanently, with an audit event, for a caller that did nothing to the session.
- Failure scenario: chat A is approved for `codex:S` in `/w`. Chat B imports any row, or starts a listing. Chat A calls `sessions.resolve` for `S` and gets `permission_request_pending` on a new request. Its approval is gone.
- Fix direction: the binding should change only when the canonical tuple changes. Compare the stored canonical workspace with the current canonicalisation of the alias, and drop the presence check from the mismatch test. If presence is needed, treat "absent from an incomplete or cleared listing" as unknown and keep the grant.

**Major, must fix. Cross-caller interference through the shared import worker.**
- `start_import_with_paging` runs `stop_import_worker()` first (`src/app/controller/import.rs:~44`). Any chat's `sessions.list`, whether bounded or manual, stops whichever worker is running: another chat's bounded listing, or the owner's manual listing.
- `bounded_import_is_active` is per agent, so a chat's `sessions.list` for codex also stops an opencode listing. The reset is global.
- Consequence: a chat can kill the owner's manual paging (no owner consent), and a chat's own listing can be replaced by another chat's. Indices a chat got from its list can then point at different rows when it calls `sessions.import` by index.
- Fix direction: the chat path must not stop or reset another caller's worker. Either queue or refuse a chat listing while another listing is active, and key the listing to the caller (or to the agent and workspace the caller may see), not one global `ImportState`.

**Minor:**
- An owner who approves a `sessions.resolve` request while the listing is partial or cleared gets an `Unavailable` binding. The grant is then useless until the session appears, and then it is invalidated. The owner-facing approval should say the session is not currently listed.
- `sessions.list` (chat) spawns an adapter process on every call that is not joined. Each call is bounded in time (32 pages, 8 s), but there is no rate limit. Pre-existing pattern; now bounded per call.
- Session count has no cap, only the page count. The memory bound is therefore per page size times 32.
- `launch(agent)` and `connection.shutdown()` in the worker are outside the deadline.

### Fixture modes

- `list-endless` returns a new session ID on every page. `list-repeat` returns the same session and cursor. `list-alias` returns the `--list-cwd` value unchanged. `list-delay-pages` and `list-marker-pages` hold pages until released.
- The product behaviour under these modes matches what a real adapter could do, so none of the modes makes the product pass where a real adapter would fail.
- `list-alias` gives an un-aliased canonical path in `unbound_resolve_requires_exact_approval` (`tests/discovery_reads_spec.rs:1456+`), so the name over-claims. The retarget test uses a real symlink (`chat_authority_spec.rs:1739`), so the alias case itself is covered.

### Widening check

- Nothing widens authorization beyond #8/#17 that I can find.
- A3, the same-directory subchat session: `session_target_in_scope` (`server.rs:886-924`) accepts a same-directory session when every matching chat is in chat scope. Per #17's table, a top-level caller may control same-directory subchats. Peer top-level chats still pend.
- A lexical approval scope for an absent directory (`validate_scope`, `approvals.rs`) cannot widen access. An approved `Unavailable` binding only yields `not_found`, and any appearance of the session invalidates it.
- Question: `workspace_in_chat_scope` (`server.rs:839-856`) lets a subchat see adapter sessions in its own directory that no chat is bound to. #17 says a subchat is "self only". Unbound sessions are not chats, so I read this as acceptable, but the architect should confirm.

### Test adequacy

- Covered: page cap, repeated cursor, failed page, endless and repeated fixtures finite, retarget invalidation, binding persisted outside request metadata, canonical import without duplication, workspace oracle, and the alias case.
- Missing (must add with the two majors): a test where a second chat imports a session, or starts a listing, while another chat holds an approved `sessions.resolve` grant, asserting the grant survives. A test where a chat's listing does not stop the owner's manual listing.
- Missing (can wait): a repeated `sessions.list` join test; a worker-panic test for stuck loading.

### Verdict split

- **Must fix before commit:** the binding-invalidation defect and the cross-caller worker interference. Both need a regression test.
- **Must decide:** whether the listing is per caller or shared (drives the fix for the two majors).
- **Can wait:** the minor items above, and the unbound-session visibility question.

---

## A final delta review: revision 6e04298 (static, per-caller listings and durable bindings)

**Verdict: CHANGES REQUIRED.** The per-caller model fixes the shared-state defects from the previous pass. The listing ID fence, the generation fence and the decision path are sound. Two product defects and four test gaps remain, and two of the test gaps are the ruling's own required regressions.

### Fingerprints (checked)

- HEAD `6e04298`.
- `git diff 6e04298 | sha256sum` begins `4c29d7bf`, which matches.
- `tests/discovery_reads_spec.rs` begins `ace331d2`, which matches. It has 22 `#[test]` functions.
- `docs/tasks/23-discovery-reads.md`: the brief gives no hash. Observed `fdaf977c`.
- Static pass only; cargo not run. The tester's 22/22 is not verified by me.

### What holds

**Listing ID (forge, replay, cross).**
- `new_listing_id` is 16 bytes from `getrandom`, hex-encoded (`src/app/controller/import.rs:246-250`).
- A caller's `sessions.import` is checked only against that caller's own state. `session_from_listing` (`import.rs:296-330`) compares the presented ID to `state.listing_id` in the caller's own listing. A foreign or stale ID returns `Changed`, which maps to conflict with the fixed message (`src/api/server.rs:~4166-4170`). No index or existence oracle is exposed.
- Owner and chat states are separate (`import_view_mut`, `import.rs:336-340`). An owner ID presented by a chat fails in the chat's state, and the reverse also holds.
- A replayed ID after a successful import fails, because `close_chat_import` removes the listing and `chat_import_state` returns nothing (`import.rs:503-508`).

**Retired generation.** A prefix change retires the view: `state.listing_id = None; view.retired = true` (`import.rs:~305-320`). Import then returns `Changed`. A replaced listing gets a new ID, so the old one fails the comparison.

**Generation fence.** `apply_import` accepts a worker event only if its owner and generation match the owner's current worker (`import.rs:527-541`). Events from a superseded worker are dropped.

**Join.** `start_chat_import_bounded` (`import.rs:~100-115`) joins only when the same caller key, same connector and a bounded worker are all still loading. It starts no second worker and returns `started: false`. The owner's manual `more` path is not reachable from a chat (`server.rs:2707` in `sessions.list`).

**Decision path does not read the picker.** The retry reads the pinned binding from `session_bindings` (`server.rs:1127-1131`). The approval-time pin uses `observed_import_session` (`server.rs:3881`). Neither reads `import_state()`. The picker is read only for visibility and import (`import_state_for`, `server.rs:4187-4196`).

**Retarget.** Invalidation needs a positive observation of the new tuple (`server.rs:~1164-1167`). `invalidate_grant` runs once, sets `ended_at`, and appends an audit event (`src/api/approvals.rs`, `invalidate_grant`). After invalidation the request is not authorised automatically (`server.rs:~1168-1174`, `in_scope: false`).

**Unbound and transcript.** An agent caller gets the empty default with a null `listing_id` (`server.rs` `import_json_for`, `Caller::Agent` branch). `transcript_gated_operation` is unchanged (`server.rs:3845`). `require_transcript_access` still applies only to parent callers (`server.rs:1369-1374`). An unbound `threads.read` needs an exact approval (`server.rs:2331`).

**Credential key.** `ImportCallerKey.credential` is `grant.id`, not the bearer token (`server.rs:4395-4398`).

### Must fix before commit

**F1. An `Unavailable` decision-time binding can never reach a fresh approval (major, product).**
- Evidence: `src/api/server.rs:~1128-1131`. For an approved, active grant, `Some(Unavailable) | None` returns `not_found` immediately. The grant stays active and no new request is created. A later observation of the tuple does not reach the mismatch branch, because that branch runs only for `Resolved`.
- Scenario: the owner approves `codex:S` while `S` is not listed. Later `S` appears. Every retry returns `not_found`, and no pending request is ever created, so the owner cannot approve again.
- Ruling: "require a fresh approval when that target becomes available."
- Fix: on an `Unavailable` binding, if a positive observation of the exact tuple now exists (`observed_import_session`), invalidate the grant once with an audit event and fall through to a fresh pending request. Otherwise keep returning `not_found` with the grant intact.

**F2. `observed_imports` grows without bound (major, product).**
- Evidence: `src/app/controller.rs:679` declares the map. The only insert is `src/app/controller/import.rs:556`, inside `apply_import`. Nothing evicts entries. Every row of every listing from every chat is retained for the life of the host.
- Scenario: a chat repeats `sessions.list` (each call starts a new bounded listing and each listing can return up to 32 pages). Each listing adds rows that are never removed. Host memory grows with agent-controlled input.
- Fix: retain only rows that a binding or a live listing still needs. Cap the map, or evict when a listing closes and no binding pins the row.

**T1. The first required regression does not run its import step (test, must fix).**
- Evidence: `tests/discovery_reads_spec.rs:1785-1944`. The comment says chat B "imports and closes its own listing". The call is `_agent_b.call("call sessions.list …")`, which joins the running scan and imports nothing. The close path is never exercised.
- Ruling regression 1 requires B to import and close, then A's retry to return exit 0, the original tuple, the same active grant ID, no new request and no invalidation audit event.
- Fix: make B perform a real `sessions.import` of a row from its own listing, then close, then check A.

**T2. The second required regression is not implemented (test, must fix).**
- Evidence: `tests/discovery_reads_spec.rs:1946-2085` (`owner_listing_is_independent_of_chat_listings`).
  - "Other chat refreshes its own listing" uses `loaded_sessions(&agent, …)`. That is the same chat handle, not a second caller.
  - The first import is asserted only as `assert_ne!(…, Some(0))` (around line 2005). That accepts any error, including unrelated failures.
  - No controlled page boundary is held, so two chat callers never progress at the same time.
  - The first chat's import never succeeds, so the claim that the saved ID survives another caller's refresh is never tested.
- Ruling regression 2 requires: a held owner listing; two chat callers listing different rows while the owner advances with `--more`; the first chat's saved ID and index importing successfully after the other chat refreshes; then a replacement and a repeated import returning conflict (exit 5) with unchanged selection and chat count; then the owner's continuation completing.
- Fix: rewrite the test to match the ruling, with two chat credentials, a `list-delay-pages` or barrier fixture, and exact exit codes.

**T3. No test covers the `Unavailable` binding (test, must fix with F1).** Neither spec file mentions it. The decision-time-unavailable branch and its liveness are untested.

**T4. Boundaries the ruling names but no test covers (test, must add).**
- A chat presenting another chat's listing ID, or the owner's, must get conflict. The only foreign-ID test (`listing_id_fences_imports`, around line 1644) runs as the owner.
- A replay of a listing ID after a successful import must get conflict. Only replacement is tested, not close.
- A retired view (prefix change) must get conflict on import.

### Can wait

- Stale comment in `tests/discovery_reads_spec.rs:1738-1741` ("hangs on product 597cf683; keep it failing loudly"). That state no longer exists; remove it.
- `None` binding returns `not_found` without the observed-row fallback (`server.rs:~1128-1131`). Unreachable for new requests, because `decide_with_session_binding` passes a binding for every `sessions.resolve` approval (`server.rs:3092`). It affects only records with no binding entry. The ruling says "preserve existing records"; if such records can exist, add the fallback.
- `chat_imports` entries are never removed when a chat is deleted (keyed by thread, `controller.rs`). Minor leak.
- A worker panic before a `Problem` event leaves `loading` true, and a chat cannot recover from it. Minor, carried from the previous pass.
- A terminal agent caller's `sessions.import` returns conflict rather than an empty result (`import_owner` returns `None`, `server.rs` `sessions.import`). Consistent with "foreign → conflict"; the architect may prefer an explicit message.

### Fixture modes

No mode gives the product an easier path than a real adapter would. `list-endless`, `list-repeat` and `list-pages` behave as adapters can. `list-alias` uses the `--list-cwd` value unchanged, so the alias-named cases do not use a real alias. The real symlink retarget is covered in `tests/chat_authority_spec.rs:1739`.

### Verdict split

- **Must fix before commit:** F1, F2, T1, T2, T3, T4.
- **No new architect decisions needed.** The ruling covers the behaviour; F1 and F2 are conformance and bounds fixes.
- **Can wait:** the minor items above.

---

## A final delta review 2: revision 6e04298 (static, after the six must-fix items)

**Verdict: CHANGES REQUIRED.** Four of your six items are verified in code and tests (F1, T1, T2, T3, T4 and the cross-caller and replay cases). Two must-fix items remain, both in product code. The first is a conformance failure against the ruling: a decision still reads the transient picker through a fallback, so an approval can pin `Unavailable` for a row that exists. The second is a host stall: the retention pass clones the whole approval list once per listed row.

### Fingerprints (checked)

- HEAD `6e04298`.
- `git diff 6e04298 | sha256sum` begins `61475c94`, which matches.
- `tests/discovery_reads_spec.rs` begins `01d991c9`, which matches. It has 25 `#[test]` functions and no `#[ignore]`.
- `docs/tasks/23-discovery-reads.md` begins `fdaf977c`, unchanged from the last pass.
- Static pass only; cargo not run. The tester's 25/25 is not verified by me.

### F1. Unavailable binding: verified

`require_session_resolve_authority` (`src/api/server.rs:~1128-1151`) handles an approved, active grant whose pinned binding is `Unavailable`.
- While no positive observation of the exact tuple exists, it returns `not_found` and makes no change. The grant stays active.
- When the tuple is observed, it calls `invalidate_grant` once (sets `ended_at`, appends an audit event) and then `require_scoped_chat_authority` with `in_scope: false`, which creates a fresh pending request.
- After invalidation the grant is no longer active, so the branch cannot run again. The invalidation happens once.

### F2. observed_imports: bounded, with an open dependency

**Units held.** The map holds one entry per exact tuple `(connector, session ID, canonical workspace)` that a live approval still needs. `approval_needs_observation` (`src/app/controller/import.rs:45-85`) decides this. An entry is needed when a request for the tuple is:
- pending; or
- approved and active with an `Unavailable` pin; or
- approved and active with a `Resolved` pin that has no metadata or a different canonical workspace.

**Eviction.** Rows are retained in `retain_approval_observations` (`import.rs:88-96`), which runs on listing events. `prune_observed_imports` (`import.rs:98-107`) runs after every page is applied (`import.rs:662`). Nothing evicts when a request is created or decided.

**Bound.** The unit test `observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings` (`import.rs:1019-1090`) shows the map does not grow across 64 listings. Its size is still set by the number of pending requests, and pending requests are not capped. That is pre-existing request growth, not a new defect.

**Must fix, product: decisions still read the transient picker.**
- `observed_import_session` (`import.rs:25-42`) falls back to every live listing's rows (`import_state()` and each `chat_import_state`) when the map has no entry.
- Four decision paths use it: the `Unavailable` branch (`server.rs:1140`), the metadata fallback (`:1190`), the retarget evidence (`:1205`), and the approval-time pin `session_approval_binding_for_request` (`:3915`). `sessions.resolve`'s response (`:2850`) also uses it, but only after the authority check.
- Failure scenario: chat A lists row R with no request outstanding, so R is not retained. A's listing is then closed by an import of another row. Chat B requests R (pending). No listing event occurs, so R is still not retained. The owner approves. `session_approval_binding_for_request` finds neither the map nor a picker row, pins `Unavailable`, and R becomes unusable until it reappears and a fresh approval is issued. The decision depends on picker timing, which the ruling forbids.
- Fix direction: retain the verified row when a request is created or when a pin is decided, so the decision reads only the retained evidence. Remove the picker fallback from decision paths. The response path (`:2850`) may keep it. The architect may prefer an explicit "not currently observed" refusal to a silent `Unavailable` pin; either way the outcome must not depend on picker state.
- Test gap: no test covers this ordering (row listed, then the listing replaced, then request, then approval). The existing cache test only covers rows observed while a request is already pending.

**Must fix, product: retention clones the whole approval list per row.**
- `approval_needs_observation` calls `approvals.requests()` (`import.rs:49`). That clones the entire request vector for every row, and `prune_observed_imports` calls it again for every map entry.
- Per page this is roughly rows × requests clones (plus entries × requests), on the controller poll path (`controller.rs:1290`, where `apply_import` runs on the dispatch thread).
- Requests are never removed, so this cost grows for the life of the host.
- Fix direction: take one snapshot of the requests per event, or index the needed tuples once per event, and reuse it for all rows.

### T1–T4: verified

- **T1, `approval_survives_another_callers_listing`** (`tests/discovery_reads_spec.rs:1785-1973`): chat B now starts its own listing, reads its row, and imports index 0 with exit 0 (asserted). The import closes B's listing. A's retry then asserts exit 0, the same tuple, the same active grant, no new request, and no invalidation audit event. The retarget step after it still follows the rule.
- **T2, `owner_listing_is_independent_of_chat_listings`** (`:1974-2113`): the owner's manual listing is held at its first page (manual paging waits for an explicit `--more`). Both chat callers list their own rows while it is held (asserted non-empty, `loaded_sessions` waits for `loading: false`). The owner's `--more` reaches `loading-more` and settles. A's saved ID and index import with exit 0 after B refreshes. A's replacement listing makes the old ID fail with exit 5, `conflict`, and the exact message. Selection and chat count are compared before and after. Adequate.
- **T3, `unavailable_binding_invalidates_when_tuple_appears`** (`:2114-2220`): a dangling alias gives an `Unavailable` pin at approval. The retry returns exit 5 `not_found` with the grant still active. The target is created and the owner's listing observes it. The retry then produces exactly one `invalidated` grant status, `ended_at` set, one audit event, and a fresh pending request with a new ID. Minor gap: the retry that performs the invalidation (`observed`, around `:2180`) has no assertion of its own.
- **T4, `retired_view_on_prefix_change_conflicts_on_import`** (`:2221-2317`): the owner imports the same row, which becomes bound to a chat in A's directory. A's visible set shrinks, so A's saved view's prefix changes. A's import then returns exit 5 `conflict` with the exact message. Thread count and selection are asserted unchanged. This is the architect's public route and it exercises the prefix check.
- **Cross-caller and replay, `listing_ids_are_fenced_across_callers_and_replays`** (`:2411-2475+`): another chat's ID and the owner's ID each return exit 5 `conflict`. A's own import succeeds, and a replay of the same ID returns exit 5 `conflict`. Minor gap: the foreign-ID loop checks the code and kind but not the message or the unchanged state.

### Re-check of the new tests and launchers for false passes

- **Helpers fail loudly.** `owner_json` asserts the CLI exit status. `wait_until` panics on timeout. `parse_json` panics on non-JSON output (`discovery_reads_spec.rs:73-84`). `finish_call_before` goes through `wait_until`, so a timeout panics rather than returning a passing value (`chat_authority_spec.rs:427`).
- **`is_null` assertions are guarded.** `metadata.json["thread"]["messages"].is_null()` (`discovery_reads_spec.rs:723`) follows an exit-0 assertion. `page["next_cursor"]` and `listing["selection"]` follow successful, loaded states.
- **Discovery launcher.** The wrapper runs the CLI commands with the agent's own environment (`AKERFLUX_GRANT`), so the tests use the chat credential rather than the owner's. No false pass found.
- **Chat-authority launcher.** The wrapper no longer `exec`s the fixture. It runs the fixture as a child of a shell, kills the CLI loop after it exits, and waits for it. This changes the test harness's process tree only (a shell parent; a host signal reaches the shell, not the fixture). The fixture's responses are unchanged, so it does not create a pass the product would fail. It is a harness-hygiene point.
- **Stale comment still present.** `tests/discovery_reads_spec.rs:1741` says the chat-bound test "hangs on product 597cf683; keep it failing loudly". It no longer describes the state. Remove it.

### Verdict split

- **Must fix before commit:**
  - picker fallback on decision paths (`import.rs:25-42`; `server.rs:1140, 1190, 1205, 3915`), plus a test for the listed-then-requested-then-approved ordering;
  - per-row request cloning in retention (`import.rs:45-96`).
- **Can wait:** the stale comment at `discovery_reads_spec.rs:1741`; the unasserted invalidating retry in T3; the foreign-ID message check; the chat-authority launcher's process-tree change (harness hygiene); pending-request growth (pre-existing).

### Open question for the architect

For a decision on a selector that is not currently observed, is the outcome an `Unavailable` pin (the ruling's literal case, retained-evidence based) or an explicit refusal asking the owner to wait for the row? Both satisfy the ruling if the outcome depends only on retained evidence. The current code satisfies neither.

---

## A final delta review 3: revision 6e04298 (static, after ruling (b))

**Verdict: CHANGES REQUIRED, for one test item.** The product changes implement ruling (b). I verified no picker rows are copied into evidence, the decision and retarget paths read only observations and the stored binding, and ingestion is gated. One public regression does not prove what its name claims, because its picker "replacement" still holds the row.

### Fingerprints (checked)

- HEAD `6e04298`.
- `git diff 6e04298 | sha256sum` begins `2006aebc`, which matches.
- `tests/discovery_reads_spec.rs` begins `79504363`, which matches. It has 26 `#[test]` functions and no `#[ignore]`.
- `docs/tasks/23-discovery-reads.md` begins `e4a48f09`. The last pass recorded `fdaf977c`, so the task doc changed. I re-read it: it states the (b) model, the 512 recent set, pinning, and that an unretained tuple pins `Unavailable`.
- Static pass only; cargo not run. The tester's 26/26 is not verified by me.

### Verified

**No picker copy into evidence.**
- The only writer to the evidence map is `record_import_observations` (`src/app/controller/import.rs:121-131`). Its only caller is the accepted-page path in `apply_import` (`import.rs:688-702`).
- `pin_live_approval_observations` and the close and replacement promotion paths are gone. `grep` finds no remaining references.
- `observed_import_session` (`import.rs:25-42`) is a map lookup with no picker fallback.

**Ingestion gating.** `apply_import` checks the owner's current worker generation (`import.rs:~660-670`) before it records anything. Recording uses only rows whose canonical workspace resolves and is a directory (`import.rs:~693-697`). A `Problem` event records nothing.

**Decision and retarget read only observations and the stored binding.**
- Unavailable branch: `observed_import_session` at `src/api/server.rs:1151`.
- Metadata fallback for a `Resolved` pin with no metadata: `server.rs:1202`.
- Retarget evidence: `server.rs:1217`.
- Approval-time pin: `session_approval_binding_for_request` at `server.rs:3951`.
- The durable pin itself is read from `session_binding` (`server.rs:~1138-1140`).

**Cap and pins (512).**
- Unpinned observations are kept in `observed_import_order`. `evict_unpinned_import_observations` (`import.rs:133-142`) removes the oldest unpinned entries once the set exceeds 512. Pinned entries are never removed.
- Pinned keys come from `compute_approval_pinned_session_keys` (`import.rs:~54-100`). They include every pending request, every approved active grant with an `Unavailable` pin, and every approved active grant whose `Resolved` pin lacks metadata or names a different canonical workspace.
- A key is removed from the order when pinned, and is re-added when it becomes unpinned (`refresh_approval_pins`, `import.rs:~144-185`). So the eviction order is consistent with pinning.
- Pins are refreshed when a request is created (`server.rs:809-811` for the implicit path; `server.rs:1343-1346` for the sessions path). A request therefore protects an already-recorded observation at creation time.
- Test `observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings` (`import.rs:1019-1090`) drives 64 listings through `apply_import`. It asserts the recent set stays at 512 and the pinned pending row survives listing replacement and `close_import`.

**Which observations a later request can still lose.** The cap can evict an unpinned observation that a request created later would pin. Once more than 512 newer unpinned rows have been recorded, that older row is gone, and a request for it pins `Unavailable`. The outcome depends only on adapter history, never on picker state, which is what ruling (b) allows. The task doc (line 13) states that a later request may pin only a tuple already in the recorded set. I recommend an explicit line in the doc that a row older than the recent set is not pinned.

**Coder's picker-only test.** `session_approval_binding_uses_durable_observations_not_picker_state` (`src/api/server.rs:4463-4506`) injects a row with `set_import_state_for_test` (`#[cfg(test)]`, `import.rs:15-18`). No adapter page or `apply_import` event is involved. It asserts `Unavailable` at approval, and again after `close_import`. This is a genuine picker-only injection.

**Unavailable (F1), T1–T4 and the cross-caller and replay cases.** The `Unavailable` branch (`server.rs:1140`) still invalidates once on a positive observation and otherwise returns `not_found` with the grant intact. The review-2 items are unchanged in the files I read. The launcher is unchanged since review 2. The per-row request clone is gone: `refresh_approval_pins` takes one snapshot per call.

### Must fix

**Public regression `observed_row_outlives_picker_replacement` does not prove the picker lost the row** (`tests/discovery_reads_spec.rs:2486-2600`).
- Step 2 replaces the owner's listing with another `owner_loaded_sessions` call on the same `list-alias` fixture. That fixture returns the same row for every listing, so the new picker still holds the row at request time. The assertion checks only that `listing_id` changed.
- A picker-based implementation would therefore pass this test as written. The test name claims the observation outlives picker replacement, but the picker still contains the row.
- Fix: before creating the request, make the picker lose the row, for example by listing an agent whose adapter has no matching row, or by an owner listing that excludes it. Assert the row is absent from the owner's `sessions.state` at that point. Then create the request, approve, and assert the retry returns the same metadata with the same grant, as the test already does.
- Ruling (b) asks for exactly this: the observation must outlive a picker that no longer holds the row. The coder's unit test covers the picker-only direction, but not the public outlives case.

### Architect confirmation (not a blocker)

- `live_import_session` (`import.rs:~44-58`) is still read in the `sessions.resolve` response path (`src/api/server.rs:2881-2882`), after authority and approval have been decided. It only supplies metadata for an in-scope tuple. It is not decision evidence, and nothing copies it. A tuple whose only row is in a picker can still return `not_found` for an in-scope caller after the picker is cleared. Please confirm that response-only lookups may use the picker, or switch that line to observations.

### Remaining items (can wait)

- Stale comment `tests/discovery_reads_spec.rs:1741` ("hangs on product 597cf683") is still present. Remove it.
- The invalidating retry in T3 (`observed`) is still not asserted.
- Pending requests are not capped, and each pinned pending tuple occupies a map entry. That growth is pre-existing request growth, not new.

### Verdict split

- **Must fix before commit:** the public `observed_row_outlives_picker_replacement` picker step, so the picker demonstrably lacks the row when the request is created.
- **Architect confirm:** the response-path `live_import_session` read.
- **Can wait:** the stale comment, the unasserted T3 retry, pending-request growth.

---

## A final delta review 4: revision 6e04298 (static, narrow)

**Verdict: APPROVE** for the A product and the independent spec on this revision. The one must-fix from review 3 is resolved. Two can-wait items and the architect's pending confirmation remain.

### Fingerprints (checked)

- HEAD `6e04298`.
- `git diff 6e04298 | sha256sum` begins `2006aebc`, unchanged since review 3.
- `tests/discovery_reads_spec.rs` begins `f2c3490f`, which matches. It has 26 `#[test]` functions and no `#[ignore]`.
- Static pass only; cargo not run. The tester's 26/26 and the focused 3/3 are not verified by me.

### The must-fix: resolved

`observed_row_outlives_picker_replacement` (`tests/discovery_reads_spec.rs:2486`) now does this:
1. Lists the exact row through the owner (`owner_loaded_sessions`). The row is ingested and recorded (`import.rs:688-702`).
2. Reconfigures the connector to `list-empty` (`Agent::install_with_args`, which calls `host.configure`, i.e. `agents config --command`). It then runs an owner listing. The assertions require zero rows and a new `listing_id`.
3. Creates the request, approves it, and retries. The retry must return exit 0, the exact tuple, and the fixture title `Authorized alias session`. The same active grant ID must remain, with zero `invalidated` audit events.

Why this now discriminates:
- `list-empty` falls through to the default arm `_ => json!({ "sessions": [] })` (`src/bin/acp-fixture.rs:348`), so the owner's picker holds no row when the request is created. The owner state is asserted empty before the request.
- The replacement listing resets the owner's view (`import.rs:630`), so its `listing_id` is a real string. The `assert_ne!` is therefore not vacuous.
- A picker-based decision would find no row at request or approval time and pin `Unavailable`. The retry would then return `not_found`, and the test would fail. The retry succeeds only because the recorded observation supplies the pinned metadata. The retry reads the pinned metadata before any live-picker fallback, so the picker cannot supply the result.

### The rest of the test, and the rest of the spec

- The retry, grant, and invalidation assertions (`:2573-2600`) are the same ones I read in review 3.
- Function start lines are unchanged for all 25 earlier tests. The list matches review 3 exactly, from `discovery_is_scoped_to_authority` (525) through `listing_ids_are_fenced_across_callers_and_replays` (2411). The helpers `install` (266), `install_with_args` (270), `install_with_command` (275), `seed_git_workspace` (447), `grant_call` (469), `normalize_error` (486), `owner_loaded_sessions` (495) and `loaded_sessions` (504) are also in their prior positions.
- The only function that moved is the one edited. The spec's byte-level diff against its prior copy cannot be checked by me: the file is untracked, and I have no earlier copy. Unchanged line positions above the edited test are good evidence that nothing earlier changed, but they do not rule out a same-length edit inside an earlier test.

### Can wait

- Stale comment `tests/discovery_reads_spec.rs:1741` ("hangs on product 597cf683; keep it failing loudly") is still present. Remove it.
- The invalidating retry in `unavailable_binding_invalidates_when_tuple_appears` (`:2114-2220`, the `let observed = agent.call(...)` call) still has no assertion of its own. The invalidation assertions that follow would catch a failure, but the retry's own response is never checked.
- `assert_ne!` on `listing_id` would pass vacuously if the ID were null. In this test it is not null (see above), so this is a hygiene point only. Prefer `assert!(replaced["listing_id"].is_string())` plus the inequality.

### Still open from review 3 (architect)

- `live_import_session` in the `sessions.resolve` response path (`src/api/server.rs:2881-2882`). It reads picker state only to serve metadata for an already-authorized in-scope tuple. Confirm that response-only picker reads are acceptable, or switch that line to observations.

### Verdict split

- **Must fix before commit:** none on this revision.
- **Can wait:** the stale comment, the unasserted T3 retry, and the `listing_id` assertion hygiene.
- **Architect confirm:** the response-path `live_import_session` read.

---

## B. #19 Entry points

Not started. The coder has not started B. This section will be added when the coder starts it.

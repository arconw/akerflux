# Wave 5 A — architect fix list

**Status: delta fixes implemented; independent acceptance pending.** A1–A3, A8 and the caller-listing/durable-approval delta are implemented and verified on this tree. Both Wave 5 A majors remain blockers until the tester and reviewer accept the same revision. The tester owns the independent discovery spec. No commit was made.

## Revision identity

- A1–A3 comparison base: c2b7707b73c8af92043ec78843e78105f40300a7.
- A8 freeze base and current HEAD: 6e0429891e21db555b3bea2ddce0fe755253e7a9.
- Pre-delta git diff 6e04298 SHA-256: 937830e31aa1d082b0bc7af8e75dee7eba0bb5dd0536cd3e779aca1b5e21569f.
- Current git diff 6e04298 SHA-256: `4c29d7bfd1aa3aa9d84be5d2a14bee6f77aff26fd198ff9f64dfc9a9355b17c7`.
- Current untracked discovery task document SHA-256: `fdaf977c6c97cfed9cab61c6076ed13e194905fd50e998318b7619bf8e33e5ba`.
- Tester-owned untracked spec SHA-256 at the listing-hang check: `0fc05c722765e30aacb21ce0e1e49114230db142f3b0772c4d57e3a0067ee4a1`.
- The tracked diff includes an approved concurrent #5 design-page commit already on the supplied base. I did not create a commit or change branches. Separate hashes cover the untracked task document and tester-owned spec.

## Work done

1. Session listing now runs on the controller’s import worker with a 32-page cap and an 8-second total budget. Repeated cursors, page errors, page-cap exhaustion, and deadline exhaustion terminate with a generic incomplete-listing error and a null continuation. Bounded page events keep loading true between pages and never publish an intermediate cursor. The existing visibility filter remains on sessions.list and sessions.state.
2. Owner approval of sessions.resolve now persists an internal decision-time binding: the resolved connector, session ID, and canonical workspace, or Unavailable. The binding is stored separately from public request metadata in approvals.json. On retry, the current canonical tuple must match; a changed binding invalidates the active grant, sets ended_at, records an invalidated audit event, and requires a fresh request. An approved unavailable selector returns not_found and cannot authorize a later replacement.
3. Session authority now recognizes a known same-directory subchat session when that subchat is within the caller’s #17 authority. Tests prove that a canonical alias import selects the original chat without increasing the chat count, that importing a new session stores its canonical workspace, and that a known same-directory subchat session resolves without approval.
4. No terminal-grant behavior was changed. The A4 decision’s empty discovery lists and exact-target request boundary are preserved. No GUI or tester-owned spec file was edited.

## Architect decisions A4–A6

- Applied A4 as documentation only. `.agents/skills/akerflux/SKILL.md` and `docs/tasks/23-discovery-reads.md` now state that an operation-wide terminal allow permits command use but does not confer workspace or target authority. An unbound credential gets a successful empty filtered list; this is an empty authorized result, not a denial. Explicit `threads.read`, `threads.resolve` and `sessions.resolve` still require an exact-target request bound to the authenticated credential with `owning_thread: null`.
- The docs preserve the separate transcript gate and state that the same metadata filter applies to list, resolve and event resync. Approval remains credential-bound and does not widen discovery.
- A5/A6 require no product changes: global import agent, revision and seq may remain visible as synchronization metadata without row access; visible summaries may include message counts and active-turn state. Protected records, selection and content remain filtered.
- No code, tests or GUI were changed for this ruling. The final git-diff fingerprint above includes the tracked skill update; the discovery task document hash is listed separately because it is untracked.

## Architect decision A8 — repeat listing joins

- An authorized parent `sessions.list` call with `more` omitted or false joins an active bounded scan only when its connector matches. It returns the latest caller-filtered import state, `started: false`, and the existing `loading: true` without mutating the worker or controller state. This preserves the original generation, pages, accumulated rows, deadline and page budget.
- A later call starts a fresh scan after the bounded scan settles. Owner manual paging remains on its existing path, and an unbound agent still gets the empty response without starting or joining work.
- Added the controlled `list-marker-pages` ACP fixture mode. Its first page records `session/list` then waits for `--list-release-file`; the test releases it after issuing a repeated list request. The regression verifies the join response, exactly one adapter process/two page requests, and completion of the original scan.
- Added `repeated_sessions_list_joins_active_bounded_scan` in `tests/chat_authority_spec.rs`. Documented the one-start-then-poll workflow in the CLI skill and discovery task contract.

## Paging failure fixture modes

- `list-endless`: each `session/list` response contains one distinct `endless-session-N` row and a distinct `endless-cursor-N` continuation. It never naturally exhausts; the bounded scan's page budget or deadline terminates it.
- `list-repeat`: every `session/list` response contains the same `repeat-session` row and the same `repeat-cursor` continuation. The repeated-cursor guard terminates it.
- `list-error` remains unchanged and continues to return an adapter error for a failing page.
- Added unit tests `list_endless_advances_rows_and_cursors` and `list_repeat_keeps_the_same_row_and_cursor` in `src/bin/acp-fixture.rs`.

## Delta ruling — caller listings and durable session approvals

- Chat listings are now keyed by the authenticated chat ID and credential, stable across CLI connections. The owner's manual listing remains separate from chat views and desktop picker state. Start, poll, replacement, import, worker events and close use only the owning listing; only the same caller and connector can join an active bounded scan. Event scopes and resync payloads use the same caller filter.
- `sessions.list` and `sessions.state` return the caller generation's opaque `listing_id` or null. Each issued index remains attached to its canonical connector/session/workspace tuple. Appended rows keep prior indexes; a visibility shift retires the view. IPC import requires `{listing_id,index}`, and CLI import is `akerflux sessions import INDEX --listing-id ID`. Current authority and the exact tuple are checked before materialization.
- A stale, closed, replaced or foreign listing ID returns conflict `-32003` / CLI exit 5 with `Session listing changed or expired. List sessions again.` and does not change selection or chat count. A valid index absent from the current view returns not_found `-32002` / exit 5. Malformed arguments return invalid_argument `-32602` / exit 2. Catalog, task contract and skill now state these outcomes.
- Owner approval pins the exact canonical connector/session/workspace plus title and update time from the controller's tuple-keyed observed-row cache into the private `approvals.json` binding. The cache outlives picker generations, so unrelated list/import activity cannot remove the decision evidence. Matching retries return pinned metadata after recanonicalizing the lexical selector. A positively observed retarget invalidates the active grant once and opens a fresh request. Missing/unresolvable selectors, absent rows and decision-time-unavailable bindings return not_found without invalidating the grant; unavailable decisions stay closed to later arrivals. Old records without metadata use only an independently observed exact tuple, otherwise not_found with the grant intact.
- Approval target parsing selects the longest valid connector prefix, so custom connector IDs and session IDs containing colons retain the exact tuple.
- Added `session_approval_survives_other_chat_listing_and_import`: chat B completes then replaces its own listing with a marker-held scan, chat A's approved retry succeeds during that scan, and the same grant remains active after B imports and closes its listing.
- Added `caller_session_listings_are_isolated_and_import_ids_expire`: the owner manual listing remains at its page boundary while two chat callers list different rows, the owner advances with `--more`, chat B refreshes, chat A imports using its saved ID/index, and replacing A's view makes the old ID conflict without changing selection or chat count.
- Added `api::server::tests::approval_session_target_parses_connector_ids_with_colons` for the custom connector/session delimiter case.
- Updated `session_metadata_is_filtered_and_resolution_never_selects_a_chat` to exercise the separate owner manual and chat listing states. Updated `approved_session_alias_cannot_be_retargeted` to keep the real retarget invalidation case while verifying a decision-time-unavailable grant stays active and returns not_found after a later row appears. Extended `session_resolution_binding_is_persisted_separately_from_request_metadata` to prove pinned title/update metadata survives reload and stays out of public request data.
- No changes were made to `tests/discovery_reads_spec.rs`; its tester-owned hash is recorded above. The only test changes are to coder-owned `tests/chat_authority_spec.rs`, `tests/api_cli.rs`, and the approval unit test.

## Delta verification

Final commands and results on the current revision:

    cargo fmt                                      # passed
    git diff --check                               # passed
    cargo build --all-targets                      # passed, exit 0
    cargo clippy --all-targets                     # passed, exit 0; existing warnings remain
    env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --lib
                                                   # 204 passed, 0 failed, 1 ignored
    env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test api_cli -- --test-threads=1
                                                   # 17 passed, 0 failed
    env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test chat_authority_spec -- --test-threads=1
                                                   # 25 passed, 0 failed

The focused `session_approval_survives_other_chat_listing_and_import` test also passed after the strengthened replacement-scan ordering. The full final chat-authority suite includes it, `caller_session_listings_are_isolated_and_import_ids_expire`, and `approved_session_alias_cannot_be_retargeted`.

## Delta deviations and blockers

- The first sandboxed host test could not bind its local Unix socket (`Operation not permitted`); the same host-backed test passed with the required local socket execution permission. This was an environment restriction before product code ran.
- The first API/CLI attempt inherited the invoking agent's `AKERFLUX_CALLER`/endpoint/profile variables and the test host exited with status 4. Clearing those variables produced the passing 17/17 suite.
- Clippy exits 0 with existing warnings in session configuration, event subscription arity, connection setup, UI code and existing tests. The new import worker has no Clippy warning.
- The independent `tests/discovery_reads_spec.rs` suite remains unrun by the coder and untouched; the tester owns its run. Independent tester and delta reviewer evidence remain required, so both Wave 5 A majors remain open.

## Files changed for this fix list

- src/api/approvals.rs
- src/api/client.rs
- src/api/catalog.rs
- src/api/server.rs
- src/app/controller.rs
- src/app/controller/import.rs
- src/app/mod.rs
- src/app/opencode_sessions.rs
- src/bin/acp-fixture.rs
- src/cli/mod.rs
- src/ui.rs
- src/ui/tests.rs
- src/ui/voice.rs
- tests/api_cli.rs
- tests/chat_authority_spec.rs
- .agents/skills/akerflux/SKILL.md
- docs/architecture.md
- docs/tasks/23-discovery-reads.md
- .agents/waves/wave-5/coder.md

The independent tests/discovery_reads_spec.rs remained untouched by the coder; its exact hash is recorded above.

## Verification

Passed:

    rustfmt --edition 2024 --check src/bin/acp-fixture.rs
    git diff --check
    cargo build --bin acp-fixture
    cargo clippy --bin acp-fixture --tests
    cargo test --bin acp-fixture
    rustfmt --edition 2024 --check src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/bin/acp-fixture.rs tests/chat_authority_spec.rs
    git diff --check
    cargo build --all-targets
    cargo clippy --all-targets
    env -u AKERFLUX_CALLER -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE -u AKERFLUX_CLI cargo test --test chat_authority_spec repeated_sessions_list_joins_active_bounded_scan -- --test-threads=1
    env -u AKERFLUX_CALLER -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE -u AKERFLUX_CLI cargo test --test chat_authority_spec -- --test-threads=1
    rustfmt --edition 2024 --check src/api/approvals.rs src/api/catalog.rs src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/app/opencode_sessions.rs src/bin/acp-fixture.rs src/cli/mod.rs tests/api_cli.rs tests/chat_authority_spec.rs
    env -u AKERFLUX_CALLER -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE -u AKERFLUX_CLI SLINT_BACKEND=headless cargo test --lib -- --test-threads=1
    cargo test --test chat_authority_spec -- --test-threads=1
    env -u AKERFLUX_CALLER -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE -u AKERFLUX_CLI cargo test --test api_cli -- --test-threads=1
    env -u AKERFLUX_CALLER -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE -u AKERFLUX_CLI cargo test --test permissions_spec -- --test-threads=1
    cargo test --test chat_authority_spec parent_session_paging_is_bounded_and_does_not_block_host_calls -- --test-threads=1
    cargo test --test chat_authority_spec approved_session_alias_cannot_be_retargeted -- --test-threads=1
    cargo test --test chat_authority_spec known_same_directory_subchat_session_resolves_in_scope -- --test-threads=1
    cargo test --test chat_authority_spec canonical_alias_import_reuses_chat_and_stores_new_import_canonically -- --test-threads=1
    cargo test --lib api::approvals::tests::session_resolution_binding_is_persisted_separately_from_request_metadata -- --test-threads=1

Results for A8: formatting and diff checks passed; `cargo build --all-targets` passed; `cargo clippy --all-targets` exited 0 with pre-existing warnings; the focused regression passed 1/1; `chat_authority_spec` passed 23/23, including `repeated_sessions_list_joins_active_bounded_scan`. Host integration tests required local socket access because sandboxed socket binds fail.

Fixture-mode results: formatting and diff checks passed; `cargo build --bin acp-fixture` passed; `cargo clippy --bin acp-fixture --tests` exited 0 with pre-existing warnings; `cargo test --bin acp-fixture` passed 3/3, including both new mode tests.

The first default-sandbox attempt of the focused A8 test failed before the test body because the host could not bind `host.sock` (`Operation not permitted (os error 1)`). The same command with local socket access passed. The full suite was run with local socket access and passed.

Earlier A1–A3 results: library tests passed 203, failed 0, ignored 1; `chat_authority_spec` passed 22; `api_cli` passed 17; `permissions_spec` passed 9; focused A1/A2/A3 regressions passed.

    cargo test --test discovery_reads_spec -- --test-threads=1

The earlier discovery-spec result was from its then-current hash `acc5e16a5c21b38914adbcb46902c0ed18e86d3c9e496ab36b16a67dc8b6c90d`: 10 passed, 8 failed, 1 ignored. The file was subsequently updated; the current tester-owned hash is `c1e4dddc36574ba6414c70a2eeda13a39d9e9a66cd17d6d769f02f6becf1710a`, recorded at the top of this report. Per the A8 handoff and current ruling, the tester owns its run. I did not edit or rerun the tester-owned file.

Exact independent-spec failures:

- canonical_import_does_not_duplicate — tests/discovery_reads_spec.rs:244: “timed out waiting for adapter session page”
- canonical_import_stores_canonical_workspace — tests/discovery_reads_spec.rs:244: “timed out waiting for adapter session page”
- pagination_cursor_hides_when_no_visible_rows — tests/discovery_reads_spec.rs:244: “timed out waiting for adapter session page”
- pagination_pages_only_visible_rows — tests/discovery_reads_spec.rs:244: “timed out waiting for adapter session page”
- paging_harness_smoke_hidden_tail — tests/discovery_reads_spec.rs:244: “timed out waiting for agent call”
- paging_is_bounded_on_endless_and_repeated_cursors — tests/discovery_reads_spec.rs:244: “timed out waiting for agent call”
- paging_returns_visible_rows_after_hidden_pages — tests/discovery_reads_spec.rs:244: “timed out waiting for agent call”
- paging_survives_a_failed_page — tests/discovery_reads_spec.rs:244: “timed out waiting for agent call”

Other verification notes:

- The first bounded paging integration run reached an assertion with actual rows 1 and expected rows 2 (left: 1, right: 2). It exposed that the controller marked loading false after page one. Page events now preserve loading through intermediate pages; the regression passes.
- The first sandboxed host integration attempts failed with “could not bind … host.sock: Operation not permitted (os error 1)”. Rerunning socket-using suites with socket access produced the passing results above.
- The first api_cli attempt inherited AKERFLUX_CALLER/ENDPOINT/PROFILE/CLI from the invoking environment: 16 tests failed with “host exited early with exit status: 4”; host_start_failure_cleans_endpoint_and_lock reported left Some(4), right Some(3). Clearing those variables produced 17/17 passing.
- cargo fmt --all -- --check still reports unrelated existing formatting differences in src/api/client.rs, src/ui/tests.rs, and src/ui/voice.rs. Targeted rustfmt checks for the changed Rust files pass; the unrelated files were left untouched.
- Clippy exits 0 with existing warnings in session_config, server subscription setup, connection setup, UI code, and existing integration tests. No warning is from the new session-binding logic or bounded page code.

## Remaining work / handoff

The coder-owned A1–A3 and A8 cases pass. The updated independent spec is pending the tester's run; no coder-owned blocker remains. A4 behavior stayed unchanged per the architect’s decision.

## Follow-up — chat-bound session listing hang report

- Traced `sessions.list` for `Caller::Parent`: dispatch calls `start_chat_import_bounded` with the authenticated `(thread, credential)` key, then immediately serializes that caller's current listing state. A new scan uses `spawn_import`; ACP connection setup and all page requests run on the detached import worker. Repeated calls for the same caller and connector return the existing listing state without starting another worker. `Controller::poll` applies page events separately. `Caller::Agent` without a chat binding bypasses worker creation and gets the default empty state (`listing_id: null`, no sessions, `loading: false`). No path in this flow waits for pages on the request dispatch thread.
- Added `chat_bound_sessions_list_returns_own_listing_after_owner_list`: the owner first lists an alias row, then the chat-injected credential calls the JSON-RPC `sessions.list` form. It returns within 250 ms with a distinct `listing_id`; polling returns the canonicalized row under that same ID.
- Tightened `repeated_sessions_list_joins_active_bounded_scan`: start and repeat calls must each return within 250 ms, the repeat has `started: false` and preserves the same listing ID, and the marker fixture confirms the repeat did not enqueue another page. The original scan still settles with both rows.
- Added `unbound_sessions_list_returns_empty_without_starting_listing`, asserting an unbound grant gets an immediate successful empty shape for both list and state.
- Ran the current tester-owned `chat_bound_caller_gets_its_own_listing` read-only three times; all three runs passed (about 0.5 seconds each). The current untracked spec hash is `0fc05c722765e30aacb21ce0e1e49114230db142f3b0772c4d57e3a0067ee4a1`; the caller-supplied reproduction referred to spec prefix `c8b1936e`. I did not edit or format the tester file.
- Verification: `cargo fmt`; `cargo test --test chat_authority_spec -- --test-threads=1` (26 passed); focused `chat_bound_sessions_list_returns_own_listing_after_owner_list` (1 passed); focused `repeated_sessions_list_joins_active_bounded_scan` (1 passed); focused `unbound_sessions_list_returns_empty_without_starting_listing` (1 passed); tester-owned `chat_bound_caller_gets_its_own_listing` (3/3 repeated runs passed); `git diff --check` passed.
- Root-cause status: the reported hang did not reproduce on the supplied product diff (the product diff fingerprint before these test-only changes was `597cf683cd448e0ea6981ecffc02b2571c46dfd0228d7132692bae57d06adb37`). The A implementation already dispatches asynchronously. I made no product-code change because a speculative change to a nonblocking path would add risk without explaining the reported timeout. The earlier failure remains unverified against the caller-referenced spec revision; if it still occurs there, that precise spec revision or its failing trace is needed to identify a missing condition.

## Fixture behavior confirmation — read-only

1. `list-delay-pages` sleeps 300 ms before each `session/list` response. An empty cursor returns `slow-page-a` with `nextCursor: slow-page-2`; a request carrying `slow-page-2` returns `slow-page-b` with no cursor. A bounded chat listing automatically requests the next adapter page, so the 300 ms second-page delay leaves an observable interval with page A and `loading: true` while another caller can list. It is a delay, not an indefinite marker gate. `parent_session_paging_is_bounded_and_does_not_block_host_calls` verifies the two rows and that unrelated host calls return during paging.
2. Owner `sessions.list` with `more: true` routes to `Controller::import_more()`. For a manual listing the worker sends page one, then waits for `ImportCommand::Next`; `import_more()` sends that command to the same worker and sets the same owner state loading. `caller_session_listings_are_isolated_and_import_ids_expire` verifies a real owner continuation with the same listing ID after chat A and B list, and `tests/app_controller.rs` covers manual page continuation directly. The current tester-owned `owner_listing_is_independent_of_chat_listings` case uses `list-alias`, which returns no cursor, so its `more: true` call does not prove a continuation. To test a held owner continuation after another caller imports, configure the owner's connector with `list-pages` or `list-delay-pages` and place the owner's `more: true` after that import. No new mode is needed for the manual pause; `list-delay-pages` adds a 300 ms response delay after continuation. An indefinite page-two marker gate would need a new fixture mode/flag, but the current contract does not require that.
- No product or fixture source was changed for the behavior confirmation; the test-launcher-only change is recorded below.

## Harness leak fix — test launcher only

- Changed the agent launcher in `tests/chat_authority_spec.rs`: it records the polling subshell PID, runs the fixture in the foreground instead of `exec`ing it, saves the fixture exit status, kills and waits for the polling loop, then exits with the saved status. This stops one polling loop per fixture process and preserves the fixture's result.
- Searched owned test launchers: `tests/api_cli.rs` has no shared queue-polling loop. The repeated queue-loop patterns remaining in `tests/permissions_spec.rs` and `tests/entry_points_spec.rs` are tester-owned spec files, so they were left untouched; the current `tests/discovery_reads_spec.rs` launcher already saves and kills its loop.
- No Cargo command was run, keeping the tester's evidence window quiet. `git diff --check` passed.
- Current git diff 6e04298 SHA-256 after this test-only change: `4c29d7bfd1aa3aa9d84be5d2a14bee6f77aff26fd198ff9f64dfc9a9355b17c7`. The tester-owned discovery spec changed independently during this turn; its hash at the final check was `a3558666cb079a6859af716311dcc8c83a7b2eccf4e13328a61f5ac97f71d04d`. I did not edit or format it.

## Durable session retarget finding — tester handoff

- The retry uses the same lexical selector as the request key: `require_session_resolve_authority` builds the attempt from `lexical_absolute_workspace` / `lexical_workspace_scope` at `src/api/server.rs:1114-1123`. For an active approved binding, it canonicalizes that selector again at `1140-1144`, compares connector, session ID and current canonical path to the pinned tuple at `1145-1147`, and checks the observed import cache for the exact replacement tuple at `1172-1176` before invalidating at `1178-1181`.
- Positive adapter evidence is keyed by connector, session ID and canonical workspace in `src/app/controller/import.rs:25-37`, and page events populate that cache only after canonicalizing the observed row at `552-558`. Decision-time binding capture likewise requires that exact observed tuple at `src/api/server.rs:3867-3893`. On a confirmed change the code invalidates the grant and then requests fresh approval; absent evidence returns not_found without invalidating.
- The current tester-owned `approval_survives_another_callers_listing` test does not perform the claimed positive opencode observation after retarget. It repoints the alias at `tests/discovery_reads_spec.rs:1905-1907`, then immediately retries `sessions.resolve` at `1908`; there is no intervening `sessions.list` or poll for `opencode:fixture-session` at dir_b. The earlier post-approval listing at `1828` observes dir_a; the other caller's intervening scan at `1854-1857` is `codex`, not `opencode`. Therefore the current observed cache contains no exact `(opencode, fixture-session, dir_b)` tuple, and the expected invalidation at `1913-1919` is incorrect for the actions in that test. Under the ruling, the expected result without new evidence is not_found with the old grant active and no invalidation event. To test verified retarget, the spec should issue an opencode `sessions.list` after repointing and wait until the row is recorded at dir_b before retrying.
- Coder-owned `approved_session_alias_cannot_be_retargeted` already performs that positive observation: `tests/chat_authority_spec.rs:2290-2297` repoints and loads the alias row at the new canonical directory before retrying at `2299`; it then verifies invalidation, ended_at and audit at `2305-2319`.
- An unavailable selector leaves the grant intact. A decision-time `Unavailable` binding returns not_found at `src/api/server.rs:1128-1130`; a missing or unresolvable selector returns not_found at `1140-1144`; a changed tuple without positive cached evidence returns not_found at `1172-1176`. The regression at `tests/chat_authority_spec.rs:2366-2400` verifies the approved unavailable binding stays active, produces no invalidation audit event, and does not authorize a later arrival.
- No product code or tester-owned spec change was made. No Cargo command was run. Current git diff fingerprint remains `4c29d7bfd1aa3aa9d84be5d2a14bee6f77aff26fd198ff9f64dfc9a9355b17c7`; this is handed back to the architect as a test-expectation correction, not a product-code defect.

## Final delta — unavailable approvals and observation retention

- F1: `sessions.resolve` now treats an approved `Unavailable` binding as closed only while the selector is still unavailable. On retry it canonicalizes the original selector and asks `observed_import_session` for the exact connector/session/canonical-workspace row. No positive row still returns `not_found` and leaves the grant active. Once the row is positively observed, it invalidates that grant once (including `ended_at` and the audit event), then falls through to a fresh pending request. This supersedes the earlier “unavailable approval stays closed to later arrivals” behavior recorded above.
- F2: live owner/chat listing states retain their own rows; `observed_imports` now retains only exact tuples pinned by a pending or active `sessions.resolve` binding that still needs adapter evidence (pending decision capture, unavailable binding becoming available, or a legacy/moved resolved binding). The bound is one map entry per distinct exact tuple currently needed by such approvals; multiple approvals for the same tuple share one entry. Closing/replacing listings retains only pinned rows, and approval decisions, revocation, and page updates prune rows whose binding no longer needs them. A pending approval’s row is never evicted while that request still needs it, so unrelated repeated listings cannot starve the approval.
- F1 regression is covered by `approved_session_alias_cannot_be_retargeted`: the unavailable retry leaves the grant active with zero invalidations; after the fixture reports the exact row, retry returns one fresh request, the old grant is invalidated once with `ended_at` and audit, and the newly approved retry resolves the session.
- F2 regression is `observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings`: 64 listings each report 32 unrelated unique rows, while one pending approval pins one exact row; after every close, the retained map remains exactly one entry and that row remains resolvable.
- Changed files for this delta: `src/api/server.rs`, `src/app/controller/import.rs`, `tests/chat_authority_spec.rs`, and this report. `tests/discovery_reads_spec.rs` was not edited.

Verification for this delta:

    rustfmt --edition 2024 src/api/server.rs src/app/controller/import.rs tests/chat_authority_spec.rs
    cargo test --lib observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings
    cargo test --test chat_authority_spec approved_session_alias_cannot_be_retargeted
    cargo test --test chat_authority_spec approved_session_alias_cannot_be_retargeted  # rerun with local socket access
    rustfmt --edition 2024 --check src/api/server.rs src/app/controller/import.rs tests/chat_authority_spec.rs
    cargo clippy --lib
    git diff --check -- src/api/server.rs src/app/controller/import.rs tests/chat_authority_spec.rs

Results: the cache regression passed 1/1; the first integration attempt compiled but could not bind the host socket in the default sandbox (`Operation not permitted`), and the same test passed 1/1 when rerun with local socket access. Targeted rustfmt and diff checks passed. `cargo clippy --lib` exited 0 with existing warnings in `session_config`, subscription setup, connection setup, and UI code; it emitted no warning for this delta. The tester-owned discovery spec was not run during its concurrent rewrite.

Current revision evidence: `git diff HEAD | sha256sum` = `61475c946320b93881510497b23cbc0d7d3ac6a8e479344204e75c7cbd4c11f1`; current tester-owned `tests/discovery_reads_spec.rs` SHA-256 = `3c32417e24ef5d1fb07d0b1644851f546241afb097836f5a68e6fe0c42a80b6e`.

## Final delta 2 — durable-only decisions and indexed approval pins

- Decision-time and retry checks now use `observed_import_session`, which reads only the tuple-keyed durable observation map. The transient owner/chat picker lookup is a separate `live_import_session`, used only by the already-authorized in-scope `sessions.resolve` payload path after the authority/approval gate. Durable rows are recorded from adapter pages for currently pinned tuples; when a request is created while a matching row is already in a live listing, request handling promotes that adapter-observed row into the durable map before the owner can decide. Replacing or clearing the picker preserves pinned observations.
- Added `session_approval_binding_uses_durable_observations_not_picker_state`: a row present only in picker state yields `Unavailable`; after explicit durable promotion the decision binding is `Resolved`, and clearing the picker leaves the binding unchanged. The existing `approved_session_alias_cannot_be_retargeted` integration regression also passes through the real request creation, owner approval, positive retarget observation, one invalidation, and fresh request flow.
- The approval pin set is indexed by exact `(connector, session ID, canonical workspace)` tuple and refreshed once per adapter page or approval lifecycle mutation, then reused for all rows and cache pruning in that event. Before this change, each row/cache entry cloned and searched the full request list, giving O((S + P) × R) work and request-list copying per page, where R is approvals, S is page rows and P is retained observations. It is now O(R + S + P) per page, with one request-list clone and a hash set of approval-pinned tuples; membership checks per row are expected O(1).
- F1 and F2 behavior remains intact. `observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings` still retains exactly one requested tuple across 64 listings containing 2,048 unrelated unique rows. The unavailable-target case still returns not_found without evidence and invalidates exactly once only after the positive row arrives.
- Changed files for this delta: `src/api/server.rs`, `src/app/controller.rs`, `src/app/controller/import.rs`, `src/app/controller/threads.rs`, and this report. The pre-existing `tests/chat_authority_spec.rs::approved_session_alias_cannot_be_retargeted` regression was rerun but not edited in this delta. The tester-owned `tests/discovery_reads_spec.rs` was not edited.

Verification for this delta:

    rustfmt --edition 2024 src/api/server.rs src/app/controller/import.rs src/app/controller/threads.rs src/app/controller.rs tests/chat_authority_spec.rs
    cargo test --lib session_approval_binding_uses_durable_observations_not_picker_state
    cargo test --lib observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings
    cargo test --test chat_authority_spec approved_session_alias_cannot_be_retargeted  # local socket access
    rustfmt --edition 2024 --check src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/app/controller/threads.rs tests/chat_authority_spec.rs
    cargo clippy --lib
    git diff --check -- src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/app/controller/threads.rs tests/chat_authority_spec.rs

Results: the two library regressions passed 1/1 each; the focused integration regression passed 1/1 with local socket access; formatting and diff checks passed; `cargo clippy --lib` exited 0 with seven pre-existing warnings outside this delta. An intermediate integration run exposed stale pin keys after alias retargeting (expected pending, got `not_found` / RPC `-32002`); refreshing the tuple index once per adapter page fixed it, and the final run passed. No final blocker remains.

Current revision evidence: `git diff HEAD | sha256sum` = `9a4ba031d5aa955a57a5aac65ebe6c851d481d1421243c84e02639d91b6a7a37`; current tester-owned `tests/discovery_reads_spec.rs` SHA-256 = `89f5bbd5a240c34ab647a991d38966bf3ef53f042c9da89fc673e6e1049b291e`.

## Architect ruling (b) — adapter-ingested approval evidence

- Followed `.agents/waves/wave-5/decisions.md` A2 ruling: `observed_imports` is written only while `apply_import` handles an accepted worker-generation page, and only for rows whose workspace canonicalizes to an existing directory. Stored `ImportSession` rows contain connector, session ID, canonical workspace, title and update time only.
- Removed picker promotion. `pin_live_approval_observations` is gone; owner/chat close and replacement paths no longer copy picker rows. Request creation and approval lifecycle changes refresh the approval tuple index only; this pins an observation already in `observed_imports` and cannot manufacture evidence from picker state. Decision and retarget paths read the observation map and stored approval binding. The separately named `live_import_session` remains only for the already-authorized in-scope resolve response after the authority gate.
- Retention is 512 least-recently-observed unpinned tuples plus every exact observation currently needed by a pending or active approval. A page precomputes the approval-pinned tuple index once, then processes rows against that index. Before indexing, request-list cloning/search was repeated for each row and retained tuple: O((S + P) × R) per page, where R is approvals, S is page rows and P is cache entries. Now request indexing is O(R) once per page; row recording/index lookup is O(S) with a 512-entry recency queue, pruning is O(P), and pinned evidence is excluded from eviction. Overall per page is O(R + S + P) with a fixed 512-entry unpinned recent bound.
- Updated `docs/tasks/23-discovery-reads.md` with ingestion provenance, the bounded recent set, picker-only `Unavailable`, and the F1 reapproval behavior when a later exact tuple is ingested.
- Added/updated coder-owned coverage: `api::server::tests::session_approval_binding_uses_durable_observations_not_picker_state` injects a picker-only row without an adapter event and verifies the binding remains `Unavailable` before and after picker close; `app::controller::import::tests::observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings` drives accepted page events across 64 listings, checks the 512 recent + one pinned bound, and verifies picker close preserves the pin; existing `approved_session_alias_cannot_be_retargeted` still covers unavailable reapproval, audit, and verified retargeting.
- Changed files for this delta: `src/api/server.rs`, `src/app/controller.rs`, `src/app/controller/import.rs`, `src/app/controller/threads.rs`, `docs/tasks/23-discovery-reads.md`, and this report. The tester-owned `tests/discovery_reads_spec.rs` was not edited.

Verification for this delta:

    rustfmt --edition 2024 src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/app/controller/threads.rs tests/chat_authority_spec.rs
    cargo test --lib session_approval_binding_uses_durable_observations_not_picker_state
    cargo test --lib observed_import_cache_is_bounded_by_approval_pins_across_repeated_listings
    cargo test --test chat_authority_spec approved_session_alias_cannot_be_retargeted  # local socket access
    rustfmt --edition 2024 --check src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/app/controller/threads.rs tests/chat_authority_spec.rs
    cargo clippy --lib
    git diff --check -- src/api/server.rs src/app/controller.rs src/app/controller/import.rs src/app/controller/threads.rs docs/tasks/23-discovery-reads.md tests/chat_authority_spec.rs

Results: the two focused library tests passed 1/1 each; the alias integration test passed 1/1 with local socket access; formatting and diff checks passed; `cargo clippy --lib` exited 0 with seven existing warnings elsewhere in the codebase. No final blocker or deviation. No commit was made.

Current revision evidence: `git diff HEAD | sha256sum` = `2006aebc5cf13343833b46e0be15917832bcaec01fcab3a80a4a66ff12cb110d`; current tester-owned `tests/discovery_reads_spec.rs` SHA-256 = `795043632d489daea14f38d97e1f005abd59acea48314e1f052a2522afa817db`.

# Wave 6.2 independent tester report

**Status: architect-requested test revisions applied; baseline failures recorded — 2 passed, 5 failed, 0 ignored.** The public-API suite covers unbound capability-wide action/read allowances, chat-bound action/read separation and out-of-scope broad read allows, queue mutations and Send now pre-authorization state, diff/refresh/fork gates and prefix selection, non-owner move `diff: null`, exact scope controls, metadata separation and hidden/missing privacy. No product file, existing test, prior working-tree change or `.ctx` file was modified. No `.ctx` or secrets were accessed. No commit was made.

**Follow-up direct/read-dependent parity pass (current working tree): 12 passed, 5 failed, 0 ignored in `content_authority_spec`; see the follow-up section below.**

## Revisions in this tester pass

- `Host::spawn` sets `AKERFLUX_NO_SHELL_ENV=1` on the isolated host command.
- Unbound `queue.list` now seeds and approves an explicit action request before its first read, so the missing transcript gate is reached independently of broad action policy.
- Added `unbound_send_now_requires_exact_read_after_seeded_action`: explicit `queue.send_now` action approved before the first attempt, `threads.read` pending reuse, unchanged owner active/queue/handoff/cancel snapshots, then read approval and a positive retry with exactly one cancellation and one prompt dispatch.
- Revised the Send now tail to wait for both queued prompts instead of expecting the unselected prompt never to run. With the release marker left in place, the selected ALPHA prompt runs once and the unselected BETA prompt follows by normal FIFO; the test now requires both to complete once in `cancelled`, `completed`, `completed` turn order, with ALPHA before BETA in the transcript and adapter marker.
- Bound queue mutation test now checks `queue.edit` and `queue.remove` remain pending on the shared read request after action approval alone, with unchanged state and no protected response text.
- Unbound `workspace.set` keeps its standing authority and expects immediate success with a present `diff: null` rather than an action request. Both bound and unbound null checks require `.get("diff") == Some(&Value::Null)`.

## Fingerprints

- HEAD: `a3654196832dc652871d742aaa5c1cd36f7e3740` (`a365419`)
- Current tracked working-tree diff (`git diff HEAD | sha256sum`): `d0ef469ff4dc492a3e5a103e998e6f5e6bcd0ca4a07939139db740cde9265287` (the working tree already differed from the spec's `7ffa79e3...` baseline before this tester pass; the tester changed no tracked file)
- `tests/content_authority_spec.rs`: `1d645fde57f0b9e87c640011047dc213e8607d5237e31fb1582abe64e302c4b5` (git blob `7d0547d62e0acbcc2c93358388c5e9ffb6d59d8e`)
- Existing untracked independent suites unchanged: `tests/approval_bindings_spec.rs` `2e8ffc7f4225a60654879cdd106cf077ee8ef4eb62e64fa0f63561705d236d4d`, `tests/host_diagnostics_spec.rs` `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`, `tests/peer_send_spec.rs` `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6`
- `rustfmt --edition 2024 --check tests/content_authority_spec.rs`: pass
- `git diff --check`: pass

## Tests in `tests/content_authority_spec.rs`

1. `unbound_capability_allows_request_exact_action_then_exact_read`
2. `unbound_send_now_requires_exact_read_after_seeded_action`
3. `chat_bound_action_then_exact_read_and_out_of_scope_broad_read_allow`
4. `queue_mutations_and_send_now_keep_state_until_both_gates_pass`
5. `diff_refresh_and_fork_require_both_gates_and_keep_state_until_authorized`
6. `workspace_set_returns_diff_null_for_non_owners`
7. `exact_scope_controls_metadata_and_privacy`

## Baseline run

`cargo test --test content_authority_spec -- --test-threads=1`

Result after the Send now FIFO test revision: `FAILED. 2 passed; 5 failed; 0 ignored; 0 measured; 0 filtered out`, 22.45 s. The focused `unbound_send_now_requires_exact_read_after_seeded_action` run also still stops at the earlier seeded-action read gate (`FAILED. 0 passed; 1 failed`, 1.27 s), so the corrected FIFO tail is not reached on the baseline; its first failing expectation is unchanged below.

| Test | Baseline | First failing expectation |
|---|---|---|
| `unbound_capability_allows_request_exact_action_then_exact_read` | FAIL | After seeded explicit `queue.list` action approval, the first read returned exit 0 and the protected queue entries; expected exit 4 pending `threads.read`. |
| `unbound_send_now_requires_exact_read_after_seeded_action` | FAIL | After seeded explicit `queue.send_now` action approval, the first attempt returned exit 0 with `status: "accepted"` and protected queue entries; expected exit 4 pending `threads.read`. |
| `chat_bound_action_then_exact_read_and_out_of_scope_broad_read_allow` | FAIL | After `queue.list` action approval, an out-of-scope caller with a broad `threads.read` profile allow received exit 0 and the protected queue text; expected a pending exact `threads.read` request. |
| `queue_mutations_and_send_now_keep_state_until_both_gates_pass` | PASS | Chat-bound queue list/edit/remove/Send now kept queue, entries, active turn, Send now handoff and cancellation unchanged before both gates, then applied each mutation once. |
| `diff_refresh_and_fork_require_both_gates_and_keep_state_until_authorized` | FAIL | After `diff.refresh` action approval and without `threads.read` approval, the call returned exit 0 with the protected diff snapshot and `loading: true`; expected the shared pending `threads.read` request. |
| `workspace_set_returns_diff_null_for_non_owners` | FAIL | An approved non-owner same-directory `workspace.set` succeeded but returned the protected diff object; expected a present `diff: null` with the owner snapshot still available. |
| `exact_scope_controls_metadata_and_privacy` | PASS | Exact per-target read grants, metadata-only resolve, in-scope newly supplied `threads.send`, hidden/missing pending parity and pre-authorization entry/anchor privacy held. |

## Regression runs on the same baseline

| Command | Result |
|---|---|
| `cargo test --test chat_authority_spec -- --test-threads=1` | `26 passed; 0 failed; 0 ignored` |
| `cargo test --test discovery_reads_spec -- --test-threads=1` | First run: `25 passed; 1 failed; 0 ignored` (`listing_ids_are_fenced_across_callers_and_replays`: timed out waiting for agent call). Rerun: `26 passed; 0 failed; 0 ignored`. |
| `cargo test --test approval_bindings_spec -- --test-threads=1` | `23 passed; 0 failed; 0 ignored` |
| `cargo test --test permissions_spec -- --test-threads=1` | `9 passed; 0 failed; 0 ignored` |
| `cargo test --test entry_points_spec -- --test-threads=1` | `7 passed; 0 failed; 0 ignored` |
| `cargo test --test api_cli -- --test-threads=1` | `18 passed; 0 failed; 0 ignored` |
| `cargo test --test host_diagnostics_spec reachable_host_owner_agent_and_socket_access_denial -- --test-threads=1` | `1 passed; 0 failed` (6 filtered out) |
| `cargo test --test peer_send_spec -- --test-threads=1` | `61 passed; 0 failed; 0 ignored` |

The regression rows above were recorded on the same unchanged product baseline; this test-only revision changed no product file or other suite, so they were not rerun. The known `terminal_skill` listing assertion remains tracked separately and was not rerun. The passing run after the product fix is pending.

## Follow-up direct/read-dependent parity pass

Added ten independent tests to `tests/content_authority_spec.rs` without changing any product file, prior test or earlier test revision:

- `injected_manual_read_grant_without_profile_allow_requires_same_exact_read_for_direct_and_action`: first verifies the profile policy omits `threads.read`, issues `grant issue --caller fixture-reader --agent opencode --allow threads.read --inject` before launching the fixture, and checks the fixture launch probe carries `caller=agent grant=present`. Direct `threads.read` and the already-approved `queue.list` action share one exact pending read request, disclose no queue sentinel, and leave queue/active turn/messages unchanged. Approval lets both succeed and return the sentinel.
- `revoked_exact_read_precedence_blocks_direct_read_and_queue_action_with_same_binding`: standing `threads.read` allow, active `queue.list` action and approved exact read grant; after revoking that grant, direct read and the queue action both return exit 4 `grant_revoked` (`-32013`) naming the same request and grant IDs, disclose no sentinel, and change no thread, pending request, approval grant, terminal grant or audit event.
- Eight isolated legacy-store cases: bound/unbound caller × standing `threads.read` allowed/omitted × direct read/queue action. Each case writes its own seeded approvals store with one exact `threads.read` request having `status: "approved"`, `grant_id: null`, `grant_status: null`, no associated grant, seeded historical events, restarts the host, relaunches the saved bound caller chat when applicable, verifies the historical row stays readable, approves the queue action separately for action cases, and requires exit 4 `permission_denied` with no sentinel, chat mutation, pending request, approval grant, terminal grant or audit change.

### Current working-tree outcomes

`cargo test --test content_authority_spec -- --test-threads=1`

Result: `FAILED. 12 passed; 5 failed; 0 ignored; 0 measured; 0 filtered out`, 46.25 s. All seven prior tests now pass on the current working tree, as do the injected-manual-grant test, the revoked-precedence test, and three legacy direct-read cells.

| Added test | Current result | First failing expectation |
|---|---|---|
| `injected_manual_read_grant_without_profile_allow_requires_same_exact_read_for_direct_and_action` | PASS | — |
| `revoked_exact_read_precedence_blocks_direct_read_and_queue_action_with_same_binding` | PASS | — |
| `legacy_approved_none_bound_standing_allowed_direct_read` | PASS | — |
| `legacy_approved_none_bound_standing_allowed_queue_action` | FAIL | Expected exit 4 `permission_denied`; got exit 0 with the protected queue entry `SECRET_LEGACY_APPROVED_QUEUE_XYZ`. |
| `legacy_approved_none_bound_standing_omitted_direct_read` | PASS | — |
| `legacy_approved_none_bound_standing_omitted_queue_action` | FAIL | Expected `permission_denied`; got `permission_request_pending` (`-32011`) with a new request ID. |
| `legacy_approved_none_unbound_standing_allowed_direct_read` | PASS | — |
| `legacy_approved_none_unbound_standing_allowed_queue_action` | FAIL | Expected `permission_denied`; got `permission_request_pending` (`-32011`) with a new request ID. |
| `legacy_approved_none_unbound_standing_omitted_direct_read` | FAIL | Expected `permission_denied`; got `permission_request_pending` (`-32011`) with a new request ID. |
| `legacy_approved_none_unbound_standing_omitted_queue_action` | FAIL | Expected `permission_denied`; got `permission_request_pending` (`-32011`) with a new request ID. |

The legacy tests assert from the public CLI only. Each case has its own profile and seeded request so a red-path pending replacement cannot affect another matrix cell or route. The failing pending responses include a fresh request ID and therefore also indicate the expected no-new-record assertions will fail until approved-without-grant-state is handled as a settled denial rather than reopened.

### Regression runs on the same current working tree

| Command | Result |
|---|---|
| `cargo test --test chat_authority_spec -- --test-threads=1` | `26 passed; 0 failed; 0 ignored` |
| `cargo test --test discovery_reads_spec -- --test-threads=1` | `26 passed; 0 failed; 0 ignored` |
| `cargo test --test approval_bindings_spec -- --test-threads=1` | `23 passed; 0 failed; 0 ignored` |
| `cargo test --test permissions_spec -- --test-threads=1` | `9 passed; 0 failed; 0 ignored` |
| `cargo test --test entry_points_spec -- --test-threads=1` | `7 passed; 0 failed; 0 ignored` |
| `cargo test --test api_cli -- --test-threads=1` | `18 passed; 0 failed; 0 ignored` |
| `cargo test --test host_diagnostics_spec reachable_host_owner_agent_and_socket_access_denial -- --test-threads=1` | `1 passed; 0 failed` (6 filtered out) |
| `cargo test --test peer_send_spec -- --test-threads=1` | `61 passed; 0 failed; 0 ignored` |

### Fingerprints after this tester pass

- HEAD: `a3654196832dc652871d742aaa5c1cd36f7e3740` (`a365419`)
- Current tracked working-tree diff (`git diff HEAD | sha256sum`): `1f76f752aa996acd46c6f18ee073afb768f7968bf39eff305e8b23db232706e1` (the tracked working tree already carried product changes beyond the earlier tester report hash; this tester changed no tracked file)
- `tests/content_authority_spec.rs`: `2efdf5e8f9b4f03ed6c9706b504f06579fe8fd3324f286697eb1e9fe1b5a96df` (git blob `73f132edbae44821d37a34191d941d147ccd7ff1`)
- Existing untracked independent suites unchanged: `tests/approval_bindings_spec.rs` `2e8ffc7f4225a60654879cdd106cf077ee8ef4eb62e64fa0f63561705d236d4d`, `tests/host_diagnostics_spec.rs` `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`, `tests/peer_send_spec.rs` `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6`
- `rustfmt --edition 2024 --check tests/content_authority_spec.rs`: pass
- `git diff --check`: pass

The known `terminal_skill` listing assertion remains tracked separately and was not rerun. A separate pre-fix baseline run was not created because the product working tree already contains partial fixes and was preserved unchanged; the earlier baseline evidence above is retained, and the failures above are the current first failing expectations.

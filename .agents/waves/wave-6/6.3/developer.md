# Wave 6.3 developer report

Status: **not complete**. The independent `grant_lifetime_spec` suite has 4 failing cases that depend on the tester's pending CLI assertion correction. `terminal_skill` fails on clean HEAD as well. Nothing is committed.

## Implemented

- Live-session grants (`session.options`, `session.configure`, `sessions.reconnect`) capture a private effective-session identity in the same store write as the approval and grant (`SessionIdentity` in `src/domain/thread.rs`, `live_sessions` in `src/api/approvals.rs`). Public payloads stay `thread` scoped.
- A pending approval with no bound session returns `invalid_state` without saving a partial decision.
- Identity ends on any change of effective session (new binding counter on replacement, unbind, or segment switch). Reopening the same bound session keeps it.
- Settlement ends only active, verified request/grant pairs whose captured identity no longer matches the chat. Each ended grant gets one `invalidated` audit event (actor `system:session_binding_changed`), `ended_at`, and one persist.
- Session change ordering: `settle_session_identities` now persists the chat (`persist_now`) before any grant ends. If that write fails, the affected grants are fenced and the original durable session keeps working after restart. If the approval write fails after the chat write commits, the grant is fenced until a restart or a later settlement ends it once.
- `ensure_settled` reports fenced grants as `store_error` before any protected read, adapter command or implicit request.
- Verified-pair checks replace `Approved/Active` as standalone authority in `require_operation_authority`, `require_transcript_access`, `require_scoped_chat_authority`, `require_session_resolve_authority`, `require_peer_send_authority` (fails closed) and the import pin check.
- Transcript gate: standing read authority satisfies the gate before revoked/pending records, with the record left unchanged. `revoked_exact_read_blocks_the_transcript_gate_despite_explicit_read_allow` was updated for this.
- Docs: `docs/tasks/21-permission-approvals.md` (new Live sessions section, updated for chat-first ordering and verified-pair settlement) and `docs/tasks/22-chat-authority.md`.

## Deviations

- Legacy live-session grants without a captured identity are invalidated on first settlement, not left active. Standalone grant rows (request missing) are readable for audit and authorize nothing.
- Settlement and `dispatch` call `settle_session_identities` directly; the private tests call that function rather than running a full poll or API dispatch. The brief's ordering check is covered at that function, which both production paths call first.
- The developer brief's independent-suite CLI assertions (4 cases) were left as they are; see Failing below.

## Verification

Commands run from `/home/arcon/dev/akerflux` on the final code (after the chat-first settlement change). Runner: `.tmp/regress/run.sh`, logs in `.tmp/regress/*.log`, summary in `.tmp/regress/summary.txt`.

| Suite | Result |
| --- | --- |
| `cargo test --lib` | 264 passed, 0 failed, 1 ignored |
| `content_authority_spec` | 17 passed |
| `approval_bindings_spec` | 23 passed |
| `chat_authority_spec` | 26 passed |
| `discovery_reads_spec` | 26 passed (see Discovery below) |
| `permissions_spec` | 9 passed |
| `entry_points_spec` | 7 passed |
| `api_cli` | 18 passed |
| `app_controller` | 98 passed |
| `domain_store` | 22 passed |
| `subagent_stop` | 1 passed |
| `stop_all_spec` | 2 passed |
| `stop_lock_spec` | 7 passed |
| `host_diagnostics_spec` | 7 passed |
| `peer_send_spec` | 61 passed |
| `terminal_skill` | 3 passed, **1 failed** (`host_cli_terminal_policy_controls_live_agents_and_persists`, line 222) |
| `grant_lifetime_spec` | 12 passed, **4 failed** |

Other checks:
- `cargo fmt --all -- --check`: exit 0.
- rustfmt on touched source files: clean.
- `cargo clippy --all-targets`: no new warnings in touched code after fixing two in the new tests (`PathBuf` redundant conversion in `server.rs`, complex fn-pointer type in `approvals.rs`). Remaining warnings:
  - `src/api/server.rs:2355` `subscribe_authorized` too many arguments: also present on clean HEAD.
  - `src/domain/thread.rs:834` `send_prompt_with_provenance` and `:1630` `begin_turn_with_provenance` too many arguments: new in the uncommitted peer-send work, not in 6.3. Not changed.
  - `tests/grant_lifetime_spec.rs:2147`: tester-owned file, not changed.

## Failing

1. `grant_lifetime_spec` (4 cases): `contradictory_active_read_row_with_absent_grant_status_confers_no_authority`, `approved_active_read_request_without_grant_row_confers_no_authority`, `mismatched_read_grant_backlink_confers_no_authority`, `mismatched_read_grant_fields_confers_no_authority`. Each direct read is denied with the correct machine code `permission_denied` (exit 4). The test asserts a numeric RPC code in the CLI JSON, which the generic CLI `permission_denied` mapping does not print. Per the developer brief, the CLI mapping stays and the tester corrects the assertion. Earlier, with the assertion relaxed in a throwaway copy, all 16 passed.
2. `terminal_skill` `host_cli_terminal_policy_controls_live_agents_and_persists`: fails identically on clean HEAD (exported with `git archive` to `~/.tmp/bl`). Pre-existing, the known #20 listing failure.

## Discovery

`listing_ids_are_fenced_across_callers_and_replays` failed 2 of 2 in the earlier regression runs. It timed out waiting for an agent call. The host process disappeared silently between the first and second agent calls, with an empty `host.log`, and root cause is not identified. On clean HEAD the same test fails 2 of 5 runs, so this is a flaky test that predates my work. On the final code it passed 6 of 6 standalone and in the full suite run (26 of 26).

## Settlement correction (brief)

- `settle_live_sessions` required only that a request with the same ID existed. It now requires `grant_matches_request` (`ending_live_sessions`), so a contradictory row or mismatched back-link neither changes nor fences. Covered by `settlement_ends_only_verified_live_pairs_and_leaves_inconsistent_rows_intact` (positive control: coherent historical pair without identity ends once).
- `replacement_fences_while_its_chat_write_fails_and_the_original_session_survives_restart` and `committed_replacement_survives_a_failed_approval_write_and_settles_once_after_restart` replace the old test that saved the replacement by hand before settling. Both go through `settle_session_identities`.

## Hashes

- Tracked diff (`git diff --binary | sha256sum`): `506ed05b9e9fa7509e63ccc14a98be6c6b6614dc89a71efcbe796ff4c92a6f2a`
- `tests/grant_lifetime_spec.rs`: `1b62a2c8e7db4a65f29277d2ac5190d3e2c61fbc293da4e6f7e077dccfce918a`
- `tests/discovery_reads_spec.rs`: `f2c3490f5490066d19e345213bfb24dc07dfcaa1e34a52e1ba988916888daac3`
- `tests/terminal_skill.rs`: `6a7bafe286c04c2f1c9a8cf3553ad174b9ccec96da929ace41558db9aa60d8dc`

Tester-owned test files were not modified by this work.

## Housekeeping

- `.tmp/baseline` is an earlier export that failed on socket path length. It is under the gitignored `.tmp/`. A removal attempt was blocked by the harness, so it remains. `~/.tmp/bl` holds the clean HEAD export used for baseline checks.

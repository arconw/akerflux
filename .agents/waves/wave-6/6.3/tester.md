# Wave 6.3 independent baseline test report

**Status: baseline FAIL for the new contract after fixture blocker corrections — 4 passed, 12 failed in `tests/grant_lifetime_spec.rs`; 16 passed, 1 failed in `tests/content_authority_spec.rs` after the permitted #17 revoked-case update.** The accepted product tree was preserved unchanged. No product file was edited, no commit was made, and no `.ctx` or secret material was read. All commands were run from `/home/arcon/dev/akerflux` with the environment cleared by `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE`. Synthetic credentials were passed only in child environments, never in argv or report output.

## Fingerprints

- HEAD (before and after): `a3654196832dc652871d742aaa5c1cd36f7e3740`
- Tracked diff SHA-256 (`git diff --binary | sha256sum`), before and after: `459f1f6766fd4e01c04e02b8d09f364c232f4c64ae1016ec2774a65e771ec2f8`
- `git diff --check`: pass
- `rustfmt --edition 2024 --check tests/grant_lifetime_spec.rs`: pass
- `rustfmt --edition 2024 --check tests/content_authority_spec.rs`: pass

| Test file | Before | After |
|---|---|---|
| `tests/grant_lifetime_spec.rs` | absent | `1b62a2c8e7db4a65f29277d2ac5190d3e2c61fbc293da4e6f7e077dccfce918a` |
| `tests/content_authority_spec.rs` | `2efdf5e8f9b4f03ed6c9706b504f06579fe8fd3324f286697eb1e9fe1b5a96df` | `cd8e877ea1b20eb27db524f49d470713a337a1b1e3b4e86c1eb6e4bede015f94` |

The `content_authority_spec.rs` pre-edit fingerprint was verified by reconstructing the file from the final content by reversing only the two edits in the permitted revoked test; it matches the accepted Wave 6.2 fingerprint. The first baseline `tests/grant_lifetime_spec.rs` hash was `774e523e1b981af54961aa83c370c47fb9d6ad140ab9264db94c5c6e22d846b8`; the fixture blocker corrections produced `00653ee31a4e7932b918958c9273e8bcea97847a769fcdca59c858ef753255c8`, and the architect-requested corrections below produced `1b62a2c8e7db4a65f29277d2ac5190d3e2c61fbc293da4e6f7e077dccfce918a`. The tracked diff hash remained `459f1f6766fd4e01c04e02b8d09f364c232f4c64ae1016ec2774a65e771ec2f8` before and after each correction run.

Fixture blocker corrections requested by the architect:

- Both connector-switch tests now capture the original active segment, assert the replacement activates a different segment, send and complete a real owner turn on the replacement segment before `host.restart()`, and verify the thread's active segment, agent and `fixture-session` before restart. The replacement test's post-restart turn check now advances from the completed replacement turn count rather than the pre-switch count.
- `legacy_live_session_grant_without_private_binding_invalidates_on_first_use` now requires the historical request to remain readable as `approved`, accepts the linked grant and request `grant_status` as either `active` or already `invalidated` by eager startup reconciliation, and requires the saved seeded audit prefix to remain unchanged. The mandatory first-use pending response, exactly one invalidation event, `ended_at`, and subsequent fresh-approval assertions are preserved.

Architect-requested baseline test corrections:

- `normalize_error` now strips only the opaque `request_id`; the hidden/missing pending comparison keeps every other error field, and the case explicitly asserts that both pending errors have no `grant_id` key.
- Removed the legacy live-session assertion that read the private `session_bindings` layout from `approvals.json`. Public request, grant, audit and fresh-approval assertions remain intact.

Targeted verification after these corrections:

- `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test grant_lifetime_spec hidden_and_missing_live_session_targets_return_equivalent_pending_errors -- --exact --test-threads=1`: **PASS** — 1 passed, 0 failed, exit 0.
- `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test grant_lifetime_spec legacy_live_session_grant_without_private_binding_invalidates_on_first_use -- --exact --test-threads=1`: **FAIL** — expected exit 4 `permission_request_pending`, got exit 0 with `{"options":[],"usage":null,"can_compact":false}`, matching the original baseline red failure. Exit 101.
- `rustfmt --edition 2024 --check tests/grant_lifetime_spec.rs`: pass.

## Files changed by tester

- Added `tests/grant_lifetime_spec.rs` (16 independent cases) and refined it for the two fixture blockers and the two architect-requested corrections described above.
- Updated only `revoked_exact_read_precedence_blocks_direct_read_and_queue_action_with_same_binding` in `tests/content_authority_spec.rs`: omitted `threads.read` while establishing the exact read approval, kept the revoked direct/dependent assertions and state checks, then added explicit standing `threads.read` and asserted both routes succeed without changing revoked history, pending requests, grants, audit or chat state.
- Added this report.

No product or other test file was modified.

## Independent suite baseline

Command:

```
env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test grant_lifetime_spec -- --test-threads=1
```

Result after fixture blocker corrections: `FAILED. 4 passed; 12 failed; 0 ignored; 0 measured; 0 filtered out`, exit `101`, 21.92 s. The two switch tests still fail on the baseline at the earlier missing replacement invalidation, and the legacy test still fails on the baseline at the first-use pending assertion; the corrected fixture paths are ready for the candidate without changing the intended red failures.

| Test | Result | First failing assertion / observed behavior |
|---|---|---|
| `session_configure_grant_invalidates_on_connector_switch_and_requires_fresh_approval` | FAIL | After the successful connector switch, expected the old `session.configure` grant status `invalidated` with `ended_at`; got status `active`, `ended_at: null` and no invalidation audit event. Owner configure and real adapter change controls passed before the switch. |
| `stable_live_session_binding_survives_restart_and_reconnect` | PASS | Exact `session.options` and `sessions.reconnect` approvals survived host restart and reconnect of the same saved `fixture-session`; no invalidation occurred and both routes stayed usable. |
| `session_options_and_reconnect_grants_invalidate_on_connector_replacement` | FAIL | After switching connectors, expected the old `session.options` grant status `invalidated`; got `active` with `ended_at: null` (and the old reconnect grant likewise). |
| `failed_connector_switch_preserves_live_session_binding_and_grant` | PASS | A `new-fail` replacement left the thread on `codex`/`fixture-session`, kept the old grant active with no audit invalidation, and the old grant still performed a real configure change. |
| `unbound_broad_allow_does_not_authorize_session_options` | FAIL | Expected exit 4 `permission_request_pending`; got exit 0 with the protected option surface. |
| `unbound_broad_allow_does_not_authorize_session_configure` | FAIL | Expected exit 4 `permission_request_pending`; got exit 0 and the adapter changed `mode` to `code`. |
| `unbound_broad_allow_does_not_authorize_sessions_reconnect` | FAIL | Expected exit 4 `permission_request_pending`; got exit 0 `already_connected`. |
| `pending_live_session_approval_requires_a_bound_session_and_denial_settles` | FAIL | Expected approval of a missing-target live-session request to return exit 5 `invalid_state` (`-32005`) unchanged; got exit 0 with an approved request and active grant. |
| `hidden_and_missing_live_session_targets_return_equivalent_pending_errors` | PASS | All three live-session routes returned equivalent pending errors for hidden and missing targets apart from opaque request IDs, with no title/option disclosure. |
| `standing_session_options_policy_recovers_after_revoked_exact_grant` | FAIL | After adding explicit standing `session.options`, expected exit 0; got exit 4 `grant_revoked` naming the same request/grant IDs. |
| `unbound_broad_read_allow_keeps_revoked_exact_read_error` | PASS | A broad unbound `threads.read` allow still returned exit 4 `grant_revoked` with the exact IDs after revoking the targeted read grant, with no state change. |
| `contradictory_active_read_row_with_absent_grant_status_confers_no_authority` | FAIL | Expected direct read exit 4 `permission_denied`; got exit 0 with the thread and protected queue sentinel. |
| `approved_active_read_request_without_grant_row_confers_no_authority` | FAIL | Expected direct read exit 4 `permission_denied`; got exit 0 with the thread and protected queue sentinel. |
| `mismatched_read_grant_backlink_confers_no_authority` | FAIL | Expected direct read exit 4 `permission_denied`; got exit 0 with the thread and protected queue sentinel. |
| `mismatched_read_grant_fields_confers_no_authority` | FAIL | Expected direct read exit 4 `permission_denied`; got exit 0 with the thread and protected queue sentinel. |
| `legacy_live_session_grant_without_private_binding_invalidates_on_first_use` | FAIL | Expected exit 4 `permission_request_pending` and one invalidation of the legacy grant; got exit 0 with an empty option surface, so the legacy approval silently authorized first use. |

All four integrity cases loaded the read-only request status and seeded audit unchanged before the failing direct-read assertion; each includes a valid read grant as a positive control and a separately valid `queue.list` grant for the dependent protected-read check.

## Updated #17 revoked control baseline

Command:

```
env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test content_authority_spec -- --test-threads=1
```

Result after fixture blocker corrections: `FAILED. 16 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out`, exit `101`, 48.40 s. The failure is the intended red control:

- `revoked_exact_read_precedence_blocks_direct_read_and_queue_action_with_same_binding`: the earlier revoked-state assertions passed (both routes returned exit 4 `grant_revoked` with the same request/grant IDs and unchanged queue, grants, terminal grants, audit and thread). After adding explicit standing `threads.read`, the direct read still returned exit 4 `grant_revoked` with the same IDs; expected exit 0. The dependent recovery assertions were not reached on the baseline.

All other 16 Wave 6.2 content cases passed unchanged.

## Corroborating baseline suites

| Command | Result |
|---|---|
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test peer_send_spec -- --test-threads=1` | **PASS** — `61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out` (133.14 s), exit 0 |
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --lib -- --test-threads=1` | **PASS** — `248 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out` (6.38 s), exit 0; ignored `ui::terminal::tests::terminal_render_benchmark` |

## Deterministic lifecycle cases pending implementation seam

The public baseline covers replacement invalidation, restart persistence, same-binding restart/reconnect preservation, a failed connector switch preserving the original binding, legacy missing-private-binding invalidation on first use and corrupt persisted records. The brief's commit-cut/storage-fault matrix (approval write failure, authoritative replacement committed before invalidation, retry across failed invalidation write, and same-segment replacement reusing the wire ID) cannot be modeled faithfully through the accepted public APIs and there is no production transition test hook on this baseline. Those cases are recorded as pending the implementation seam, with no speculative schema or hook assumptions added to the independent suite.

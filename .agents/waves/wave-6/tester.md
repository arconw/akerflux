# Wave 6.1 — independent tester report: regular-file destination and stale pending decisions

**Status: FAIL (11 passed, 4 failed) on the new regular-file cases; both settled-conflict controls and all 9 existing tests pass.**

- HEAD: `a3654196832dc652871d742aaa5c1cd36f7e3740` (`a365419`)
- Test file: `tests/approval_bindings_spec.rs`
- Test file SHA-256 at filing: `a33521a5ea8522831279970ebd29191d3902e1cc498c1b3c2415a10d1aca6908`
- Tracked product diff SHA-256 at filing: `28585c7bcdf51dc2d35884f902b004bc2d98e4964b2e03671b2e25e4120e01b6`
- Command: `cargo test --test approval_bindings_spec -- --test-threads=1`
- Result: `11 passed; 4 failed; 0 ignored; 0 measured; 0 filtered out`, exit 101, 21.80 s
- Files changed by tester: `tests/approval_bindings_spec.rs` and this report only. No commit.

## Added tests

- `workspace_set_regular_file_destination_is_rejected`
- `threads_create_regular_file_destination_is_rejected`
- `workspace_set_stale_pending_decisions_require_current_directory`
- `threads_create_stale_pending_decisions_require_current_directory`
- `workspace_set_settled_decision_conflicts_after_destination_removal`
- `threads_create_settled_decision_conflicts_after_destination_removal`

Each regular-file request test runs the operation call with the same destination first as a regression control, then submits an explicit request with a valid caller and target and a canonical regular-file `workspace:` scope. Each stale-pending test creates two pending requests (separate approval and denial cases), removes both directories, checks owner approval and denial at the missing-directory stage, replaces both paths with regular files, checks owner approval and denial again, then restores a directory, settles the approval request, removes the directory again and checks settled-conflict precedence. The settled controls also cover restore, settlement and conflict precedence for both actions after the destination disappears.

## Exact outcomes

| Test | Result | Observed behavior |
|---|---|---|
| `workspace_set_regular_file_destination_is_rejected` | FAIL | Operation control passed. Explicit `workspace.set` request to a regular file returned exit 0 and created pending request `approval-054c...`, instead of exit 2 `invalid_argument` / `-32602`. |
| `threads_create_regular_file_destination_is_rejected` | FAIL | Operation control passed. Explicit `threads.create` request to a regular file returned exit 0 and created pending request `approval-ed9c...`, instead of exit 2 `invalid_argument` / `-32602`. |
| `workspace_set_stale_pending_decisions_require_current_directory` | FAIL | Missing-directory stage passed for both approval and denial. At the regular-file stage, approval exited 0 and settled the request as approved with an active grant; denial exited 0 and settled the separate request as denied. Both should exit 2 `invalid_argument` / `-32602` with request, grant, audit and chat state unchanged. |
| `threads_create_stale_pending_decisions_require_current_directory` | FAIL | Missing-directory stage passed for both approval and denial. At the regular-file stage, approval exited 0 and settled the request as approved with an active grant; denial exited 0 and settled the separate request as denied. Both should exit 2 `invalid_argument` / `-32602` with request, grant, audit and chat state unchanged. |
| `workspace_set_settled_decision_conflicts_after_destination_removal` | PASS | Restored directory, approved a valid request, removed the directory again, then both approve and deny returned exit 5 `conflict` / `-32003` with state unchanged. |
| `threads_create_settled_decision_conflicts_after_destination_removal` | PASS | Same settled-conflict control passed for `threads.create`. |

## Existing suite preservation

All 9 pre-existing tests in `tests/approval_bindings_spec.rs` passed unchanged. The complete file total is 11 passed, 4 failed, with the 4 failures being the new regular-file acceptance cases above.

## Defect identified

`ApprovalAttempt::validate` / `validate_destination` canonicalizes and compares the path but does not require the destination to be a directory. Canonical regular files are therefore accepted for explicit `workspace.set` and `threads.create` requests and for owner decisions on pending requests whose directory was replaced by a regular file (including denial). Operation calls already reject regular files with `invalid_argument` / `-32602`; missing-directory pending decisions already reject with `invalid_argument` / `-32602`; settled decisions already return `conflict` / `-32003` before current-directory validation.

---

# Wave 6.1 — independent tester report: create connector preflight and public alias retarget

**Status: FAIL for create connector preflight (2 failures); all 4 alias retarget tests and both approved-retry tests pass.**

- HEAD: `a3654196832dc652871d742aaa5c1cd36f7e3740` (`a365419`)
- Test file: `tests/approval_bindings_spec.rs` (now 23 tests)
- Test file SHA-256 before this round: `a33521a5ea8522831279970ebd29191d3902e1cc498c1b3c2415a10d1aca6908` (as recorded in the prior section)
- Test file SHA-256 after this round: `2f88f467faa4b49de7d0d5cbccf1dc70e377e1830709ccd6ca462e3f1a5ba5ec`
- Tracked product diff SHA-256 measured after this round: `046713b2743fab3e56fb0bbcdc97755cf63335a3a1aa6d9379ec84c6e38911f5` (tester did not modify tracked files)
- Files changed by tester: `tests/approval_bindings_spec.rs` and this report only. No commit.

## Added tests

- `threads_create_unbound_rejects_invalid_and_unavailable_connector_before_approval`
- `threads_create_chat_bound_rejects_invalid_and_unavailable_connector_before_approval`
- `threads_create_unbound_approved_retry_with_unavailable_connector_keeps_grant_active`
- `threads_create_chat_bound_approved_retry_with_unavailable_connector_keeps_grant_active`
- `workspace_set_unbound_alias_retry_stores_canonical_and_retarget_pends`
- `workspace_set_chat_bound_alias_retry_stores_canonical_and_retarget_pends`
- `threads_create_unbound_alias_retry_stores_canonical_and_retarget_pends`
- `threads_create_chat_bound_alias_retry_stores_canonical_and_retarget_pends`

## Commands and exact outcomes

- `cargo test --test approval_bindings_spec -- --test-threads=1 connector`
  - Result: `3 passed; 2 failed; 0 ignored; 0 measured; 18 filtered out`, exit 101, 5.48 s.
  - `binding_shapes_share_alias_connector_and_profile_identity` passed.
  - Both `*_approved_retry_with_unavailable_connector_keeps_grant_active` tests passed.
  - Both `*_rejects_invalid_and_unavailable_connector_before_approval` tests failed.
- `cargo test --test approval_bindings_spec -- --test-threads=1 alias_retry`
  - Result: `4 passed; 0 failed; 0 ignored; 0 measured; 19 filtered out`, exit 0, 5.28 s.
- `cargo test --test approval_bindings_spec -- --test-threads=1`
  - Result: `21 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out`, exit 101, 31.78 s.

## Outcomes by case

| Test | Result | Observed behavior |
|---|---|---|
| `threads_create_unbound_rejects_invalid_and_unavailable_connector_before_approval` | FAIL | With a valid destination and terminal `threads.create` grant, malformed `not-a-connector` returned exit 4 `permission_request_pending` / RPC `-32011` instead of exit 2 `invalid_argument` / `-32602`, created pending request `approval-...` with target `profile` and canonical `workspace:` scope, and added a `requested` audit event. Well-formed unavailable `custom:0000000000000001` returned the same pending result instead of exit 5 `invalid_state` / `-32005`. Pending and audit state changed; grants and chat list/selection stayed unchanged. |
| `threads_create_chat_bound_rejects_invalid_and_unavailable_connector_before_approval` | FAIL | Same defect for the chat-bound caller: malformed and unavailable connectors both returned exit 4 `permission_request_pending` / `-32011`, created a pending request with target `1` (caller chat) and canonical `workspace:` scope, and added audit. Expected exit 2 `invalid_argument` / `-32602` and exit 5 `invalid_state` / `-32005` with unchanged pending, grant, audit, chat list and selection. |
| `threads_create_unbound_approved_retry_with_unavailable_connector_keeps_grant_active` | PASS | Enabled connector pended at X; approval created active grant target `profile` scope X; retry with `custom:0000000000000001` returned exit 5 `invalid_state` / `-32005`, changed no pending/grant/audit/chat state, kept the grant active, and a subsequent enabled retry succeeded at canonical X. |
| `threads_create_chat_bound_approved_retry_with_unavailable_connector_keeps_grant_active` | PASS | Same approved-retry behavior for the chat-bound caller: unavailable connector stopped creation with `invalid_state`, destination grant stayed active, and enabled retry succeeded at canonical X. |
| `workspace_set_unbound_alias_retry_stores_canonical_and_retarget_pends` | PASS | Symlink alias resolving to X bound canonical X; approved retry through the alias while still resolving to X stored canonical X. Retargeting the alias to Y produced a distinct pending binding with scope Y and no chat mutation; canonical X remained authorized. |
| `workspace_set_chat_bound_alias_retry_stores_canonical_and_retarget_pends` | PASS | Same alias retry and retarget behavior for the chat-bound caller, including canonical X storage and independent pending Y binding. |
| `threads_create_unbound_alias_retry_stores_canonical_and_retarget_pends` | PASS | Alias create bound canonical X; approved retry stored canonical X and selected the new chat. Retargeting to Y produced a fresh pending binding with scope Y and no new thread or selection change; X grant stayed active and canonical X remained authorized. |
| `threads_create_chat_bound_alias_retry_stores_canonical_and_retarget_pends` | PASS | Same alias retry and retarget behavior for the chat-bound caller, with canonical X storage and Y pending without mutation. |

## Defect identified

Reproduced the review ruling: `threads.create` authorization creates an implicit pending request before validating the connector on both the unbound and chat-bound caller paths. Malformed and unavailable connector IDs therefore produce `permission_request_pending` and persist request/audit state instead of `invalid_argument` / `invalid_state` with no state change. Approved-retry behavior already stops creation and preserves the exact destination grant. All prior tests, including the regular-file and stale-decision tests, remain passing in the full file run.

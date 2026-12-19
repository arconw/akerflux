# Wave 6.1 developer record: connector preflight and single destination handoff

- HEAD: `a365419`. Working diff on top of the accepted Wave 5 B baseline. Nothing committed.
- Tracked diff SHA-256 after this round: `793f2a935acc4dfdcc9d72c9c6324e171b893f150a051928f80f8fa4ba915726`
- Tracked `src/` diff SHA-256: `1078f5cc14cd71829cbe21a653a7ba7dcb59e8800b2d272a702ac8832202082a`
- `tests/approval_bindings_spec.rs` unchanged, SHA-256 `2f88f467faa4b49de7d0d5cbccf1dc70e377e1830709ccd6ca462e3f1a5ba5ec`

## Changes

- **Connector preflight.** `Prepared::for_operation` (`src/api/server.rs`) runs in `dispatch` before any authority check. For `threads.create` it parses the connector (`invalid_argument` if malformed), resolves the destination (`invalid_argument` for a missing directory or regular file), and checks `available_for_new` (`invalid_state` if unavailable). This runs for every caller type, so no implicit request, grant, audit or chat change is recorded. The validated `AgentId` is reused by execution.
- **Single destination handoff.** `Destination::resolve` canonicalizes once per dispatch and produces both the path and the `workspace:` scope. The chat-bound and unbound approval paths, the ancestry check and both mutations (`create_thread`, `set_workspace`) take that path. The string rewrite of `params` and the re-canonicalization in helpers are removed. `workspace_scope` now formats an already-canonical path.
- **Deterministic handoff unit test.** `prepared_destination_and_connector_are_resolved_once_per_dispatch` (`src/api/server.rs`) prepares a `workspace.set` destination through a symlink, retargets the symlink, and checks that the prepared path and the approval scope still name the first directory while a fresh resolution names the second. It also checks the `threads.create` preflight errors (malformed, unavailable, regular file).
- **Task doc.** `docs/tasks/21-permission-approvals.md` gains the preflight rule and states that a destination is resolved once per dispatch.
- Clippy's `too_many_arguments` on `subscribe_authorized` is pre-existing at HEAD and not part of this change.

## Verification (same tree, after the final edits)

| Command | Result |
|---|---|
| `cargo test --test approval_bindings_spec -- --test-threads=1` | 23 passed, 0 failed (was 21 passed, 2 failed before this change) |
| `cargo test --lib` | 238 passed, 0 failed, 1 ignored (includes the new unit test) |
| `cargo test --test permissions_spec` | 9 passed, 0 failed |
| `cargo test --test chat_authority_spec` | 26 passed, 0 failed |
| `cargo test --test discovery_reads_spec` | 26 passed, 0 failed |
| `cargo test --test entry_points_spec` | 7 passed, 0 failed |
| `cargo test --test peer_send_spec` | 61 passed, 0 failed |
| `cargo test --test api_cli` | 18 passed, 0 failed |
| `cargo test --test app_controller` | 98 passed, 0 failed |
| `cargo test --test subagent_stop` | 1 passed, 0 failed |
| `cargo test --test stop_all_spec` | 2 passed, 0 failed |
| `cargo test --test stop_lock_spec` | 7 passed, 0 failed |
| `cargo test --test domain_store` | 22 passed, 0 failed |
| `cargo check --all-targets` | clean for `src/`; warnings only in untracked `tests/peer_send_spec.rs` (dead helpers) |
| `cargo fmt --check` | `src/api/server.rs` clean; `tests/approval_bindings_spec.rs` has 46 pre-existing formatting diffs in the tester's file, not changed here |

## Deviations

- `cargo fmt` diffs in `tests/approval_bindings_spec.rs` were left for the tester, who owns that file.
- Not run: `cargo test` for the whole workspace (live ACP and app tests), which the brief does not name.

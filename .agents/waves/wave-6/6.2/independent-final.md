# Wave 6.2 independent final test report

**Status: PASS on the frozen working tree.** No product or test file was edited, no commit was made, and no `.ctx` or secret material was accessed. All commands were run from `/home/arcon/dev/akerflux` with the environment cleared via `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE`.

## Tree fingerprints

- HEAD (before and after): `a3654196832dc652871742aaa5c1cd36f7e3740`
- Tracked diff SHA-256 (`git diff | sha256sum`):
  - Before (2026-12-15T13:37Z): `061144387b87f610f966d1969acdbfc601b6734064bbc110ceed7764e5c9509f`
  - After (2026-12-15T13:43:49Z): `061144387b87f610f966d1969acdbfc601b6734064bbc110ceed7764e5c9509f`
- `git diff --check` after: pass (no output)

Test suite file SHA-256 (before == after):

| File | SHA-256 |
|---|---|
| `tests/content_authority_spec.rs` | `2efdf5e8f9b4f03ed6c9706b504f06579fe8fd3324f286697eb1e9fe1b5a96df` |
| `tests/approval_bindings_spec.rs` | `2e8ffc7f4225a60654879cdd106cf077ee8ef4eb62e64fa0f63561705d236d4d` |
| `tests/peer_send_spec.rs` | `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6` |
| `tests/host_diagnostics_spec.rs` | `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9` |

## Required runs

| Command | UTC window | Result |
|---|---|---|
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test content_authority_spec -- --test-threads=1` | 2026-12-15T13:37:38Z–2026-12-15T13:38:26Z | **PASS** — `17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out` (47.51s), exit 0 |
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --lib -- --test-threads=1` | 2026-12-15T13:38:31Z–2026-12-15T13:38:37Z | **PASS** — `248 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out` (6.10s), exit 0; ignored test: `ui::terminal::tests::terminal_render_benchmark` (manual headless performance check) |

## Existing peer, approval and host suites

| Command | UTC window | Result |
|---|---|---|
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test approval_bindings_spec -- --test-threads=1` | 2026-12-15T13:38:55Z–2026-12-15T13:39:26Z | **PASS** — `23 passed; 0 failed; 0 ignored` (30.34s), exit 0 |
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test host_diagnostics_spec reachable_host_owner_agent_and_socket_access_denial -- --test-threads=1` | 2026-12-15T13:39:32Z–2026-12-15T13:39:33Z | **PASS** — `1 passed; 0 failed; 0 ignored; 6 filtered out` (0.32s), exit 0 |
| `env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test peer_send_spec -- --test-threads=1` | 2026-12-15T13:39:36Z–2026-12-15T13:41:47Z | **PASS** — `61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out` (130.23s), exit 0; four unused-function warnings in `tests/peer_send_spec.rs` only |

## Additional brief regression suites

All run with the same cleared environment and `-- --test-threads=1`:

| Suite | UTC window | Result |
|---|---|---|
| `cargo test --test chat_authority_spec -- --test-threads=1` | 2026-12-15T13:41:58Z–2026-12-15T13:42:32Z | **PASS** — `26 passed; 0 failed; 0 ignored` (32.90s), exit 0 |
| `cargo test --test discovery_reads_spec -- --test-threads=1` | 2026-12-15T13:42:32Z–2026-12-15T13:43:01Z | **PASS** — `26 passed; 0 failed; 0 ignored` (29.14s), exit 0 |
| `cargo test --test permissions_spec -- --test-threads=1` | 2026-12-15T13:43:01Z–2026-12-15T13:43:13Z | **PASS** — `9 passed; 0 failed; 0 ignored` (11.74s), exit 0 |
| `cargo test --test entry_points_spec -- --test-threads=1` | 2026-12-15T13:43:13Z–2026-12-15T13:43:18Z | **PASS** — `7 passed; 0 failed; 0 ignored` (4.80s), exit 0 |
| `cargo test --test api_cli -- --test-threads=1` | 2026-12-15T13:43:18Z–2026-12-15T13:43:38Z | **PASS** — `18 passed; 0 failed; 0 ignored` (20.30s), exit 0 |

## Suite hashes (before and after identical)

- `tests/content_authority_spec.rs`: `2efdf5e8f9b4f03ed6c9706b504f06579fe8fd3324f286697eb1e9fe1b5a96df`
- `tests/approval_bindings_spec.rs`: `2e8ffc7f4225a60654879cdd106cf077ee8ef4eb62e64fa0f63561705d236d4d`
- `tests/peer_send_spec.rs`: `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6`
- `tests/host_diagnostics_spec.rs`: `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`
- `tests/chat_authority_spec.rs`: `04feb34e45e100e7545c9f2a01c01e0574fb55ce0873c77f56c535e39a3a226c`
- `tests/discovery_reads_spec.rs`: `f2c3490f5490066d19e345213bfb24dc07dfcaa1e34a52e1ba988916888daac3`
- `tests/permissions_spec.rs`: `50c40347426751b2d12cb545c5cb42fd3dc96e58ede6a89c83c1853ac1e45990`
- `tests/entry_points_spec.rs`: `234f8e99e5d88502015720686a0412976bd4e8f2affd835a89fab7a6d5cad002`
- `tests/api_cli.rs`: `e584c0ed65131f65bb79e651752d47654511587edcc194a4e77f59b1a36a0ed7`

The known `terminal_skill` listing assertion remains tracked separately and was not run.

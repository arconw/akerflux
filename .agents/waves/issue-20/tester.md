# Issue #20 — independent tester report

**Status: FAIL on the current candidate (6 passed, 1 failed, 0 ignored).** The independent suite now asserts the revised exit 3 wording: help and bundled skill must describe exit 3 as “host startup or transport failure,” scope the socket code table to initial connection outcomes, cover established event-stream failures, and scope the omitted `rpc_code` statement to locally generated connection and stream-read failures. The transport, local-owner-guard, remote-auth, owner-credential and event-stream behavior cases still pass; the bundled-skill/CLI-help guidance case fails on the missing revised exit 3 wording.

## Revisions and hashes (current candidate)

- HEAD: `a3654196832dc652871d742aaa5c1cd36f7e3740` (`a365419`)
- Test file: `tests/host_diagnostics_spec.rs`
- Test file SHA-256: `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`
- Tracked product diff SHA-256 (`git diff HEAD | sha256sum`): `93c7a36ebaf725a99abd4dc6cc17f7988d627a764d52adb245e81cdbc549aabb`
- Files changed by tester: `tests/host_diagnostics_spec.rs` and this report only. No product file, existing test, prior working-tree change or `.ctx` file was modified or read. No commit.
- The prior accepted seven-case test SHA-256 was `b20a516d720aa113328d653e0e6878371cc145f86f980a77bd0a1d242b0877ef`; its assertions are preserved.

## Tests in the suite

- `reachable_host_owner_agent_and_socket_access_denial`
- `missing_and_refused_sockets_report_host_unavailable_with_agent_guidance`
- `unexpected_connect_failure_reports_connection_failed`
- `event_stream_read_failure_after_subscription_keeps_exit_three`
- `local_owner_guard_precedes_connection_and_host_start_stays_denied`
- `running_host_auth_guard_and_owner_credential_failure_guidance`
- `bundled_skill_and_cli_help_distinguish_transport_from_authorization`

## Revisions in this pass

- Added `assert_exit_three_guidance` and applied it to both `akerflux --json skill show` and `akerflux --help`:
  - Require the phrase “host startup or transport failure” for exit 3.
  - Require the guidance to scope the socket outcome codes to initial connection attempts.
  - Require the guidance near exit 3 to cover established event-stream failures, including an interrupted or post-subscription stream read.
  - Require `rpc_code` guidance near the statement to be scoped to locally generated connection and stream-read failures.
- All prior checks remain: socket access denial `EACCES`, missing and refused `host_unavailable`, unexpected connect failure `host_connection_failed`, established event-stream disconnect retaining exit 3, local owner guard precedence and bounded `host start` denial, remote authorization and owner-token failure handling, and local/remote `permission_denied` guidance.
- The test file is formatted with `rustfmt --edition 2024` (`--check` passes).

## Commands and exact outcomes

### Independent suite

`cargo test --test host_diagnostics_spec -- --test-threads=1`

- Result: `FAILED. 6 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out`, exit 101, 1.14 s.
- Compiled without warnings.

| Test | Candidate result | Observed behavior |
|---|---|---|
| `reachable_host_owner_agent_and_socket_access_denial` | PASS | Owner `status`/`version`, valid agent `version`, mode-`000` socket denial probe and `host_access_denied` exit 3 checks passed; host and grant remained usable after permissions were restored. |
| `missing_and_refused_sockets_report_host_unavailable_with_agent_guidance` | PASS | Missing profile and refused dropped-listener socket both exited 3 with `host_unavailable`, endpoint and OS cause, and operator check-profile/host guidance. |
| `unexpected_connect_failure_reports_connection_failed` | PASS | Self-referential `host.sock` symlink exited 3 with `host_connection_failed`, endpoint and `ELOOP` OS cause, without startup/owner guidance. |
| `event_stream_read_failure_after_subscription_keeps_exit_three` | PASS | After successful subscription, owner `host stop` caused the established event-stream read to fail; the watcher exited 3 with a transport error JSON, no `rpc_code`, and no lifecycle/owner guidance. |
| `local_owner_guard_precedes_connection_and_host_start_stays_denied` | PASS | Agent marker, supplied dummy `--grant`, inherited `AKERFLUX_GRANT`, marker-plus-grant and refused-socket cases rejected `--owner` locally with exit 4 `permission_denied`; bounded agent `host start` probes were denied without creating profiles. |
| `running_host_auth_guard_and_owner_credential_failure_guidance` | PASS | Valid owner/agent calls succeeded, bad synthetic grant stayed exit 4 `permission_denied`, and missing `owner.token` after connection returned exit 4 `permission_denied` with the owner-token cause, no `rpc_code` and no host-start hint. |
| `bundled_skill_and_cli_help_distinguish_transport_from_authorization` | FAIL | The bundled skill still says `3` is a socket connection failure and does not say “host startup or transport failure”; the new assertion at `tests/host_diagnostics_spec.rs:279` failed with `bundled skill: must describe exit 3 as host startup or transport failure`. The skill also still labels exit 3 only as a transport result with no initial-connection scoping or established event-stream coverage, and says `Transport failures carry no rpc_code` without the locally generated connection/stream-read scope. CLI help still reads `3 socket connection failure`. |

### Existing targeted regressions

- `cargo test --test api_cli cli_requires_explicit_owner_and_agent_context_cannot_escalate -- --test-threads=1`
  - Result: `1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out`, exit 0, 0.39 s.
- `cargo test --test api_cli acp_launch_marks_agent_identity_and_injects_a_grant -- --test-threads=1`
  - Result: `1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out`, exit 0, 0.44 s.
- `cargo test --test terminal_skill skill_install_writes_the_portable_project_skill -- --test-threads=1`
  - Result: `1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out`, exit 0, 0.05 s.
- `cargo test --test approval_bindings_spec binding_shapes_share_alias_connector_and_profile_identity -- --test-threads=1`
  - Result: `1 passed; 0 failed; 0 ignored; 0 measured; 22 filtered out`, exit 0, 1.68 s.

No pre-existing failure was observed in these targeted regressions.

## Non-Unix trace (no runnable non-Unix test target available)

This is a Linux host; no non-Unix test target can be executed here, so the stub mapping was reviewed in code. On candidate `93c7a36ebaf725a99abd4dc6cc17f7988d627a764d52adb245e81cdbc549aabb`, `src/api/unsupported.rs` returns `ClientError::ConnectionFailed` with the platform limitation, and `CliError::from_connect` maps it to `host_connection_failed`, exit 3, without a startup hint. The client unit test `unsupported_transport_reports_connection_failure_without_start_hint` in `src/cli/mod.rs` covers this mapping.

## Coverage notes

- Profiles and fixtures stay under `.tmp/akerflux-acp/20`; only synthetic tokens are issued per isolated profile and recorded outcomes carry no token values.
- The locally rejected `--owner` call against an absent profile is public evidence that `permission_denied` can be local without reaching the host; the running-host bad-grant and unreadable-owner-token cases cover remote and credential failures.
- Missing and refused sockets use a truly absent profile and a temporary `UnixListener` dropped without unlinking its socket path.
- The bundled skill is checked through `akerflux --json skill show` and CLI help through `akerflux --help`.

## Passing rerun

Not available yet: the current product still labels exit 3 as a socket connection failure in skill and help and lacks the revised exit 3 scope. After the implementation is updated, rerun:

`cargo test --test host_diagnostics_spec -- --test-threads=1`

Record the new tracked product diff SHA-256 (`git diff HEAD | sha256sum`) and the final test-file SHA-256 alongside the passing result.

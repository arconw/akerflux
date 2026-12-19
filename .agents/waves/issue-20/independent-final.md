# Issue #20 — independent final verification

**Status: PASS** · Run date: 2026-12-15 (UTC) · Tester: independent verification pass.

All requested suites passed on the current working tree. Only this report was added; no product file, existing test, prior working-tree change or `.ctx` file was read or modified; no commit was made. Commands ran without `AKERFLUX_CALLER`, `AKERFLUX_GRANT`, `AKERFLUX_ENDPOINT` and `AKERFLUX_PROFILE` in the caller environment except where each command below explicitly sets its own environment.

## Hashes (recorded at 2026-12-15T11:38:54Z and rechecked at 2026-12-15T11:39:14Z, unchanged)

- HEAD: `a3654196832dc652871d742aaa5c1cd36f7e3740` (`a365419`)
- `tests/host_diagnostics_spec.rs` SHA-256: `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`
- Tracked working-tree diff (`git diff HEAD | sha256sum`) SHA-256: `7ffa79e3b2d86e82bc997be0aa98e77fe137a2d9759c39a0c1815418c3ec3ff5`
- Built test binaries:
  - `host_diagnostics_spec`: `ac65b801f129d2662f16513c47e3e05d053d9de9e4e2e6e867327fffd91a8725`
  - library unit-test binary (`akerflux-08906974d15a3316`): `93966a3ab01667abf45715e6c63b691fd430f05a8d0a1b2c8edf13379997143b`
  - `api_cli`: `27a57d8afe02ef93d256ee8a49b69aafa119ab4cae136be6ea8dd8c25b438b21`

## Commands and results

### 1. Independent diagnostics suite — PASS

- Start: `2026-12-15T11:38:58Z` · End: `2026-12-15T11:38:59Z` · Exit: `0`
- Exact command:
  ```
  env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_ENDPOINT -u AKERFLUX_PROFILE cargo test --test host_diagnostics_spec -- --test-threads=1
  ```
- Result: `7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.04s`
- Tests passed:
  - `bundled_skill_and_cli_help_distinguish_transport_from_authorization`
  - `event_stream_read_failure_after_subscription_keeps_exit_three`
  - `local_owner_guard_precedes_connection_and_host_start_stays_denied`
  - `missing_and_refused_sockets_report_host_unavailable_with_agent_guidance`
  - `reachable_host_owner_agent_and_socket_access_denial`
  - `running_host_auth_guard_and_owner_credential_failure_guidance`
  - `unexpected_connect_failure_reports_connection_failed`

### 2. Client error-mapping unit tests — PASS

- Start: `2026-12-15T11:39:03Z` · End: `2026-12-15T11:39:03Z` · Exit: `0`
- Exact command:
  ```
  cargo test --lib api::client::tests -- --test-threads=1
  ```
- Result: `4 passed; 0 failed; 0 ignored; 0 measured; 240 filtered out; finished in 0.00s`
- Tests passed:
  - `api::client::tests::access_denial_errnos_map_to_access_denied`
  - `api::client::tests::classified_errors_keep_endpoint_and_os_cause`
  - `api::client::tests::missing_and_refused_errnos_map_to_unavailable`
  - `api::client::tests::other_errnos_map_to_connection_failed`

### 3. `api_cli` focused owner guard — PASS

- Start: `2026-12-15T11:39:07Z` · End: `2026-12-15T11:39:08Z` · Exit: `0`
- Exact command:
  ```
  cargo test --test api_cli cli_requires_explicit_owner_and_agent_context_cannot_escalate -- --test-threads=1
  ```
- Result: `1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.40s`

### 4. `api_cli` focused ACP launch — PASS

- Start: `2026-12-15T11:39:09Z` · End: `2026-12-15T11:39:10Z` · Exit: `0`
- Exact command:
  ```
  cargo test --test api_cli acp_launch_marks_agent_identity_and_injects_a_grant -- --test-threads=1
  ```
- Result: `1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.41s`

## Notes

- No pre-existing failure was observed in the requested commands.
- The prior failing bundled-skill/CLI-help guidance case now passes.
- Non-Unix mapping was not executed (Linux host); it is covered by the passing client unit tests and prior code review.
- Outputs contain no credentials; fixture paths stayed under project `.tmp/` through the existing test harness.

# Issue #21 — Terminal policy regression and unbound discovery

Restore the terminal policy regression to the full test run. The independent clean baseline reproduced the first wildcard unbound `threads list` failure in `host_cli_terminal_policy_controls_live_agents_and_persists`. [Issue #21](https://github.com/arconw/akerflux/issues/21) · [Earlier report](../issue-20/verdict.md#final-acceptance)

## Clean baseline

The tester exported `a3654196832dc652871d742aaa5c1cd36f7e3740` to a short source path and used a separate Cargo target. The test artifact SHA-256 was `6a7bafe286c04c2f1c9a8cf3553ad174b9ccec96da929ace41558db9aa60d8dc` before and after the run. The 90-byte fixture socket path allowed the host to start. After the owner created the chat and issued the wildcard credential, the test reached `tests/terminal_skill.rs:222` and failed its assertion that the unbound list was nonempty. The focused run returned exit 101 with zero passes and one failure. [Failing assertion](../../../tests/terminal_skill.rs#L222)

```sh
env -u AKERFLUX_CALLER -u AKERFLUX_GRANT -u AKERFLUX_PROFILE -u AKERFLUX_ENDPOINT \
  cargo test -j 2 --test terminal_skill host_cli_terminal_policy_controls_live_agents_and_persists -- --exact --test-threads=1
```

## Accepted behavior

- An unbound terminal credential may have permission to invoke `threads list`. Its authorized set remains empty with a wildcard grant, with explicit standing `threads.list`, and after policy reload. The owner can still list the test chat. A policy omission that makes the call uncovered returns `permission_request_pending` and exit 4 under the existing contract.
- On the accepted Wave 6.2 and later product, an initial `queue list THREAD` with the same wildcard credential requires exact `queue.list` approval for that thread, then separately requires `threads.read` approval. This test should cover the initial pending action and absence of protected queue output. The accepted content suite verifies both subsequent steps.
- Continue to verify terminal policy lifecycle and precedence, including an allowed non-targeted operation, changes on the same live credential, group toggles, an empty allowlist, owner-only policy routes, and policy persistence after restart. A test failure beyond the original assertion calls for a contract check against the relevant accepted wave.

## Scope and evidence

- After Wave 6.3 freezes, reproduce against the accepted working tree before changing the test. Record the tracked diff, test file hash, exact command and first failure. Use a disposable profile with a socket path within the product's 100-byte limit.
- Correct the stale assertions in the existing test if product behavior matches the accepted contract. Keep synthetic credentials in child environments and clear inherited Akerflux caller, grant, profile and endpoint values. Keep the owner fixture and all unrelated assertions unless an additional outdated assertion is verified. A test-only correction has no interface design work.
- Final verification requires the targeted case, the entire `terminal_skill` suite and the discovery, content and permission regressions on the reviewed Wave 6.3 successor revision. Record full-suite evidence to confirm the previous blocker is gone. [Discovery ruling](../wave-5/decisions.md#a4-unbound-credentials-and-targeted-approvals) · [Content gates](../wave-6/6.2/spec.md) · [Baseline test](../../../tests/terminal_skill.rs#L191)

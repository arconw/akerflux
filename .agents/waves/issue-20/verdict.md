# Issue #20 verdict

## Final acceptance

**Issue #20 accepted.** HEAD is `a3654196832dc652871d742aaa5c1cd36f7e3740`. The accepted tracked diff SHA-256 is `7ffa79e3b2d86e82bc997be0aa98e77fe137a2d9759c39a0c1815418c3ec3ff5` and the independent suite SHA-256 is `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`. The design source SHA-256 is `c2afa0114fe73eb9a2fd9b43d7e70c2dbf9f77323bba8f27280f71ba03149b` and its built page SHA-256 is `1bef53a9ce3e187c3b4f86f58bc4fd8c4e7182373834e07279c8858665b1b651`. Local fingerprints match the product, test, design and three test-binary hashes. `cargo fmt --all -- --check` and `git diff --check` pass. [Specification](spec.md) · [Built design](../../../design/dist/issues/issue-20-host-diagnostics.html)

The independent tester recorded 7 of 7 public diagnostics cases, 4 of 4 client errno tests, and both focused CLI regressions passing on that product and test pair. Review approved the product. The non-Unix fallback was verified by code trace with the shared CLI mapping test on Linux. An earlier full run had only the known `terminal_skill` assertion at line 222, which also failed on the pre-#20 baseline. The original conversation's environment remains unknown. The reproduced socket access denial now surfaces without instructions to start the host or switch to owner mode. [Independent final verification](independent-final.md)

**Next priority.** Resume #17 Wave 6.2. Verify independent transcript and action authorization for queue content, `queue.send_now`, diffs and forks across equivalent CLI and API routes, including both chat-bound and unbound callers. Each blocked action must leave protected content and chat state untouched. [#17](https://github.com/arconw/akerflux/issues/17) · [Wave 6.2 contract](../wave-5/plan.md#62--content-gates-on-equivalent-routes)

## Independent test acceptance

**Test artifact approved for implementation.** HEAD is `a3654196832dc652871d742aaa5c1cd36f7e3740`, the tracked baseline diff SHA-256 is `e897b042b7c0dc6451056f3964817897b9211855f045b94c9cce7c040085a93b`, and the six-case independent suite SHA-256 is `16f1bf03cfb06ed4cc147716d60ed8e56a68065508a4d3a7531f7c4bc3c88a0c`. The tester reported six expected baseline failures. Local fingerprints match that evidence. [Tester report](tester.md) · [Independent suite](../../../tests/host_diagnostics_spec.rs)

The public fixture uses an isolated host, a real socket permission denial and a real socket path loop. It verifies the effective filesystem restriction before asserting access denial, bounds the agent `host start` probes, keeps issued fixture credentials in the child environment, and disables login-shell startup. The six baseline failures reach the intended assertions. Some later controls run only when the earlier assertions pass.

Final acceptance requires deterministic private coverage of raw `EACCES`, `EPERM` and `EIO` classification, a clean independent rerun and the required regressions on one frozen revision. Format the test file before the final fingerprint. [Specification](spec.md) · [Tester brief](tester-brief.md)

## Review rulings

The developer candidate with tracked diff `5069dad28f97ba37ead404013bd668f201e49eb38bb27109d08dad57c6fae6cb` passed all six public cases, all four client errno unit cases, and 242 library tests with one ignored in the full run. The sole failing target was `terminal_skill`, where the assertion at line 222 also failed in the pre-change baseline run. The assertion expects an unrestricted unbound thread listing, an existing follow-up recorded in Wave 5. [Wave 5 verdict](../wave-5/verdict.md#final-wave-5-b-acceptance)

The owner credential error may use `permission_denied` and exit 4 with its credential cause. The shared display may improve MCP connection messages within its existing authorization contract. An established event-stream read retains the existing exit 3 behavior. Two changes remain required for this candidate: describe `permission_denied` in help and skill without assuming the host was reached, and classify the non-Unix transport stub without a host-start hint. [Specification](spec.md) · [Developer brief](developer-brief.md)

## Review regression test acceptance

**Expanded test artifact approved for implementation.** On candidate `5069dad28f97ba37ead404013bd668f201e49eb38bb27109d08dad57c6fae6cb`, the tester reported six passes and one expected failure. The seven-case suite SHA-256 is `b20a516d720aa113328d653e0e6878371cc145f86f980a77bd0a1d242b0877ef`. Local fingerprints match and the test file passes its formatting check. The new event case waits for the subscription response, stops the isolated host, and checks exit 3 on the established stream. The expected guidance failure reaches the first missing local-guard explanation in the bundled skill. The tester traced the unsupported-platform mapping in code because there is no runnable non-Unix target. [Tester report](tester.md) · [Independent suite](../../../tests/host_diagnostics_spec.rs)

Final acceptance still requires the passing independent rerun on the fixed candidate and a static recheck that the unsupported-platform stub produces `host_connection_failed` without an owner startup hint.

## Connection and stream guidance check

Candidate `93c7a36ebaf725a99abd4dc6cc17f7988d627a764d52adb245e81cdbc549aabb` maps the unsupported-platform connect stub to `host_connection_failed` and describes local and remote `permission_denied` correctly. Its help and skill still label exit 3 as a socket connection failure, although an established event-stream read and a local host-start failure can also return exit 3. Use “host startup or transport failure” and scope the socket code table to initial connection attempts. The event-stream and host-start behavior require no product change. [Developer brief](developer-brief.md) · [Tester brief](tester-brief.md)

**Guidance regression test artifact approved.** The suite SHA-256 is `ab7e358dab52ab3d5cadcfade710a5f4af9c5ecda4f21a42b37b6cbb24841af9`. The tester reported six passing behavior cases and one expected failure. The first failing assertion is the missing “host startup or transport failure” wording in the bundled skill. The help assertions run after the skill checks. The new text assertions complement the behavioral case that observes an established stream failing with exit 3. [Tester report](tester.md) · [Guidance assertions](../../../tests/host_diagnostics_spec.rs#L277)

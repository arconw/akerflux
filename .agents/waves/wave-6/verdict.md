# Wave 6.1 verdict

## Final acceptance

**Wave 6.1 accepted.** HEAD is `a3654196832dc652871d742aaa5c1cd36f7e3740`. The accepted tracked diff SHA-256 is `793f2a935acc4dfdcc9d72c9c6324e171b893f150a051928f80f8fa4ba915726` and the formatted independent suite SHA-256 is `2e8ffc7f4225a60654879cdd106cf077ee8ef4eb62e64fa0f63561705d236d4d`. Local fingerprints match the independent tester's report, including the three existing Wave 5 B artifacts. `cargo fmt --all -- --check` and `git diff --check` pass. The independent tester reported 23 of 23 approval cases passing and 238 library tests passed with one ignored. The developer reported the related integration suites passing on the same product diff. Independent review approved the implementation with the canonical-path contract recorded below. [Specification](spec.md) · [Developer report](developer.md) · [Independent suite](../../../tests/approval_bindings_spec.rs)

The accepted backend covers capability-specific approval bindings, exact move target and destination, independent create approval and connector validation, pending and settled decision checks, and historical audit readability with inert under-bound grants. #19 remains open for the remaining backend lifecycle and shared approval GUI work. [Remaining wave plan](../wave-5/plan.md)

**Next priority.** Investigate #20 before Wave 6.2. Reproduce the reported agent-side host availability diagnosis with an isolated profile, identify which layer returned `Operation not permitted`, correct the confirmed diagnostic or guidance and cover it with a regression. The issue's cause is still open. Resume #17 Wave 6.2 transcript and action gates after this focused investigation. [#20](https://github.com/arconw/akerflux/issues/20) · [Wave 6.2 contract](../wave-5/plan.md#62--content-gates-on-equivalent-routes)

## Independent test acceptance for #19

**Test artifact approved for implementation.** HEAD is `a365419` and the tracked diff SHA-256 is `f8c936eff989737f8d3d6f7556068d7d21b6eeaacdee9280fa1967b40f09da35`. The accepted independent suite SHA-256 is `019f0b47bf71ab352bd567b8604de8e9401fbece3ebdf59fd7903a6d5890a191`. The terminal fixture passes its synthetic credential in the CLI child environment. The legacy fixture starts a fresh launcher on the same saved caller chat after restart and checks that its original exact grant still authorizes a read. [Independent suite](../../../tests/approval_bindings_spec.rs) · [Specification](spec.md)

The tester reported three passes and six expected failures on the initial suite, SHA-256 `c4fd75b18d9d3f6f63ee8057bdcbbaa9cb2cfa42b9c31c6c7f7d7a6e48c00b59`. The tester repeated the corrected legacy case and reported the expected load failure for a historical directory that no longer exists. Acceptance of the current artifact is based on static review and those reported runs.

| Criterion | Confirmed baseline failure |
|---|---|
| 6.1a, 6.1d | An explicit `terminal.set` request accepts a connector key as its profile target. |
| 6.1b | An unbound `workspace.set` request stores `profile` as the target instead of the moved thread ID. |
| 6.1c | A capability-wide allow lets an unbound agent create a thread before an exact destination decision. |
| 6.1e | Loading a missing historical destination rejects the approval store. |
| 6.1e | An active legacy move grant with a `profile` target authorizes a move. |
| 6.1d, 6.1e | A pending legacy move with a `profile` target can be approved. |

Wave 6.1 acceptance requires the full independent suite, approval and authority regressions, and review of the binding registry and legacy paths on a common frozen revision. The independent suite samples representative routes. Review and product tests cover the full registry, including both event subscription domains. [Tester brief](tester-brief.md) · [Reviewer brief](reviewer-brief.md)

## Directory validation regression test acceptance

**Expanded test artifact approved for implementation.** HEAD is `a365419`, the tracked product diff SHA-256 is `28585c7bcdf51dc2d35884f902b004bc2d98e4964b2e03671b2e25e4120e01b6`, and the expanded suite SHA-256 is `a33521a5ea8522831279970ebd29191d3902e1cc498c1b3c2415a10d1aca6908`. The tester reported 11 passes and four expected failures. Static review verified the matching hashes and the independent pending requests used for approval and denial. [Tester report](tester.md) · [Expanded suite](../../../tests/approval_bindings_spec.rs#L1824)

For `workspace.set` and `threads.create`, an explicit regular-file request creates a pending record. When a pending directory is replaced by a file, approval creates an active grant and denial settles its own request. Both operations already reject regular files, both pending decisions already reject missing directories, and settled decisions still conflict after a directory disappears. The six cases cover the required behavior. The full expanded suite and the related regressions remain required after the validator fix. [Directory contract](spec.md)

## Review rulings

- **Blocking authorization defect.** Resolve one destination per move or create dispatch and use it for the approval scope, ancestry and mutation. The reviewed implementation still resolves the path in later helpers after the initial canonicalization and again before mutation. A stability check can reject divergence. [Specification](spec.md) · [Reviewer brief](reviewer-brief.md)
- **Required create validation.** Reject malformed and unavailable connectors before recording an implicit request. Both agent create paths currently reach approval before parsing or checking the connector. Keep connector validation on every retry and preserve the existing exact destination binding. [Developer brief](developer-brief.md) · [Tester brief](tester-brief.md)

## Connector and alias regression test acceptance

**Expanded test artifact approved for implementation.** HEAD is `a365419`, the tracked product diff SHA-256 is `046713b2743fab3e56fb0bbcdc97755cf63335a3a1aa6d9379ec84c6e38911f5`, and the 23-case suite SHA-256 is `2f88f467faa4b49de7d0d5cbccf1dc70e377e1830709ccd6ca462e3f1a5ba5ec`. The tester reported 21 passes and two expected failures. Both caller types reach `permission_request_pending` for malformed and unavailable connectors. The approved retries reject the unavailable connector and preserve the grant. The public alias tests passed for both operations and both caller types. [Tester report](tester.md#outcomes-by-case) · [Expanded suite](../../../tests/approval_bindings_spec.rs#L2515)

The alias tests verify canonical storage and retargeting between calls. The single-dispatch handoff still needs a deterministic product check or a review trace from the shared preflight through both authorization paths into the two mutations. The approved-retry fixture uses an unconfigured connector ID. Review must also verify the shared availability check covers a configured connector that becomes disabled. Repeat the full expanded suite and approval and authority regressions after both fixes. [Reviewer brief](reviewer-brief.md)

## Architecture check of the developer revision

On tracked diff `793f2a935acc4dfdcc9d72c9c6324e171b893f150a051928f80f8fa4ba915726`, both caller paths derive the approval scope from the destination prepared at dispatch. The chat-bound ancestry check and both controller mutations consume the same path. A new dispatch resolves the destination again and requires the resulting binding. The grant binds the canonical path. Tracking the filesystem object's identity across replacements is outside this contract. Connector availability is checked before approval on every dispatch, including for configured connectors that become disabled. [Developer report](developer.md) · [Specification](spec.md)

The developer reported all 23 independent cases and the listed regressions passing, with 238 library tests passed and one ignored. The available local logs at the time covered an earlier revision. A separate formatting check found 46 formatting hunks in the then-current independent test file and no source formatting findings. The final acceptance above records the formatted artifact and its independent verification.

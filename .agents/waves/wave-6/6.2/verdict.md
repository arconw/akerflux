# Wave 6.2 verdict

## Final acceptance

**Wave 6.2 accepted.** HEAD is `a3654196832dc652871d742aaa5c1cd36f7e3740`. The reviewed tracked diff SHA-256 is `061144387b87f610f966d1969acdbfc601b6734064bbc110ceed7764e5c9509f` and the independent content suite SHA-256 is `2efdf5e8f9b4f03ed6c9706b504f06579fe8fd3324f286697eb1e9fe1b5a96df`. Both fingerprints and all reported regression suite fingerprints match the local tree. The independent report's HEAD string omits one character. The full value above comes from `git rev-parse HEAD`. Formatting and `git diff --check` passed. [Independent final report](independent-final.md)

The independent run passed all 17 content authority cases and 248 library tests, with one ignored terminal render benchmark. Peer send, exact approval binding, chat authority, discovery reads, permissions, entry points, the CLI API, and the focused host diagnostics regression passed. The known `terminal_skill` listing failure was outside the verification run. [Independent final report](independent-final.md) · [Existing listing failure](../../issue-20/verdict.md#final-acceptance)

The accepted backend checks the exact action and separate transcript authority before protected queue, diff or fork work. The workspace move response carries `diff: null` for agents. The direct and dependent read gates agree for the accepted manual, revoked and historical no-grant cases. A contradictory persisted request with absent grant status and a linked active grant remains a store integrity case for Wave 6.3 review. The supported approval writer records both together. [Specification](spec.md)

**Next priority.** Start Wave 6.3 under #19 and #17. Specify and verify invalidation after a security-relevant live session change, durable grant history, and settled decision precedence across shared and chat-scoped routes. #17 remains open for its remaining backend and shared approval GUI work. [Wave 6.3 contract](../../wave-5/plan.md#63--grant-lifetime-and-settled-precedence)

## Independent test acceptance for #17

**Test artifact approved for implementation.** HEAD is `a3654196832dc652871d742aaa5c1cd36f7e3740`. The tracked baseline after the design build is `d0ef469ff4dc492a3e5a103e998e6f5e6bcd0ca4a07939139db740cde9265287`. The seven-case independent suite SHA-256 is `1d645fde57f0b9e87c640011047dc213e8607d5237e31fb1582abe64e302c4b5`. Local fingerprints match and formatting checks pass. The tester reported two passes and five expected failures. [Tester report](tester.md) · [Independent suite](../../../../tests/content_authority_spec.rs)

| Criterion | Confirmed baseline failure |
|---|---|
| 6.2a–6.2c | An unbound `queue.list` call with exact action approval returns protected queue text before a `threads.read` decision. |
| 6.2a–6.2c | An unbound `queue.send_now` call with exact action approval is accepted and returns protected queue text before a `threads.read` decision. |
| 6.2b | An out-of-scope chat caller with an exact queue action and broad read authority receives the protected text without an exact read decision. |
| 6.2a–6.2c | `diff.refresh` can start a refresh and return the snapshot after action approval alone. |
| 6.2d | An approved same-directory move returns the cached diff to a non-owner. |

The corrected Send now control waits for the selected and remaining prompts, checks their order and one dispatch each, and preserves the original one-cancellation check. The baseline fails earlier at the missing read gate, leaving the corrected FIFO tail for the passing product run. The move test preserves standing unbound move authority and requires a present `diff: null`.

Final acceptance requires the full independent suite and the related regressions on the reviewed product revision. The baseline discovery rerun passed 26 of 26 after one agent-call timeout. Keep that evidence separate from product failures during the final run. [Specification](spec.md) · [Reviewer brief](reviewer-brief.md)

## Direct and dependent read parity test acceptance

**Expanded test artifact approved for implementation.** On candidate `1f76f752aa996acd46c6f18ee073afb768f7968bf39eff305e8b23db232706e1`, the tester reported 12 passes and five expected failures. The 17-case suite SHA-256 is `2efdf5e8f9b4f03ed6c9706b504f06579fe8fd3324f286697eb1e9fe1b5a96df`. The local byte and Git blob fingerprints match and formatting passes. [Tester report](tester.md#follow-up-directread-dependent-parity-pass) · [Independent suite](../../../../tests/content_authority_spec.rs#L2627)

The seven initial regression cases and the injected grant and revoked binding parity cases pass. The eight isolated historical record cases cover both caller types and routes, with standing read policy allowed and omitted. Three direct read controls pass. The chat-bound queue action with standing authority exposes the protected queue despite the incomplete read record. The three other dependent cases and the unbound direct read without standing authority create a new pending request. All five are product failures. The launch probe confirms the authenticated fixture context, and review of the normal launch path confirms the injected grant is attached to that context.

Final acceptance requires the full expanded suite and related regressions on the fixed candidate. Keep the synthetic historical row readable and unchanged across both direct and dependent denials. [Specification](spec.md)

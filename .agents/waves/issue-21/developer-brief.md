# Issue #21 developer brief

Work after Wave 6.3 freezes. This issue is expected to change the existing terminal integration test. [Specification](spec.md)

- Review the tester's clean HEAD and accepted-tree reproduction. Treat socket setup failure separately from the reported assertion. Preserve the accepted evaluator, discovery filter and exact action and transcript gates when behavior already meets the contract.
- In `tests/terminal_skill.rs`, check for successful empty unbound listings before policy changes, after an explicit `threads.list` allow, and after restart. Verify the owner sees the created chat so an empty profile cannot satisfy the control. Update the initial wildcard `queue list` check to require the exact action pending response and no queue payload. Preserve the policy and grant lifecycle checks in the existing scenario.
- Keep synthetic credentials in the child environment. The existing `cli_raw` helper currently uses `--grant`; set `AKERFLUX_GRANT` on that child and clear inherited Akerflux values from the fixture's owner and host commands. Keep paths and profiles isolated.
- Run the targeted case, `terminal_skill`, and the related integration suites. Record exact commands, counts and fingerprints. If a separate product mismatch appears, provide the failing assertion and the applicable authority contract before adjusting production. [Test file](../../../tests/terminal_skill.rs) · [Tester brief](tester-brief.md)

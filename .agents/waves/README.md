# Wave records

One directory per wave: `.agents/waves/wave-<N>/`.

| File | Author | Content |
| --- | --- | --- |
| `spec.md` | architect | Issue contract, microtasks, coder/reviewer/tester notes |
| `coder.md` | coder | Work done, verification, deviations |
| `reviewer.md` | reviewer | Findings by severity, verdict, evidence |
| `tester.md` | tester | Per-test results, coverage, defects, harness notes |
| `decisions.md` | architect | Rulings with reasoning and what they supersede |
| `verdict.md` | architect | ACCEPTED or fix list, what closes and what stays open |

The architect reads these files and decides. The orchestrator dispatches work,
freezes revisions, runs the evidence protocol and commits; it does not arbitrate
behavior on its own.

Wave directories are working records, not product docs. They are not staged by
the git manager unless the user asks for them.

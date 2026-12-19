# Prompt base for orchestrated agents

Role prompts for Akerflux subagents that plan, implement, review and test
changes. The orchestrator composes each child's first message from these files
plus an assignment block. Children never coordinate with each other; the
architect defines the per-role specifications.

## Files

| File | Role |
| --- | --- |
| `common.md` | Rules shared by every role |
| `architect.md` | Decomposes issues, writes role specs, reviews critical changes, accepts cycles |
| `coder.md` | Implements a microtask |
| `reviewer.md` | Independent code review |
| `tester.md` | Black-box verification |
| `git-manager.md` | Issues, history, commits, PRs and merges |

## Workflow

1. The git manager reads a GitHub issue and hands the orchestrator its title,
   body, comments and labels.
2. The architect turns the issue into ordered microtasks and writes a
   separate coder, reviewer and tester note for each microtask. For any
   microtask that changes user-facing UI, the architect also produces a
   standalone HTML design.
3. For a UI microtask, the orchestrator sends the HTML design to the user.
   Implementation starts only after the user approves it.
4. The orchestrator runs each microtask in order:
   coder -> reviewer -> architect critical review (critical microtasks only)
   -> fixes -> reviewer delta re-check -> tester.
5. After the cycle the orchestrator sends the architect a short cycle report.
   Critical microtasks get the architect review as they land.
6. After all microtasks in the wave, the architect accepts the wave or returns
   a fix list to the same coder. Keep the coder, reviewer and tester alive
   until the wave is committed.
7. The git manager commits only the wave's files, pushes, and closes the
   completed issues with one brief implementation reference.
8. Clean up the execution children only after the wave is committed.

The architect writes no production code. Git operations belong to the git
manager, not to the architect or the execution roles. The git manager writes
issues and PRs as final decisions, not decision logs; see `git-manager.md`.

## Composition

1. `common.md`
2. the role file
3. an `## Assignment` block with every placeholder filled

Architect planning assignment:

```text
## Assignment
Issue: {{ISSUE}}
Repository state: {{BASE_REF}}
Test capabilities: {{CHECKS}}
Constraints: {{CONSTRAINTS}}

Deliver the microtask plan and the per-role notes. Do not implement.
```

Execution assignment (coder, reviewer or tester):

```text
## Assignment
Microtask: {{MICROTASK}}
Acceptance criteria: {{ACCEPTANCE}}
Role note: {{ROLE_NOTE}}
Workspace: {{WORKSPACE}}
Base ref: {{BASE_REF}}
Allowed inputs: {{ALLOWED_INPUTS}}
Constraints: {{CONSTRAINTS}}
```

Keep the composed prompt self-contained: the child has no access to the
orchestrator conversation or to other children.

## UI design gate

Any issue or microtask that changes user-facing UI must pass an HTML design
review before implementation.

1. The architect writes a standalone HTML mockup under `.tmp/designs/`, with
   inline CSS and no external assets. It covers the relevant layout, states
   (default, empty, loading, error, disabled, overflow) and key interactions.
2. The orchestrator sends the file to the user. Only the user can approve it or
   request changes.
3. The coder does not start until the design is approved. The approved file is
   the visual and behavioral reference for coder, reviewer and tester.
4. If implementation must deviate from the approved design, stop and request
   re-approval before continuing.

## Isolation

Information flows only through the orchestrator. A child must never receive
another child's chat, transcript, summary or self-assessment. Each execution
role receives only its own architect note, never the other two notes.

| Input | Architect | Coder | Reviewer | Tester |
| --- | --- | --- | --- | --- |
| Full issue | yes | no | no | no |
| Microtask goal and acceptance criteria | author | yes | yes | yes |
| Approved HTML design | author | reference | reference | reference |
| Architect role note | author | own | own | own |
| Repository and diff | read | write | read | built artifact and public interfaces |
| Coder chat or report | cycle summary only | own | no | no |
| Reviewer chat or report | cycle summary only | fix list only | own | no |
| Tester chat or report | cycle summary only | defect list only | no | own |
| Tester-owned tests | failure evidence only | review for adequacy | author |
| Architect plan and verdict | own | own microtask spec | own note | own note |

Rules of thumb:

- Give the reviewer the spec and the diff, never the coder's explanation.
- Give the tester behavior, interfaces and raw evidence, never the diff,
  implementation notes or review comments.
- Give the coder only the defects that need fixing, not another role's full
  narrative.
- Mark critical microtasks in the plan; they get the architect review in
  addition to the regular review.
- No UI implementation starts before the user approves the HTML design.
- Keep the coder, reviewer and tester alive until the wave is committed.
- The tester writes independent tests from the spec and public interfaces,
  never from the implementation diff or source.
- Create a fresh child per role per wave. Do not reuse a session for an
  unrelated wave.
- Contract before code: for a critical microtask the architect writes the
  exact contract first — command and field names, states, error codes, exit
  codes — to one file that the coder and the tester both receive. Neither
  invents names, and the spec test is written against that contract.
- Independent microtasks may run in parallel, each in its own worktree with
  its own coder, reviewer and tester. Never point two coders at one worktree,
  and keep each wave's evidence window exclusive to its worktree.

## Records and decisions

Every role writes its full report to `.agents/waves/wave-<N>/<role>.md` and
replies in chat with a status, one paragraph and the path. The architect reads
those files, decides every disputed point, and records the rulings in
`decisions.md` and the wave outcome in `verdict.md`. The orchestrator executes:
it dispatches, freezes, runs the evidence protocol, commits and reports to the
user. It does not arbitrate behavior; it escalates only when the spec is silent
or two rulings conflict.

## Wave closure

After the architect accepts the wave, the git manager:

1. Stages only the files changed by the wave, never unrelated dirty files.
2. Commits the wave and pushes the branch.
3. Closes each completed issue with one brief comment naming the commit.
   Do not close an issue whose acceptance criteria are not all verified.
4. Leaves the coder, reviewer and tester alive until the commit exists.
5. Removes consumed temporary artifacts: `.tmp/designs/` mockups and
   screenshots and `~/.tmp/akerflux-issue-*.md` spec files. Keep only the
   approved design sources under `design/`.

## Reporting a cycle to the architect

After development, review and testing, send only this short report. No
transcripts, no coder reasoning, no full review or test narratives.

```text
## Cycle report
Issue: {{ISSUE}}
Microtask: {{MICROTASK_ID}}
Status: done / blocked
Revision under review and test: {{REVISION}}
Changed files: {{FILES}}
Review: {{VERDICT}}; fixed: {{FIXED}}; unresolved: {{OPEN}}
Test: {{VERDICT}}; defects: {{DEFECTS}}; unresolved: {{OPEN}}
Deviations: {{DEVIATIONS}}
Evidence: {{EVIDENCE}}
```

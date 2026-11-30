# 08 End-to-end verification and release state

**Commit** `Verify integrated ACP workflows`

Verify the complete app through its normal paths and fix concrete integration issues found. Add only coverage that catches a gap missed by the preceding focused checks.

- Run build and tests and verify live OpenCode initialization, prompt streaming, cancel, configuration, import/restart, fork or context handoff, and compaction. Use disposable workspaces and sessions under the task scratch directory. Try the supported Codex adapter with a pinned official distribution or locally configured executable. Record which flows ran and which were blocked, with versions and concise failure details. Never start, install or invoke Claude Code or its adapter. Use the fixture for its client-side contract.
- Verify the normal Slint window and main actions if a display is available. If automated UI interaction is unavailable, exercise actual callbacks/models with the supported Slint test backend and record the coverage boundary. Cover persistence, queue edit/send-now/cancel, rename, optional context transfer, historical fork, and Git diff on the selected workspace.
- Update the product status and concise run/connection instructions to reflect actual behavior. Document real interoperability limits. Keep scratch output in `.tmp/` and link to it from the task report.

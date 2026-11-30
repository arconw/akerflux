# 07 Agent compaction and workspace diff

**Commit** `Use real agent compaction and workspace diffs`

Connect the remaining prototype actions to real data and remove fixture content from production. Keep the existing presentation.

- Enable Compact only when supported by a negotiated capability or explicitly advertised command. Use the adapter-specific method or advertised command through the ACP boundary. Report genuinely confirmed completion/failure. Preserve the transcript and branch anchors, handle cancellation and missing support, and avoid sending an arbitrary assumed slash command or manufacturing a summary.
- Show the selected thread workspace's actual Git branch and working-tree changes, including staged, unstaged, renames, deleted files and untracked files. Use structured path parsing or Git plumbing with correct separators and an argument vector. Handle no Git repo, unborn/detached HEAD, unusual paths, binary content and output limits cleanly. Avoid Git writes, shell interpolation, external diff helpers and UI thread blocking.
- Refresh on selection, explicit refresh and completed agent work where appropriate. Isolate stale results by workspace selection. Keep selectable line references accurate for the currently displayed snapshot.
- Remove remaining production mock bindings and dead prototype paths. Verify compaction with a fixture and real OpenCode, and diff/reference behavior with a disposable local repository. Use fixtures for Claude Code.

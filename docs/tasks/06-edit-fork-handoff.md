# 06 Edit chat, switch CLI and fork at a turn

**Commit** `Add chat editing, CLI switching and anchored forks`

Replace pencil-menu inline edits with a modal for title and CLI. Route both pencil entry points, if present, to the same flow. Fork uses a related modal for title, destination CLI, and completed turn anchor, with the most recent completed turn selected by default.

- Rename locally without touching the adapter. For a CLI change, prepare a new binding, commit the change only when the target session is ready, keep the old segment and transcript, and expose a carry-context choice. Treat active turns and queued prompts explicitly so jobs cannot move silently to a different CLI. Show recoverable setup errors without partially applying the edit.
- A fork creates a separate local thread and independent session. Persist parent ID and exact completed turn anchor. Copy transcript through that anchor. Use a native fork only if it can honor the anchor. Use the context handoff for a cross-CLI fork and where a same-CLI native fork cannot honor the anchor. Keep the parent and its queue independent.
- Build a reusable context handoff from the selected user/assistant transcript. Write a private, bounded temporary file, label the content as historical, and instruct the target to read it before answering. Include the bytes via supported ACP embedded context or a prompt fallback to ensure the target adapter receives the contents. Scope the file lifetime to the bootstrap prompt, clean it on failures and cancellation, and retain enough metadata for explicit retry after restart or ambiguous delivery. Do not claim that a model acknowledgment proves consumption.
- Verify rename, CLI change with and without history, mid-thread fork without later turns, source/target isolation, permission or transport failure and cleanup. Exercise OpenCode and Codex where available, and use fixtures for Claude Code.

# 02 Chat domain and durable storage

**Commit** `Add chat domain and durable local state`

Build the plain Rust state and storage blocks so subsequent tasks compose them independently of Slint and JSON-RPC.

- Use stable IDs for threads, segments, messages, completed turns and queued entries. Represent the workspace, configured agent ID, opaque ACP session ID, transcript, local title, branch ancestry and pending context handoff. Make selection and routing resilient to row changes.
- Define deterministic transitions for idle, running and cancelling, the per-thread queue, stop, send now, queue edit and removal, and completed/cancelled/failed prompts. Keep a turn identity and indicate how the controller fences stale effects. Queue edits preserve position. Stop pauses automatic dispatch. Send now prioritizes a selected entry and starts it only once the earlier prompt resolves or disconnects.
- Add a versioned local store for threads, selection, queue, agent settings and UI settings with atomic replacement, validation and a recoverable error for unreadable data. Preserve existing scale on upgrade and leave its live wiring to task 04. Default to an empty real store when using it in task 03. Restore in-flight work as interrupted, preserve pending work and avoid sending on startup.
- Verify store round trips, interrupted restore, invalid data and queue ordering. Leave the existing Slint shell available until task 03 composes the new blocks.

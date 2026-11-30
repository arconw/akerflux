# 03 Live chat, queue and approvals

**Commit** `Connect chat turns and permissions to ACP`

Compose the ACP client, chat domain and store from the earlier tasks through a controller and the Slint bridge. Replace the fake turn timers and demo threads on the normal entry point.

- Support empty, selected, running, cancelling, failed and disconnected chat states. Implement new, select and local delete using stable IDs. Dispatch prompt/cancel off the UI thread, create or connect a segment lazily, and restore cached chats. Session reconnection and CLI import build on this in task 05.
- Render streaming assistant text, thinking, plan and tool updates with stable identity. Merge deltas, handle updates interleaved by session and tool ID, preserve error and stop messages, and ignore stale streams. Keep queue send now, edit and cancel functional.
- Show ACP permission requests in the owning chat using the offered labels/options. Resolve exactly one choice or cancel, dismiss on turn end/disconnect, and never approve automatically. Advertise only implemented optional client capabilities. Let agent-side adapters own file and terminal operations unless a concrete client need is supported and tested.
- Verify interleaved sessions, cancel/send-now ordering, queue editing, tool reconciliation and permission handling with a fixture. Exercise a fresh real OpenCode prompt using a short read-only request and verify its response and exit. Exercise supported Codex if available. Use fixtures for Claude Code.

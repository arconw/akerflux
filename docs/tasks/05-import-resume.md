# 05 ACP import, reconnect and replay

**Commit** `Import and resume real ACP sessions`

Complete session lifecycle in the controller and ACP layers and materialize imported sessions via the existing sidebar flow.

- Offer supported sessions from the enabled chosen adapter with loading, pagination, empty and error states. Honor the adapter session's reported absolute workspace and imported title. Deduplicate per agent, session ID and workspace. Repeated imports select the existing chat. Keep a locally edited title under user control.
- On reconnect use resume when it can keep a known local transcript, or load and reconcile streamed history before enabling live turns. Route replay that arrives before the setup reply. Preserve local metadata, turn anchors and queued work. Use generation fencing for retries, thread deletion, and late delivery. No fabricated resume or destructive fallback on failure.
- Keep cached chats available when an optional operation is unavailable. Use ACP capabilities as the source of truth and handle explicit protocol errors with actionable states. Avoid parsing private CLI files where ACP provides the lifecycle operation.
- Verify duplicates, pagination and replay order with fixtures. Verify listing and reopening one disposable OpenCode session across process restart. Try supported Codex with the same precautions. Use fixtures for Claude Code.

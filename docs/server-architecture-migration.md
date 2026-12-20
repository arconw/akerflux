# Server architecture migration

**Status — Future proposal. Implementation is optional and unscheduled.**

## Motivation

Give the local and remote desktop the same behavior and let agent work
continue after the desktop closes. The CLI and other clients should be able
to use the same host contract without opening the desktop.

Akerflux already has a headless host and a local API used by the CLI and MCP
bridge. The desktop still owns an in-process controller in local mode. The
experimental remote branch adds an SSH relay and a desktop snapshot. The
largest part of the migration is replacing direct controller access in the
desktop while preserving its workflows.

## Target architecture

```mermaid
flowchart LR
    Desktop[Desktop client] -->|Local socket or SSH relay| API[Versioned host API]
    Other[CLI, MCP bridge, and other clients] --> API
    API <--> Host[Headless host]
    Host <--> Agents[Agent sessions and ACP connectors]
    Host <--> Workspace[Project files, Git, and PTYs]
```

Each profile has one state owner. In local mode the desktop connects to the
existing host or starts it and waits for readiness. Remote mode reaches the
same API over SSH. The local transport works offline. Closing the window
leaves the host running, and reopening it reconnects to the same sessions.
The host can be stopped explicitly. A tray icon that reopens the desktop is
an optional follow-up.

| Host | Client |
| --- | --- |
| Chats, agent sessions, connectors, queues, persisted messages, permissions, skills, MCP, and scripts | Draft, keyboard and pointer input, clipboard, focus, selection, scroll position, and open panes |
| Project files, Git status and actions, and diff data | File Diff navigation, folder expansion, and line highlighting |
| PTY process in the project's working directory, with an output stream | Terminal rendering and input or resize events for an opened PTY |
| Submitted messages and attachments | Clipboard previews, long-paste conversion, microphone, transcription provider and credentials |

Use explicit commands and queries keyed by chat or project ID. The client
selects chats immediately and shows a loader for uncached data. Replace
whole-profile snapshots with resource reads and revisioned updates that
can resume after reconnecting. Preserve existing CLI and MCP operation
names during the transition.

On Send, pass the chat ID, the composed message, and any attachment IDs.
A screenshot or a long paste converted to a text file stays in the client
draft until then. Upload the bytes in bounded chunks through the same
connection, then associate the completed uploads with the message on the
host. Keep the draft available on failure and expire unfinished uploads.
Transcription inserts text into the draft on the client. The host receives
the text when the user sends the message.

## Possible rollout and effort

Rough estimate for one developer, starting with Linux.

| Stage | Estimate |
| --- | --- |
| Shared chat path, local host lifecycle, reconnect, and persistent agent work | 1.5–3 weeks |
| Git, File Diff, and project files through the API | 1–2 weeks |
| Project PTY and transport for files, screenshots, and long pastes | 1–2 weeks |
| Profile migration and end-to-end verification | 0.5–1.5 weeks |

Budget roughly 4–8 weeks for comparable Linux functionality. Estimate Windows
service lifecycle and terminal support separately. Pay particular attention
to queue delivery, streaming after reconnect, profile ownership, permission
prompts, and retries of sends with attachments.

Use the first stage as a decision point. Verify that the desktop can open
a chat, send a message, close during a turn, and reconnect to the same
history over both transports. Verify that the CLI can query the running host
independently. Reassess the cost of the remaining stages after that. The
migration is most valuable if remote use is regular or sessions must
outlive the desktop window.

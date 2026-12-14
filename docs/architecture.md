# Akerflux architecture

Akerflux is a native Slint client for local Agent Client Protocol (ACP) adapters. Start with ACP v1 over stdio, which OpenCode supports. Discover optional features from each live adapter. Keep protocol extensions behind the ACP boundary.

```mermaid
flowchart LR
    Slint[Slint views] <-->|actions and view models| UI[ui bridge]
    UI <-->|commands and events| App[app controller]
    App <--> Chat[chat state and turn queue]
    App <--> Sessions[session lifecycle and handoff]
    App <--> Store[(thread and settings store)]
    App <--> Diff[workspace diff snapshots]
    UI <--> Git[Git panel jobs]
    Sessions <--> ACP[ACP client and stdio transport]
    ACP <--> CLIs[OpenCode, Codex, Claude Code]
```

| Building block | Ownership |
| --- | --- |
| `src/main.rs`, `src/ui/`, `ui/` | The composition root, Slint bindings, view model conversion, and dialogs. Slint indices are resolved to stable IDs before jobs start. |
| `src/domain/` | Plain Rust IDs, threads, session segments, completed turn anchors, messages, queues, and state transitions. No Slint or wire types. |
| `src/app/` | Composes chat, session lifecycle, settings and diff workflows. Owns runtime jobs and maps ACP events to domain actions. UI updates stay on the Slint thread. |
| `src/acp/` | Owns process lifecycle, JSON-RPC I/O and request correlation, typed ACP capabilities and events, optional protocol features, and responses to client requests. |
| `src/agents.rs` | Stable agent IDs and process launch configuration. PATH discovery, well-known install directories, explicit commands, arguments and environment overrides. |
| `src/shell_env.rs` | One-time login-shell PATH import for desktop and host launches. |
| `src/markdown.rs` | CommonMark block parsing and normalization for styled chat paragraphs, headings, tables, quotes, lists and code blocks. |
| `src/managed/` | Pinned ACP distribution catalog, bounded verified downloads, staged installation, rollback and persisted managed selection. |
| `src/voice/`, `src/ui/voice.rs` | Voice provider settings, pinned GGML model downloads, microphone capture, local and API transcription workers, and the composer microphone. |
| `src/store/` | Versioned local application state, atomic writes and restoration. ACP session IDs are scoped to agent identity and workspace. |
| `src/git_diff.rs` | Read-only Git status and diff projection for an explicit workspace. |
| `src/git_panel.rs`, `src/ui/git_panel.rs` | Repository status, history and explicit desktop Git actions. Workers keep Git I/O off the UI thread, and the bridge scopes results to the selected workspace. |
| `src/ui_scale.rs` | Platform window scaling. The settings store owns the persisted scale value. |
| `src/ui/terminal.rs`, `ui/terminal.slint` | Alpha-only terminal tab: `alacritty_terminal` grid and pty, damaged rows rebuilt as Slint text runs and rectangles, key, pointer and mouse-report translation, one shell per workspace. |

Module boundaries follow responsibility. Keep leaf helpers in their owning block and compose use cases in the controller.

## Thread and turn lifecycle

A thread owns its display title, workspace, transcript, queue and session segments. A segment binds one adapter to an optional opaque ACP session ID and has its own lifecycle generation. Keep completed turns as branch anchors. Route new events by connection, session and turn identity, including replay that arrives before load completes. Persist user messages, agent transcript and pending work. Restore interrupted turns as interrupted and leave pending work under user control. Adapters may also work between prompts: ticketless transcript updates open an agent-initiated turn that completes after four seconds of silence.

A workspace is fixed after the first session except when its folder disappears. The controller then refuses to spawn the adapter, asks for a replacement folder and retries `session/load` or `session/resume` from the new cwd. The cached transcript stays available. Import uses the same relocation step before loading a listed session. If an adapter cannot reopen a bound session from another folder, the failure names that limit instead of showing a transport error.

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Running: send
    Running --> Running: queue append, edit, or cancel
    Running --> Cancelling: stop or send now
    Running --> Idle: prompt ends
    Cancelling --> Idle: prompt ends or connection closes
    Idle --> Running: dispatch eligible queued entry
```

Queue dispatch uses one prompt at a time per session. A pending approval is associated with its session, and cancellation resolves or clears it. Send now cancels the active prompt, waits for completion and starts the chosen entry. A failed or disconnected turn and startup recovery pause the queue and leave pending work recoverable.

Queue entries are either user messages or host notices (`host`, e.g. subagent updates). Stop (`Thread::stop`) works like interrupting a CLI agent:

- On a running user thread with a queued user message, the first such message is sent once the cancel resolves (the `pending_send_now` path).
- Otherwise dispatch pauses (`dispatch_paused`). Host notices are never delivered by a stop, because they would restart a turn the user just stopped.
- A child thread's queue holds parent prompts, so a stop always pauses it until the parent sends again.
- A repeat Stop while cancelling is a no-op that preserves the queue, pending intent, and dispatch state. It never sends a duplicate cancel.

## Subagents

A child thread carries `Subagent { parent, model, effort, stopped_by }`. `stopped_by: agent | user` records who cancelled its last turn, separately from lifecycle status. Legacy `parent` attribution is read as `agent`; legacy `stopped` lock values are ignored. The child keeps its session, transcript, and queue, and the attribution clears when the next turn starts. A parent chat can stop an in-scope subchat; `subagents.stop --all` targets its direct running children. Agent stops record `agent`; a user stop records `user` and notifies the owner to await instructions.

Stopping a parent cancels only its current turn. Its children keep running, and their coalesced host notices stay in the parent's paused queue until an explicit send resumes dispatch. An agent stop does not notify the owner that issued it. `subagents wait` blocks inside the parent's turn instead and returns as soon as the child stops.

## Chat authority

The API credential is bound to its chat, including subchats. A chat may act on itself and canonical strict workspace descendants; only a top-level chat also gets same-directory access to subchats. Parent links grant no authority. Agent-created chats receive workspace rules for their own chat type without inheriting the creating chat's approvals or authority. Create and move approvals bind `workspace:<canonical absolute path>` into the exact capability, target, requester, and scope. In-scope access still checks the profile allowlist, and actions beyond metadata, messaging, stopping, session options, and status reads require approval. Transcript, terminal, and owner gates remain separate.

## Discovery and transcript disclosure

Thread and ACP session lists expose metadata filtered by the authenticated chat's workspace authority, including on later pages and state reads. `threads.resolve` returns metadata only; `threads.read` uses a separate transcript gate. Session resolution binds agent, opaque session ID, and canonical workspace, and never selects a chat. In the caller's own directory, only its own bound session resolves without approval; other session IDs pend before existence is checked so a same-directory chat collision cannot leak. Discovery and chat event snapshots omit transcript messages, queue text, diffs, and foreign titles.

## Permission approval lifecycle

```mermaid
sequenceDiagram
    participant Agent
    participant Host
    participant Owner
    Agent->>Host: threads.read without a standing grant or explicit allow
    Host-->>Agent: permission_request_pending with request_id
    Owner->>Host: approve or deny request at its exact scope
    alt approved
        Host-->>Agent: exact-scope grant created
        Agent->>Host: retry threads.read
        Host-->>Agent: thread content
    else denied
        Host-->>Agent: permission_request_denied
    end
```

Requests, grants, and audit events persist in the profile's `approvals.json` across restarts. Deleting a target thread invalidates its active grants, so a later read requires a fresh request.

## Voice input

Dictation is optional and stays outside the transcript until the user accepts it. Settings persist provider metadata, but API keys never enter `state.json`: the Secret Service is tried first, then a private 0600 key file outside the repository. Pinned GGML models install under `<profile>/managed/voice/` after SHA-256 verification.

```mermaid
flowchart LR
    Mic[cpal capture thread] --> Buffer[5 minute mono buffer]
    Buffer --> Worker[transcription worker]
    Worker --> Local[whisper.cpp GGML]
    Worker --> Api[OpenAI-compatible API]
    Local --> Caret[composer caret]
    Api --> Caret
```

The microphone button is a layout sibling of the composer input and the stop/send buttons, so the draft never runs underneath it. Recording is capped at five minutes; `Ctrl+Shift+Space` toggles it and `Esc` cancels without inserting text.

## Switching and forking

The pencil opens a modal with title and CLI fields. Renaming is local. A CLI change prepares a new segment and retains the old transcript and binding. The user can opt into carrying context. The first target prompt supplies a private, bounded context file and a direct instruction to read it before using the history. Deliver the file contents as ACP embedded context where supported, or explicitly attach the contents to the bootstrap prompt where a path could go unread. Treat the transferred transcript as historical data and include user and assistant messages only. The client can verify delivery to the adapter. The model's consumption is outside the protocol contract.

Fork opens a related modal with title, target CLI and a completed turn to branch from. It creates a separate thread with parent and anchor IDs. Use native ACP fork when its semantics match the selected point. For an older point without a native equivalent, seed a new session with the selected transcript prefix through the same handoff. Keep the parent unchanged. Materialize the handoff from the retained transcript when needed, keep it through the bootstrap request and clean it up on completion, failure or cancel. Preserve a clear retry path if delivery fails.

## Protocol and storage boundaries

Use the adapter's advertised list, load, resume, fork, configuration, commands, and usage data. Present unavailable operations in the relevant flow. Keep a locally imported or cached transcript accessible when an adapter is disconnected. Sessions with a lost binding recover explicitly. Treat adapter subprocesses as user-selected executables. Avoid printing configured environment values or transcript content in transport diagnostics. Persist app data with user-level access and retain compatibility with the prototype's scale setting.

`UiSettings::validate` checks the whole UI settings record before every state save. One invalid field rejects the entire save: threads, queues and settings stop persisting, and the only trace is `[store] ...` on stderr (`journalctl --user` for the installed app). Extend `validate` together with any new UI value range, such as a new right-pane tab index.

## Build channels

The `alpha` Cargo feature builds the alpha channel (`./install.sh --alpha`, desktop name "Akerflux Alpha"). It is the same binary layout and profile as stable, so the installs replace each other. `src/ui.rs` reads `cfg!(feature = "alpha")` once at startup and sets the Slint properties `channel` (window title) and `terminal-enabled`. Alpha-only UI is gated on these properties, not on separate Slint files. Stable maps a persisted alpha-only state, such as `right_tab == 2`, to a stable value at load. The Slint default of `terminal-enabled` is `true`, so tests cover the alpha UI.

[ACP v1](https://agentclientprotocol.com/protocol/v1/overview) · [OpenCode ACP](https://opencode.ai/docs/cli/acp/) · [Codex adapter](https://github.com/agentclientprotocol/codex-acp) · [Claude Code adapter](https://github.com/agentclientprotocol/claude-agent-acp)

See [Akerflux extensions and automation](extensions.md) for the plugin host, CLI, MCP and terminal permission architecture.

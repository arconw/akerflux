# Akerflux: product

Native desktop client for coding agents (Codex, Claude Code, OpenCode, …), Zed-style. Talks to agents over ACP.

## Layout

Threads list (left) · Agent chat (center) · Agent and File Diff tabs (right).

## Features

- **Threads:** import from agent CLIs, add as chats, rename, fork, compact.
- **Thinking:** first 3 lines shown, rest collapsed; expand/collapse.
- **Tool calls:** first 2 lines shown, rest collapsed; expand/collapse.
- **Queue:** input sent while the agent is running is queued (like CLIs). Each item: send now, edit, cancel.
- **Composer controls:** permission mode (manual, accept, plan, bypass), fast mode, reasoning, model.
- **Settings:** theme, interface scale, font sizes, and expansion defaults for thinking and tool calls.
- **Agents (settings):** like Zed's agent servers: each agent is a local ACP server over stdio (`command`, `args`, `env`), detected from PATH (CLI + ACP adapter), can be enabled and tested. Fixed set: Claude Code, Codex, OpenCode.
- **Layout:** the threads list and right panel are resizable. The right panel can be hidden.
- **Persistence:** the app remembers UI state between runs: panel sizes and visibility, all settings, agent configs.
- **Dynamic:** modes, models, reasoning levels and options are fetched from the target CLI and changed on it directly. Nothing is hardcoded.

## Architecture

```mermaid
flowchart LR
    UI[Slint UI] <--> Core[App core]
    Core <--> ACP[ACP client]
    ACP <--> A1[Codex]
    ACP <--> A2[Claude Code]
    ACP <--> A3[OpenCode]
    Core --> Store[(Threads store)]
    Core --> Git[git diff]
```

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Running: send
    Running --> Running: send / queue
    Running --> Idle: done, queue empty
    Running --> Running: done, next from queue
    Running --> Idle: stop
```

## Status

Chat turns, streaming transcript, queue, permissions, persisted UI settings,
adapter-supplied session configuration, import, fork and adapter-advertised
compaction run over ACP. The File Diff panel reads the selected workspace's
branch and working-tree changes with read-only Git plumbing. Remaining work is
covered by the later integration, automation and plugin tasks.

# Akerflux: product

Native desktop client for coding agents (Codex, Claude Code, OpenCode, …), Zed-style. Talks to agents over ACP.

## Layout

Threads list (left) · Agent chat (center) · Agent, Git, File Diff, and Terminal tabs (right).
The Git tab keeps file lists and history; per-file diffs open in File Diff. File Diff history mode names its commit, branch and subject in Ask references, while working-tree references carry an uncommitted-changes marker.

File Diff highlights supported languages and previews PNG, JPEG, WebP and GIF.
All files hides unchanged dotfiles until **Show hidden files** is enabled.
Right-click a file or folder to open it in a system app or file manager. Runnable
files and folders also offer the embedded and external terminals.
Chat links to audio and video files in the workspace open in the system player, with
**Show in folder** next to them. Links to folders open in the file manager.

## Features

- **Threads:** import from agent CLIs, rename, fork from local or imported history, and compact. The sidebar can group chats by folder, activity date, or harness and sort within each group by name or date.
- **Thinking:** the first line sits beside the heading. The chevron opens the full thought.
- **Session warnings:** ACP notices stay visible in the transcript. Repeated instruction-budget and model-resume warnings appear once per distinct warning.
- **Tool calls:** first 2 lines shown, rest collapsed; expand/collapse.
- **Message select mode:** the Select button over the transcript checks whole messages to copy the chat, copy checked messages, or quote them into the composer.
- **Queue:** input sent while the agent is running is queued (like CLIs). Each item: send now, edit, cancel. A connector can opt into steering so eligible queued rows also offer Steer while the adapter advertises `_session/steering`; confirmed injection joins the active turn, while unconsumed or uncertain results keep the row safely queued. A parent agent can steer its child the same way with `subagents send --urgent`; it is refused, not queued, when steering is unavailable. Stop interrupts the turn and sends the first queued message; a second Stop keeps the queue paused.
- **Composer controls:** permission mode (manual, accept, plan, bypass), fast mode, reasoning, model.
- **Voice input.** Dictate into the composer with a local Whisper model, an optional Parakeet TDT v3 model, or an OpenAI-compatible `/v1/audio/transcriptions` API. `Ctrl+Shift+Space` toggles recording, `Esc` cancels, and the transcript is inserted at the caret. Download models and configure providers in Settings → Voice input. The API key field accepts the key itself or a reference to a key file, `{file:PATH}` (for example `{file:~/key/openai}`; absolute or `~/` paths only). The settings keep only the reference, and the file is checked when recording starts and read again for the request. `install.sh` enables `voice-capture` and `voice-local` when their dependencies are installed. Parakeet is available in builds with `voice-parakeet`.
- **Pasted text attachments:** pastes up to 256 KiB stay inline in the draft; larger pastes up to 100 MiB are saved as `.txt` files under `<profile>/pasted-text/` and attached as files. Inline markers read the start of the text (for example `[Lorem ipsum dolor sit…]`) and are disambiguated with a number when they collide.
- **Attachment markers:** markers such as `[image 2]` or `[Report…]` are atomic in the composer: the caret skips them, Backspace/Delete removes the whole marker and its attachment, and selections expand to cover them. Clicking a marker in the composer or in a sent message opens an image, text, or file preview; close it with the X button, Esc, or a click outside.
- **File drops:** native file drop works on Windows, macOS and X11. It is unavailable on Wayland for now; the file picker and clipboard paste still add attachments.
- **Settings → Appearance:** theme, interface scale, font sizes, text spacing, and expansion defaults for thinking and tool calls.
- **Agents (settings):** add named ACP connectors from Claude Code, Codex, OpenCode, or Custom ACP templates. Each has its own command, arguments, environment, and enable switch. **Download & Install** verifies and reuses an app-managed package for supported templates. Deleting a connector disconnects its chats and keeps their history.
- **Skills (settings):** manage profile-owned skills with validated unique names, descriptions, Markdown bodies and an enabled switch. Enabled skills add their name and description to agent prompts; agents expand the body with `akerflux skill show NAME`. Disabled skills stay editable and deletable in Settings.
- **Agent terminal permissions:** the collapsed “Akerflux Terminal Command Permissions” section in Settings lists catalog groups and actions with all/none/mixed checkboxes. The persisted policy is enforced server-side on every agent call and applies immediately to running callers.
- **Chat scripts:** named multiline shell commands managed from the chat in global or exact-folder scope. Manage adds, edits and deletes with confirmation; Run filters and sends the selected script verbatim to the current workspace terminal, opening and focusing it. See [scripts](scripts.md) and `akerflux scripts list|add|edit|remove|run`.
- **Agent Skill:** the portable `akerflux` skill teaches agents to discover the live catalog, use explicit IDs and JSON output, handle permission failures and poll async work safely.
- **Subagents:** user-created ACP chats receive a host-scoped grant for their own children, subject to the chat’s permissions. Agents learn the workflow with `akerflux skill show subagents`. Child chats can use another enabled connector and model. The sidebar nests their read-only transcripts under the parent. A finished child turn wakes its parent with a host notice prompt that carries the final reply (`subagents wait` blocks in-turn instead). Long replies are truncated and name the command that reads the full message. A completed turn without a result sends no notice, and reading the child withdraws a notice that is still queued. Each parent has a host-enforced limit of 10 child chats by default; Settings → General → Subagents sets it (1–50). Stopping a parent cancels only its turn; children keep running and updates wait in its paused queue until a send resumes dispatch. The owner can stop one or all direct children with `subagents stop`; the user can stop an individual child in its chat. A user stop notifies the parent to wait for instructions. The parent or user can delete them.
- **MCP:** `akerflux mcp serve` exposes a policy-scoped stdio MCP tool and resource set to ACP agents without inheriting terminal grants.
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

## Run

```sh
cargo run
```

The app stores threads and settings in `$XDG_CONFIG_HOME/akerflux/state.json`
(`%APPDATA%` on Windows). Set `XDG_CONFIG_HOME` to a disposable directory for
isolated runs. Tests: `cargo test --all-targets`; the Slint window callbacks run
headlessly in `tests/it/ui_actions.rs`.

## Connecting agents

Agents are local ACP servers over stdio. Configure `command`, `args` and `env`
in Settings, or keep the PATH defaults. Desktop and host launches import PATH
from the user's login shell once at startup, so tools installed by version
managers are found; set `AKERFLUX_NO_SHELL_ENV=1` to keep the inherited PATH.
The Settings agent cards also offer
**Download & Install** for the current OS and architecture. The managed catalog
pins OpenCode 1.19.6, Codex ACP 2.12.1 with its Codex CLI 0.172.0 and Node.js
24.11.1 runtime, and the standalone Claude ACP 0.113.0 archive with its paired
CLI. Packages are staged and verified under `<profile>/managed/agents`; PATH,
user-owned installations and CLI login data are left intact. Codex on musl Linux
is reported as unsupported because no official portable Node build exists.
The same operations are available as `akerflux agents catalog`,
`akerflux agents install <agent> --wait`, `akerflux agents status <agent>` and
`akerflux agents cancel <agent>`.

The desktop app checks for newer releases of installed managed packages at
startup, every 2 hours, and when Settings → Agents opens. It offers them in a
window and downloads only on request. Connectors move to a new package after it
passes the connection check.

- **OpenCode:** `opencode` / `acp`. Verified with 1.19.6 for initialize,
  streaming, cancel, session configuration, import/restart, handoff and fork.
- **Codex:** official `codex-acp` (verified with
  `@agentclientprotocol/codex-acp` 2.12.1 and Codex CLI 0.172.0). Verified for
  initialize, prompts, import/restart, OpenCode-to-Codex handoff and compaction.
- **Claude Code:** used with the managed Claude ACP adapter. Automated tests
  cover its contract with the ACP fixture.

Chats of one folder share its diff and Git state. A switch between them keeps the state on screen, unless a turn
is running in the repository, a shell is open for it, or the window was inactive since the last read. A finished
turn, a Git action and Refresh read it again at once, and a switch to another folder always does. File Diff and the
Git tab show when their state was read.

The window reads the contents of changed files when the Diff tab opens, for the selected chat's folder, and releases
them when another folder is selected or the right panel closes. `diff.get` always returns the contents.

Agents of unused chats are stopped after ten minutes to free memory and start
again with the same session on the next message. An agent that still runs a
background command stays connected.

## Chat permissions, presets and the agent skill

**Allow all** is on by default in the global rules. Folders inherit it and store
nothing until customized; turn it off globally or for one folder to require
approvals there.

Open Permissions from a chat's Actions menu. Chat rules apply to the CLI and
MCP using the same chat identity. A matching approval is reused for its target.
An independent local agent can call agent operations in its profile. Grant
issuance and approval decisions require explicit owner access.
Existing standalone tokens issued with `grant issue` retain their configured
operation allowlist.

The preset selector manages rules for all permission groups. Presets are shared
by the profile's chats. Applying one copies its rules to that chat. Import adds
new names to the shared list. Export writes the entire list as one JSON file.

New default profiles use `~/.akerflux` on Linux and macOS and
`%USERPROFILE%\.akerflux` on Windows. The desktop and CLI honor
`AKERFLUX_PROFILE`. Existing profiles retain their location. Settings → General
opens the `config/` folder, where `settings.json` and
`permission-presets.json` can be synced independently. Chat state and
credentials stay outside that folder. Synchronized files load when the
profile starts. Terminal host access currently uses Unix sockets.

Install the skill into a project so OpenCode or Codex can discover it:

```sh
akerflux skill install /path/to/project
```

The tested path is `/path/to/project/.agents/skills/akerflux/SKILL.md`. Both
OpenCode and Codex scan project `.agents/skills` directories. Re-run with
`--force` to refresh an existing copy; `akerflux skill show` prints the bundled
content and `akerflux skill show subagents` prints the subagent workflow offline.
`akerflux skill show NAME` expands an enabled profile skill through the host.
Profile skills are managed with `akerflux skills list|show|add|edit|enable|disable|delete`
or in Settings → Skills.

## MCP connections and workspace context

The sidebar uses the chat's workspace directory as its project. The project
gear opens Access, MCP and Skills. Global, folder and agent settings resolve
in that order. A folder or agent can override each MCP connection or skill
independently. An off entry stays in the settings catalog and is omitted from
the MCP session configuration and skill prompt hints. Configure a new chat
before its first connection with **Configure** in the New chat dialog.

Folder settings are stored in `config/projects.json` in the active profile.
Agents with project access can call `projects.access`, `projects.mcp` and
`projects.skills`, or use `akerflux projects <access|mcp|skills> <json-file>`.
The request includes an absolute `workspace` and may include `thread` for
agent settings. MCP and skill actions are `list`, `add`, `edit`, `remove`
and `enabled`. A parent can set initial `mcp_enabled` and `skill_enabled`
maps and optional `mcp_connections` and `skills` lists with
`subagents create --configuration <json-file>`, subject to project permissions.

Settings → Access contains global rules and pending and active approvals by
category. Approval history opens on demand and shows a timeline per request.

Settings → MCP connections stores shared entries in `config/mcp-connections.json`.
Use names and short descriptions for discovery. Agent settings let each chat
override inherited connections. Connections enabled globally apply across the profile.
Changes apply on reconnect or before the next turn. Active turns continue with
their existing connections.

Connection settings accept JSON for stdio (`command`, `args`, `env`) or
HTTP/SSE (`type`, `url`, `headers`) when the adapter supports the transport.
Keep credentials in the user's protected profile. Agent discovery returns
descriptions and identifiers. The profile owner can inspect the complete configuration in Settings.
Global Allow all and explicit shared MCP permissions also let agents manage active connections.

`akerflux mcp list` shows available connections. Use `mcp search` to look up
other entries and `mcp show` for the detailed description. Agents can add or
edit inactive entries through `mcp add`, `mcp edit` and `mcp remove`, subject
to chat permissions.

The Agent pane lists instruction files and skills found for the workspace.
ACP session setup supplies the workspace directory. Akerflux adds context for
ancestor instructions outside Codex's project root and for compatible file names
or skill layouts the adapter does not read. A symlink to the same instruction file
appears once. Standard ACP session responses do not confirm which files the model
loaded. Skills that Codex advertises as session commands are shown separately.

Live smoke tests are opt-in and must select one flow, because each test asserts
that its own agent is enabled. For example:

```sh
AKERFLUX_LIVE_ACP=opencode cargo test --test it app_live::opencode_reads_a_file_and_completes -- --ignored --test-threads=1
```

Run the whole `app_live::` module with `AKERFLUX_LIVE_ACP=all` only when both OpenCode and
the pinned Codex adapter are installed. Filter by any test name from
`tests/it/app_live.rs` (for example `codex_compacts` or `opencode_cancels`) and set
`AKERFLUX_LIVE_SCRATCH=<dir>` to redirect live workspaces.

## Status

Chat turns, streaming transcript, queue, permissions, persisted UI settings,
adapter-supplied session configuration, import, fork and adapter-advertised
compaction run over ACP. The Git panel shows the selected repository's staged
and working-tree changes, commit graph, and selectable diffs. It supports
staging, commits, branches, remote sync, stash, and history actions. With an
empty index, Commit stages the working-tree changes before writing the commit.
The normal Slint window starts, and its callbacks and models are exercised with the headless
Slint backend.

## Interoperability limits

- ACP v1 only. Operations not advertised by the adapter stay disabled with an
  explanatory message.
- Fork uses an anchored transcript handoff rather than native `session/fork`;
  the pinned schema has no fork cursor. Delivery is verified at the ACP request,
  but model consumption is outside the protocol contract.
- Compaction requires an advertised compact command. OpenCode 1.19.6 does not
  advertise one, so Compact stays disabled there; Codex 2.12.1 advertises
  `/compact`.
- Session configuration is adapter-defined; rejected or unsupported changes
  roll back to the authoritative value. Sign-in happens in the agent's CLI.

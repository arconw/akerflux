# Chat scripts

Chat scripts are named multiline shell commands stored in two scopes.

- Global scripts live in `<profile>/scripts.json`.
- Folder scripts live in `<canonical workspace>/.akerflux/scripts.json`.

Each file is versioned JSON (`version: 1`), validated on every read and write,
and replaced atomically through a synced temporary file. Names are required and
unique case-insensitively per scope. Non-empty commands are stored verbatim.
Folder scripts apply only to their exact canonical folder. Global scripts
apply to every workspace. `<profile>/script-folders.json` remembers folders so
Manage can still find their scripts after the last chat in a folder closes.

```mermaid
flowchart LR
    Chat[Chat scripts panel] --> Store[(Profile and folder stores)]
    CLI[CLI scripts commands] --> API[Local API host]
    API --> Store
    API -->|desktop runner| Terminal[Current workspace terminal]
    API -->|no desktop terminal| Error[invalid_state]
```

## Chat UI

Active chats show a Manage button and, only when at least one script applies to
the workspace, a Run button. Manage lists global scripts and scripts from
known folders. It supports add, edit, delete, bulk deletion with confirmation,
and moving a script between scopes. The editor validates name, command and
folder on save.

Run opens a filter popup focused on its filter input. Filtering matches name and
description case-insensitively. Escape, clicking outside, switching chats, and
changing the current workspace close it. Running a
selected script sends its command verbatim plus one newline to the existing
terminal for the chat workspace, opening and focusing the Terminal tab when
closed. A missing workspace, unavailable terminal or exited shell shows an
error instead of starting a different shell.

## CLI and API

Typed operations `scripts.list`, `scripts.add`, `scripts.edit`,
`scripts.remove` and `scripts.run` use the same grant, policy and exact-scope
approval checks as other agent terminal operations. A folder outside the
agent's chat workspace requires exact approval.

```sh
akerflux --owner --json scripts list
akerflux --owner --json scripts list --folder /canonical/workspace
akerflux --owner --json scripts add --name build --scope global \
  --description "Compile the workspace" --command "cargo build"
akerflux --owner --json scripts add --name test --scope folder \
  --folder /canonical/workspace --command "cargo test"
akerflux --owner --json scripts edit build --command $'cargo fmt\ncargo test'
akerflux --owner --json scripts remove build
akerflux --owner --json scripts run test --folder /canonical/workspace
```

`scripts.list` defaults to global scripts plus the current folder. Pass
`--global` to list global scripts. Folder-scoped edit, remove and run use the current
directory. Ambiguous names across global and folder scope require `--scope`.

`scripts.run` writes to the desktop terminal. A headless host or a build without
the desktop terminal returns `invalid_state`.

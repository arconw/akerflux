---
name: akerflux
description: Operate a running Akerflux desktop or headless host through the akerflux CLI. Use when a task needs Akerflux threads, transcripts, queues, workspace diffs, adapter sessions, agents, plugins, or scoped change events, especially when AKERFLUX_GRANT is present or the project contains .agents/skills/akerflux. Discover operation IDs from the live catalog instead of guessing them.
---

# Akerflux

Akerflux exposes its typed application operations through the `akerflux` CLI.
When explicitly asked to use subagents, run `akerflux skill show subagents` before creating any.
An ACP-launched agent receives a scoped terminal grant in the environment.
Use that inherited authority; never try to become the owner.

## Start with discovery

Run these before acting:

```sh
akerflux --help
akerflux --json version
akerflux --json catalog
```

`version` proves the host is reachable and reports its instance. `catalog`
returns the exact operation IDs, groups, parameter schemas, result schemas,
`async` flags and `owner_only` flags. Use only IDs that appear there; do not
invent command names.

The CLI selects the host with `--profile <dir>` or `AKERFLUX_PROFILE`, falling
back to the default desktop profile. An ACP launch sets both
`AKERFLUX_PROFILE` and `AKERFLUX_ENDPOINT`; the CLI uses the profile directory.
Machine output always uses:

```sh
akerflux --json <command> [arguments]
```

With `--json`, each stdout line is one JSON value. Diagnostics go to stderr.
Do not scrape human-formatted output when the JSON form is available.

## Authority

- Keep `AKERFLUX_GRANT` private. Do not print it, write it to files or pass it
  to unrelated processes.
- Never pass `--owner`, read `owner.token`, or start a competing host.
- Grant issuance, approval resolution, plugin lifecycle, MCP policy and the
  terminal policy remain owner-only. If one is requestable, approval records
  permission but does not let you execute it; the owner must run it separately.
- `permissions.approve`, `permissions.deny` and `permissions.resolve` are
  owner decisions and cannot be requested.
- ACP-launched MCP inherits the same authenticated chat identity as the CLI.
  MCP uses an inherited grant regardless of caller marker and fails closed if
  the grant is missing. Never try another route to get broader authority.
- The desktop chat controls the adapter's own mode, reasoning, permissions and
  sandbox. This CLI authority covers only Akerflux application operations.

## Common read workflow

```sh
akerflux --json threads list
akerflux --json threads read 3
akerflux --json queue list 3
akerflux --json workspace diff 3
akerflux --json session options 3
akerflux --json permissions list 3
akerflux --json plugins list
```

`threads read` returns the transcript, queue, anchors, live session
configuration, permission request and diff snapshot. Use stable IDs from the
result, not display titles or row positions.

## Permitted mutation workflow

Check the catalog for the exact ID, then call it with explicit arguments:

```sh
akerflux --json threads rename 3 "New title"
akerflux --json threads send 3 "Summarize the failing tests"
akerflux --json queue edit 3 1 "Updated queued prompt"
akerflux --json workspace set 3 /absolute/path/to/project
akerflux --json threads select 3
```

`threads send` starts a turn or appends to the queue and returns `status` and
the updated thread. Mutations are durable and visible to the desktop at once.

## Async work and events

When the catalog marks an operation `async`, the immediate result may only say
that work started. Follow progress with a bounded poll or an event stream.

Bounded polling:

1. Read the current state once with `threads read`, `queue list`,
   `sessions state` or `sessions list`.
2. Wait between checks. Do not spin in a tight loop.
3. Stop when the thread is `idle` or no longer `running`, the queue drains, the
   requested import appears, or the task times out.
4. Report the final state and any error from the operation result.

Event stream:

```sh
akerflux --json events watch --scope thread:3 --last-seq 0
```

Use the current `seq` and `instance` from `version`/`events.subscribe` when
resuming. If a subscription returns `"resync": true`, use its `state` snapshot,
discard stale assumptions and restart from the returned sequence. Run a
blocking watch with a bounded timeout and close it when the task finishes.

## Permission and failure handling

For any requestable capability, a missing grant or policy entry returns
`permission_request_pending` with a `request_id` and no protected result. Wait
for the owner to decide, then retry the same operation. A matching approval
grant allows that exact capability, target and scope; a profile allowlist miss
does not override it. Workspace, transcript, terminal and owner gates remain
separate. An approved owner-only operation still returns `permission_denied`
with a message that the owner must execute it separately.

Use `akerflux --json permissions requests` to list requests for this chat and
`akerflux --json permissions status REQUEST_ID` to inspect a known request. An
implicit retry after denial returns `permission_request_denied`; after
revocation it returns `grant_revoked`. These outcomes are final unless an
explicit `permissions request` reopens the denied or revoked binding with a
new request ID:

```sh
akerflux --json permissions request --capability threads.read --target 3 --scope thread --reason "Read thread 3"
```

MCP policy controls tool discovery only. A supported operation called
directly through MCP still reaches the host evaluator and may return
`permission_request_pending`; `mcp policy` shows the resolved exposed tools.
The catalog reports which operations are requestable and owner-only, and
`terminal policy` shows the profile's default-deny entries.

Stable failures look like:

```json
{"error":{"code":"permission_denied","message":"permission denied"}}
```

Exit status `4` covers permission denials and approval requests. Exit `2` is an
argument or usage error, `3` means the host is unavailable, and `5` is an
operation failure. A missing standing grant is generic; explicit configured
policy denials name the rule. Report the decision and wait for the owner. Do
not retry with owner credentials.

If the host is unavailable, ask the user to start Akerflux or its headless host.
Do not start one yourself from an agent context.

## Installing this skill

Install the bundled skill into a project so OpenCode or Codex can discover it:

```sh
akerflux skill install /path/to/project
```

This writes `/path/to/project/.agents/skills/akerflux/SKILL.md`. Both OpenCode
and Codex discover project skills under `.agents/skills`. Re-run with `--force`
to refresh an existing copy. `akerflux skill show` prints the bundled content.

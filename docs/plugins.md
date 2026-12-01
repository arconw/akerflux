# Plugin developer contract

Akerflux plugins are local, versioned packages. The host validates a manifest,
installs an owned copy, supervises one native process per enabled plugin and
exposes only the contributions and capabilities the manifest declares. This
task ships no production plugin; test fixtures are the only plugins.

## Trust boundary

A plugin is a native executable chosen by the operator. It runs as the same OS
user with the same filesystem access as Akerflux; there is no sandbox. Install
only packages you trust. The host clears the launch environment to a whitelist
(`PATH`, `HOME`, `USER`, `LOGNAME`, locale, temporary-directory and platform
basics) plus `AKERFLUX_PLUGIN_PROTOCOL`, `AKERFLUX_PLUGIN_ID`,
`AKERFLUX_PLUGIN_VERSION`, `AKERFLUX_PLUGIN_PACKAGE` and
`AKERFLUX_PLUGIN_DATA`. It sets `cwd` to the installed package directory and
never passes owner tokens, terminal grants, IPC endpoints or agent
configuration. Native process isolation and OS restrictions for adapters do not
apply to plugins.

## Package layout

```text
my-plugin/
  akerflux-plugin.json
  bin/plugin-linux        # or any executable/assets the manifest names
  assets/panel.html
```

Sources may be a local directory or a `.tar.gz`/`.tgz` archive. Source
resolution is isolated from installation, so another artifact backend only
needs to produce the same staged directory and optional digest; the registry
records the source kind and path for each installed plugin. Install/update
accept an optional locally supplied SHA-256 digest (`sha256:<hex>`). Directory
digests cover sorted relative paths, lengths and file bytes; archive digests
cover the archive bytes. Archives are limited to 32 MiB compressed, 128 MiB
unpacked and 2048 entries. Absolute paths, `..`, links and non-regular entries
are rejected. Inspection stages a copy; the source is never modified.

## Manifest schema

`akerflux-plugin.json` is JSON with `deny_unknown_fields`.

```json
{
  "manifest_version": 1,
  "id": "dev.example.notes",
  "name": "Notes",
  "description": "Example plugin",
  "version": "1.2.0",
  "api": { "range": ">=1.0.0, <2.0.0" },
  "entry": {
    "command": "./bin/plugin",
    "args": [],
    "platforms": {
      "linux-x86_64": { "command": "./bin/plugin-linux" },
      "macos-aarch64": { "command": "./bin/plugin-macos" }
    }
  },
  "capabilities": [
    "commands.register",
    "queries.register",
    "events.subscribe:action.*",
    "hooks.pre_action:threads.send",
    "assets.read"
  ],
  "assets": ["assets/panel.html"],
  "settings": [
    {
      "id": "greeting",
      "label": "Greeting",
      "type": "string",
      "default": "hello",
      "choices": ["hello", "hi"]
    }
  ],
  "commands": [{ "id": "ping", "title": "Ping" }],
  "queries": [{ "id": "status", "title": "Status" }],
  "updates": [{ "id": "refresh", "title": "Refresh" }],
  "tools": [{ "id": "lookup", "title": "Lookup" }],
  "hooks": [{
    "id": "guard-send",
    "event": "pre_action",
    "action": "threads.send",
    "timeout_ms": 250
  }],
  "subscriptions": [{
    "id": "log-actions",
    "events": ["action.post", "app.*"],
    "actions": ["threads.*"],
    "scopes": ["threads", "app"]
  }],
  "ui": [{
    "id": "panel",
    "kind": "panel",
    "title": "Notes"
  }]
}
```

- `id` is a stable 3–128 character lowercase identity. Contribution IDs are
  validated separately; the live global ID is `<plugin>/<kind>/<id>`.
  Contribution kinds are `command`, `query`, `update` and `tool`.
- `version` is SemVer. `api.range` is a SemVer requirement matched against the
  host API (`1.0.0` in this build). `manifest_version` must be `1`.
- `entry.platforms` keys are `<os>-<arch>` (`linux`, `macos`, `windows`;
  `x86_64`, `aarch64`, `x86`, `arm`). When the map is present the current
  platform must have an entry. Relative commands must stay inside the package.
- Capabilities are exact names, optionally scoped with `name:scope` where the
  scope is an exact value or a trailing-`*` prefix. Unknown capabilities,
  scoped non-scoped capabilities, or declarations not covered by a capability
  fail validation before any files are installed. Settings are `string`,
  `integer` or `boolean` with typed defaults and optional string choices.
- Supported capabilities: `commands.register`, `queries.register`,
  `updates.register`, `tools.export`, `events.subscribe:<event-glob>`,
  `hooks.pre_action:<action-glob>`, `ui.surface:<surface-id-glob>` and
  `assets.read`.
- Hooks in protocol 1 are `pre_action` only, with `10..=2000` ms timeouts.
  Subscriptions filter by event glob, action glob and scope glob.

## Protocol

Newline-delimited JSON-RPC 2.0 on stdin/stdout; stderr is diagnostic only.
Protocol version, framing and byte limits are negotiated in `initialize`.

Host request:

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{
  "protocol_version":1,
  "app":{"name":"akerflux","version":"0.1.0"},
  "plugin":{"id":"dev.example.notes","version":"1.2.0"},
  "capabilities":["commands.register"],
  "settings":{"greeting":"hello"},
  "package_dir":"/.../plugins/packages/dev.example.notes/1.2.0",
  "protocol":{"framing":"newline-json","max_message_bytes":65536,"max_line_bytes":262144},
  "contributions":[{"kind":"command","id":"ping","title":"Ping"}]
}}
```

Plugin response:

```json
{"jsonrpc":"2.0","id":1,"result":{
  "protocol_version":1,
  "plugin":{"id":"dev.example.notes","version":"1.2.0"},
  "capabilities":["commands.register"]
}}
```

The host rejects another protocol version, a mismatched identity or version,
an ungranted capability and an undeclared contribution. A successful
`initialize` is followed by `health`; `{"status":"ok"}` is required before the
plugin is `running` and its contributions become live.

Invocation is `command`, `query`, `update` or `tool` with
`{"id":"ping","input":<json>}`. Any object result is returned as the operation
output; fixture example: `{"output":{"kind":"command","id":"ping",...}}`.
Hooks are method `hook` with `{"hook":"guard-send","action":"threads.send",
"input":<json>,"deadline_ms":250}` and return
`{"decision":"continue"|"deny","message":"..."}`. Only the decision and a
bounded message are honoured; hooks cannot mutate state.

The host sends notifications `event` (ordered `seq`, event, action, scopes,
subscription, bounded data), `settings` and `cancel` (`{"id":<request>}`).
Plugin-to-host requests are limited to `host.log` and `host.ping`; there is no
synchronous callback into the controller, so plugins cannot create a
controller/host cycle. Every host wait is bounded and runs on the
state-owner thread. On real shutdown the host queues `app.stop`, then
`shutdown`, drains the writer queue, closes stdin and waits up to `500 ms` for
the plugin to exit before terminating the process group. Requests time out
(`5 s` startup, `2 s` health, `30 s` maximum invocation, `2 s` total hook
budget), late responses are ignored, and a dead process or fatal protocol I/O
fails outstanding requests, revokes live registrations and reaps the process.
Event and request queues are bounded.

Hooks run in plugin-ID then hook-ID order. A deny stops the chain; the action
fails with machine code `hook_denied`. The same controller path runs the hook
guard for desktop and API sends, before any transcript or worker side effect.
Timeouts, crashes and invalid decisions fail open (the action continues) and
are visible as hook failures/errors.

## Views and URL surfaces

Manifest `ui` entries are live view registrations while the plugin runs. The
stable view ID is `<plugin>/view/<id>`; disable, uninstall or a crash removes it
immediately. The host opens a panel-like surface with a `view` request:

```json
{"jsonrpc":"2.0","id":7,"method":"view","params":{
  "id":"panel","action":"open","message":null
}}
```

The result is `{"schema":{...},"content":{...}}`; both are bounded JSON. Later
host messages use `action: "message"` and return the updated content. A plugin
can push one scoped message with the notification
`{"jsonrpc":"2.0","method":"view.event","params":{"view":"panel","message":{...}}}`.
The host accepts only its own registered surface ID, so one plugin cannot post
into another plugin's view. An open desktop panel applies the pushed message as
its current content. Disabled or uninstalled plugins have no view bridge.

`kind: "url"` surfaces are validated HTTP(S) URLs and open through the system
browser (or `AKERFLUX_BROWSER` for portable installations and tests). This build
does not embed a webview, so URL pages have no privileged host bridge and
`plugins.view.message` rejects them. Panel surfaces are the supported
bidirectional custom-content path.

## Lifecycle and permissions

`plugins.json` in the profile directory stores identity, active version,
enabled state, settings, declared and granted capabilities, source, timestamps
and the last error. Package files live under `plugins/packages/<id>/<version>`
and plugin data under `plugins/data/<id>`. Writes are atomic; failures keep the
previous metadata visible. Configure, enable, disable and uninstall restore the
previous registry and runtime state when the registry write fails. A successful
startup clears and persists the previous last error; a running slot never
inherits a stale error. Configure persists typed settings first and reports a
settings-delivery failure as a runtime error instead of claiming success.

Install does not enable. Enable starts the new version, negotiates, registers
contributions and health-checks it. Update stages the new version, stops the
old one, starts the new one and commits only after a successful health check.
A failed update removes the staged copy and restarts/preserves the previous
version. Updates that add capabilities are rejected with
`capability_review_required` unless `accept_capabilities` is set; removed
capabilities are dropped from the grant. Disable and uninstall stop the
process and revoke live contributions, subscriptions and settings delivery.

Uninstall first moves the package and data directories into
`plugins/.trash/<id>-<token>` and writes a durable sibling marker
`<id>-<token>.plugin-id`, then commits the registry removal. If the commit
fails the directories are moved back. If permanent cleanup after the commit
fails, the operation reports the failure and the host retries the staged
cleanup on its next start. Startup loads the registry before touching trash: an
entry still referenced by the registry is an uncommitted removal and is
restored, while an unreferenced entry is committed and deleted. A failed
restore keeps the only copy and is reported through the startup error.

## Terminal and API

The shared operation catalog uses the `plugins` group:

```sh
akerflux --owner --json plugins install ./my-plugin --digest sha256:<hex>
akerflux --owner --json plugins enable dev.example.notes
akerflux --owner --json plugins configure dev.example.notes '{"greeting":"hi"}'
akerflux --owner --json plugins invoke dev.example.notes command ping '{"n":1}'
akerflux --owner --json plugins update dev.example.notes ./next --accept-capabilities
akerflux --owner --json plugins disable dev.example.notes
akerflux --owner --json plugins uninstall dev.example.notes
```

Local IPC operations are `plugins.list`, `plugins.inspect`, `plugins.install`,
`plugins.configure`, `plugins.enable`, `plugins.disable`, `plugins.update`,
`plugins.uninstall`, `plugins.invoke`, `plugins.health`, `plugins.views`,
`plugins.view.open` and `plugins.view.message`. `configure` merges the supplied
typed values into the stored settings. Lifecycle, invocation and view actions
are owner-only; listing, inspection and view discovery may be granted to scoped
agent callers. Plugin state and view changes publish the `plugins` event scope.

## Compatibility

The manifest version, host API range and plugin protocol version are separate
compatibility axes. This build supports manifest `1`, host API `1.0.0` (matching
ranges such as `>=1.0.0, <2.0.0`) and protocol `1`. New optional manifest fields
use serde defaults; unknown fields, unsupported capabilities and incompatible
ranges are rejected instead of being silently ignored.

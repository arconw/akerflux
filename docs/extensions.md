# Akerflux extensions and automation

The desktop and a headless host share one application controller per profile. Slint, the local automation API, and extension calls dispatch the same typed operations. Keep UI-only inputs in Slint and report capabilities and unavailable operations explicitly.

```mermaid
flowchart LR
    Shell[Akerflux CLI and Agent Skill] --> IPC[Local JSON-RPC endpoint]
    External[External software] --> IPC
    Agent[Agent MCP client] --> MCP[Scoped MCP stdio bridge]
    MCP --> IPC
    Plugin[Supervised plugin processes] <-->|versioned requests, events, and hooks| Host[Extension host]
    Host <--> App[Application controller]
    IPC --> Auth[Caller and operation authorization]
    Auth --> App
    UI[Slint desktop] <--> App
    Host --> Views[Commands, panels, and web surfaces]
```

| Block | Responsibility |
| --- | --- |
| `src/api/` | Versioned operation and event schemas, local IPC, caller identity, and dispatch. |
| `src/cli/` | Terminal commands, machine-readable results, help, watch, and headless startup. |
| `src/extensions/` | Manifest, package and version registry, runtime supervision, contributions, subscriptions and hooks. |
| `src/mcp/` | Agent-facing tools and resources mapped to approved operations and exported plugin contributions. |
| `src/ui/`, `ui/` | Plugin manager, contributed views and actions, terminal policy settings. |
| `.agents/skills/akerflux/` | Portable instructions for discovering and operating the CLI. |

## Automation contract

Use JSON-RPC 2.0 with newline framing on a private OS-local IPC endpoint. The receiver binds each connection to an authenticated caller. Use one operation catalog for versions, parameter schemas, typed outcomes, events and command discovery. GUIs and scripts share state through the controller, including async operations. Consumers can query and subscribe to ordered, scoped events. Use bounded queues, sequence numbers and an explicit resync result on lag or reconnect.

An ACP-launched agent receives a scoped terminal grant through its launch context. Terminal commands always present this grant to Akerflux. The collapsed “Akerflux Terminal Command Permissions” section in Settings controls the profile-wide policy ceiling at group and individual action level, persisted with the grants. Effective agent access is the intersection of that ceiling and the caller's grant; an explicit policy denies every unlisted grantable action. A disabled action returns the machine code `permission_denied` and the CLI message “permission denied” before work starts, including through the generic CLI call route. Policy and grant changes apply to already-running callers. Grants have their own route and cannot inherit owner access. An operator can explicitly authorize a separate owner CLI client. Native subprocesses still run under the OS identity and restrictions selected for them. Chat controls remain the authority for the adapter's own modes and sandbox.

MCP is a distinct, scoped interface with its own tool exposure and consent. Use a standard stdio MCP server that proxies to the active Akerflux instance. Pin a negotiated revision compatible with the supported adapter clients. Leave native event subscriptions and full command discovery on local IPC and the CLI. Publish an Agent Skills package that leads agents to `akerflux --help` and the live command catalog. `akerflux skill install <project>` writes the portable package to `<project>/.agents/skills/akerflux/SKILL.md`, which both OpenCode and Codex discover.

The `rmcp` stdio bridge is `akerflux mcp serve --profile <dir>`. New and reopened
ACP sessions receive it as a scoped stdio `mcpServers` entry. Its policy lives in
`<profile>/mcp.json`, separately from terminal grants:

```json
{
  "version": 1,
  "enabled": true,
  "allow": ["catalog.list", "threads.list", "threads.read", "plugins.list", "plugins.views"],
  "plugin_tools": false,
  "resources": true
}
```

A missing `mcp.json` uses read-only defaults. `allow` accepts operation IDs and
group patterns. Owner-only operations such as plugin lifecycle and grants are
never exposed, even if listed. `plugin_tools`
opts in tools exported by running, enabled plugins; disabling a plugin removes
its tool from the next `tools/list` and rejects a stale `tools/call`. Plugin
tool names escape the full plugin and contribution IDs (`.` becomes `_2e`, for
example), so a lifecycle change cannot move a name to another plugin. Resources
are `akerflux://catalog`, `akerflux://threads`, `akerflux://thread/<id>` and
`akerflux://plugins`, filtered by the same operation policy. Run
`akerflux mcp policy` to print the active policy and path. Embedded web content is
not supported in this build; URL surfaces use the external browser with no
privileged page bridge.

[JSON-RPC 2.0](https://www.jsonrpc.org/specification) · [MCP transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) · [MCP Rust SDK](https://github.com/modelcontextprotocol/rust-sdk) · [Agent Skills specification](https://agentskills.io/specification)

## Extension contract

A plugin is a versioned manifest, its declared executable and optional assets. It contributes typed commands, settings, views, hooks, event subscriptions, or explicitly exported tools. The extension host validates the manifest, supervises the plugin process and speaks a bidirectional, versioned protocol over stdio. Independently installed software consumes local IPC. The manifest declares capabilities, operations and event filters. Persist granted capabilities, invalidate live grants on disable, and review added capabilities before an update activates.

Use lifecycle and action events for observation. Hooks are named, typed extension points with deadlines, deterministic ordering and documented output behavior. Keep the application responsive if a plugin stalls or crashes. Register UI contributions by ID. Support arbitrary plugin-owned web content through a URL surface and a pluggable presentation backend. Keep the Slint integration portable by providing a system-browser launcher and isolating optional WebView dependencies. Origin-bound bridge messages use the same permissioned dispatcher, with no privileged bridge for arbitrary remote pages.

See the [plugin developer contract](plugins.md) for the manifest, protocol,
lifecycle and trust boundary.

[VS Code contribution points](https://code.visualstudio.com/api/extension-capabilities/overview) · [VS Code Webview API](https://code.visualstudio.com/api/extension-guides/webview) · [Wry platform support](https://github.com/tauri-apps/wry)

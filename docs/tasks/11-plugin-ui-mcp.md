# 11 Plugin management UI, custom surfaces and MCP gateway

**Commit** `Connect plugin management and views to Slint and MCP`

Build execution paths through actual Slint views, local IPC and standard MCP. Follow `docs/extensions.md`. Use fixtures only. Ship no production plugin.

- Add a Plugins section in Settings with installed plugin rows, versions, running/error status, manifest capabilities, configuration, inspect/install, enable/disable, update and uninstall. Use the shared operation path and show in-flight, confirmation and error states. Handle refresh, lifecycle changes and revoked grants without restarting the desktop.
- Render live contributed commands and panels with a stable view registration model, schema-backed custom content and messages in both directions. Support plugin-provided HTTP(S) URL surfaces including local app UIs, with a working external browser path. If native hosting is supported by an available backend, expose it behind the same view API and keep platform-specific web dependencies optional. Document actual embedded platform coverage. Test a URL surface, actions, view updates and removal using a harmless fixture.
- Expose `akerflux mcp serve` over standard stdio using a maintained compatible toolkit. Map a scoped collection of built-in actions and opted-in plugin tool exports to typed `tools/list` / `tools/call` and applicable resources. Wire scoped registration for supported ACP adapters, handle lifetime and dynamic contributions, and document standalone configuration. MCP has its own policy and tool list, independently of terminal permissions.
- Keep URL-origin messages scoped to the owning contribution, and apply authority and parameter checks on the host. A tool cannot invoke unadvertised operations, install another plugin by implication, or promote its own grants. Enforce disabled plugin state immediately across UI, local API and MCP.
- Verify the plugin UI flows, scope intersection, sanitized browsing bridge, standard MCP client interop, call/list changes, request/response routing and cleanup. Exercise OpenCode if practical. Claude Code stays fixture-only.

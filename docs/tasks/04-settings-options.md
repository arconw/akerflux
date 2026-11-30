# 04 Workspace, settings and agent-supplied controls

**Commit** `Persist settings and surface negotiated agent controls`

Connect saved settings, agent launches, and live ACP configuration to the Slint UI.

- Persist panel sizes, visibility and chosen tab, theme, scale, font sizes, thinking/tool expansion and visible-line defaults, and each adapter's enabled state and launch config. Keep scale compatible with the prototype and avoid duplicate persistence. Use the existing Slint appearance and settings controls.
- Make agent Test a real asynchronous initialize check and rescan real PATH detection. Handle errors and apply results only to the matching config revision. Hide env values from diagnostics. Detect and make actionable missing adapters, login requirements and unsupported operations. Do not start disabled agents in automatic flows.
- Give new chats an explicit absolute workspace with a path field and dev-friendly default, and show the active workspace. Resolve agent choices by ID, including when enabled agents change. Persist the workspace with the thread.
- Render session config from `configOptions`, including adapter labels, IDs, selected values, categories and model-dependent groups. Use legacy mode/model fields only when appropriate. Submit values by stable ID, reconcile authoritative updates and failures, and display context usage only if reported. Keep mode, model, speed, reasoning and future options usable when advertised. Preserve existing selected state when switching chats.
- Verify settings restore, async config races and supported config changes with a fixture and OpenCode. Claude Code stays fixture-only.

# Issue #20 reviewer brief

Review transport, CLI guidance and credentials against one frozen revision. [Specification](spec.md) · [Design](../../../design/src/pages/issues/issue-20-host-diagnostics.html)

- Trace socket errno through the client, CLI error and exit handling. Denial to inspect or traverse the selected endpoint must surface as access denial rather than absence. Check both JSON and stderr, and verify that failures to establish the connection omit RPC error details.
- Trace the early owner-mode guard in both marker and grant credential cases. Confirm `host start` stays blocked in agent context. Check legitimate owner and agent controls and the distinction between local transport failures and explicit authorization errors.
- Confirm the skill and help use the machine code. A permission result should neither claim a sandbox cause nor recommend host startup or owner mode. Preserve the missing-endpoint guidance and the existing contract for agent authentication and approvals.
- Verify help and skill describe `permission_denied` without implying that every call reached the host. Check the owner-token credential message, the non-Unix transport stub and the distinction between initial connection and an established event-stream read. The shared display may change MCP diagnostics while preserving its authorization and RPC behavior.
- Check the independent evidence covers a reachable isolated host, a denied socket and a truly absent or refused endpoint. A synthetic socket restriction supports the diagnostic result. The original conversation still has unknown environmental provenance.

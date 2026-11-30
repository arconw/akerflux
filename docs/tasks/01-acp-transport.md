# 01 ACP transport and adapter discovery

**Commit** `Add ACP stdio transport and agent discovery`

Provide the protocol and launch foundation in `src/acp/` and `src/agents.rs`. Keep the existing prototype functional while later tasks adopt the new client.

- Implement an ACP v1 stdio connection. Use a maintained Rust schema/client crate if it fits the build and lifetime model. Isolate wire types and spawn with separate command, argument and environment values. Read stdout as newline-delimited JSON-RPC and drain stderr independently. Bound diagnostic output, never log prompt data or environment values, and shut down and reap children.
- Support initialize and capabilities, session new and prompt requests, session updates, session cancel, request ID matching, and routing inbound client requests to a response path. Handle malformed messages, unknown methods, EOF, timeouts, version mismatch and failures with structured errors. Keep the caller responsive and preserve update/terminal response ordering. Leave session feature methods to their tasks.
- Introduce stable provider identities and reuse PATH discovery for OpenCode, Codex and Claude Code. Parse quoted arguments and environment assignments without a shell. Keep Slint conversions outside the transport. Replace the Test button placeholder with a bounded background initialize check or provide a reusable check for task 04 if wiring it would require changing controller ownership now. Detect current official adapter binary names. A handshake reports protocol availability and exposes auth information without sending a prompt.
- Prove framing, correlation of overlapping requests, notification and inbound-request handling, failure cleanup, and a real OpenCode handshake with focused tests or a small fixture. Keep headless verification accessible to later tasks. Try Codex initialize if an adapter can be run with the authorized CLI setup. Use fixtures for Claude Code and do not execute Claude Code or its adapter.

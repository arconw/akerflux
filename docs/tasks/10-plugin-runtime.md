# 10 Plugin package lifecycle, runtime and extension points

**Commit** `Add plugin package lifecycle and extension host`

Implement the runtime behind `docs/extensions.md`. This task creates infrastructure, with test fixtures as the only plugins.

- Define a versioned manifest and validate plugin identity, compatible API ranges, platform entry points, scoped capabilities, assets, typed settings, commands, hooks, subscriptions and declared UI surfaces. Allow user-selected local packages and extensible artifact sources. Support packages with arbitrary platform executables or assets via the manifest rather than fixed backend languages.
- Implement inspect, install, list, configure, enable, disable, staged update, rollback on startup/health failure, and uninstall through the controller and terminal. Validate archive paths and bounds, verify source integrity with locally supplied digests where applicable, preserve the current version on failed updates, and preserve or re-request permissions when scopes change. Keep metadata durable and visible during failures.
- Run enabled plugins as supervised subprocesses with dedicated protocol I/O, documented environment and cwd, version negotiation, correlation, cancellation, timeouts, bounded resource queues, health reporting and cleanup. Deny missing capabilities before side effects. Document the trust boundary of native executables and keep app credentials out of launch context.
- Register plugin commands, queries, updates and exported tools by stable ID. Support filtered subscriptions and at least one typed, deterministic pre-action hook, plus post-action/app lifecycle events. Hook results have a bounded scope, documented semantics and a timeout fallback. Disable/uninstall revokes live registrations and shuts down workers; in-flight work fails predictably. Ensure no synchronous cycle blocks the controller.
- Verify install/version rejection/update rollback/uninstall, permission revocation, cross-plugin namespace isolation, event ordering, hook timeout/failure and process exit using disposable fixtures. Document the manifest schema, protocol examples, return values and compatibility in a concise developer contract.

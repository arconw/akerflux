# Issue #20 — Host connection diagnostics

Give agents an accurate CLI diagnosis when their local connection to the Akerflux host fails. Keep host lifecycle and owner authorization with the operator. [Issue #20](https://github.com/arconw/akerflux/issues/20) · [Approved diagnostic design](../../../design/src/pages/issues/issue-20-host-diagnostics.html)

## Confirmed behavior

The reported conversation paired agent-side `Operation not permitted` with successful owner `status` and `version`. The original sandbox configuration and logs are unavailable. In an isolated headless profile, owner `status` and `version` and agent `version` worked. Applying a Linux seccomp filter only to the fixture agent child returned `EPERM` from `connect`. The same agent's `status` and `version` then exited 3 with `host_unavailable` and a host-start instruction while the owner still reached the running host. Invalid grant authentication on the intact connection exited 4. An agent's `--owner` attempt reported the socket error before its local permission guard, while an agent's `host start` remained denied. The isolated reproduction establishes the diagnostic defect and does not identify the original source of the sandbox error.

`Client::connect` treats a failed `Path::exists` probe as absence and flattens every `UnixStream::connect` failure into `ClientError::Unavailable`. Its display text recommends starting a host. CLI `open_client` connects before rejecting owner mode in an agent context. The bundled skill currently treats exit 3 as a reason to ask for a host start. [Client](../../../src/api/client.rs#L21) · [Error display](../../../src/api/error.rs#L275) · [CLI](../../../src/cli/mod.rs#L1620) · [Agent guidance](../../../.agents/skills/akerflux/SKILL.md#L230)

## Acceptance criteria

| ID | Behavior |
|---|---|
| 20a | Classify the result of the actual socket connection attempt. `EACCES` or `EPERM` returns `host_access_denied`, exit 3, with the selected endpoint and OS cause. JSON and stderr describe denied access and omit host lifecycle or owner-mode instructions. Other unexpected connection failures use `host_connection_failed`, exit 3, with the endpoint and OS cause. On platforms without local Unix IPC, use `host_connection_failed` with the platform limitation and omit startup guidance. |
| 20b | A missing endpoint or refused connection retains `host_unavailable`, exit 3. The text identifies the selected endpoint and observed failure. Agent-facing guidance asks the operator to check the profile and host. An owner may start a host if the profile is correct and a start is needed. A valid connection still uses the existing authentication and permission protocol. |
| 20c | An agent-marked or grant-bearing CLI invocation with `--owner` is rejected locally as `permission_denied`, exit 4, before socket connection or owner credential access. Agent `host start` remains denied. Preserve the existing remote authorization results. An owner credential failure after connection returns `permission_denied`, exit 4, with the credential cause and without host-start guidance. The machine code alone does not establish that the host was reached. |
| 20d | Bundled skill and CLI help explain the machine codes and distinguish connection failures from authorization outcomes. Exit 3 alone does not establish that the host is stopped. Under access denial, the agent reports the endpoint and OS error to the operator. The agent stays in its current authorization context. Explain that `permission_denied` can arise from a local guard, a credential failure or a host authorization decision. |

Keep the `error.code` and `error.message` wire fields and the current connection-failure exit status. Locally generated socket connection errors omit `rpc_code`. Use one profile selection and one socket attempt. No host start, socket permission change, privilege change or grant fallback follows a failed connection. The desktop and MCP authorization contracts stay as they are.

An event-stream read may fail after a successful subscription and retains its existing exit 3 behavior. The socket errno rules apply at connection establishment. MCP can display the shared connection diagnostic without changing its authorization or RPC handling.

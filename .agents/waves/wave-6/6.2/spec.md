# Wave 6.2 — Independent chat content authorization

Use the accepted Wave 6.1 and #20 working tree at HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740` and tracked diff SHA-256 `7ffa79e3b2d86e82bc997be0aa98e77fe137a2d9759c39a0c1815418c3ec3ff5`. Preserve the accepted peer-send backend and tests. [#17](https://github.com/arconw/akerflux/issues/17) · [Wave 6.2 plan](../../wave-5/plan.md#62--content-gates-on-equivalent-routes) · [Wave 6.1 verdict](../verdict.md#final-acceptance) · [#20 verdict](../../issue-20/verdict.md#final-acceptance)

## Behavior

| ID | Contract |
|---|---|
| 6.2a | Apply both gates to `queue.list`, `queue.edit`, `queue.remove`, `queue.send_now`, `diff.get`, `diff.refresh`, and `threads.fork` through the public host dispatch. The first gate checks the operation on the exact target chat with the existing caller and policy rules. Unbound terminal credentials have no workspace authority, so a capability-wide profile or terminal allow requires the exact action binding before it can affect the target. For a chat-bound caller, keep workspace hierarchy, policy, and exact action approvals. |
| 6.2b | After the action is authorized, require `threads.read` for that same target and requester, using the accepted targeted read rules. An in-scope chat caller can use an explicit profile read allow, or an injected manual read grant when the profile policy permits `threads.read`. An injected manual grant alone cannot satisfy the gate if the current profile allowlist omits `threads.read`. An out-of-scope chat or unbound caller requires exact read approval even when a capability-wide read allow exists. An action grant does not satisfy `threads.read`, and a read grant does not satisfy the action. |
| 6.2c | An uncovered valid gate creates or reuses one pending request for its capability and target, with `scope: "thread"`, and requires an explicit retry. The action gate is evaluated first. Before both gates succeed, disclose no protected content, do not inspect entry or anchor existence for the response, and do not mutate a queue, cancel a turn, schedule a diff refresh or create or select a fork. Keep the existing settled errors and deletion recovery fences, and keep missing targets indistinguishable from hidden targets before authorization. |
| 6.2d | A successful non-owner `workspace.set` returns the chat summary with `diff: null`. The exact move can complete without a separate content request. Agents use `diff.get` to obtain the protected snapshot. Owner responses, direct transcript reads and canonical `subagents.read` behavior retain their existing contract. |
| 6.2e | Owners and authorized agents retain the existing success payloads, state checks and peer-queue restrictions on protected routes. The metadata-only discovery paths and `threads.send` with newly supplied text retain their current authority behavior. |

```mermaid
flowchart LR
  Request[Validate request and caller] --> Action[Authorize action on target chat]
  Action -->|Uncovered| ActionApproval[Request action approval]
  Action -->|Authorized| Read[Authorize threads.read on the same target]
  Read -->|Uncovered| ReadApproval[Request read approval]
  Read -->|Authorized| Execute[Run operation and return permitted result]
```

The host currently applies the dependent read check only to `Caller::Parent`. `Caller::Agent` passes through generic operation authority and can reach queue, diff or fork handling after one gate. `diff.refresh` is also missing from the transcript-gated operation list and returns a snapshot as it schedules a refresh. `workspace.set` currently returns a diff with its move result, including on a same-destination call. [Host dispatch](../../../../src/api/server.rs#L2571) · [Role-specific transcript check](../../../../src/api/server.rs#L1641) · [Queue and diff routes](../../../../src/api/server.rs#L3062) · [Accepted targeted read rules](../../wave-5/decisions.md#a4-unbound-credentials-and-targeted-approvals)

For a protected route, preserve the current canonical `threads.read` evaluator's decision for the same caller and target. A revoked exact read grant that blocks direct `threads.read` also blocks the dependent gate, even when standing read authority would otherwise apply. Both routes surface the same revoked binding. A historical exact read request marked approved without grant state stays readable. Direct and dependent reads by chat-bound or unbound agents return `permission_denied` with or without standing read authority. Neither changes the historical record or creates a new request. Changes to other settled precedence belong to Wave 6.3.

The shared approval GUI is Wave 7.3. Live-session invalidation and wider settled precedence are Wave 6.3. Default session controls and the subordinate-create clarification are Wave 6.4. [Design](../../../../design/src/pages/issues/issue-17-content-authority.html)

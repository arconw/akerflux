# Wave 5 B — #7 peer send

Base HEAD `a365419`. This is the backend delivery. Ship the approved peer message and queue presentation in Wave 8.4 with the #13/#7 transcript work. #7 stays open for that presentation. #6 can use the accepted backend before the UI ships. The #19 approval UI remains in Wave 7.3. [Issue #7][7] · [Expanded criteria][7-criteria] · [Approved design][design] · [Built design][dist] · [Rulings](decisions.md#b-peer-send-contract) · [Public evidence paths](decisions.md#b-tester-coverage-resolutions)

## Issue criteria

| Criterion | Delivery |
|---|---|
| Resolve a peer by thread ID or ACP session tuple and get authorized metadata | B1 reuses #8 and fills in role, parent, connector, model and state where authorized |
| Explicit, policy-controlled send by thread ID from any eligible chat | B1 uses the #17 workspace model and #19 exact approval. A send grants zero read authority |
| Busy delivery, lifecycle drops, and role isolation | B2 queues in order without interrupting or waking a stopped target. No broadcasts, automatic replies, forwarding or completion subscriptions |
| Sender identity, both transcript records, and a user notice | B2 persists trusted provenance and delivery results. Wave 8.4 renders the approved peer card, queue row, outcomes and notices |
| Loop guard, pair limit, and skill documentation | B3 enforces both limits. B4 documents commands, approvals and orchestration rules |

## Public contract

- `akerflux --json threads send THREAD_ID TEXT` calls `threads.send` with `{ "thread": THREAD_ID, "text": TEXT }`. Require a positive thread ID and nonblank text. Keep the existing request shape. Only the authenticated chat supplies sender identity. An agent calls it only at the user's or orchestrator's direction. Approval records the exact capability and target. The original text stays with the requester and must be submitted explicitly after approval.
- Reuse owner `permissions pending`, `permissions approve REQUEST_ID --scope thread` and `permissions deny REQUEST_ID --scope thread`. Continued delivery starts with a new explicit `threads send` call using the same target. Pending approval never enqueues the original text.
- Accepted peer sends return `status` (`started` or `queued`), `queue_entry` (the exact new integer ID when queued, otherwise `null`), `peer_message_id` (opaque host-generated string), and `thread: { "id": THREAD_ID }`. Exit `0`. Preserve existing owner send results. The receipt contains no recipient title, queue content, session data or reply. A queued send later reaches `delivered` or `dropped` in the sender's own transcript. `delivered` means the host committed the recipient prompt and turn for normal dispatch. It does not depend on the adapter's eventual answer or turn outcome. There is no separate polling command. Read the sender's receipt through existing authorized self transcript access, with events carrying only the normal scoped refresh signals.
- Reuse `threads resolve THREAD_ID` and `sessions resolve CONNECTOR SESSION_ID WORKSPACE`. Keep `thread.agent` for the connector, `state` and `status` for lifecycle, and existing metadata. Add `thread.role` (subagent role title or `null`), `thread.parent` (an authorized parent thread ID or `null`) and `thread.model` (current model ID or `null`). Add `session.thread` with the same metadata object only for a unique linked chat whose metadata the caller may independently see, otherwise `null`. Keep existing session metadata. Discovery has no selection effects, transcript, queue body, diffs or foreign titles. A peer send never satisfies `threads.read`.
- Owner-only connector policy uses `akerflux --json --owner agents config CONNECTOR_ID --peer-send default|approval|deny`, RPC `agents.config` with `{ "agent": CONNECTOR_ID, "peer_send": MODE }`. Report `peer_send` in `agent` results from config and list. The setting is per configured **sender** connector ID, including custom connectors. Old settings use `default`. Missing option preserves its current value. The existing profile `terminal.set` and `threads.send` allow entry still govern standing access. Configuration changes grant zero agent access to the settings surface.

| Outcome | Machine code | RPC | CLI exit | Details |
|---|---|---:|---:|---|
| Malformed thread, text or policy mode | `invalid_argument` | `-32602` | 2 | Local CLI parsing may omit `rpc_code` |
| No bound sender or an otherwise unusable prompt target | `invalid_state` | `-32005` | 5 | No approval request for a caller without a chat |
| Exact approval needed | `permission_request_pending` | `-32011` | 4 | `request_id`. Repeats deduplicate. Pending for an inaccessible existing and missing target has the same shape |
| Owner denied the request | `permission_request_denied` | `-32012` | 4 | `request_id`. No retry through another route |
| Grant revoked | `grant_revoked` | `-32013` | 4 | `request_id`, `grant_id` |
| Configured final connector rule refuses an uncovered attempt | `permission_denied` | `-32001` | 4 | `rule: "peer_send:<CONNECTOR_ID>"`, also named in `message` |
| Authorized lookup has no live recipient | `not_found` | `-32002` | 5 | Ordinary generic message. Deletion of an admitted queued send records `reason: "deleted"` on its durable sender receipt |
| Recipient is stopped, or loop guard rejects | `invalid_state` | `-32005` | 5 | `reason: "stopped"` or `"loop"` |
| Pair limit rejects | `rate_limited` | `-32014` | 5 | `reason: "rate_limited"`, `retry_after_ms`, `limit: 5`, `window_ms: 60000` |
| Existing plugin hook or persistence failure | `hook_denied` / `store_error` | `-32009` / `-32008` | 5 | Existing hook name or store error. No accepted queue item or receipt |

Keep the existing JSON-RPC `error.data` and CLI `error` envelopes. Expose the structured peer error fields in both. Authorization failures carry no peer receipt, target metadata or target-state hint. Never create an approval or a queue item for malformed input.

## B1 — Actor, discovery and authority · critical

Use the authenticated ACP chat identity for top-level, subchat and agent-created callers. A strict canonical workspace descendant is in scope. A top-level caller can also send to any same-directory subchat. A different same-directory top-level chat, a same-directory target of a subchat, siblings, ancestors and unrelated workspaces need exact approval. Parent links add zero authority. A chat targeting itself fails the loop guard. A terminal credential without a bound chat cannot act as a peer. Preserve normal owner send and the existing owner subchat gate until #13. CLI, ACP, MCP and raw calls use the same host checks.

An active exact grant for requester, `threads.send`, target thread ID and scope `thread` authorizes its binding. It survives an allowlist omission. Without it, `default` follows #17 plus the profile allowlist, `approval` suppresses the connector's automatic path, and `deny` returns the named explicit owner rule. Owners can still inspect an explicitly lodged request and decide it through #19. The named rule applies to uncovered calls. For other approvable misses, create or reuse one #19 request. Revocation and settlement follow existing rules. The policy check precedes target lookup or peer side effects. Name the configured rule for a rule-based refusal.

- **Coder · deterministic.** Implement the authority matrix, connector setting, separate discovery fields and exact approval via normal dispatch. [#7 criteria][7-criteria] · [#17][17] · [#19][19]
- **Reviewer · deterministic static and fixture-based.** Check canonical ancestry, same-directory exceptions, subchat requests, policy precedence, path parity and zero content disclosure on send or discovery. [#7 criteria][7-criteria]
- **Tester · fixture-based.** Exercise both chat types, a same-directory peer, a descendant, an unrelated target and a path-prefix collision. Prove pending dedupe, exact retry, named refusal, revoked grant and independent read access. Verify unbound and owner boundaries. [#7 criteria][7-criteria]

## B2 — Queue, receipts and provenance · critical, after B1

Start an eligible idle recipient through normal dispatch. Append busy recipients' messages to the normal FIFO behind existing entries. Consume each on its normal eligibility boundary, with no cancel, steering, host-notice priority or implicit resume. Classify queue entries by origin so Stop's existing user-message handoff cannot select a peer entry. A real Stop drops all undelivered peer entries for that recipient before any user handoff. New peer sends to a stopping or stopped recipient return `reason: "stopped"` until normal explicit resume. Ordinary cancellation for an existing user Send now does not itself drop peer work. Deleting a recipient drops remaining peers and preserves their sender receipts. Stop and delete leave unrelated user and host work to the existing rules. Keep peer text and ordering immutable through queue edit, remove and Send now (`invalid_state` for a peer entry). A normal restart preserves queued messages and lineage and reconciles each receipt once under the normal paused recovery rules.

Keep direct-owner `subagents.send` as the existing explicit delegation and resume path under its existing authority, with trusted agent origin and its existing response. Any agent `subagents.send` to a child it does not own uses the same peer delivery, checks, guards and result fields as `threads.send`. The direct delegation path retains its queue rules. When invoked from a peer turn, it increments and enforces the same hop bound and carries that lineage into the child turn. A parent link alone never authorizes delivery. Neither send route auto-responds or routes role output on completion.

Persist optional `origin` on queue entries and messages as `{ "kind": "agent", "thread": ID, "title": TEXT, "role": TEXT_OR_NULL, "agent": CONNECTOR_ID }` for a peer. Snapshot title, subagent role title and connector at admission. Capture them from host state. The shared `origin.kind` vocabulary is `user`, `agent`, `host`. Legacy records without origin keep their existing meaning. Persist a `peer` object on the queued entry and associated transcript records with `id`, `direction` (`incoming` or `outgoing`), `recipient_thread`, `status` (`queued`, `delivered`, `dropped`), `turn` (recipient turn ID or `null`), and `reason` (drop reason or `null`). Keep one sender receipt per admitted send and update it in place. The recipient stores the text and typed origin when delivered. Unauthorized transcript reads stay gated. Save state consistently so a retry of an internal delivery event neither duplicates a turn nor rewrites a settled receipt. This origin model is the dependency for #13 and carries no caller-supplied identity.

Persist a host notice for the user when peer traffic is dropped or throttled. Coalesce notices per sender, recipient and reason in each affected surviving transcript for 60 seconds from the first notice. Store `peer_notice` with `sender_thread`, `recipient_thread`, `reason`, `count` and `retry_after_ms` (or `null`). A notice is a transcript entry only. It never schedules a turn. For authorized attempts with a visible live recipient, surfaces can show the notice in both chats. Drops after deletion are recorded at the sender only. Keep the reason set `stopped`, `deleted`, `rate_limited`, `loop`. The last two reject before admission. Pending and policy denials use the approval lifecycle and create no recipient notice. The Wave 8.4 presentation uses those existing records, with no automatic reply or recipient reply content in the sender's receipt.

- **Coder · deterministic lifecycle.** Reuse ordered queue and Stop/delete hooks and persist trusted origin, receipts and coalesced notices. Preserve existing explicit delegation and user handoff. [#7 criteria][7-criteria] · [#2 queue contract](../../../docs/tasks/20-queue-delivery.md)
- **Reviewer · deterministic static and fixture-based.** Trace admission, cancellation, recovery, deletion and duplicate events. Verify no stranded receipts and no mutation of another role's queue or transcript outside the approved send. [#7 criteria][7-criteria]
- **Tester · fixture-based with event barriers.** Hold an active turn, queue mixed user, peer and host entries, and prove ordering, no interruption, immutable source identity after rename, correct receipts on delivery, and restart persistence. Stop and delete queued targets, verify exact reasons and one coalesced notice, then explicitly resume and prove none of the dropped entries runs. Finish a turn and assert zero unsolicited peer sends. [#7 criteria][7-criteria]

## B3 — Pair rate and loop guards · critical, after B2

Allow **five accepted peer sends per ordered sender-thread/recipient-thread pair in a rolling 60,000 ms window**. Count at admission, including queueing, and prune expired admissions. The sixth call returns `rate_limited` and the remaining time until the oldest counted admission expires, rounded up to milliseconds. Rejected calls and later delivery do not spend a slot. Use the host monotonic clock. The limiter survives connector reconnect and credential refresh in-process and resets on host restart. Reverse and unrelated pairs are independent. Remove counters for expired pairs.

Reject self-targets and a fifth hop in a chain as `reason: "loop"`. The first peer send from an ordinary turn or an idle sender starts at hop one. An explicit send while processing a peer turn inherits that turn's host-owned chain and increments its hop count. A direct reply is allowed within the four-hop bound. Keep lineage across queued delivery and reload. The client cannot provide or reset it. Rate checks run after authorization and target availability, and after the loop check. Record the rejection notice without starting a turn or creating a queue item.

- **Coder · deterministic with a controlled clock.** Test the exact 60,000 ms boundary, rejected attempts, pair isolation, hop inheritance and reload without adding a public test-control route. [#7 loop criterion][7]
- **Reviewer · deterministic static.** Check rate accounting, monotonic expiry, stable pair identity, self-loop handling and alternate-route lineage. [#7][7]
- **Tester · fixture-based.** On isolated pairs, prove the first five admissions succeed, the sixth gives `-32014` with a positive bounded retry time, and another pair is unaffected. Drive a four-hop chain and fifth-hop rejection using controlled prompt barriers. Verify that rejected messages never reach the queue. [#7][7]

## B4 — Docs and independent evidence · normal docs, critical acceptance after B1–B3

Ship `docs/tasks/24-peer-send.md`, update `docs/architecture.md`, and update `.agents/skills/akerflux/SKILL.md` and `.agents/skills/akerflux/subagents.md`. Document exact commands, policy and approval, separate reads, results, rate and drop behavior, and the orchestrator's routing role. Keep #6 subscriptions and #13 child Send/options out of B.

- **Coder · deterministic.** Keep catalog, CLI, task and skill examples aligned with the public contract. [#7 docs criterion][7]
- **Reviewer · deterministic static.** Check every documented example and public field against the implementation. File one delta report for the frozen tree. [#7][7]
- **Tester · fixture-based.** Own the new `tests/peer_send_spec.rs`. Derive it from this contract and public CLI/API calls. Run isolated on the frozen revision and record spec hash, commands, results and before/after fingerprints. Keep coder-owned regressions separate. [#7][7]

[7]: https://github.com/arconw/akerflux/issues/7
[7-criteria]: https://github.com/arconw/akerflux/issues/7#issuecomment-7669732285
[17]: https://github.com/arconw/akerflux/issues/17
[19]: https://github.com/arconw/akerflux/issues/19
[design]: ../../../design/src/pages/issues/issue-7-peer-send.html
[dist]: ../../../design/dist/issues/issue-7-peer-send.html

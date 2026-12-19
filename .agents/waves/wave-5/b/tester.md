# Wave 5 B (#7 peer send) — tester plan

Base HEAD a365419. Oracle: `.agents/waves/wave-5/spec-b.md`, issue #7, approved design `design/src/pages/issues/issue-7-peer-send.html`.

## Harness

Reuses the wave-5 A launcher harness (copied into `tests/peer_send_spec.rs`): agent CLI calls inherit the chat-injected identity; owner calls use `--owner`; fixture modes `cancel` (park turns), `list-*`, `subagent-child`; host start/stop for persistence. No product code or shared fixture changed.

## Smoke (written, not yet run on a quiet tree)

`smoke_descendant_peer_send_receipt`: chat A at `repo` sends `threads send <descendant> 'hello peer'`; asserts exit 0, status started|queued, non-empty `peer_message_id`, `thread.id` = target. One assertion, identity + setup.

## Planned cases (B1–B4)

- B1 authority: top-level -> strict descendant, same-directory subchat, same-directory top-level peer (approval), same-directory target of a subchat (approval), sibling/ancestor/unrelated (approval), parent link adds no authority, self-target loop (invalid_state/loop), path-prefix collision (/repo vs /repo2), subchat caller.
- B1 policy: owner `agents config --peer-send default|approval|deny` per sender connector (incl. custom), reported in `agents config/list` `peer_send`; missing option preserves; deny refusal is permission_denied with `rule: peer_send:<connector>` in message; default/approval precedence over #17/#19 and profile allowlist; active exact grant survives allowlist omission; revocation (`grant_revoked`) and denial final.
- B1 approvals: pending with `request_id`, dedupe on repeat, identical pending for existing vs missing target, no enqueue before approval, explicit retry after approval, deny final, no read authority from send (`threads.read` still pends), discovery fields (`thread.role/parent/model`, `session.thread` only for uniquely linked visible chat).
- B1 boundaries: unbound credential (no chat) -> invalid_state with no approval request; owner sends/subchat gate preserved; malformed inputs -> invalid_argument and no request/queue; policy check before target lookup and side effects; unknown/deleted recipient -> not_found (reason deleted for known deletion); stopped recipient -> invalid_state reason stopped.
- B2 queue/provenance: idle recipient starts; busy recipient queues FIFO behind user/host entries without interruption; queue entry origin `{kind:"agent", thread, title, role, agent}` snapshotted and immutable after rename; receipt status queued -> delivered once; delivered independent of adapter answer; stop drops undelivered peer entries and never hands them off (user handoff unaffected); delete drops peers and keeps sender receipts + sender-only notice; dropped/queued reasons; peer entries immutable to queue edit/remove/send-now (invalid_state); restart preserves queue and lineage, reconciles receipts once; coalesced notices per sender/recipient/reason with count/retry_after_ms and transcript-only (no turn); no automatic replies/forwards/subscriptions; `subagents.send` owned-child delegation preserved and agent non-owned uses peer path; hop lineage from peer turn.
- B3 guards: six sends same pair in 60 s -> five accepted, sixth rate_limited (-32014, retry_after_ms > 0 <= 60000, limit 5, window_ms 60000), reverse/unrelated pairs independent, rejected not queued, no slot spent by rejected/delivery; self-loop + fifth hop rejection (loop) via prompt barriers (fixture modes to be confirmed with coder: a chained/peer-turn fixture or barrier mode may be needed); limit resets on host restart.
- B4 docs: catalog/CLI/task/skill examples vs public fields (static assertions on `akerflux --help`/catalog/skill output where feasible).

## Ambiguities / fixture needs to confirm with the architect or coder

1. Observing peer queue entries from the sender: contract says receipts appear in the sender's transcript via authorized self access; `queue list` shows recipient entries. Need the exact public read (threads.read self / events) and a stable field path for `peer` and `origin` (assumed on queue entries and messages).
2. Loop-hop chain and rate-window clock are internal; driving four hops deterministically needs a fixture path where a peer turn sends onward (fixture mode not yet known). Without it, hop coverage is limited to self-loop and direct bound.
3. Rate-window exact 60,000 ms boundary needs a controlled clock; not exposed publicly, so the test can assert positive/bounded retry_after_ms and pair isolation, not the exact expiry instant.
4. Notices are transcript-only records; the public read for `peer_notice` fields (count/retry_after_ms/reason) needs confirmation.
5. `agents config --peer-send` response field placement (`agent.peer_send`) vs list entries assumed per contract.
6. Deleted-recipient `reason: "deleted"` vs generic not_found for unknown IDs: need a deletion route that leaves the deletion known after restart.
7. Restart reconciliation "once" observable only through receipts/messages; relies on host stop/start and the persisted queue.

Status: smoke written in `tests/peer_send_spec.rs`; full suite to be written after the smoke proof on a quiet tree (coder editing in parallel). No full-suite run and no hashes finalized yet.

## B1 policy group written (spec cd0de833)

- b1_policy_config_reports_and_preserves: agent.peer_send in config/list, missing option preserves, invalid mode invalid_argument/2.
- b1_policy_deny_names_the_rule: permission_denied, rule peer_send:opencode in data and message.
- b1_policy_approval_suppresses_in_authority_path: approval mode pends even in scope.
- b1_policy_allowlist_exact_grant_and_revocation: allowlist miss pends then exact grant survives omission and deny; revocation grant_revoked; denial final.
- Custom-connector peer_send variant not covered (no public creation route in the harness); flagged for architect ruling.

## B2 chunk 1 complete (spec 1781270c, no run)

Added `b2_queued_receipt_becomes_delivered_once` (prompt-marker target held; sender receipt row observed queued then same row id updated in place to delivered, one recipient prompt, still one receipt after settle) and `b2_delivery_is_reported_independently_of_adapter_answer` (fail-mode target yields failed recipient turn, sender receipt remains delivered with no drop reason and one receipt). Existing `b2_idle_recipient_send_starts_a_turn` and `b2_busy_recipient_queues_fifo_with_immutable_origin` unchanged. New helper `allow_peer_transcripts` includes threads.read for authorized self transcript reads.

## B2 chunk 2 complete (spec 6eb276fb, no run)

Added:
- `b2_stop_drops_queued_peer_and_keeps_user_handoff`: held target with queued user + peer entries; Stop drops peer with sender receipt in place `status: dropped`, `reason: stopped`; first user entry still handed off once; later turn never receives peer.
- `b2_delete_drops_queued_peer_and_notifies_sender_only`: owner delete settles queued peer receipt to `dropped`/`deleted`, keeps same receipt row, emits sender `peer_notice` (`sender_thread`, `recipient_thread`, `reason: deleted`, `count: 1`, null retry), deleted recipient read is `not_found`.
- `b2_peer_queue_entries_are_immutable_and_user_entries_keep_behavior`: queue edit/remove/send-now on peer entry return `invalid_state`/-32005 and leave queue unchanged; user entries still edit, remove, and send-now starts the user entry while peer stays queued.
- `b2_rejection_reasons_are_exact_contract_values`: self-target loop error reason `loop` creates no receipt/queue; sixth same-pair send returns `rate_limited`/-32014 with `reason: rate_limited`, bounded `retry_after_ms`, `limit: 5`, `window_ms: 60000`, no queue change, no receipt, no prompt. Contract places `rate_limited`/`loop` on pre-admission rejections rather than dropped receipts.

## B2 chunk 3 complete (spec 4886f145, no run)

Added:
- `b2_restart_keeps_queue_paused_until_resume_once`: graceful host stop/start on same profile preserves one queued peer entry (same id, peer, origin) with `dispatch_paused: true` and no sender or recipient delivery; sender self-read shows original sender receipt still `queued` with same row id; explicit owner Send resumes, delivering exactly one recipient prompt with identical origin/peer id and one in-place sender receipt transition to `delivered` with matching turn id, queue drains, no duplicate reconciliation records.
- `b2_drop_notices_coalesce_per_group_without_waking`: two stopped peer drops for sender→A coalesce into one sender `peer_notice` (`reason: stopped`, `count: 2`, null retry) and one matching recipient notice; a deleted drop for sender→B produces a separate sender notice (`reason: deleted`, `count: 1`, null retry); sender and stopped recipient turn/queue state unchanged by notices.
- `b2_rate_limit_notices_coalesce_with_latest_retry_time`: two rate-limited rejects for the same pair coalesce into one sender `peer_notice` (`reason: rate_limited`, `count: 2`, `retry_after_ms` equal to latest rejection retry); sender active turn/completed turns/queue and recipient active turn/completed turns/queue unchanged, no rejected prompt enters recipient transcript, no extra sender receipt.

## B2 chunk 4 complete (spec 2b894916, no run)

Added:
- `b2_peer_prompt_does_not_auto_reply_forward_or_subscribe`: delivered peer prompt to an idle target completes only that recipient turn; recipient sends no outgoing peer record or queued reply; sender transcript gains no reply, forwarded `slow-reply`, notice, or completion subscription work, and its active/completed turns and queue are unchanged.
- `b2_subagents_send_owned_child_delegation_preserved`: orchestrator creates its own codex child and sends via `subagents send`; legacy response carries the child thread with no peer result fields; child receives the prompt with trusted agent origin and no peer record.
- `b2_subagents_send_non_owned_uses_peer_path_and_authority`: non-owned same-directory child send succeeds through peer path with `status`, `queue_entry`, `peer_message_id`, `thread.id` and delivers an incoming peer prompt with sender origin; out-of-workspace non-owned child pends with capability `threads.send` request and approves then delivers through peer path.
- `b2_hop_lineage_records_origin_and_increments_from_peer_turn`: prompt-marker barrier chain A→B→C; B's delivered peer prompt records agent origin A, `peer_hops: 1`, `peer_chain: [A, B]`; B's onward send from that held peer turn delivers to C with origin B, `peer_hops: 2`, `peer_chain: [A, B, C]`, and B has one outgoing receipt; releases held turns cleanly.
- `b2_linked_session_thread_only_for_unique_visible_chat`: unique visible opencode linked chat returns `session.thread` identical to `threads.resolve` metadata; duplicate codex chats on the same tuple resolve with `session.thread: null`; uniquely linked foreign claude-code chat is visible to owner but approved resolution for chat A still returns `session.thread: null` because A cannot independently see that chat.

## B3 guard group complete (spec 919a78a0, no run)

Added:
- `b3_rate_limit_pairs_are_independent`: A→B fills 5 queued admissions and sixth returns rate_limited/-32014 with bounded retry; B→A requires exact approval then has its own five admissions and sixth rate_limited; A→C unrelated target still accepts while A→B is saturated.
- `b3_rejected_send_spends_no_slot_and_drop_does_not_extend_window`: five accepted sends followed by two rejected rate_limited attempts (retry does not increase; queue and receipts unchanged); Stop drops the four queued peer sends, explicit resume unpauses the target, and the next send is still rate_limited with retry not greater than before, proving rejected and dropped/undelivered sends neither spend nor extend the window.
- `b3_four_hop_chain_rejects_fifth_hop_as_loop`: prompt-marker authenticated chats drive A→B→C→A→B four peer hops (C→A exact approval), B receives hop 4, then B→C fifth hop returns invalid_state/-32005 `reason: loop` with no queue entry, no recipient prompt or marker, and no extra outgoing receipt.
- `b3_rate_limit_resets_on_graceful_restart`: five accepted sends and rejected sixth before graceful host stop/start; explicit resume drains the paused queue and a post-restart send is accepted with a peer id.

## Completion-brief test corrections and frozen run

Spec edits only in `tests/peer_send_spec.rs` (report updated here):
- Policy case uses distinct sender/recipient connector launchers (`opencode/sender` -> `codex/recipient`), verifies approved send under allowlist omission and connector deny, then revokes, requests/denies a second binding while `threads.send` is still omitted, restores default automatic access, and checks `grant_revoked` and `permission_request_denied` precedence with structured-error/fixture-identity diagnostics.
- Parent-link case starts the owned child through the authenticated parent's `subagents send` instead of the denied owner `threads.send` gate.
- Fresh deleted, missing and hidden targets assert identical pending shape before authorized lookup; approved absent retries require generic `not_found` (-32002, exit 5, no reason/target disclosure) and zero sender receipts.
- FIFO case asserts the queued user entry exists before peer admission; linked-session readiness observes `segments[].session_id` plus owner session rows for unique, duplicate and hidden cases; rate-notice case expects all five admissions `queued`; deletion test additionally verifies receipt and notice persistence across graceful restart; sixth-hold retry assertion accepts the inclusive 60,000 ms bound.

Frozen inputs:
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `git diff a365419 | sha256sum` before and after: `a17bd51fa3919e122bc6fee110188d97cc1a920f20fb0348ea92cc4f415934c3`
- `tests/peer_send_spec.rs` before and after: `8fe9af3ea3488a0e766ded461e353da9269bf13a66dd3e8ae645cae56e13aa46`
- `docs/tasks/24-peer-send.md` before and after: `8b36fe5c4cd49bc875c1d8be0b85c5c5af9022f7c3002ba769e2212c87fa1d71`

Commands and results (env `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec b1_policy_allowlist_exact_grant_and_revocation -- --test-threads=1 --nocapture` (focused): 0 passed, 1 failed, 0 ignored (exit 101). Exact approval under allowlist omission and deny passed; failed at settlement precedence after revoke.
- `cargo test --test peer_send_spec -- --test-threads=1` (final): 41 passed, 2 failed, 0 ignored, 69.22 s (exit 101).

Remaining peer-spec failures:
1. `b1_boundary_fresh_deleted_missing_and_hidden_targets` — deleted target (sender chat 1 `opencode/sender` -> target 7) returned exit 5 `{"error":{"code":"not_found","message":"thread does not exist","rpc_code":-32002}}` instead of pending exit 4. Hidden target passed pending parity; missing was not reached after this failure. This matches the unresolved deleted-thread workspace authority dependency in `require_peer_send_authority`.
2. `b1_policy_allowlist_exact_grant_and_revocation` — after revoke, default restored and `threads.send` allowlisted, the revoked send returned exit 0 `{"status":"started","queue_entry":null,"peer_message_id":"peer_5261c0255f4d9dd813725482252c1612","thread":{"id":16}}` instead of exit 4 `grant_revoked`; the denied second binding also returned exit 0 `started` instead of `permission_request_denied`. This matches the unresolved precedence of automatic return over settled exact bindings.

Related regressions on the same tree:
- `cargo test --lib -- --test-threads=1`: 211 passed, 0 failed, 1 ignored, 5.05 s.
- `cargo test --test api_cli -- --test-threads=1`: 18 passed, 0 failed, 16.00 s.
- `cargo test --test app_controller -- --test-threads=1`: 98 passed, 0 failed, 13.87 s.
- `cargo test --test discovery_reads_spec --test permissions_spec -- --test-threads=1`: discovery 26 passed, permissions 9 passed, 0 failed, 30.56 s + 10.04 s.
- `cargo test --test chat_authority_spec -- --test-threads=1` (within combined invocation): 24 passed, 2 failed, 71.40 s; both failures timed out at `tests/chat_authority_spec.rs:258` waiting for `subchat creation` (`subchat_requests_access_and_gets_exactly_the_approved_scope`, `subchat_subagent_routes_follow_authority_and_depth_limit`). Focused rerun of the first reproduced the timeout (0 passed, 1 failed, 21.17 s).

Fixture limits: public clock control is absent, so the exact 60,000 ms expiry remains unit-covered (`peer_send_pair_window_expires_at_exactly_sixty_seconds` in lib run) while the independent suite asserts bounded positive retry and pair isolation; custom-connector `--peer-send` remains without a public creation route in this harness; restart coverage is graceful stop/start as ruled; a fresh deleted/missing target has no post-restart tombstone reason by contract.

## B2c/B2d architect-ruling tests

Added independent public-fixture tests in `tests/peer_send_spec.rs` only (report updated here):

- `b2c_admission_store_failure_leaves_no_state_and_preserves_rate_slot`: drives a real store write failure by temporarily removing write permission from the isolated host profile directory, then attempts a peer send to a busy held target. Asserts exit 5, `store_error`, RPC `-32008`, no peer receipt ID, unchanged recipient queue/messages/status, identical adapter marker (zero adapter work), no sender receipt or peer transcript row, and then five accepted admissions plus a throttled sixth on the same pair, proving the failed admission spent zero rate slots.
- `b2c_failed_queued_dispatch_keeps_entry_and_receipt_without_prompt`: queues an admitted peer behind a held active turn, blocks profile writes, releases the active turn, and waits for the active turn to finish while the peer dispatch cannot persist. Asserts the recipient is idle with one completed turn, the original peer queue entry and sender receipt remain queued together with the same IDs, no incoming peer prompt is recorded, and the adapter marker contains only the original active prompt (zero peer adapter prompts).
- `b2d_stop_during_send_now_cancellation_drops_peers_and_keeps_user_handoff`: uses a test-owned shell proxy around the existing `prompt-marker` fixture to hold the cancellation barrier and count `session/cancel`, with separate marker/release files. Queues selected user then peer, runs Send now on the user entry, waits for the first cancellation, calls explicit Stop twice, and asserts one in-place dropped/stopped peer receipt, one coalesced stopped notice in each transcript, selected user entry/handoff remains selected, queue keeps only that user entry, and no additional cancellation is sent. After release, asserts completed turn outcomes `cancelled` then `completed`, selected user prompt once, no dropped peer prompt in transcript or adapter marker, exactly one cancellation total, and the sender receipt stays dropped/stopped.

Spec hash before/after this delta:
- `tests/peer_send_spec.rs` before: `8fe9af3ea3488a0e766ded461e353da9269bf13a66dd3e8ae645cae56e13aa46`
- `tests/peer_send_spec.rs` after: `7ae8988982983c736eef207b656bdd19436c7a4b97199133b12b39970ecd39a9` (46 tests)

Current working-tree fingerprints (tester edited only tests and this report):
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `git diff a365419 | sha256sum`: `687ce572c6dc1d98f7aed890fe0ccda0ede41c2c40f38901584e2ffdf8bac130`
- `docs/tasks/24-peer-send.md`: `5abe6bbec45bd13b579c9ae72b0d6b97a6b26d2b588cc8e3eb095c64424686af`

Commands and exact outcomes (env `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec b2c_ -- --test-threads=1 --nocapture`: 0 passed, 2 failed, 0 ignored, 44 filtered out, 23.18 s (exit 101).
  - `b2c_admission_store_failure_leaves_no_state_and_preserves_rate_slot` failed at the expected `store_error` assertion: the send returned exit 0 with `{"status":"queued","queue_entry":10,"peer_message_id":"peer_0bbd363e354983bb1aab65aabab48ac8","thread":{"id":6}}` instead of exit 5.
  - `b2c_failed_queued_dispatch_keeps_entry_and_receipt_without_prompt` timed out waiting for the active turn to finish with the peer still queued (`tests/peer_send_spec.rs:252`).
- `cargo test --test peer_send_spec b2d_ -- --test-threads=1 --nocapture`: 0 passed, 1 failed, 0 ignored, 45 filtered out, 23.03 s (exit 101).
  - `b2d_stop_during_send_now_cancellation_drops_peers_and_keeps_user_handoff` timed out waiting for the peer receipt to become dropped/stopped during the Send now cancellation barrier (`tests/peer_send_spec.rs:252`); Stop leaves the peer queued on the current tree.
- `cargo test --test peer_send_spec -- --test-threads=1`: 43 passed, 3 failed, 0 ignored, 125.22 s (exit 101). Only the three new B2c/B2d tests failed; all 43 pre-existing peer-spec tests passed on the current tree.

B2c/B2d status: the independent suite now drives both failure modes through the public fixture; the controlled store failure worked reliably via the isolated profile directory permissions (no write hook added). Both ruling families remain failed on this revision because the current product does not yet return `store_error`/roll back admission, preserve the queued peer on failed dispatch, or drop queued peers on explicit Stop while a Send now cancellation is pending. No product code, fixture code, or docs were changed by the tester.

## B2d parent Stop and B2e durable Stop/Delete ruling tests

Added six independent tests in `tests/peer_send_spec.rs` only (report updated here). Product code, fixtures, docs, and secrets were not modified or read.

- `b2d_parent_subagents_stop_during_send_now_drops_peers_and_keeps_handoff`: parent creates an owned child with a cancellation-barrier proxy, starts a held turn, queues a non-peer handoff and a peer, approves and runs parent `queue.send_now` on the handoff, then invokes authorized parent `subagents stop` during the Send now cancellation. Asserts one in-place dropped/stopped peer receipt, one stopped notice in each transcript, only the selected handoff remains queued and `pending_send_now` preserved, no additional adapter cancellation, repeat parent Stop is a no-op, the selected prompt runs once with `cancelled` then `completed` outcomes and Send now cancellation attribution preserved, and the dropped peer never reaches the adapter or transcript.
- `b2e_stop_persists_peer_drop_before_autosave_or_shutdown`: uses an in-process `Controller::new` over a seeded `Store` with a running recipient, queued peer, sender queued receipt, and queued user handoff. Calls Stop and reads the raw persisted `state.json` directly before any autosave, save, or shutdown; asserts the same persisted receipt is dropped/stopped, the peer queue entry and peer metadata are absent, no incoming peer prompt exists, the user handoff survives, and one recipient stopped notice is committed.
- `b2e_delete_persists_peer_drop_direct_and_parent_cascade`: same in-process store ordering for direct recipient deletion and parent deletion of a child holding queued peer work. Reads raw persisted state immediately and asserts recipient removal (both parent and child in the cascade snapshot), one matching dropped/deleted sender receipt in place, and one sender notice.
- `b2e_stop_and_delete_write_failure_reports_store_error`: public fixture with a hung active target, queued user handoff, and queued peer; makes the isolated profile directory read-only with `StoreWriteBlock`. Asserts `threads stop` and `threads delete` return exit 5, `store_error`, RPC `-32008`, leave the target turn/queue/sender receipt unchanged, and that a failed Stop does not let the user handoff reach the adapter.
- `b2e_parent_subagents_stop_write_failure_reports_store_error`: authorized parent Stop on an owned child with an active turn and queued peer under the same store write fault. Asserts exit 5 `store_error` with the child turn, queue, and queued receipt unchanged, then retries parent Stop successfully to drop the peer.
- `b2e_stop_drop_stays_dropped_after_reopen_and_resume`: public fixture Stop on a held target with queued peer, graceful host restart, explicit resume, and assertions that the dropped peer never runs or reaches the adapter while the in-place sender receipt and single stopped notice survive.

Tester edit hashes and frozen inputs:
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `tests/peer_send_spec.rs` before: `1c0b7b23c69d29ff559af42521d2aa4156a4e356be8b57f248e5512923d4594f`
- `tests/peer_send_spec.rs` after: `7e32ae029a5dff050eed24eff47c65615e413c754d8b63e08ce9054b2996cddc`
- `git diff a365419 | sha256sum` after: `f544bbf9bb40cccb870f60adb16639effa9ac8e3deed72a44e1c7b42a7a04611`
- `rustfmt --edition 2024 --check tests/peer_send_spec.rs`: passed.

Commands and exact outcomes (environment `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec --no-run`: passed, with only the pre-existing four dead-code warnings in the test file.
- `cargo test --test peer_send_spec b2d_parent -- --test-threads=1 --nocapture`: 0 passed, 1 failed, 53 filtered out, 2.53 s (exit 101). Failed at `tests/peer_send_spec.rs:3990` with `left: String("queued") right: "dropped"`: authorized parent Stop during Send now did not drop the queued peer.
- `cargo test --test peer_send_spec b2e_ -- --test-threads=1 --nocapture`: 1 passed, 4 failed, 49 filtered out, 5.75 s (exit 101).
  - `b2e_stop_persists_peer_drop_before_autosave_or_shutdown` failed at `tests/peer_send_spec.rs:1749`: raw persisted sender receipt stayed `"queued"` instead of `"dropped"` because Stop did not commit the drop to the store.
  - `b2e_delete_persists_peer_drop_direct_and_parent_cascade` failed at `tests/peer_send_spec.rs:4198`: raw persisted snapshot still contained the removed recipient and queued peer work because deletion did not commit to the store.
  - `b2e_stop_and_delete_write_failure_reports_store_error` failed at `tests/peer_send_spec.rs:4280`: `threads stop` returned exit 0 `{"status":"cancelling"}` instead of exit 5 `store_error`.
  - `b2e_parent_subagents_stop_write_failure_reports_store_error` failed at `tests/peer_send_spec.rs:4435`: parent `subagents stop` returned exit 0 `{"thread":6,"status":"cancelling"}` instead of exit 5 `store_error`.
  - `b2e_stop_drop_stays_dropped_after_reopen_and_resume` passed.
- `cargo test --test peer_send_spec -- --test-threads=1`: 49 passed, 5 failed, 0 ignored, 104.21 s (exit 101). The five failures are the ones listed above; all 48 pre-existing peer-spec tests passed.

Remaining B2d/B2e product gaps observed by this independent run: parent `subagents.stop` during a Send now cancellation does not drop queued peers; Stop/Delete settle peer drops only in memory and do not commit the queue, receipts, and notices before API success; and forced store write failures surface as successful Stop/Delete instead of `store_error` (`-32008`, exit 5). Ordering tests use the brief-permitted in-process `Controller` over a real `Store`; public fixture tests cover parent Stop behavior, store write failures, and reopen/resume persistence.

## B2e delete approval consistency ruling tests

Added four independent tests in `tests/peer_send_spec.rs` only (report updated here). Product code, fixtures, docs, secrets and `.ctx` were not read or modified, and no commit was made.

- `b2e_delete_approval_consistency_chat_store_fault_direct` and `..._cascade`: run an in-process `ApiServer` plus `Controller` with independently controlled paths (approvals in the API profile directory, chat state in a separate persisted directory). Seed active exact `threads.send` and `threads.read` grants on the direct recipient, or on both the parent and child in the cascade, plus an active unaffected grant on the sender and a queued peer with sender receipt. Make only the chat-state directory non-writable, call `threads delete`, and assert exit 5 `store_error` with RPC `-32008`, live target(s), unchanged CLI and raw persisted queued peer entry/origin/metadata and queued sender receipt identity/status/reason, unchanged active grant IDs/states/ended_at in CLI `grant list --approvals` and after `ApprovalStore::load` reload, continued `allows` usability for every seeded grant, and zero `system:target_deleted` audit events on the CLI audit route and reloaded store. After restoring writes, retry deletion and assert removed target(s), `not_found` reads, in-place dropped/deleted sender receipt, one sender deleted notice, and exactly one persisted and CLI-visible `system:target_deleted` invalidation event per affected grant (2 direct, 4 cascade) with the unaffected grant still active, usable and un-audited.
- `b2e_delete_approval_consistency_approval_store_fault_direct` and `..._cascade`: the same independent store setup and assertions with only the profile/approval directory non-writable. Assert the API reports `store_error`, the target remains live with queued peer and receipt, every grant stays active and usable on reload, no target-deletion audit event is recorded, and the restored retry removes the target(s), settles the dropped receipt and emits one invalidation event per affected grant.

Tester edit hashes and current frozen inputs:
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `tests/peer_send_spec.rs` before (prior report): `7e32ae029a5dff050eed24eff47c65615e413c754d8b63e08ce9054b2996cddc`
- `tests/peer_send_spec.rs` after: `de089dcf6b45e5394b74e94b5d1e10fa94f9d4befac88a05fcb60fd3934dbcdf`
- `git diff a365419 | sha256sum`: `0b2227425e70203ec8bfce05dd4cd525dcfc74609f28d2cef5e1be72d0abf62a` (tracked diff unchanged by this tester delta)
- `docs/tasks/24-peer-send.md`: `1b87c91722df73ee3ec19629b312c6699f0411395dc8774250ec9bc4e64a2ab0`
- `rustfmt --edition 2024 --check tests/peer_send_spec.rs`: passed.

Commands and exact outcomes (environment `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec --no-run`: passed, with the same four pre-existing dead-code warnings in the test file.
- `cargo test --test peer_send_spec b2e_delete_approval_consistency -- --test-threads=1 --nocapture`: 2 passed, 2 failed, 0 ignored, 54 filtered out, 1.64 s (exit 101).
  - `b2e_delete_approval_consistency_approval_store_fault_direct` and `..._cascade`: passed.
  - `b2e_delete_approval_consistency_chat_store_fault_direct` failed at `tests/peer_send_spec.rs:1824`: failed deletion recorded two `system:target_deleted` invalidation events for the direct recipient's two grants while the target remained live. `..._cascade` failed at the same assertion with four such events for the parent and child grants. This reaches the ruling's intended defect: `delete_checked` invalidates approvals before the chat commit can fail.
- `cargo test --test peer_send_spec b2e_delete_persists_peer_drop_direct_and_parent_cascade -- --test-threads=1 --nocapture`: 1 passed, 0 failed, 0 ignored, 57 filtered out, 0.08 s.
- `cargo test --test peer_send_spec b2e_ -- --test-threads=1 --nocapture`: 7 passed, 2 failed, 0 ignored, 49 filtered out, 10.88 s (exit 101). The only failures are the new direct and cascade chat-store-fault approval-consistency tests; all five pre-existing B2e tests and both new approval-store-fault tests passed.

Remaining product gap observed by this independent run: direct and cascade chat-state write failures still leave existing grants invalidated and `system:target_deleted` audit events recorded even though the deletion returns `store_error` and leaves the targets live. The approval-store-fault path currently passes the same consistency and retry assertions.

## Removal of architect-rejected LD_PRELOAD crash hook

Removed the newly added `LD_PRELOAD` crash/cut-point hook and its tests from `tests/peer_send_spec.rs` only, following the architect rejection. Product code, secrets, `.ctx`, fixtures and docs were not edited, and no commit was made.

Removed:
- `CUT_HOOK_SOURCE`, `cut_hook_library`, `CutChildOutcome`, `run_cut_child`, `run_cutpoint_helper_process`, `cut_targets`, `run_interrupted_before_chat_case`, `run_interrupted_after_chat_case`, and hook-only helpers.
- Eight hook-based tests: `b2e_cutpoint_helper_process`, the six `b2e_interrupted_delete_*` cut-point cases, and `b2e_delete_chat_commit_failure_with_failed_approval_rollback_preserves_grants`.

Preserved:
- `b2e_delete_active_grants_no_peer_public_api_commits_immediately` with the minimal raw-persistence helpers it uses (`PersistedGrantOnlyCase`, `persisted_grant_only_case`, `read_json_file`, raw approval helpers and `assert_raw_targets_removed`).
- All earlier tests. The file now has 59 tests (58 earlier tests plus the retained public no-peer test).

Tester edit hashes and current inputs:
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `tests/peer_send_spec.rs` before: `b6ae2f001cfa99435d2352cc8163999539535aaa659029ccc6a71c6301410c3c`
- `tests/peer_send_spec.rs` after: `588dbcbb13b7be4ba4372b00cc27617711028e400f569a444ab6ab6bcc3d2ab0`
- `docs/tasks/24-peer-send.md`: `1b87c91722df73ee3ec19629b312c6699f0411395dc8774250ec9bc4e64a2ab0`
- Current `git diff a365419 | sha256sum`: `834dad1a345592c3d0075a0cf71be32c21c5f5040ad210feeb04db8a86b05ed1` (product working tree changed by others since the prior report; not edited by the tester)
- `rustfmt --edition 2024 --check tests/peer_send_spec.rs`: passed.
- `cargo test --test peer_send_spec --no-run`: passed with the same four pre-existing dead-code warnings (`assert_allowed`, `json_has_thread`, `seed_git_workspace`, `loaded_sessions`).

Commands and exact outcomes (environment `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec b2e_delete_active_grants_no_peer_public_api_commits_immediately -- --test-threads=1 --nocapture`: 0 passed, 1 failed, 0 ignored, 58 filtered out, 0.17 s (exit 101). The retained public test failed at `tests/peer_send_spec.rs:6565`: after `threads delete` returned success, the raw persisted chat snapshot still contained recipient `ThreadId(2)` ("Persisted Recipient") instead of having it removed, so deletion had not committed to the store before API success.
- `cargo test --test peer_send_spec -- --test-threads=1`: 58 passed, 1 failed, 0 ignored, 0 measured, 115.69 s (exit 101). The only failure is the retained `b2e_delete_active_grants_no_peer_public_api_commits_immediately`; all 58 other tests passed.

## B2e authority during recovery tests

Added two independent tests in `tests/peer_send_spec.rs` only (report updated here). Product code, fixtures, docs, secrets and `.ctx` were not read or edited, and no commit was made.

- `b2e_unsettled_deletion_exact_grants_fail_closed_across_authority_paths`: builds a recovered in-process host with a durably removed target absent from the chat store, active exact grants remaining in `approvals.json`, and a persisted `pending_deletions` record, then blocks the profile/approval directory before `apply_launch_environment` attaches approvals. On this revision startup settlement fails and marks the removed target unsettled. Exercises parent chat-bound exact grants through `threads.send`, `threads.read`, `queue.list` and `threads.resolve`, plus terminal-credential generic exact-approval routes `threads.select` and `queue.list` with a restricted terminal allowlist so standing policy does not authorize them. Collects all six outcomes, then verifies no sender message/receipt/queue change, no target content, no approval-file or chat-store mutation, unaffected `threads.read` and `threads.resolve` grants still return exit 0, owner `threads delete` returns `store_error` (`-32008`, exit 5) while settlement is blocked with approvals unchanged, and after restoring writes retries return generic `not_found` (`-32002`, exit 5), clear `pending_deletions`, invalidate every affected grant once with one `system:target_deleted` event each, keep both unaffected grants active, and add no duplicate events on a repeated retry.
- `b2e_unsettled_deletion_unapproved_requests_keep_existence_privacy`: uses the same recovered/faulted fixture and compares parent `threads stop` for the removed target and an unknown target. Both return `store_error` (`-32008`, exit 5); after normalizing only the random approval temp-file path in the storage message, their errors are identical, neither discloses target content, and no approval record is persisted while writes fail.

Tester edit hashes and current inputs:
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `tests/peer_send_spec.rs` before: `588dbcbb13b7be4ba4372b00cc27617711028e400f569a444ab6ab6bcc3d2ab0`
- `tests/peer_send_spec.rs` after: `75cc45be38da6ead704e8d01227142775366584e53e66bccd9a8ebc59b9137c0` (61 tests)
- `git diff a365419 | sha256sum`: `ed6f47cbca3963ed8d321e835d23a398dfecc123a56b2d3b0e1f4a5d298f8ab8` (unchanged by this tester delta)
- `rustfmt --edition 2024 --check tests/peer_send_spec.rs`: passed.
- `cargo test --test peer_send_spec --no-run`: passed with the same four pre-existing dead-code warnings (`assert_allowed`, `json_has_thread`, `seed_git_workspace`, `loaded_sessions`).

Commands and exact outcomes (environment `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec b2e_unsettled_deletion -- --test-threads=1 --nocapture`: 1 passed, 1 failed, 0 ignored, 59 filtered out, 1.93 s (exit 101).
  - `b2e_unsettled_deletion_unapproved_requests_keep_existence_privacy` passed.
  - `b2e_unsettled_deletion_exact_grants_fail_closed_across_authority_paths` failed at the final consolidation assertion. All six affected exact-grant routes returned exit 5 `{"error":{"code":"not_found","message":"thread does not exist","rpc_code":-32002}}` instead of exit 5 `store_error` with RPC `-32008`: parent `threads.send`, parent `threads.read`, parent `queue.list`, parent `threads.resolve`, generic terminal `threads.select`, and generic terminal `queue.list`. The product still allows the durable request with status `active` to authorize past the unsettled target gate before lookup. All non-bypass assertions in the same test executed and passed: no side effects, unaffected grants usable, owner Delete retry `store_error` during the fault, then generic `not_found` after settlement with one invalidation event per affected grant.
- `cargo test --test peer_send_spec b2e_ -- --test-threads=1`: 11 passed, 1 failed, 0 ignored, 49 filtered out, 17.94 s (exit 101). All ten pre-existing B2e tests and the new privacy test passed; only the new exact-grant fail-closed test failed with the six bypass routes above.

Remaining product gap observed by this independent run: while an interrupted deletion's approval finalization cannot write, affected active exact grants still bypass the unsettled gate through the durable request fallback (`ApprovalStatus::Approved` with `grant_status: active`) and proceed to the removed-target lookup as generic `not_found`. They must instead fail closed with `store_error` (`-32008`, exit 5) on every consuming route.

Limitations: the recovered fixture is synthesized at the settled persisted format (removed thread absent from chat state, active grants plus `pending_deletions` present) and opened through the normal API/controller startup path; it exercises recovery behavior, not the writer's commit order, which remains covered by `src/app/controller/deletion_tests.rs`. The public parent transcript route runs the scoped chat evaluator before the direct transcript approval requirement, so the direct `require_approval_scoped` fallback branch cannot be isolated through the public API on a corrected product; deterministic host coverage for that private branch remains with the developer regression and review trace.

## Recovery test nits addressed

Applied the two architect-required test nits in `tests/peer_send_spec.rs` only (report updated here). Product code, fixtures, docs, secrets and `.ctx` were not modified or read for oracle changes, and no commit was made.

- `normalize_privacy_error` now replaces only the random approval temporary filename (`/.tmpXXXXXX`) in the error message while preserving the stable error text, OS error and surrounding path. It no longer rewrites the complete message to a constant.
- `grant_call` now passes the ephemeral grant through the child `AKERFLUX_GRANT` environment variable instead of `--grant` argv.
- The parent token capture launcher sets `umask 077` before writing the temporary credential, and `capture_parent_token` removes the temporary token file immediately after reading it.

Tester edit hashes and current inputs:
- HEAD `a3654196832dc652871d742aaa5c1cd36f7e3740`
- `tests/peer_send_spec.rs` before: `75cc45be38da6ead704e8d01227142775366584e53e66bccd9a8ebc59b9137c0`
- `tests/peer_send_spec.rs` after: `cc962effb152b1725dbdc5972e251acd21e27df1ea2a7cf2da92c063e11cbec6`
- `git diff a365419 | sha256sum`: `ed6f47cbca3963ed8d321e835d23a398dfecc123a56b2d3b0e1f4a5d298f8ab8` (unchanged by this tester delta)
- `docs/tasks/24-peer-send.md`: `1b87c91722df73ee3ec19629b312c6699f0411395dc8774250ec9bc4e64a2ab0`
- `rustfmt --edition 2024 --check tests/peer_send_spec.rs`: passed.

Commands and exact outcomes (environment `AKERFLUX_CALLER/GRANT/ENDPOINT/PROFILE` unset):
- `cargo test --test peer_send_spec b2e_unsettled_deletion -- --test-threads=1 --nocapture`: 1 passed, 1 failed, 0 ignored, 59 filtered out, 1.89 s (exit 101).
  - `b2e_unsettled_deletion_unapproved_requests_keep_existence_privacy` passed with the narrowed message normalization.
  - `b2e_unsettled_deletion_exact_grants_fail_closed_across_authority_paths` still failed at the final consolidation assertion: all six affected exact-grant routes returned exit 5 generic `not_found` (`-32002`) instead of `store_error` (`-32008`). The same six bypass routes remain.
- `cargo test --test peer_send_spec b1_boundary_unbound_credential_cannot_send -- --test-threads=1 --nocapture`: 1 passed, 0 failed, 0 ignored, 60 filtered out, 0.43 s (exit 0). Confirms the child-env grant path still exercises the unbound credential boundary.

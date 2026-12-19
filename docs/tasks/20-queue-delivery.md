# 20 Queue delivery while the agent works

**Status** done.

## Problem

Messages typed while the agent works wait in the queue until the whole turn
ends. Stopping the turn paused the queue, so the messages never arrived until
the user pressed Resume. Claude Code and Codex CLIs deliver typed input to the
running agent.

## 1. Stop delivers the queue (done)

- `Thread::stop` (`src/domain/thread.rs`):
  - When the thread is running and the queue is not empty, the first entry is
    sent as soon as the cancel resolves. This reuses the `pending_send_now`
    path.
  - Otherwise dispatch pauses as before.
- A second Stop while cancelling is a no-op that preserves the queue, pending
  intent, and dispatch state.
- Failed turns and startup recovery still pause the queue.

## 2. Mid-turn delivery (done)

Deliver a queued message into the running turn without cancelling it.

- **ACP extension:** Codex ACP and Claude ACP advertise
  `initialize._meta.steering.supported` and implement `_session/steering` with
  normal prompt content plus `_meta.steering.idleBehavior: "promptRequired"`.
  The compatible pinned adapters are Codex ACP 2.12.1 and Claude ACP 0.113.
- **Opt-in:** each connector has a default-off "Steer running turns" setting.
  The Steer action only appears for a running host-owned turn whose live worker
  advertised the extension and whose connector opted in.
- **Confirmation and fallback:** a queued entry is removed only on confirmed
  `injected`. `promptRequired` confirms the adapter did not consume it and
  leaves the row queued for normal prompt delivery. Failed, unknown, replaced
  or disconnected steering pauses dispatch, keeps the row with an error and
  waits for the user's next action. Each request tracks its exact turn, session
  and queue entry across cancellation and late results; regular prompts are
  never sent concurrently with an in-flight steer.
- **OpenCode stays on ordinary queue:** OpenCode 1.19.6 lacks the extension,
  and OpenCode 2.x can return a misleading `injected` acknowledgement
  (https://github.com/anomalyco/opencode/issues/69527). Steering is disabled
  for OpenCode connectors regardless of the initialize flag until support can
  be established safely.

## Tests

- Stop with a queued message starts it after the cancel resolves.
  Covered by `stop_with_queued_message_delivers_it_after_cancel`.
- A double Stop keeps the queue.
- Steering protocol, confirmed injection, fallback without duplicates,
  opt-in/capability gating, OpenCode exclusion, cancellation/late results,
  uncertain failures and connection loss are covered by mock ACP fixture
  tests in `tests/app_controller.rs`, `tests/domain_store.rs` and
  `tests/ui_actions.rs`.

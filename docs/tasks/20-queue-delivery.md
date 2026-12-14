# 20 Queue delivery while the agent works

**Status** part 1 done, part 2 open.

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

## 2. Mid-turn delivery (open, research)

Deliver a queued message into the running turn without cancelling it.

- **ACP v1 has no steering.** A turn is one `session/prompt` until its stop
  reason. The v2 draft lets clients send `session/prompt` during active work
  and defers explicit steer and queue capabilities to a later RFD.
- **Per-adapter checks:**
  - **Claude (`claude-agent-acp`):** test what a second concurrent
    `session/prompt` does. Strings in the bundled CLI suggest that it ends the
    current turn to deliver the message ("the turn was ended to deliver the
    message that follows"), which would equal part 1.
  - **Codex:** app-server has `turn/steer`. Check whether `codex-acp` exposes
    it.
  - **OpenCode:** check its ACP prompt handling.
- If an adapter supports real steering, add an opt-in per connector. The UI
  needs a "Steer" action on queued rows next to "Send now".

## Tests

- Stop with a queued message starts it after the cancel resolves.
  Covered by `stop_with_queued_message_delivers_it_after_cancel`.
- A double Stop keeps the queue.

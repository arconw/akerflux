# 19 Stopping subagents

**Status** stop behavior implemented; #14 remains open for its authority and grant integration. Stop attribution is stored as `stopped_by`, separate from lifecycle status. Legacy stop locks are ignored.

## Deferred authority integration

Do not add an interim authority policy for #14. Its authority and approved-grant
integration belongs in the permissions wave: implement the #19 approval
lifecycle first, then the #17 authority work. #14 stays open until that
integration is complete.

## Problem

- **The parent cannot stop a child's turn.**
  - The CLI `subagents` group has `create|read|send|watch|wait|delete`, but no
    `stop`.
  - `threads stop CHILD` is denied for the parent's grant
    (`permission_denied`).
  - The only way to halt a runaway child is `delete`, which throws away its
    context.
- **The user has no stop button inside a child chat.**
  - The composer is hidden for subagent threads (`ui/chat.slint`, the
    `!root.thread.subagent` checks).
  - The user can only stop all children at once from the parent header
    ("Stop subagents", `stop_subagents` in `src/app/controller/threads.rs`).

## Goal

The parent and the user can both stop a single child's current turn without
losing the child. A user stop asks the parent to wait for instructions.

## Work items

1. **`subagents.stop` operation.**
   - Add the `subagents.stop` operation (`subagents stop THREAD_ID` in the
     CLI), allowed for the parent that owns the child, like
     `subagents.send` / `subagents.delete`.
   - It cancels the child's active turn (same path as `threads.stop`). The
     child stays alive with its session and transcript.
   - A later `subagents send` continues the same child.
   - Add the operation to the catalog and to
     `"$AKERFLUX_CLI" skill show subagents` (Capabilities and workflow).
2. **Stop button in a child chat.**
   - Show the regular stop action while the child is running, including the
     "Stopping…" state.
   - The composer otherwise stays hidden for children.
3. **Parent notification when the user stops a child.**
   - A stop from the child's button sends the parent a
     `[Akerflux] Subagent update`. Use the existing
     delivery in `src/app/controller/updates.rs`: it is queued while the
     parent is busy and coalesced.
   - Add a new outcome, e.g. `stopped by the user`. The update text tells the
     parent to wait for the user's instructions and not to resend or recreate
     the child on its own.
   - A stop issued by the parent itself does not notify the parent, because it
     already knows.
4. **Stopped state.**
   - The child row in the sidebar and `subagents list/read` show that the last
     turn was stopped and by whom (`parent` or `user`).
   - `subagents wait` returns as soon as the child stops.

## Tests

- The parent grant can stop its own child and is denied for foreign threads.
- The child survives a stop and accepts a following `send`.
- A stop by the user delivers exactly one parent update with the user outcome.
  A stop by the parent delivers none.
- The stop button is visible in a running child chat and hidden when it is
  idle.

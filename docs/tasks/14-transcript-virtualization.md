# 14 Long transcript memory and scroll virtualization

**Commit** `Virtualize transcript rendering and preserve scroll position`

## Problem

`ViewState.items` currently owns a `VecModel<ChatItem>` for the whole selected thread. Every refresh converts every `Message`, reparses every agent Markdown body, and only then calls `sync_items`. `ChatPane` also instantiates every row in a `ScrollView`, so both UI memory and rendering work grow with transcript length. Its 40 ms scroll timer follows the bottom unconditionally, including while the user is reading older messages.

`Thread::insert_history` can splice replayed entries before existing messages or the active prompt. The current positional, append-only synchronization therefore also needs replacing; numeric `MessageId` order is not transcript order.

## Desired behavior

Keep the complete transcript in `Thread.messages` as the authoritative persistent history, but bound the UI projection to a fixed-size materialization cache and the visible/overscan delegates. Materialize older rows only when Slint requests them and release their heavy `ChatItem`, Markdown and delegate state after they leave the working set. Scrolling through a long live or imported chat must not rebuild the whole transcript.

Preserve transcript order, streaming updates, visible text selection, expansion state, queue state, permissions, compaction anchors, forks and diff references. Ordinary lazy loading and replay insertions above the viewport must keep the same visible message at the same pixel offset. Append and streaming growth scroll only when the user is already at the bottom; selecting another thread explicitly opens its tail.

## Implementation

### 1. Replace the eager item vector with a lazy full-length model

- In `src/ui.rs`, replace `ViewState.items: Rc<VecModel<ChatItem>>` with a `TranscriptModel` implementing Slint 1.19's `Model<Data = ChatItem>` and exposing `ModelNotify`. Keep it on the UI thread; use a weak reference to the existing `Shared<Controller>` plus the selected `ThreadId`, and keep controller borrows short so notification callbacks cannot encounter a mutable borrow.
- `row_count()` returns the selected thread's full `messages.len()`. `row_data(row)` resolves the current message by vector position and calls the existing `chat_item`/`tool_details`/`markdown_blocks` conversion only on demand. Never clone the full `Thread` or its messages into the view model.
- Add `id: string` to `ChatItem` in `ui/theme.slint` and populate it from `MessageId`. Add the model to `AppWindow.items` once, as today; do not replace the `ModelRc` on refreshes.
- Keep an ordered lightweight row index containing `MessageId` and a UI-only content revision, plus a bounded LRU of materialized `ChatItem`s keyed by `MessageId` (start with 256 entries). Store runtime revisions in `Controller` as a per-thread `HashMap<MessageId, u64>` advanced from one monotonic counter; initial/new rows use zero, and deleting a thread removes its map. Do not serialize this derived state.
- Change the internal `append_stream`, `set_plan` and `apply_tool` results from `bool` to `Option<MessageId>` so `Controller::apply_update` can record the exact changed row; `settle_compaction` already returns its ID. New prompts, notices and replay entries are covered by the structural ID diff. A refresh may compare IDs/revisions, but must not clone message bodies, construct offscreen `ChatItem`s or parse offscreen Markdown. Do not use full-body hashing on every poll as a substitute for mutation revisions.
- On a thread switch, clear the selected-thread cache and emit one intentional `reset`. On same-thread changes, reconcile old and new `MessageId` sequences and emit exact `row_removed`, `row_added` and `row_changed` notifications. Remove from higher indices to lower ones and insert at final current indices. Handle replay insertions in the prefix or middle by position, never by sorting IDs and never by truncating from the end.
- Deliver `row_changed` for every live row whose revision changed, independently of whether its `ChatItem` is still cached. Cache eviction is only a memory optimization and cannot be the change-detection mechanism. An evicted row must always be rebuilt from the latest domain message.
- Delete `sync_items` and its append-only test after equivalent coverage exists. Scrolling, cache eviction and expansion changes must not call `Controller::touch`, mark the store dirty or change persistence.

### 2. Virtualize delegates in `ChatPane`

- In `ui/chat.slint`, replace the transcript `ScrollView`/`VerticalLayout` message loop with Material `ListView` over the same full-length lazy model. Slint then instantiates only visible/overscan rows and supports their measured variable heights; no manual page prepending, top/bottom spacers or message-height database is needed.
- Keep one direct `for it in root.items` delegate, as required by `ListView`. Move the existing 880 px maximum width, horizontal centering, 28 px side padding, 22 px vertical padding and 16 px row spacing into that delegate. Reuse `UserMessage`, `AgentMessage`, `Thinking`, `ToolCall`, `PlanMessage`, `ErrorMessage`, `NoticeMessage` and `CompactedMarker` without changing their rendering.
- Put the empty state and the running indicator outside the `ListView`, inside the existing message area. The indicator must remain in normal layout flow rather than overlap the last message; do not add a synthetic domain message or sentinel transcript row for it.
- Move thinking/tool expansion overrides out of delegate-only storage and key them by `MessageId`. A row without an override continues to use `Settings.thinking-expanded` or `Settings.tool-expanded`; recreating a delegate restores its override. Forward the existing toggle actions to the UI model and include the override in subsequent `row_data` calls.
- Preserve visible delegates for append, streaming, compaction and replay. Keep the Markdown block model of a streaming reply so its text selection survives appended paragraphs. Offscreen eviction releases the delegate's native selection state.
- Treat the rendered Markdown blocks of an agent reply as one text selection. Hit-test with Slint's text layout and highlight each block in the selected range. Clipboard text follows reading order and separates table cells by tabs.

### 3. Make scrolling anchor-based and bottom-aware

- Replace unconditional following with `follow-bottom`, initialized to `true`. Update it from `ScrollView.scrolled`, not from `content-y` changes, because layout and programmatic scrolling also change `content-y`. Treat a small tolerance such as 8 px as the bottom.
- Keep the 40 ms coalescing timer, but make each trigger re-check `follow-bottom` before scrolling. Item-count, content-height, viewport-height and running-indicator changes follow only when this flag is true. A user scroll away from the bottom cancels the effect of an already pending timer; scrolling back within the tolerance enables following again.
- Freeze the scrollbar thumb height and grab offset during a drag. Use the pointer position on the track to scroll against the current content extent, which can change as Slint measures newly visible rows.
- On `thread.id` changes, reset the old viewport anchor, set `follow-bottom = true`, and scroll to the tail after the new model has laid out. Restore expansion overrides belonging to the newly selected message IDs rather than clearing them. Switching away and back may reopen the tail; do not persist pixel offsets in the store.
- Normal backward scrolling changes only which rows `ListView` materializes, not model indices, so it needs no prepend compensation. For real replay insertions, send precise insertion notifications before the visible range and use Slint's before-visible insertion offset handling to keep the first visible `MessageId` at the same viewport-relative y offset across the layout pass. Preserve that ID/offset pair in `ChatPane` until the post-layout anchor check completes; `ensure-row-visible` alone is not an exact pixel anchor.
- When following is disabled, streaming and history insertion must leave `content-y` and the anchor stable. When it is enabled, use the existing bottom calculation after growth so the running indicator and bottom padding remain reachable.

### 4. Leave domain and adjacent features authoritative

Do not paginate or evict `Thread.messages`; validation, `threads.read`, forks and handoff materialization require the complete canonical transcript. Queue and permission models remain independent of transcript rows. Compaction keeps its existing stable message/branch identity, replay keeps generation fencing and local IDs, and diff snapshots remain keyed by thread and diff revision. No ACP, store-version, public API or CLI changes are part of this task.

## Verification

- Add `TranscriptModel` unit tests with a recording `ModelTracker`: tail append, in-place stream/tool/plan changes, compaction kind changes, prefix and middle replay insertion, numerically out-of-order IDs, cache eviction/rematerialization and intentional reset only on thread switch. Assert exact notification ranges and final domain order.
- Add a deterministic large-transcript test with several thousand mixed Markdown, thinking and tool messages. Assert that canonical message count remains complete, cached `ChatItem` count never exceeds 256, instantiated row delegates stay bounded while scrolling top/middle/bottom, and an unrelated delta does not rebuild unchanged or offscreen Markdown rows. Use counters/model observations rather than wall-clock thresholds.
- Extend `tests/ui_actions.rs` with stable element IDs for the transcript viewport and rows. Use `ElementHandle::scroll`, geometry queries and `mock_elapsed_time` to verify initial tail positioning, bottom-following streaming, no following after scrolling up, and re-enabling after returning to the bottom.
- Verify a visible anchor's absolute y remains unchanged within 1 logical px after older variable-height rows materialize and after prefix/middle replay insertion. Include expanded tool/thinking rows, wrapped text and a viewport resize; check both follow states and ensure there are no blank gaps or duplicate rows.
- Verify a visible selection and expansion overrides survive unrelated streamed updates and replay, expansion survives delegate eviction, and thread switching opens the new tail. Reuse existing fixtures to confirm queue, permission, compaction, fork/handoff and diff-reference behavior remains unchanged with only a transcript suffix materialized.
- Run `cargo test --all-targets`. Manually exercise one long imported OpenCode or Codex session with continuous streaming while scrolled upward; use the ACP fixture for Claude Code coverage.

## Boundary

The bounded-memory guarantee covers materialized UI rows and delegates, not the canonical domain transcript, lightweight ID/revision index, whole-state JSON autosave, or the existing buffered ACP replay. Those remaining linear costs require separate storage/replay work and must not be presented as solved by this task.

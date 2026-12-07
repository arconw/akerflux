# 17 Pixel-art activity indicators

**Status** done.

## Goal

Replace every activity animation with pixel-art square indicators. They animate in discrete steps, with no smooth fades or rotation.

## Why pixel art

Activity animation runs on a deliberately low-rate shared tick: `Motion.phase` advances every 90 ms, about 11 fps, and only while something is running (`sync_motion` in `src/ui.rs`). This keeps repaints cheap. Smooth effects such as the rotating arc and the sine opacity pulse look choppy at this rate. Pixel art is stepped by nature, so the low frame rate becomes part of the style instead of a visible compromise. Keep the existing tick and do not raise its frequency.

## Indicators

### 1. Grid replacing the blinking dots

A 2×2 grid replaces every blinking dot:

```
[ ][ ]
[ ][ ]
```

- It occupies about the same box as the dot it replaces (≈8 px): four square cells with a 1 px gap and no rounded corners.
- Cells light up one at a time in sequence, for example clockwise, with a short trail. Use 3–4 quantized brightness levels rather than continuous alpha.
- Replace:
  - `ActivityDot` in `ui/chat.slint` (the "Working…" pill and its other use);
  - the running dot in the sidebar subagent pill (`subagent-running-dot` in `ui/sidebar.slint`);
  - any other `Motion.phase`-driven dot.
- Colors stay as today: accent for "Working…", success for the running subagent dot.

### 2. Column replacing the avatar spinner

Remove the rotating arc around the agent avatar (`agent-spinner` in `ThreadRow`, `ui/sidebar.slint`). Running rows get a vertical column of cells at the right edge of the row instead:

```
[ ][ ]
[ ][ ]
  ...   (about 12 rows)
[ ][ ]
```

- The same treatment applies to parent and subagent rows.
- The column is 2 cells wide. Its height is about 80% of the row's main area, vertically centered. Derive the number of rows and the cell size from that height; sizes are approximate.
- **Animation: Orbit (chosen).** Two sparks race around the column as a closed loop: up the right column, then down the left one.
  - The loop has `2 × rows` cells. The sparks sit half a loop apart, and each advances one cell per `Motion.phase` tick.
  - Each spark has a tail: head at level 3, then levels 2 and 1, then off. Where cells overlap, the higher level wins.
  - This is a pure function of `Motion.phase` and the cell index:
    - path position `p` of a cell: right column rows bottom→top, then left column rows top→bottom;
    - cell level `max(0, 3 - ((phase + offset - p) mod n))` for both offsets `0` and `n/2`, where `n = 2 × rows`.
  - Reference mockup: `.ctx/pixel-activity.html`, pattern "Orbit".
  - Other patterns tried and rejected: wave, scan, sparkle, synapse, Rule 30 stream, drip, equalizer.
- Hover actions (edit/remove) must not overlap the column. Hide the column while hovered, or reserve room for it, and keep the title elision correct.

## Visibility

- Indicators exist only while the chat is actually working: the turn is running or cancelling, or a subagent runs (for the pill grid). When nothing runs, there are no squares at all: no dimmed or empty cells, and no reserved space.
- While animating, the unlit cells stay barely visible (`Theme.faint` at low opacity), so only the moving wave reads.

## Design limits

- Cells stay small, 2–3 px with a 1 px gap, so the sharp squares accent the rounded UI without competing with it.
- Use theme colors only. The peak brightness is the agent color or the accent, never pure white.
- With several running subagents, the columns must stay calm. Use low contrast, and a shorter column on the lower subagent rows.

## Constraints

- Build one reusable component, for example `PixelActivity { columns, rows, color }`, in `ui/widgets.slint`. Cell states are pure functions of `Motion.phase` and the cell index; no extra timers.
- Idle rows must not instantiate the animated cells, so idle windows never repaint, the same as today.
- Remove the dead code from the old animations.

## Tests

- Testing-backend tests:
  - indicators appear only while running;
  - the column sits about 80% height and is centered;
  - the 2×2 grid fits the old dot box;
  - no `agent-spinner` remains.
- The motion tick still stops when nothing runs.

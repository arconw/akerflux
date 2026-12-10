# Terminal tab

The terminal tab ships only in the alpha build: `cargo build --features alpha` or `./install.sh --alpha`. The alpha install replaces the stable one and keeps the same profile.

The right pane has a third tab, `Terminal`. It is a native bitmap terminal:
`alacritty_terminal` parses VT output and owns the grid, scrollback and pty
loop; Akerflux rasterizes the grid with the bundled Adwaita Mono font and
handles Slint input and focus.

```mermaid
flowchart LR
    Pane[TerminalPane] -->|keys, pointer, size| Bridge[ui/terminal.rs]
    Bridge -->|input, resize| Pty[pty event loop]
    Pty -->|VT bytes| Term[alacritty Term]
    Term -->|damage| Raster[damage-only raster rows]
    Raster -->|Image| Pane
    Shell[$SHELL] <--> Pty
```

## Behavior

- One shell per workspace. The shell starts with `$SHELL` (after
  `shell_env` PATH import) in the selected chat's workspace. Chats that share
  a workspace share the shell. Sessions for workspaces with no remaining
  thread are shut down, and all shells are killed when the app exits.
- A shell that exits shows `Shell exited (status). Press Enter to restart.`
  Enter starts a new shell in the same workspace.
- The tab focuses the terminal when it is opened; switching away restores the
  composer focus. Clicking the terminal focuses it.
- ANSI 0-15 come from `Theme.terminal`; 16-255 use the xterm cube and grayscale
  ramp. The cursor is solid (no blinking), and drag selection uses the theme
  selection colors.
- Keys cover control/alt/meta combinations, arrows, Home/End, Insert/Delete,
  PageUp/PageDown, F1-F12, Tab/Backtab, Escape, Return and Backspace.
  Ctrl+Shift+C copies the selection and Ctrl+Shift+V pastes with bracketed
  paste when the application enables it.
- The wheel scrolls scrollback by about three lines per notch. Only damaged
  rows are re-rasterized; a theme, font or size change repaints the full grid.
- Wide characters occupy two cells. Monochrome emoji covered by Adwaita Mono
  render; glyphs missing from the bundled font draw a box.

Not implemented: mouse reporting to TUI applications (`vim`, `htop`), system
CJK or color-emoji fallback, a blinking cursor, and IME preedit display
(committed IME text is sent as UTF-8).

## Performance

Release-mode headless check with the Slint software testing backend, a
120x40 grid and a 968x688 bitmap (2026-12-07):

| Scenario | Result |
|---|---|
| Full grid raster + full-window snapshot | 10.2 ms median, 11.0 ms p95 |
| `seq 1 200000` (1.29 MB) | 74 ms parse, 20 frames at 9.7 ms/frame |
| `yes \| head -c 5000000` (5 MB) | 636 ms parse, 77 frames at 10.6 ms/frame |
| `seq 1 200000` through a pty | 65 ms to child exit |
| `yes \| head -c 5000000` through a pty | 654 ms to child exit |

The per-frame figure includes rasterizing the full grid and taking a full
software-rendered window snapshot. Normal output only repaints damaged rows.
At the default right-pane width the bitmap is roughly half this stress size.

# Terminal tab

The Terminal tab is available in every build. The installer accepts `--alpha` as a compatibility alias for the standard install.

The Slint text renderer replaced the `fontdue` bitmap renderer. The Wayland
and Skia smoke test opens Vim and htop, returns to the shell, and checks that
the last line of a 200,000-line burst reaches the visible grid. It completed
those steps in 1.62 seconds on December 15, 2026.

The right pane's `Terminal` tab uses native rendering.
`alacritty_terminal` parses VT output and owns the grid, scrollback and pty
loop; Akerflux renders visible rows as Slint text runs over a fixed cell grid
and handles Slint input and focus.

```mermaid
flowchart LR
    Pane[TerminalPane] -->|keys, pointer, size| Bridge[ui/terminal.rs]
    Bridge -->|input, resize, mouse reports| Pty[pty event loop]
    Pty -->|VT bytes| Term[alacritty Term]
    Term -->|damage rows| Rows[styled row models]
    Rows -->|changed rows only| Pane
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
- Cells use `Theme.font-mono`, the same Slint font fallback chain as the rest of
  the UI, including color emoji and CJK. The cell size is measured from the
  rendered font, so content zoom resizes the grid with the text.
- Each visible row is a Slint `TerminalRow`: text runs carry foreground, bold
  and italic; rectangles draw backgrounds, selection, the cursor, underlines
  and strikeouts. ANSI 0-15 come from `Theme.terminal`; 16-255 use the xterm
  cube and grayscale ramp. The cursor is solid (no blinking).
- Drag selects text. A click without movement does not create a selection,
  double-click selects a word, triple-click selects a line, and any terminal
  input clears the selection. Ctrl+Shift+C copies, Ctrl+Shift+V pastes with
  bracketed paste when the application enables it. Right-click opens Copy and
  Paste when the terminal is handling the pointer. On Linux a released
  selection also goes to the primary clipboard, and middle-click pastes it.
- The wheel scrolls scrollback by about three lines per notch. Only rows that
  `alacritty_terminal` marks as damaged, plus rows whose selection or cursor
  changed, are rebuilt; a theme, font or size change repaints the full grid.
- Keys follow one rule: the terminal consumes a key only when it produces pty
  bytes. Ctrl+Shift+C/V are handled by the terminal itself. Ctrl+Shift+Space
  (voice), Ctrl+Tab (pane switching), every Super/Meta chord, and keys with no
  terminal encoding pass through, so app and system shortcuts keep working.
- When a TUI application enables SGR mouse reporting, pointer presses,
  releases, motion and the wheel are sent to it as `\x1b[<...M/m` reports.
  Shift+drag always selects text instead.
- Chat scripts run by writing the selected command verbatim plus one newline
  to the workspace shell and opening/focusing the tab. An exited shell or
  unavailable terminal reports an error instead of starting another shell; a
  headless API host returns `invalid_state`. See [scripts](scripts.md).
- Wide characters occupy two cells. Glyphs missing from every fallback family
  draw as tofu from Slint.

The cursor is solid. IME input sends committed text as UTF-8. Mouse reporting covers the
SGR protocol.

## Performance

Release-mode headless check with the Slint software testing backend, a
120x40 grid and 8x17 px cells (2026-12-10):

| Scenario | Result |
|---|---|
| Full grid row build + full-window snapshot | 16.2 ms median, 16.9 ms p95 |
| `seq 1 200000` (1.29 MB) | 58 ms parse, 20 frames at 7.6 ms/frame |
| `yes \| head -c 5000000` (5 MB) | 411 ms parse, 77 frames at 7.5 ms/frame |
| `seq 1 200000` through a pty | 65 ms to child exit |
| `yes \| head -c 5000000` through a pty | 586 ms to child exit |

The per-frame figure includes rebuilding the damaged rows and taking a full
software-rendered window snapshot. Normal output only touches damaged rows.
At the default right-pane width the grid is roughly half this stress size.

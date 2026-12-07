# 15 Terminal tab

**Status** done for the MVP. Remaining: mouse reporting for TUI apps, CJK and
color-emoji fallback beyond Adwaita Mono, and multiple terminals per workspace.
See [terminal](../terminal.md).

## Goal

Add a third right-pane tab: `Agent | Git/File Diff | Terminal`. It runs an interactive shell in the selected chat's workspace.

## Approach

- No Slint terminal widget exists. Follow the pattern of [iced_term](https://docs.rs/crate/iced_term/latest) and [egui_term](https://docs.rs/crate/egui_term/latest): [alacritty_terminal](https://docs.rs/alacritty_terminal) (Apache-2.0) supplies the VT parser, grid, scrollback, selection and its own pty. Akerflux adds a thin Slint layer for rendering and input.
- Wayland cannot embed external terminal windows, so the terminal must be a native widget.
- Start `$SHELL` (resolved through `shell_env`) with the workspace as cwd. A reader thread pushes damage events to the UI thread.
- Add the tab to `right-tabs` in `ui/app.slint`.

## Work items

1. **Prototype first.** Render the grid with only damaged lines redrawn: either rasterize into a `SharedPixelBuffer` shown by an `Image`, or use styled text rows. Measure `htop` and fast scrolling output before building the rest. This is the main risk.
2. **Keyboard.** Map Slint key events to terminal bytes: Ctrl/Alt combinations, arrows, F-keys, Tab, Esc, bracketed paste and IME.
3. **Resize.** Send cols/rows to the pty when the pane changes size.
4. **Mouse.** Selection, copy/paste, wheel scrollback and mouse reporting for `vim`, `mc` and `htop`.
5. **Fonts.** Monospace cell grid, wide characters, emoji fallback. See the Adwaita Mono emoji note in `src/ui/fonts.rs`.
6. **Lifecycle.** One shell per chat or workspace, restart after exit, and cleanup when a chat is deleted or the app quits.

## Estimate

- **MVP** (shell, colors, input, scrollback, resize, copy/paste): roughly 1.5–3k lines.
- **Full TUI support** (`vim`, `tmux`, `htop`, mouse, multiple terminals): about the same again.

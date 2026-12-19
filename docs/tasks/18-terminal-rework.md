# 18 Terminal rework

Tracked in GitHub issue #1. The Slint renderer, mouse selection, context-menu
copy and paste, shortcut handling, SGR reports and shared fonts are implemented.
The isolated Wayland smoke test checked Vim, htop and a 200,000-line burst.
The clipboard test checked that terminal text replaces a Wayland image offer.
See [terminal](../terminal.md) and [15](15-terminal-tab.md).

## Goal

Make the terminal look and behave like a native part of Akerflux, not a
separately drawn bitmap.

- Keep `alacritty_terminal` for the VT parser, grid, scrollback and pty.
- Replace the `fontdue` bitmap renderer with Slint's own text rendering.
- Fix the input and selection problems found in personal testing.

Embedding an external terminal is not an option. Wayland cannot embed another
client's window (XEmbed is X11 only), and Slint cannot host GTK/Qt widgets such
as VTE or QTermWidget. Zed uses the same model: `alacritty_terminal` plus the
app's own text rendering.

## Reported problems

1. **Phantom selection while typing.** Typing a command highlights text, as if
   something were selected, although nothing was selected.
2. **Shortcut conflicts.** Some system and app key combinations do not work or
   are swallowed by the terminal.
3. **Text cannot be selected.** Mouse drag selection does not work reliably.
4. **Looks foreign.** The font, antialiasing, cursor and selection differ from
   the rest of the app.

## Work items

1. **Rendering.**
   - Render visible rows as Slint text with the app's monospace font and the
     Skia renderer.
   - Build style runs per row (foreground, background, bold, italic,
     underline, inverse) from `alacritty_terminal` cells.
   - Draw cell backgrounds, the cursor and the selection as rectangles on a
     fixed cell grid.
   - Measure the cell size from the real font.
   - Repaint only damaged rows. Each frame should cost about the same as the
     current bitmap renderer, even under fast output (`seq 1 200000`, `htop`).
     Remove `fontdue` when done.
2. **Selection.**
   - Find the cause of the phantom highlight. Suspects: stale selection or
     inverse attributes, damage handling, cursor painting.
   - Support drag selection, double-click to select a word and triple-click to
     select a line.
   - Clear the selection on input.
   - Copy with Ctrl+Shift+C and the context menu. Support the primary
     selection on Linux.
3. **Keyboard.**
   - Audit which keys the terminal consumes. App shortcuts (tab switching,
     Ctrl+Shift+Space voice, settings) and system combinations must pass
     through. Only keys that produce terminal input are consumed.
   - Document the rule in `docs/terminal.md`.
4. **Mouse reporting** for TUI apps (`vim`, `mc`, `htop`) when the app enables
   it. Shift+drag still selects.
5. **Fonts.** Use the same fallback chain as the rest of the UI, including color
   emoji and CJK (`src/ui/fonts.rs`).

## Done when

- The three reported problems are gone.
- `vim`, `htop` and fast output stay smooth.
- The terminal visually matches the app.

# UI: Slint

**Decision:** Slint, `material` style (set in `build.rs`), Skia renderer, bundled fonts.
**Why:** own renderer, identical look on Linux/macOS/Windows, fast, no web, Material out of the box.
**Rejected:** iced (no Material), egui (tool-like look), GTK (foreign on macOS/Windows), Tauri/Dioxus (WebView).
**Open:** Slint license, version.

File drops use the Winit window events on Windows, macOS and X11. Winit 0.30 has
no native Wayland drops, so Wayland also runs Winit + Skia and has no native drop
for now. The Linux installer still enables `wayland-file-drop` when Qt 6 Widgets
and Wayland development files are available: it builds the Qt backend and wheel
filter for the explicit `SLINT_BACKEND=qt` opt-in, which keeps native drops
available. The Qt Wayland platform plugin is needed at runtime for that opt-in.
Clipboard paste and the file picker also work as entry points for the same draft
attachments.

Regular text prefers the platform color emoji family at startup so emoji do not
fall through to the monochrome emoji glyphs in Adwaita Mono. Explicit monospace
runs keep Adwaita Mono. The Skia renderer draws CBDT color glyphs (verified with
Noto Color Emoji); the software testing backend is not a color-font check.

## Slint pitfalls (1.19)

- `int / int` yields a float. Use `floor()` for integer results such as minutes
  in a timer.
- A `HorizontalLayout` overrides its children's `y`. To center a small element
  vertically, wrap it in `VerticalLayout { alignment: center; }`.
- Blinking and pixel animations use the shared `Motion.phase` global from
  `ui/theme.slint` instead of per-element timers.

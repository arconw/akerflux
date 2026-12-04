# UI: Slint

**Decision:** Slint, `material` style (set in `build.rs`), Skia renderer, bundled fonts.
**Why:** own renderer, identical look on Linux/macOS/Windows, fast, no web, Material out of the box.
**Rejected:** iced (no Material), egui (tool-like look), GTK (foreign on macOS/Windows), Tauri/Dioxus (WebView).
**Open:** Slint license, version.

File drops use the Winit window events on Windows, macOS and X11. For native Wayland,
the Linux installer enables `wayland-file-drop` when Qt 6 Widgets and Wayland
development files are available. That build selects Slint's Qt backend in Wayland
sessions, unless `SLINT_BACKEND` is set. The Qt Wayland platform plugin is needed
at runtime. Clipboard paste and the file picker also work as entry points for the
same draft attachments.

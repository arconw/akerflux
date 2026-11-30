# UI: Slint

**Decision:** Slint, `material` style (set in `build.rs`), Skia renderer, bundled fonts.
**Why:** own renderer, identical look on Linux/macOS/Windows, fast, no web, Material out of the box.
**Rejected:** iced (no Material), egui (tool-like look), GTK (foreign on macOS/Windows), Tauri/Dioxus (WebView).
**Open:** Slint license, version.

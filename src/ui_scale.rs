use crate::ui::shortcuts::EditingShortcuts;
use crate::ui::wheel::WinitWheel;
use crate::ui::{AppWindow, Settings};
use slint::platform::WindowEvent;
use slint::winit_030::{
    EventResult, WinitWindowAccessor, winit::event::WindowEvent as NativeEvent,
};
use slint::{ComponentHandle, DataTransfer, SharedString, Timer, TimerMode, Window};
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

pub(crate) fn select_desktop_backend() -> Result<bool, slint::PlatformError> {
    #[cfg(all(target_os = "linux", feature = "wayland-file-drop"))]
    {
        if let Some(backend) = std::env::var_os("SLINT_BACKEND") {
            return Ok(backend.to_string_lossy().eq_ignore_ascii_case("qt"));
        }
        // Winit 0.30 has no native Wayland file drops, but Qt's glyph-cache bug
        // costs more than the drop support is worth. Winit + Skia is the default
        // on Wayland too; Qt remains an explicit SLINT_BACKEND=qt opt-in.
        // Select Winit explicitly because compiling the Qt backend makes it the
        // selector's default backend.
        slint::BackendSelector::new()
            .backend_name("winit".to_owned())
            .select()?;
        Ok(false)
    }
    #[cfg(not(all(target_os = "linux", feature = "wayland-file-drop")))]
    Ok(false)
}

/// Enables Skia's dirty-region tracking for the automatic Winit renderer.
///
/// Slint 1.19.1 reads `SLINT_SKIA_PARTIAL_RENDERING` when it constructs the
/// Skia renderer and has no builder API for it. Without the flag, automatic
/// `winit-skia` only uses partial rendering when it lands on Skia software or
/// usable-age OpenGL; the CPU fallback otherwise repaints the whole window.
/// WGPU/Vulkan surfaces still redraw fully. Set the default only when the user
/// did not, so `log`, `visualize` and explicit runs keep working. Leave the
/// variable alone for the Qt opt-in because Qt does not use Skia.
pub(crate) fn enable_skia_partial_rendering() {
    if std::env::var_os("SLINT_SKIA_PARTIAL_RENDERING").is_some()
        || std::env::var_os("SLINT_BACKEND")
            .is_some_and(|backend| backend.to_string_lossy().eq_ignore_ascii_case("qt"))
    {
        return;
    }
    // SAFETY: called at startup before the Slint backend or its threads exist,
    // so no other thread can read the environment concurrently.
    unsafe { std::env::set_var("SLINT_SKIA_PARTIAL_RENDERING", "1") };
}

#[derive(Default)]
struct PendingFileDrop {
    paths: Rc<RefCell<Vec<PathBuf>>>,
    thread: SharedString,
    timer: Timer,
}

impl PendingFileDrop {
    fn attach(&mut self, ui: &AppWindow, path: PathBuf) {
        let thread = ui.get_file_drop_target();
        if self.thread != thread {
            self.paths.borrow_mut().clear();
            self.thread = thread.clone();
        }
        if thread.is_empty() {
            return;
        }
        self.paths.borrow_mut().push(path);

        // Winit 0.30 emits one event per file for a single drop.
        let (weak, paths) = (ui.as_weak(), self.paths.clone());
        self.timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(12),
            move || {
                let paths = std::mem::take(&mut *paths.borrow_mut());
                if let Some(ui) = weak.upgrade()
                    && ui.get_file_drop_target() == thread
                {
                    let mut data = DataTransfer::default();
                    data.set_file_paths(paths);
                    ui.invoke_receive_file_drop(data);
                }
            },
        );
    }
}

pub(crate) fn init(ui: &AppWindow, percent: i32, qt: bool) {
    ui.global::<Settings>().set_scale_percent(percent);

    let base_override = std::env::var("SLINT_SCALE_FACTOR")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0);

    if qt {
        #[cfg(akerflux_qt_wheel)]
        crate::ui::wheel::install_qt_filter(ui);
        // Qt paints in device-independent units. Changing Slint's window scale
        // here makes text measurement and painting disagree about line geometry.
        let base = base_override.unwrap_or(1.0);
        let settings = ui.global::<Settings>();
        settings.set_content_zoom(base * (percent as f32 / 100.0));
        let weak = ui.as_weak();
        ui.on_scale_changed(move |percent| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<Settings>()
                    .set_content_zoom(base * (percent as f32 / 100.0));
            }
        });
        return;
    }

    let weak = ui.as_weak();
    let mut shortcuts = EditingShortcuts::default();
    let mut file_drop = PendingFileDrop::default();
    let mut wheel = WinitWheel::default();
    ui.window().on_winit_window_event(move |window, event| {
        if let Some(event) = shortcuts.translate(event) {
            window.dispatch_event(event);
            return EventResult::PreventDefault;
        }
        if shortcuts.voice_shortcut(event) {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_voice_shortcut();
            }
            return EventResult::PreventDefault;
        }
        if wheel.handle(&weak, window, event) {
            return EventResult::PreventDefault;
        }
        if !matches!(
            event,
            NativeEvent::ScaleFactorChanged { .. }
                | NativeEvent::Resized(_)
                | NativeEvent::HoveredFile(_)
                | NativeEvent::HoveredFileCancelled
                | NativeEvent::DroppedFile(_)
        ) {
            return EventResult::Propagate;
        }
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        let zoom = ui.global::<Settings>().get_scale_percent() as f32 / 100.0;
        match event {
            NativeEvent::HoveredFile(_) => {
                ui.set_native_file_hover(true);
                return EventResult::PreventDefault;
            }
            NativeEvent::HoveredFileCancelled => {
                ui.set_native_file_hover(false);
                return EventResult::PreventDefault;
            }
            NativeEvent::DroppedFile(path) => {
                ui.set_native_file_hover(false);
                file_drop.attach(&ui, path.clone());
                return EventResult::PreventDefault;
            }
            NativeEvent::ScaleFactorChanged { scale_factor, .. } if zoom != 1.0 => {
                apply_scale(window, base_override.unwrap_or(*scale_factor as f32) * zoom);
                return EventResult::PreventDefault;
            }
            NativeEvent::Resized(_) => {
                // Set the scale before winit recalculates logical window geometry.
                set_scale(
                    window,
                    base_override.unwrap_or_else(|| native_scale(window)) * zoom,
                );
            }
            _ => {}
        }
        EventResult::Propagate
    });

    let weak = ui.as_weak();
    ui.on_scale_changed(move |percent| {
        let ui = weak.unwrap();
        let window = ui.window();
        let base = base_override.unwrap_or_else(|| native_scale(window));
        apply_scale(window, base * (percent as f32 / 100.0));
    });

    let window = ui.window();
    let base = base_override.unwrap_or_else(|| native_scale(window));
    apply_scale(window, base * (percent as f32 / 100.0));
}

fn native_scale(window: &Window) -> f32 {
    window
        .with_winit_window(|native| native.scale_factor() as f32)
        .unwrap_or(1.0)
}

fn set_scale(window: &Window, scale_factor: f32) {
    if window.scale_factor() != scale_factor {
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
    }
}

fn apply_scale(window: &Window, factor: f32) {
    if window.scale_factor() == factor {
        return;
    }
    set_scale(window, factor);
    let size = window.size();
    if size.width > 0 && size.height > 0 {
        window.dispatch_event(WindowEvent::Resized {
            size: size.to_logical(factor),
        });
        window.request_redraw();
    }
}

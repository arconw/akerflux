use crate::{AppWindow, Settings};
use slint::platform::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent as NativeEvent};
use slint::{ComponentHandle, Window};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn init(ui: &AppWindow) {
    let path = config_path();
    let percent = path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|value| value.trim().parse::<i32>().ok())
        .filter(|value| (75..=150).contains(value) && value % 5 == 0)
        .unwrap_or(100);
    ui.global::<Settings>().set_scale_percent(percent);

    let base_override = std::env::var("SLINT_SCALE_FACTOR")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0);

    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |window, event| {
        if !matches!(event, NativeEvent::ScaleFactorChanged { .. } | NativeEvent::Resized(_)) {
            return EventResult::Propagate;
        }
        let Some(ui) = weak.upgrade() else { return EventResult::Propagate };
        let zoom = ui.global::<Settings>().get_scale_percent() as f32 / 100.0;
        match event {
            NativeEvent::ScaleFactorChanged { scale_factor, .. } if zoom != 1.0 => {
                apply_scale(window, base_override.unwrap_or(*scale_factor as f32) * zoom);
                return EventResult::PreventDefault;
            }
            NativeEvent::Resized(_) => {
                // Set the scale before winit recalculates logical window geometry.
                set_scale(window, base_override.unwrap_or_else(|| native_scale(window)) * zoom);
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
        if let Some(path) = &path
            && let Err(error) = save(path, percent)
        {
            eprintln!("Could not save interface scale: {error}");
        }
    });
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

fn config_path() -> Option<PathBuf> {
    let directory = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::home_dir().map(|home| home.join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
    }?;
    Some(directory.join("akerflux").join("ui-scale"))
}

fn save(path: &Path, percent: i32) -> io::Result<()> {
    let directory = path.parent().expect("scale path has a config directory");
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    writeln!(file, "{percent}")?;
    file.persist(path)?;
    Ok(())
}

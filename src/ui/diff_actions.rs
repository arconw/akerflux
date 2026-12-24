use super::{AppWindow, GitPanelModel, ViewState};
use slint::ComponentHandle;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn target(workspace: &Path, path: impl AsRef<Path>) -> Result<PathBuf, String> {
    let workspace = workspace
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let target = workspace
        .join(path)
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if target.starts_with(&workspace) && (target.is_file() || target.is_dir()) {
        Ok(target)
    } else {
        Err("The path is unavailable in the working tree.".into())
    }
}

#[derive(Debug, PartialEq)]
enum LinkAction {
    Open(PathBuf),
    Reveal(PathBuf),
}

/// What a chat link does outside the app. `None` leaves it to File Diff, which
/// also reports a missing file or one outside the workspace.
fn link_action(workspace: &Path, path: &Path, show_in_folder: bool) -> Option<LinkAction> {
    let path = target(workspace, path).ok()?;
    if show_in_folder || path.is_dir() {
        Some(LinkAction::Reveal(path))
    } else if crate::git_panel::is_media_file(&path.to_string_lossy()) {
        Some(LinkAction::Open(path))
    } else {
        None
    }
}

/// Opens media and folders from a chat link in a system app.
pub(super) fn open_link(
    workspace: &Path,
    path: &Path,
    show_in_folder: bool,
) -> Option<Result<(), String>> {
    Some(match link_action(workspace, path, show_in_folder)? {
        LinkAction::Open(path) => desktop_open(&path),
        LinkAction::Reveal(path) => reveal(&path),
    })
}

fn script_command(path: &Path) -> Option<String> {
    let metadata = path.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let argument = path.to_str()?;
    let extension = path
        .extension()
        .and_then(|part| part.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 {
            return Some(shell_words::quote(argument).into_owned());
        }
    }
    let interpreter = match extension.as_str() {
        "sh" => "sh",
        "bash" => "bash",
        "zsh" => "zsh",
        "fish" => "fish",
        "py" | "pyw" => {
            if cfg!(windows) {
                "python"
            } else {
                "python3"
            }
        }
        "rb" => "ruby",
        "js" | "mjs" | "cjs" => "node",
        "pl" => "perl",
        "php" => "php",
        "lua" => "lua",
        "ps1" => {
            if cfg!(windows) {
                "powershell -File"
            } else {
                "pwsh -File"
            }
        }
        "exe" | "com" | "bat" | "cmd" if cfg!(windows) => return Some(format!("\"{argument}\"")),
        _ => "",
    };
    if !interpreter.is_empty() {
        return Some(format!("{interpreter} {}", shell_words::quote(argument)));
    }
    let file = std::fs::File::open(path).ok()?;
    let mut first = String::new();
    std::io::BufReader::new(file.take(1024))
        .read_line(&mut first)
        .ok()?;
    let mut parts = shell_words::split(first.strip_prefix("#!")?.trim()).ok()?;
    if parts.is_empty() {
        return None;
    }
    parts.push(argument.to_owned());
    Some(shell_words::join(parts.iter().map(String::as_str)))
}

pub(super) fn handles(action: &str) -> bool {
    matches!(action, "menu" | "open" | "reveal" | "terminal" | "external")
}

pub(super) fn action(ui: &AppWindow, view: &mut ViewState, action: &str, path: &str) {
    let git = ui.global::<GitPanelModel>();
    let Some((_, workspace)) = view.workspace.clone() else {
        return;
    };
    let target = target(view.git.repository_root().unwrap_or(&workspace), path);
    if action == "menu" {
        git.set_diff_context_available(target.is_ok());
        git.set_diff_context_runnable(
            target
                .as_ref()
                .is_ok_and(|path| script_command(path).is_some()),
        );
        git.set_diff_context_error("".into());
        return;
    }
    let result = target.and_then(|path| match action {
        "open" => desktop_open(&path),
        "reveal" => reveal(&path),
        "terminal" | "external" => {
            let (folder, command) = if path.is_dir() {
                (path.as_path(), None)
            } else {
                (
                    path.parent().ok_or("The file has no parent directory.")?,
                    Some(script_command(&path).ok_or("This file is not executable.")?),
                )
            };
            if action == "external" {
                external_terminal(folder, command.as_deref())
            } else {
                let folder = folder
                    .to_str()
                    .ok_or("The directory is not a UTF-8 path.")?;
                let cd = format!("cd -- {}", shell_words::quote(folder));
                let command = command.map_or_else(|| cd.clone(), |run| format!("{cd} && {run}"));
                view.terminal
                    .run_script_command(ui, &workspace, &command)
                    .map_err(|error| error.to_string())?;
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_right_tab(3);
                    }
                });
                Ok(())
            }
        }
        _ => Ok(()),
    });
    git.set_diff_context_error(result.err().unwrap_or_default().into());
}

fn spawn(mut command: Command) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn desktop_open(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if path.is_file() {
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let opened = Command::new("xdg-open")
                .arg(&path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            if !opened
                && let Ok(file) = std::fs::File::open(&path)
                && let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
            {
                let _ = runtime.block_on(async {
                    ashpd::desktop::open_uri::OpenFileRequest::default()
                        .ask(true)
                        .send_file(&file)
                        .await
                });
            }
        });
        return Ok(());
    }
    let program = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(program);
    command.arg(path);
    spawn(command)
}

fn reveal(path: &Path) -> Result<(), String> {
    // `open` would launch a macOS bundle, so a folder with an extension is selected instead.
    if path.is_dir() && !(cfg!(target_os = "macos") && path.extension().is_some()) {
        return desktop_open(path);
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("explorer.exe");
        command.arg(format!("/select,{}", path.display()));
        return spawn(command);
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.args(["-R"]).arg(path);
        return spawn(command);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let shown = url::Url::from_file_path(&path).ok().is_some_and(|url| {
                Command::new("gdbus")
                    .args([
                        "call",
                        "--session",
                        "--timeout",
                        "2",
                        "--dest",
                        "org.freedesktop.FileManager1",
                        "--object-path",
                        "/org/freedesktop/FileManager1",
                        "--method",
                        "org.freedesktop.FileManager1.ShowItems",
                    ])
                    .arg(format!(
                        "['{}']",
                        url.as_str().replace('\\', "\\\\").replace('\'', "\\'")
                    ))
                    .arg("")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            });
            if !shown && let Some(parent) = path.parent() {
                let _ = desktop_open(parent);
            }
        });
        Ok(())
    }
}

fn external_terminal(folder: &Path, run: Option<&str>) -> Result<(), String> {
    let path = folder
        .to_str()
        .ok_or("The directory is not a UTF-8 path.")?;
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("osascript");
        let cd = format!("cd -- {}", shell_words::quote(path));
        let input = run.map_or_else(|| cd.clone(), |run| format!("{cd} && {run}"));
        command.args([
            "-e",
            "on run argv",
            "-e",
            "tell application \"Terminal\"",
            "-e",
            "activate",
            "-e",
            "do script (item 1 of argv)",
            "-e",
            "end tell",
            "-e",
            "end run",
            &input,
        ]);
        return spawn(command);
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("wt.exe");
        command.args(["-d", path]);
        if let Some(run) = run {
            command.args(["cmd.exe", "/K", run]);
        }
        return spawn(command);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let shell = run.map(|run| format!("{run}; status=$?; printf '\\nExit status: %s\\n' \"$status\"; exec \"${{SHELL:-/bin/sh}}\""));
        for (program, flags, execute) in [
            ("xdg-terminal-exec", Vec::new(), "--"),
            ("konsole", vec!["--workdir", path], "-e"),
            ("gnome-terminal", vec!["--working-directory", path], "--"),
            ("xterm", Vec::new(), "-e"),
        ] {
            if crate::agents::resolve(program).is_none() {
                continue;
            }
            let mut command = Command::new(program);
            command.current_dir(folder).args(flags);
            if let Some(shell) = &shell {
                command.args([execute, "/bin/sh", "-c", shell]);
            }
            return spawn(command);
        }
        Err("No supported external terminal is available.".into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn chat_links_open_media_and_folders_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let workspace = root.join("work");
        let hidden = workspace.join(".history");
        std::fs::create_dir_all(&hidden).unwrap();
        let sound = hidden.join("beep.wav");
        let script = workspace.join("run.sh");
        let outside = root.join("outside.mp3");
        for file in [&sound, &script, &outside] {
            std::fs::write(file, "").unwrap();
        }
        let disguised = workspace.join("song.mp3");
        std::os::unix::fs::symlink(&script, &disguised).unwrap();
        let escaping = workspace.join("escaping.mp3");
        std::os::unix::fs::symlink(&outside, &escaping).unwrap();

        let action = |path: &Path, show| link_action(&workspace, path, show);
        assert_eq!(action(&sound, false), Some(LinkAction::Open(sound.clone())));
        assert_eq!(action(&sound, true), Some(LinkAction::Reveal(sound.clone())));
        assert_eq!(action(&hidden, false), Some(LinkAction::Reveal(hidden.clone())));
        for path in [&script, &disguised, &outside, &escaping, &hidden.join("missing.wav")] {
            assert_eq!(action(path, false), None, "{}", path.display());
        }
        assert_eq!(action(&outside, true), None);
    }
}

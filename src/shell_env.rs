//! Imports PATH from the user's login shell for desktop launches.
//!
//! Desktop menus start applications with a minimal environment that omits
//! directories added by `~/.bashrc` or `~/.zshrc`. Query the user's shell once
//! at startup and merge its PATH with the inherited one.

#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
const TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(unix)]
const MAX_OUTPUT: u64 = 256 * 1024;
#[cfg(unix)]
const KNOWN_INTERACTIVE_SHELLS: &[&str] = &[
    "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "sh",
];

/// Merges the login shell's PATH into the process PATH.
///
/// Call this once at the beginning of a desktop or host startup, before any
/// threads or child processes are created. Normal CLI subcommands do not need
/// it because they already run inside the user's shell.
#[cfg(unix)]
pub fn import_login_shell_path() {
    if std::env::var_os("AKERFLUX_NO_SHELL_ENV").is_some() {
        return;
    }
    let Some(login_path) = login_shell_path(TIMEOUT) else {
        return;
    };
    let current = std::env::var_os("PATH");
    let merged = merge_paths(&login_path, current.as_deref());
    // SAFETY: Callers invoke this once at the start of `ui::run` or `run_host`,
    // before the application spawns threads or child processes, so no other
    // thread reads or writes the environment concurrently.
    unsafe { std::env::set_var("PATH", merged) };
}

/// No-op outside Unix, where GUI processes already inherit the user PATH.
#[cfg(not(unix))]
pub fn import_login_shell_path() {}

#[cfg(unix)]
fn login_shell_path(timeout: Duration) -> Option<OsString> {
    let configured = std::env::var_os("SHELL").filter(|shell| !shell.is_empty());
    let (shell, interactive) = match configured {
        Some(shell) => {
            let shell = PathBuf::from(shell);
            let known = shell
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| KNOWN_INTERACTIVE_SHELLS.contains(&name));
            (shell, known)
        }
        None => (PathBuf::from("/bin/sh"), false),
    };
    query_shell_path(&shell, interactive, timeout)
}

#[cfg(unix)]
fn query_shell_path(shell: &Path, interactive: bool, timeout: Duration) -> Option<OsString> {
    let token = getrandom::u64().ok()?;
    let begin = format!("__AKERFLUX_PATH_BEGIN_{token:016x}__");
    let end = format!("__AKERFLUX_PATH_END_{token:016x}__");
    // Fish stores PATH as a list, so quoted expansion would join it with
    // spaces. Other shells use the POSIX colon-separated string directly.
    let path = if shell.file_name().and_then(OsStr::to_str) == Some("fish") {
        "(string join : $PATH)"
    } else {
        "\"$PATH\""
    };
    let script = format!("printf '%s' '{begin}'; printf '%s' {path}; printf '%s' '{end}'");
    let mut command = Command::new(shell);
    command.arg("-l");
    if interactive {
        command.arg("-i");
    }
    command
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut bytes = Vec::new();
        let _ = stdout.take(MAX_OUTPUT).read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let output = rx.recv_timeout(remaining).ok()?;
    parse_marked_path(&output, begin.as_bytes(), end.as_bytes())
}

/// Extracts a non-empty value strictly between two markers. Shell startup
/// files may print banners or escape codes before and after the markers.
#[cfg(unix)]
fn parse_marked_path(output: &[u8], begin: &[u8], end: &[u8]) -> Option<OsString> {
    let start = find_bytes(output, begin)? + begin.len();
    let rest = &output[start..];
    let end = find_bytes(rest, end)?;
    let value = trim_line_breaks(&rest[..end]);
    if value.is_empty() || value.contains(&0) {
        return None;
    }
    Some(OsStr::from_bytes(value).to_os_string())
}

#[cfg(unix)]
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(unix)]
fn trim_line_breaks(mut value: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = value {
        if matches!(first, b'\n' | b'\r') {
            value = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = value {
        if matches!(last, b'\n' | b'\r') {
            value = rest;
        } else {
            break;
        }
    }
    value
}

/// Login-shell entries first, then current entries that are not already
/// present. Empty entries are ignored.
#[cfg(unix)]
fn merge_paths(login: &OsStr, current: Option<&OsStr>) -> OsString {
    let mut seen = std::collections::HashSet::new();
    let mut paths = Vec::new();
    for path in
        std::env::split_paths(login).chain(current.into_iter().flat_map(std::env::split_paths))
    {
        if path.as_os_str().is_empty() || !seen.insert(path.clone()) {
            continue;
        }
        paths.push(path);
    }
    std::env::join_paths(paths).unwrap_or_else(|_| login.to_os_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn as_string(value: Option<OsString>) -> Option<String> {
        value.map(|value| value.to_string_lossy().into_owned())
    }

    fn path_entries(value: &OsStr) -> Vec<String> {
        std::env::split_paths(value)
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn parsing_uses_only_the_marked_value() {
        let output = b"banner \x1b[0m\nBEGIN/home/a:/home/bEND trailing prompt";
        assert_eq!(
            as_string(parse_marked_path(output, b"BEGIN", b"END")).as_deref(),
            Some("/home/a:/home/b")
        );
        assert_eq!(
            as_string(parse_marked_path(
                b"\r\nBEGIN\n/home/a\r\nEND\n",
                b"BEGIN",
                b"END"
            ))
            .as_deref(),
            Some("/home/a")
        );
    }

    #[test]
    fn parsing_rejects_missing_and_empty_markers() {
        assert_eq!(parse_marked_path(b"BEGIN/home/a", b"BEGIN", b"END"), None);
        assert_eq!(parse_marked_path(b"/home/aEND", b"BEGIN", b"END"), None);
        assert_eq!(parse_marked_path(b"BEGINEND", b"BEGIN", b"END"), None);
        assert_eq!(parse_marked_path(b"BEGIN\n\rEND", b"BEGIN", b"END"), None);
        assert_eq!(parse_marked_path(b"BEGINA\0BEND", b"BEGIN", b"END"), None);
    }

    #[test]
    fn merging_keeps_login_order_then_new_current_entries() {
        let login = std::env::join_paths(["/a", "/b", "/a"]).unwrap();
        let current = std::env::join_paths(["/b", "/c", "/d", "/c"]).unwrap();
        let merged = merge_paths(&login, Some(&current));
        assert_eq!(path_entries(&merged), ["/a", "/b", "/c", "/d"]);
    }

    #[test]
    fn merging_without_current_path_keeps_login_entries() {
        let login = std::env::join_paths(["/a", "", "/b"]).unwrap();
        let merged = merge_paths(&login, None);
        assert_eq!(path_entries(&merged), ["/a", "/b"]);
    }

    #[test]
    fn a_slow_shell_times_out_without_waiting_for_it() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/shell-env-tests");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::Builder::new()
            .prefix("timeout-")
            .tempdir_in(root)
            .unwrap();
        let shell = directory.path().join("slow-shell");
        std::fs::write(&shell, b"#!/bin/sh\nexec sleep 5\n").unwrap();
        let mut permissions = std::fs::metadata(&shell).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&shell, permissions).unwrap();

        let started = Instant::now();
        let result = query_shell_path(&shell, false, Duration::from_millis(150));
        assert_eq!(result, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the timeout bounds the shell query"
        );
    }
}

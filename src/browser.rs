//! Validated external-browser launch for plugin URL surfaces.
//!
//! The desktop has no embedded webview backend. URL surfaces open in the
//! operator's browser; `AKERFLUX_BROWSER` overrides the platform launcher for
//! tests and portable installations.

use std::process::{Command, Stdio};

const MAX_URL_BYTES: usize = 16 * 1024;

/// Rejects non-HTTP(S), control-character and user-info URLs.
pub fn validate_url(url: &str) -> Result<(), String> {
    if url.len() > MAX_URL_BYTES {
        return Err("the URL exceeds the supported length".into());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("only http(s) URLs can be opened".into());
    }
    if url
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err("the URL contains whitespace or control characters".into());
    }
    let authority = url
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
        .unwrap_or("");
    if authority.contains('@') {
        return Err("URLs with user information are not opened".into());
    }
    Ok(())
}

/// Opens one validated URL without waiting for the browser process.
pub fn open_external_url(url: &str) -> Result<(), String> {
    validate_url(url)?;
    let mut command = if let Ok(override_value) = std::env::var("AKERFLUX_BROWSER") {
        let parts = shell_words::split(&override_value)
            .map_err(|error| format!("could not parse AKERFLUX_BROWSER: {error}"))?;
        let (program, args) = parts
            .split_first()
            .ok_or_else(|| "AKERFLUX_BROWSER is empty".to_owned())?;
        let mut command = Command::new(program);
        command.args(args);
        command
    } else {
        platform_command()
    };
    command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("could not open the external browser: {error}"))
}

#[cfg(target_os = "linux")]
fn platform_command() -> Command {
    Command::new("xdg-open")
}

#[cfg(target_os = "macos")]
fn platform_command() -> Command {
    Command::new("open")
}

#[cfg(target_os = "windows")]
fn platform_command() -> Command {
    let mut command = Command::new("cmd");
    command.args(["/C", "start", ""]);
    command
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn platform_command() -> Command {
    Command::new("xdg-open")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_surfaces_are_limited_to_safe_http_urls() {
        assert!(validate_url("https://example.invalid/app").is_ok());
        assert!(validate_url("http://127.0.0.1:3000/panel").is_ok());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
        assert!(validate_url("https://user:secret@example.invalid/").is_err());
        assert!(validate_url("https://example.invalid/a b").is_err());
        assert!(validate_url("https://example.invalid/\n").is_err());
    }
}

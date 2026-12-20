//! HTTP URL validation for MCP connections.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_are_limited_to_http_urls() {
        assert!(validate_url("https://example.invalid/app").is_ok());
        assert!(validate_url("http://127.0.0.1:3000/panel").is_ok());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
        assert!(validate_url("https://user:secret@example.invalid/").is_err());
        assert!(validate_url("https://example.invalid/a b").is_err());
        assert!(validate_url("https://example.invalid/\n").is_err());
    }
}

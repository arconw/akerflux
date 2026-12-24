//! OpenAI-compatible `POST /v1/audio/transcriptions` client.

use serde_json::Value;
use std::io::Read;
use std::time::Duration;

use super::wav;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(300);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiConfig {
    pub base_url: String,
    pub model: String,
    pub key: Option<String>,
    pub language: Option<String>,
}

/// Returns the transcription endpoint for a base URL. Both
/// `https://host` and `https://host/v1` are accepted.
pub fn endpoint(base_url: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("The voice API base URL is empty.".into());
    }
    let url = url::Url::parse(base)
        .map_err(|error| format!("The voice API base URL is invalid: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("The voice API base URL must use http or https.".into());
    }
    if base.ends_with("/v1") {
        Ok(format!("{base}/audio/transcriptions"))
    } else {
        Ok(format!("{base}/v1/audio/transcriptions"))
    }
}

/// Sends 16 kHz mono samples as a WAV file and returns the trimmed transcript.
pub fn transcribe(config: &ApiConfig, samples: &[f32]) -> Result<String, String> {
    if samples.is_empty() {
        return Err("No audio was captured.".into());
    }
    let endpoint = endpoint(&config.base_url)?;
    let boundary = format!(
        "akerflux-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    );
    let body = multipart_body(
        &boundary,
        &config.model,
        config.language.as_deref(),
        &wav::encode_pcm16(samples),
    );
    let agent = ureq::AgentBuilder::new()
        .timeout(TOTAL_TIMEOUT)
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(READ_TIMEOUT)
        .timeout_write(READ_TIMEOUT)
        .redirects(3)
        .build();
    let mut request = agent.post(&endpoint).set(
        "Content-Type",
        &format!("multipart/form-data; boundary={boundary}"),
    );
    if let Some(key) = config.key.as_deref().filter(|key| !key.is_empty()) {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    let response = request.send_bytes(&body).map_err(|error| match error {
        ureq::Error::Status(code, response) => {
            format!(
                "Transcription failed: HTTP {code} {}.",
                response.status_text()
            )
        }
        // The original message quotes the header, which contains the key.
        other if other.kind() == ureq::ErrorKind::BadHeader => {
            "The voice API key has characters that cannot be sent. The key must be a single line."
                .into()
        }
        other => format!("Transcription request failed: {other}"),
    })?;
    let mut text = String::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES)
        .read_to_string(&mut text)
        .map_err(|error| format!("Could not read the transcription response: {error}"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("The transcription response is not JSON: {error}"))?;
    let transcript = value
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "The transcription response has no text field.".to_owned())?
        .trim()
        .to_owned();
    if transcript.is_empty() {
        return Err("No speech was recognized.".into());
    }
    Ok(transcript)
}

fn multipart_body(boundary: &str, model: &str, language: Option<&str>, wav: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav.len() + 512);
    push_field(&mut body, boundary, "model", model);
    if let Some(language) = language {
        push_field(&mut body, boundary, "language", language);
    }
    push_field(&mut body, boundary, "response_format", "json");
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

fn push_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(value.as_bytes());
    body.extend_from_slice(b"\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::thread;

    fn read_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let read = stream.read(&mut chunk).unwrap();
            assert!(read > 0, "request closed before headers");
            bytes.extend_from_slice(&chunk[..read]);
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(str::trim)
                    .and_then(|value| value.parse::<usize>().ok())
            })
            .expect("content length");
        let mut body = bytes[header_end..].to_vec();
        while body.len() < length {
            let read = stream.read(&mut chunk).unwrap();
            assert!(read > 0, "request body ended early");
            body.extend_from_slice(&chunk[..read]);
        }
        (headers, body)
    }

    #[test]
    fn a_key_that_is_not_a_valid_header_never_appears_in_the_error() {
        let config = ApiConfig {
            base_url: "http://127.0.0.1:9".into(),
            model: "whisper-test".into(),
            key: Some("sk-first\nsk-second".into()),
            language: None,
        };
        let error = transcribe(&config, &[0.0; 160]).unwrap_err();
        assert!(error.contains("single line"), "{error}");
        assert!(!error.contains("sk-"), "{error}");
    }

    #[test]
    fn api_client_posts_multipart_to_a_local_fixture_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (headers, body) = read_request(&mut stream);
            assert!(headers.starts_with("POST /v1/audio/transcriptions HTTP/1.1"));
            let lower = headers.to_ascii_lowercase();
            assert!(lower.contains("content-type: multipart/form-data; boundary="));
            assert!(lower.contains("authorization: bearer sk-fixture"));
            let body = String::from_utf8_lossy(&body);
            assert!(body.contains("name=\"model\"\r\n\r\nwhisper-test"));
            assert!(body.contains("name=\"language\"\r\n\r\nru"));
            assert!(body.contains("filename=\"audio.wav\""));
            assert!(body.contains("RIFF"));
            let response = b"{\"text\":\"  hello world  \"}";
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len()
            )
            .unwrap();
            stream.write_all(response).unwrap();
        });
        let config = ApiConfig {
            base_url: format!("http://{address}"),
            model: "whisper-test".into(),
            key: Some("sk-fixture".into()),
            language: Some("ru".into()),
        };
        let samples = vec![0.0f32; 1600];
        let text = transcribe(&config, &samples).expect("fixture transcription");
        assert_eq!(text, "hello world");
        server.join().unwrap();
    }

    #[test]
    fn endpoint_accepts_base_and_v1_urls() {
        assert_eq!(
            endpoint("https://api.example.test").unwrap(),
            "https://api.example.test/v1/audio/transcriptions"
        );
        assert_eq!(
            endpoint("https://api.example.test/v1/").unwrap(),
            "https://api.example.test/v1/audio/transcriptions"
        );
        assert!(endpoint("ftp://example.test").is_err());
        assert!(endpoint("not a url").is_err());
    }
}

//! Bounded artifact downloads with publisher digest verification.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256, Sha512};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Remote(String),
    Local(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Sha256,
    Sha512,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Digest {
    pub algorithm: Algorithm,
    pub expected: String,
}

impl Digest {
    pub fn parse(value: &str) -> Result<Self, String> {
        if let Some(expected) = value.strip_prefix("sha256:") {
            let expected = expected.trim().to_ascii_lowercase();
            if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("sha256 digest must be 64 hex characters".into());
            }
            return Ok(Self {
                algorithm: Algorithm::Sha256,
                expected,
            });
        }
        if let Some(expected) = value.strip_prefix("sha512-") {
            if expected.trim().is_empty() {
                return Err("sha512 digest must not be empty".into());
            }
            return Ok(Self {
                algorithm: Algorithm::Sha512,
                expected: expected.to_owned(),
            });
        }
        Err("digest must start with sha256: or sha512-".into())
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self.algorithm {
            Algorithm::Sha256 => format!("sha256:{}", self.expected),
            Algorithm::Sha512 => format!("sha512-{}", self.expected),
        }
    }

    fn verify(&self, computed_sha256: &str, computed_sha512: &str) -> Result<String, String> {
        match self.algorithm {
            Algorithm::Sha256 => {
                if computed_sha256 != self.expected {
                    return Err(format!(
                        "artifact digest mismatch: expected sha256:{}, got sha256:{computed_sha256}",
                        self.expected
                    ));
                }
                Ok(format!("sha256:{computed_sha256}"))
            }
            Algorithm::Sha512 => {
                if computed_sha512 != self.expected {
                    return Err("artifact digest mismatch: the npm registry sha512 value \
                        does not match the downloaded tarball"
                        .into());
                }
                Ok(format!("sha512-{computed_sha512}"))
            }
        }
    }
}

/// Downloads `source` to `destination`, enforcing `max_bytes` and the expected
/// digest. The returned value is the verified digest label.
pub fn fetch(
    source: &Source,
    destination: &Path,
    expected: &Digest,
    max_bytes: u64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<String, String> {
    let Some(parent) = destination.parent() else {
        return Err("the download destination has no parent directory".into());
    };
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("could not create a temporary download: {error}"))?;
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut written = 0u64;
    match source {
        Source::Remote(url) => {
            let agent = ureq::AgentBuilder::new()
                .timeout(TOTAL_TIMEOUT)
                .timeout_connect(CONNECT_TIMEOUT)
                .timeout_read(READ_TIMEOUT)
                .timeout_write(READ_TIMEOUT)
                .redirects(5)
                .build();
            let response = agent.get(url).call().map_err(|error| {
                format!("could not download {url}: {}", transport_message(error))
            })?;
            let total = response
                .header("Content-Length")
                .and_then(|value| value.parse::<u64>().ok());
            if total.is_some_and(|total| total > max_bytes) {
                return Err(format!(
                    "{url} is larger than the {} byte download limit",
                    max_bytes
                ));
            }
            let mut reader = response.into_reader();
            copy_bounded(
                &mut reader,
                temporary.as_file_mut(),
                total,
                max_bytes,
                cancel,
                &mut sha256,
                &mut sha512,
                &mut written,
                &mut progress,
            )?;
        }
        Source::Local(path) => {
            let metadata = fs::metadata(path).map_err(|error| {
                format!("could not read the artifact {}: {error}", path.display())
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "the artifact {} is not a regular file",
                    path.display()
                ));
            }
            let total = metadata.len();
            if total > max_bytes {
                return Err(format!(
                    "{} is larger than the {} byte download limit",
                    path.display(),
                    max_bytes
                ));
            }
            let mut reader = File::open(path).map_err(|error| {
                format!("could not read the artifact {}: {error}", path.display())
            })?;
            copy_bounded(
                &mut reader,
                temporary.as_file_mut(),
                Some(total),
                max_bytes,
                cancel,
                &mut sha256,
                &mut sha512,
                &mut written,
                &mut progress,
            )?;
        }
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("could not sync the downloaded artifact: {error}"))?;
    let sha256 = hex(&sha256.finalize());
    let sha512 = STANDARD.encode(sha512.finalize());
    let verified = expected.verify(&sha256, &sha512)?;
    temporary.persist(destination).map_err(|error| {
        format!(
            "could not move the downloaded artifact to {}: {}",
            destination.display(),
            error.error
        )
    })?;
    Ok(verified)
}

#[allow(clippy::too_many_arguments)]
fn copy_bounded(
    reader: &mut impl Read,
    writer: &mut File,
    total: Option<u64>,
    max_bytes: u64,
    cancel: &AtomicBool,
    sha256: &mut Sha256,
    sha512: &mut Sha512,
    written: &mut u64,
    progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<(), String> {
    let mut buffer = [0u8; CHUNK_BYTES];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("installation cancelled".into());
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("could not read the artifact: {error}"))?;
        if read == 0 {
            break;
        }
        *written = written.saturating_add(read as u64);
        if *written > max_bytes {
            return Err(format!(
                "the artifact exceeded the {max_bytes} byte download limit"
            ));
        }
        sha256.update(&buffer[..read]);
        sha512.update(&buffer[..read]);
        writer
            .write_all(&buffer[..read])
            .map_err(|error| format!("could not write the artifact: {error}"))?;
        progress(*written, total);
    }
    if let Some(total) = total
        && *written != total
    {
        return Err(format!(
            "the artifact ended after {written} of {total} bytes"
        ));
    }
    Ok(())
}

fn transport_message(error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(code, response) => {
            let reason = response.status_text().to_owned();
            format!("HTTP {code} {reason}")
        }
        other => other.to_string(),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn scratch() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/13-managed-connections/unit");
        fs::create_dir_all(&root).expect("test root");
        tempfile::Builder::new()
            .prefix("download-")
            .tempdir_in(root)
            .expect("temporary download root")
    }

    #[test]
    fn local_fetch_verifies_sha256_and_rejects_changes() {
        let root = scratch();
        let source = root.path().join("artifact.bin");
        fs::write(&source, b"payload").unwrap();
        let digest = Digest::parse(
            "sha256:239f59ed55e737c77147cf55ad0c1b030b6d7ee748a7426952f9b852d5a935e5",
        )
        .unwrap();
        let destination = root.path().join("copy.bin");
        let verified = fetch(
            &Source::Local(source.clone()),
            &destination,
            &digest,
            1024,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .expect("fetch");
        assert_eq!(verified, digest.label());
        assert_eq!(fs::read(destination).unwrap(), b"payload");

        let wrong = Digest::parse(&format!("sha256:{}", "0".repeat(64))).unwrap();
        let error = fetch(
            &Source::Local(source),
            &root.path().join("wrong.bin"),
            &wrong,
            1024,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .expect_err("digest mismatch");
        assert!(error.contains("digest mismatch"), "{error}");
    }

    #[test]
    fn cancellation_and_bounds_are_enforced() {
        let root = scratch();
        let source = root.path().join("artifact.bin");
        fs::write(&source, b"payload").unwrap();
        let digest = Digest::parse(&format!("sha256:{}", "0".repeat(64))).unwrap();
        let error = fetch(
            &Source::Local(source.clone()),
            &root.path().join("cancelled.bin"),
            &digest,
            1024,
            &AtomicBool::new(true),
            |_, _| {},
        )
        .expect_err("cancelled");
        assert!(error.contains("cancelled"), "{error}");

        let error = fetch(
            &Source::Local(source),
            &root.path().join("too-large.bin"),
            &digest,
            2,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .expect_err("bounds");
        assert!(error.contains("download limit"), "{error}");
    }
}

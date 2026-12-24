//! API key storage. The Secret Service is preferred; when it is unavailable,
//! the key is written to a private file outside the repository. Settings only
//! ever store the file reference, never the key itself.
//!
//! Instead of a key the user can enter `{file:PATH}`. That text is stored as
//! is, and the user's file is read each time the key is needed.

use super::settings::VOICE_KEY_SERVICE;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedKey {
    pub keyring: bool,
    pub key_file: Option<PathBuf>,
}

impl SavedKey {
    #[must_use]
    pub fn key_file_string(&self) -> Option<String> {
        self.key_file
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
    }
}

#[must_use]
pub fn safe_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[must_use]
pub fn key_file_path(root: &Path, provider_id: &str) -> PathBuf {
    root.join(format!("{}.key", safe_id(provider_id)))
}

/// Returns the path inside a `{file:PATH}` reference. Any other text is a
/// literal key.
#[must_use]
pub fn file_reference(value: &str) -> Option<&str> {
    value
        .trim()
        .strip_prefix("{file:")?
        .strip_suffix('}')
        .map(str::trim)
}

/// The error does not repeat the path: it may be a key typed by mistake.
fn resolve_reference(path: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(rest) = path.strip_prefix("~/") {
        return home
            .map(|home| home.join(rest.trim_start_matches('/')))
            .ok_or_else(|| {
                "Could not find the home folder for ~/ in the voice API key file path.".into()
            });
    }
    if Path::new(path).is_absolute() {
        return Ok(PathBuf::from(path));
    }
    Err(
        "Use an absolute path or a path that starts with ~/ in {file:PATH}, for example {file:~/key/openai}."
            .into(),
    )
}

fn read_reference(path: &str, home: Option<&Path>) -> Result<String, String> {
    let file = resolve_reference(path, home)?;
    let describe = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => format!("Voice API key file not found: {path}"),
        _ => format!("Could not read the voice API key file {path}: {error}"),
    };
    // Reading a pipe or a device could block the window.
    if !fs::metadata(&file).map_err(describe)?.is_file() {
        return Err(format!("Voice API key file is not a regular file: {path}"));
    }
    let secret = fs::read_to_string(file).map_err(describe)?;
    let secret = secret.trim();
    if secret.is_empty() {
        return Err(format!("Voice API key file is empty: {path}"));
    }
    Ok(secret.to_owned())
}

/// Stores a key. Returns `keyring: true` on Secret Service success, otherwise
/// a 0600 file reference. A `{file:PATH}` reference is only checked and
/// returned, without reading the file. Errors never include the secret.
pub fn save(provider_id: &str, secret: &str, key_root: Option<&Path>) -> Result<SavedKey, String> {
    if secret.is_empty() {
        return Err("the API key is empty".into());
    }
    if let Some(path) = file_reference(secret) {
        resolve_reference(path, std::env::home_dir().as_deref())?;
        return Ok(SavedKey {
            keyring: false,
            key_file: Some(PathBuf::from(secret.trim())),
        });
    }
    let entry = keyring::Entry::new(VOICE_KEY_SERVICE, provider_id);
    let keyring_error = match entry {
        Ok(entry) => match entry.set_password(secret) {
            Ok(()) => {
                if let Some(root) = key_root {
                    let stale = key_file_path(root, provider_id);
                    if stale.exists() {
                        let _ = fs::remove_file(stale);
                    }
                }
                return Ok(SavedKey {
                    keyring: true,
                    key_file: None,
                });
            }
            Err(error) => error.to_string(),
        },
        Err(error) => error.to_string(),
    };
    let Some(root) = key_root else {
        return Err(format!(
            "the Secret Service is unavailable ({keyring_error}) and this profile has no directory for a key file"
        ));
    };
    write_private(root, provider_id, secret)
        .map_err(|error| format!("{error}; the Secret Service was unavailable ({keyring_error})"))
}

fn write_private(root: &Path, provider_id: &str, secret: &str) -> Result<SavedKey, String> {
    create_private_dir(root)
        .map_err(|error| format!("could not create {}: {error}", root.display()))?;
    let path = key_file_path(root, provider_id);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    file.write_all(secret.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    set_private(&path).map_err(|error| format!("could not secure {}: {error}", path.display()))?;
    Ok(SavedKey {
        keyring: false,
        key_file: Some(path),
    })
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let existed = path.exists();
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = existed;
    Ok(())
}

fn set_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Loads a configured API key. `Ok(None)` means the provider has no key, which
/// is valid for local OpenAI-compatible servers.
pub fn load(
    provider_id: &str,
    key_file: Option<&str>,
    keyring: bool,
) -> Result<Option<String>, String> {
    if let Some(path) = key_file.and_then(file_reference) {
        return read_reference(path, std::env::home_dir().as_deref()).map(Some);
    }
    if let Some(path) = key_file {
        let path = Path::new(path);
        let secret = fs::read_to_string(path)
            .map_err(|error| format!("could not read the voice API key file: {error}"))?;
        let secret = secret.trim_end_matches(['\r', '\n']).to_owned();
        return if secret.is_empty() {
            Err(
                "the voice API key file is empty; save the key again in Settings → Voice input"
                    .into(),
            )
        } else {
            Ok(Some(secret))
        };
    }
    if !keyring {
        return Ok(None);
    }
    let entry = keyring::Entry::new(VOICE_KEY_SERVICE, provider_id)
        .map_err(|error| format!("the Secret Service is unavailable: {error}"))?;
    match entry.get_password() {
        Ok(secret) if !secret.is_empty() => Ok(Some(secret)),
        Ok(_) => Err(
            "the voice API key in the Secret Service is empty; save the key again in Settings → Voice input"
                .into(),
        ),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(format!("could not read the voice API key: {error}")),
    }
}

/// Removes the Secret Service entry and the fallback file, ignoring missing
/// entries. Used when a provider is deleted.
pub fn delete(provider_id: &str, key_root: Option<&Path>) {
    if let Ok(entry) = keyring::Entry::new(VOICE_KEY_SERVICE, provider_id) {
        let _ = entry.delete_credential();
    }
    if let Some(root) = key_root {
        let _ = fs::remove_file(key_file_path(root, provider_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// `delete` reaches the real Secret Service. The app only creates
    /// `voice-<number>` ids, so this one never names a user's key.
    const TEST_ID: &str = "akerflux-unit-test-only";

    fn scratch() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/voice/unit");
        fs::create_dir_all(&root).expect("voice test root");
        tempfile::Builder::new()
            .prefix("keys-")
            .tempdir_in(root)
            .expect("temporary key root")
    }

    #[test]
    fn fallback_key_files_are_private_and_never_returned_by_settings() {
        let root = scratch();
        let saved = write_private(root.path(), TEST_ID, "sk-test-secret").unwrap();
        assert!(!saved.keyring);
        let path = saved.key_file.clone().expect("key file");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "sk-test-secret\n",
            "stored key"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let loaded = load(TEST_ID, Some(path.to_string_lossy().as_ref()), false).unwrap();
        assert_eq!(loaded.as_deref(), Some("sk-test-secret"));
        assert_eq!(load(TEST_ID, None, false).unwrap(), None);

        delete(TEST_ID, Some(root.path()));
        assert!(!path.exists());
    }

    #[test]
    fn only_the_exact_form_is_a_file_reference() {
        assert_eq!(file_reference("{file:~/key/openai}"), Some("~/key/openai"));
        assert_eq!(file_reference("  {file: /key/a b }\n"), Some("/key/a b"));
        assert_eq!(file_reference("{file:}"), Some(""));
        for literal in [
            "sk-test-secret",
            "{file:~/key",
            "file:~/key}",
            "{~/key}",
            "{ file:~/key}",
            "{FILE:~/key}",
            "sk-{file:~/key}",
            "{file:~/key} x",
            "",
        ] {
            assert_eq!(file_reference(literal), None, "{literal:?}");
        }
    }

    #[test]
    fn reference_paths_expand_home_and_reject_relative_paths() {
        let home = Path::new("/home/user");
        assert_eq!(
            resolve_reference("~/key/openai", Some(home)).unwrap(),
            Path::new("/home/user/key/openai")
        );
        assert_eq!(
            resolve_reference("~//key", Some(home)).unwrap(),
            Path::new("/home/user/key")
        );
        assert_eq!(
            resolve_reference("/key/~/openai", None).unwrap(),
            Path::new("/key/~/openai")
        );
        assert!(resolve_reference("~/key", None).is_err());
        for path in ["", "sk-typed-by-mistake", "./key", "../key", "~", "~user/key"] {
            let error = resolve_reference(path, Some(home)).unwrap_err();
            assert!(error.contains("absolute path"), "{path:?}: {error}");
            assert!(!error.contains("sk-typed-by-mistake"), "{error}");
        }
    }

    #[test]
    fn references_are_saved_as_text_and_read_at_use_time() {
        let root = scratch();
        let file = root.path().join("openai");
        let reference = format!("{{file:{}}}", file.display());

        let saved = save(TEST_ID, &format!(" {reference} "), Some(root.path())).unwrap();
        assert!(!saved.keyring);
        assert_eq!(saved.key_file_string().as_deref(), Some(reference.as_str()));
        assert_eq!(
            fs::read_dir(root.path()).unwrap().count(),
            0,
            "nothing is written for a reference"
        );
        assert!(save(TEST_ID, "{file:key/openai}", Some(root.path())).is_err());

        // `keyring: true` must not matter: a reference has no fallback.
        let error = load(TEST_ID, Some(&reference), true).unwrap_err();
        assert!(error.contains("not found"), "{error}");

        fs::write(&file, " \n\n").unwrap();
        let error = load(TEST_ID, Some(&reference), true).unwrap_err();
        assert!(error.contains("is empty"), "{error}");

        for secret in ["sk-first", "sk-second"] {
            fs::write(&file, format!("  {secret} \r\n")).unwrap();
            assert_eq!(
                load(TEST_ID, Some(&reference), true).unwrap().as_deref(),
                Some(secret)
            );
        }
        assert_eq!(
            read_reference("~/openai", Some(root.path())).unwrap(),
            "sk-second"
        );

        let directory = format!("{{file:{}}}", root.path().display());
        let error = load(TEST_ID, Some(&directory), true).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");

        fs::write(&file, b"sk-secret\xff").unwrap();
        let error = load(TEST_ID, Some(&reference), true).unwrap_err();
        assert!(error.contains("Could not read"), "{error}");
        assert!(!error.contains("sk-secret"), "{error}");
    }

    #[test]
    fn unsafe_provider_ids_cannot_escape_the_key_directory() {
        assert_eq!(safe_id("../evil/id"), "___evil_id");
        assert_eq!(
            key_file_path(Path::new("/keys"), "../evil"),
            Path::new("/keys/___evil.key")
        );
    }
}

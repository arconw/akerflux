//! Staging, archive extraction, path validation and digests for plugin packages.
//!
//! Packages are always staged into an owned directory and validated there
//! before the registry points at them. Archives are treated as untrusted input:
//! absolute paths, parent components, links and oversized entries are rejected.

use super::hash::Sha256;
use super::manifest::Manifest;
use super::registry::SourceRecord;
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const MAX_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_PACKAGE_ENTRIES: usize = 2048;
const MAX_PATH_BYTES: usize = 1024;

/// A staged package directory that is removed unless it is committed.
pub struct StagedPackage {
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub digest: String,
    pub source: SourceRecord,
    keep: bool,
}

impl StagedPackage {
    /// Moves the validated staging directory to its final location. The parent
    /// must already exist and the destination must not.
    pub fn commit(mut self, destination: &Path) -> Result<PathBuf, String> {
        if destination.exists() {
            return Err(format!(
                "package directory {} already exists",
                destination.display()
            ));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        fs::rename(&self.dir, destination).map_err(|error| {
            format!(
                "could not move the staged package to {}: {error}",
                destination.display()
            )
        })?;
        self.keep = true;
        Ok(destination.to_path_buf())
    }
}

impl Drop for StagedPackage {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Removes the staging directory on any early return until the package has
/// been fully validated.
struct StagingCleanup {
    dir: PathBuf,
    keep: bool,
}

impl StagingCleanup {
    fn new(dir: PathBuf) -> Self {
        Self { dir, keep: false }
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Stages a directory or `.tar.gz` archive under `work_parent`, validates its
/// manifest and verifies an optional locally supplied SHA-256 digest.
pub fn stage(
    source: &Path,
    work_parent: &Path,
    expected_digest: Option<&str>,
) -> Result<StagedPackage, String> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    if metadata.file_type().is_symlink() {
        return Err("package sources must not be symbolic links".into());
    }
    fs::create_dir_all(work_parent)
        .map_err(|error| format!("could not create {}: {error}", work_parent.display()))?;
    let dir = unique_staging_dir(work_parent)?;
    let mut cleanup = StagingCleanup::new(dir.clone());
    let (kind, digest) = if metadata.is_dir() {
        copy_tree(source, &dir)?;
        ("directory", directory_digest(&dir)?)
    } else if metadata.is_file() {
        if metadata.len() > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "package archive exceeds the {MAX_ARCHIVE_BYTES} byte limit"
            ));
        }
        extract_archive(source, &dir)?;
        ("archive", sha256_file(source)?)
    } else {
        return Err("package source must be a directory or a .tar.gz archive".into());
    };
    if let Some(expected) = expected_digest {
        let expected = normalize_digest(expected)?;
        if expected != digest {
            return Err(format!(
                "package digest mismatch: expected {expected}, got {digest}"
            ));
        }
    }
    let manifest = Manifest::load(&dir)?;
    let path = fs::canonicalize(source)
        .ok()
        .map(|path| path.display().to_string());
    cleanup.keep();
    Ok(StagedPackage {
        dir,
        manifest,
        digest: format!("sha256:{digest}"),
        source: SourceRecord {
            kind: kind.to_owned(),
            path,
            digest: Some(format!("sha256:{digest}")),
        },
        keep: false,
    })
}

pub fn directory_digest(directory: &Path) -> Result<String, String> {
    let files = collect_files(directory)?;
    let mut hasher = Sha256::new();
    for relative in files {
        let path = directory.join(&relative);
        let bytes = fs::read(&path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        hasher.update(relative.as_bytes());
        hasher.update(&[0]);
        hasher.update(&(bytes.len() as u64).to_be_bytes());
        hasher.update(&bytes);
    }
    Ok(super::hash::to_hex(&hasher.finish()))
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(super::hash::to_hex(&hasher.finish()))
}

fn unique_staging_dir(parent: &Path) -> Result<PathBuf, String> {
    let token = super::super::api::grants::random_token(8, "plugin staging directory")
        .map_err(|error| format!("could not allocate a staging name: {error}"))?;
    let dir = parent.join(format!("stage-{token}"));
    fs::create_dir(&dir).map_err(|error| {
        format!(
            "could not create staging directory {}: {error}",
            dir.display()
        )
    })?;
    Ok(dir)
}

fn normalize_digest(value: &str) -> Result<String, String> {
    let value = value
        .strip_prefix("sha256:")
        .unwrap_or(value)
        .trim()
        .to_ascii_lowercase();
    if value.len() != 64 || !value.chars().all(|character| character.is_ascii_hexdigit()) {
        return Err("digest must be a 64 character SHA-256 hex value".into());
    }
    Ok(value)
}

fn collect_files(directory: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    let mut entries = 0usize;
    collect_files_inner(directory, directory, &mut files, &mut entries)?;
    files.sort();
    Ok(files)
}

fn collect_files_inner(
    root: &Path,
    directory: &Path,
    files: &mut Vec<String>,
    entries: &mut usize,
) -> Result<(), String> {
    let reader = fs::read_dir(directory)
        .map_err(|error| format!("could not read {}: {error}", directory.display()))?;
    for entry in reader {
        let entry = entry.map_err(|error| format!("could not read a package entry: {error}"))?;
        *entries += 1;
        if *entries > MAX_PACKAGE_ENTRIES {
            return Err(format!(
                "package exceeds the {MAX_PACKAGE_ENTRIES} entry limit"
            ));
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "package entry {} is a symbolic link",
                path.display()
            ));
        }
        if metadata.is_dir() {
            collect_files_inner(root, &path, files, entries)?;
        } else if metadata.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(|_| "package path escaped its root".to_owned())?;
            let relative = relative
                .to_str()
                .ok_or_else(|| "package paths must be valid UTF-8".to_owned())?;
            if relative.len() > MAX_PATH_BYTES {
                return Err("package path is too long".into());
            }
            files.push(relative.replace('\\', "/"));
        } else {
            return Err(format!(
                "package entry {} is not a regular file or directory",
                path.display()
            ));
        }
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    copy_tree_inner(source, destination, &mut files, &mut bytes)
}

fn copy_tree_inner(
    source: &Path,
    destination: &Path,
    files: &mut usize,
    bytes: &mut u64,
) -> Result<(), String> {
    let reader = fs::read_dir(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    for entry in reader {
        let entry = entry.map_err(|error| format!("could not read a package entry: {error}"))?;
        *files += 1;
        if *files > MAX_PACKAGE_ENTRIES {
            return Err(format!(
                "package exceeds the {MAX_PACKAGE_ENTRIES} entry limit"
            ));
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "package entry {} is a symbolic link",
                path.display()
            ));
        }
        let target = destination.join(entry.file_name());
        if metadata.is_dir() {
            fs::create_dir(&target)
                .map_err(|error| format!("could not create {}: {error}", target.display()))?;
            copy_tree_inner(&path, &target, files, bytes)?;
        } else if metadata.is_file() {
            *bytes = bytes.saturating_add(metadata.len());
            if *bytes > MAX_PACKAGE_BYTES {
                return Err(format!(
                    "package exceeds the {MAX_PACKAGE_BYTES} byte limit"
                ));
            }
            fs::copy(&path, &target)
                .map_err(|error| format!("could not copy {}: {error}", path.display()))?;
        } else {
            return Err(format!(
                "package entry {} is not a regular file or directory",
                path.display()
            ));
        }
    }
    Ok(())
}

fn extract_archive(source: &Path, destination: &Path) -> Result<(), String> {
    let file = File::open(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let mut entries = 0usize;
    let mut bytes = 0u64;
    let mut seen = std::collections::BTreeSet::new();
    let items = archive
        .entries()
        .map_err(|error| format!("could not read the package archive: {error}"))?;
    for item in items {
        let mut entry =
            item.map_err(|error| format!("could not read a package archive entry: {error}"))?;
        entries += 1;
        if entries > MAX_PACKAGE_ENTRIES {
            return Err(format!(
                "package exceeds the {MAX_PACKAGE_ENTRIES} entry limit"
            ));
        }
        let header = entry.header();
        let entry_type = header.entry_type();
        let path = entry
            .path()
            .map_err(|error| format!("invalid package archive path: {error}"))?
            .into_owned();
        let relative = safe_archive_path(&path)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        if !seen.insert(relative.clone()) {
            return Err(format!(
                "package archive contains duplicate path {}",
                relative.display()
            ));
        }
        let target = destination.join(&relative);
        if entry_type.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|error| format!("could not create {}: {error}", target.display()))?;
            continue;
        }
        if !entry_type.is_file() {
            return Err(format!(
                "package archive entry {} is not a regular file or directory",
                relative.display()
            ));
        }
        let size = header
            .size()
            .map_err(|error| format!("invalid package archive entry size: {error}"))?;
        let mode = header.mode().unwrap_or(0o644);
        bytes = bytes.saturating_add(size);
        if bytes > MAX_PACKAGE_BYTES {
            return Err(format!(
                "package exceeds the {MAX_PACKAGE_BYTES} byte limit"
            ));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        let mut output = File::create(&target)
            .map_err(|error| format!("could not create {}: {error}", target.display()))?;
        let copied = io::copy(&mut entry, &mut output)
            .map_err(|error| format!("could not extract {}: {error}", target.display()))?;
        if copied != size {
            return Err(format!(
                "package archive entry {} changed while extracting",
                relative.display()
            ));
        }
        output
            .flush()
            .map_err(|error| format!("could not write {}: {error}", target.display()))?;
        apply_mode(&target, mode)?;
    }
    Ok(())
}

fn safe_archive_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Err(format!(
            "package archive contains an absolute path: {}",
            path.display()
        ));
    }
    if path.to_string_lossy().len() > MAX_PATH_BYTES {
        return Err("package archive path is too long".into());
    }
    let mut safe = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => safe.push(part),
            std::path::Component::CurDir => {}
            _ => {
                return Err(format!(
                    "package archive path escapes its root: {}",
                    path.display()
                ));
            }
        }
    }
    Ok(safe)
}

fn apply_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))
            .map_err(|error| format!("could not set permissions on {}: {error}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

/// Removes `directory` only when it is inside `root`.
pub fn remove_package_dir(root: &Path, directory: &Path) -> Result<(), String> {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let target = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    if !target.starts_with(&root) || target == root {
        return Err("refusing to remove a directory outside the plugin root".into());
    }
    fs::remove_dir_all(&target)
        .map_err(|error| format!("could not remove {}: {error}", target.display()))
}

/// The destination directory for one installed version.
#[must_use]
pub fn version_dir(root: &Path, id: &str, version: &str) -> PathBuf {
    root.join("packages").join(id).join(version)
}

/// Reads a manifest from an installed directory without staging it.
pub fn inspect_directory(directory: &Path) -> Result<(Manifest, String), String> {
    let manifest = Manifest::load(directory)?;
    let digest = directory_digest(directory)?;
    Ok((manifest, format!("sha256:{digest}")))
}

#[must_use]
pub fn is_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::manifest::MANIFEST_FILE;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use serde_json::json;

    fn root() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/10-plugin-runtime/unit");
        fs::create_dir_all(&root).expect("test root");
        tempfile::Builder::new()
            .prefix("package-")
            .tempdir_in(root)
            .expect("temp package root")
    }

    fn write_manifest(dir: &Path, id: &str, version: &str) {
        fs::write(
            dir.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&json!({
                "manifest_version": 1,
                "id": id,
                "name": "Fixture",
                "version": version,
                "entry": { "command": "/bin/true" }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn directory_stage_verifies_digest_and_rejects_tampering() {
        let root = root();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        write_manifest(&source, "dev.example.one", "1.0.0");
        let digest = directory_digest(&source).unwrap();
        let staged = stage(&source, &root.path().join("work"), Some(&digest)).expect("stage");
        assert_eq!(staged.manifest.id, "dev.example.one");
        drop(staged);
        let error = stage(&source, &root.path().join("work"), Some(&"0".repeat(64)))
            .err()
            .expect("bad digest");
        assert!(error.contains("digest mismatch"), "{error}");
    }

    #[test]
    fn archive_with_parent_path_is_rejected() {
        let error = safe_archive_path(Path::new("../escape.txt")).expect_err("traversal");
        assert!(error.contains("escapes"), "{error}");
        let error = safe_archive_path(Path::new("/absolute")).expect_err("absolute");
        assert!(error.contains("absolute"), "{error}");
    }

    #[test]
    fn archive_stage_extracts_manifest() {
        let root = root();
        let archive = root.path().join("good.tar.gz");
        let encoder = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let body = serde_json::to_vec(&json!({
            "manifest_version": 1,
            "id": "dev.example.archive",
            "name": "Archive",
            "version": "1.0.0",
            "entry": { "command": "/bin/true" }
        }))
        .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, MANIFEST_FILE, body.as_slice())
            .unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();
        let digest = sha256_file(&archive).unwrap();
        let staged = stage(&archive, &root.path().join("work"), Some(&digest)).expect("stage");
        assert_eq!(staged.manifest.id, "dev.example.archive");
    }

    #[test]
    fn symlink_source_entries_are_rejected() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let root = root();
            let source = root.path().join("source");
            fs::create_dir(&source).unwrap();
            write_manifest(&source, "dev.example.link", "1.0.0");
            symlink("/etc/passwd", source.join("link")).unwrap();
            let work = root.path().join("work");
            let error = stage(&source, &work, None).err().expect("symlink rejected");
            assert!(error.contains("symbolic link"), "{error}");
            assert!(
                fs::read_dir(&work).is_ok_and(|mut entries| entries.next().is_none()),
                "rejected staging directories are cleaned up"
            );
        }
    }

    #[test]
    fn archive_entry_limit_is_enforced() {
        let root = root();
        let archive = root.path().join("many.tar.gz");
        let encoder = GzEncoder::new(File::create(&archive).unwrap(), Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for index in 0..=MAX_PACKAGE_ENTRIES {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("file-{index}"), &[][..])
                .unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();
        let work = root.path().join("work");
        let error = stage(&archive, &work, None).err().expect("entry limit");
        assert!(error.contains("entry limit"), "{error}");
        assert!(
            fs::read_dir(&work).is_ok_and(|mut entries| entries.next().is_none()),
            "rejected staging directories are cleaned up"
        );
    }

    #[test]
    fn archive_is_detected_by_name() {
        assert!(is_archive(Path::new("plugin.tar.gz")));
        assert!(is_archive(Path::new("plugin.TGZ")));
        assert!(!is_archive(Path::new("plugin.zip")));
    }
}

//! Bounded, traversal-safe extraction for managed artifacts.
//!
//! Managed archives are untrusted input even when their digest matches. Only
//! regular files, directories and relative in-tree links are accepted.

use super::catalog::ArchiveFormat;
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_entries: usize,
    pub max_bytes: u64,
    pub max_path_bytes: usize,
}

pub const MANAGED_LIMITS: Limits = Limits {
    max_entries: 50_000,
    max_bytes: 2 * 1024 * 1024 * 1024,
    max_path_bytes: 4096,
};

pub fn extract(
    source: &Path,
    destination: &Path,
    format: ArchiveFormat,
    strip_components: usize,
    limits: Limits,
    cancel: &AtomicBool,
) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| {
        format!(
            "could not create the extraction directory {}: {error}",
            destination.display()
        )
    })?;
    match format {
        ArchiveFormat::TarGz => {
            extract_tar_gz(source, destination, strip_components, limits, cancel)
        }
        ArchiveFormat::Zip => extract_zip(source, destination, strip_components, limits, cancel),
    }
}

fn extract_tar_gz(
    source: &Path,
    destination: &Path,
    strip_components: usize,
    limits: Limits,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file = File::open(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    let mut entries = 0usize;
    let mut bytes = 0u64;
    let mut seen = std::collections::BTreeSet::new();
    for item in archive
        .entries()
        .map_err(|error| format!("could not read the archive: {error}"))?
    {
        if cancel.load(Ordering::SeqCst) {
            return Err("installation cancelled".into());
        }
        let mut entry =
            item.map_err(|error| format!("could not read an archive entry: {error}"))?;
        entries += 1;
        if entries > limits.max_entries {
            return Err(format!(
                "archive exceeds the {} entry limit",
                limits.max_entries
            ));
        }
        let entry_type = entry.header().entry_type();
        let path = entry
            .path()
            .map_err(|error| format!("invalid archive path: {error}"))?
            .into_owned();
        let relative = safe_path(&path, strip_components, limits.max_path_bytes)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = destination.join(&relative);
        if entry_type.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|error| format!("could not create {}: {error}", target.display()))?;
            continue;
        }
        if entry_type.is_symlink() {
            if !seen.insert(relative.clone()) {
                return Err(format!(
                    "archive contains duplicate path {}",
                    relative.display()
                ));
            }
            let link = entry
                .link_name()
                .map_err(|error| format!("invalid archive link: {error}"))?
                .ok_or_else(|| "archive link has no target".to_owned())?
                .into_owned();
            create_link(&target, &link, &relative)?;
            continue;
        }
        if !entry_type.is_file() {
            return Err(format!(
                "archive entry {} is not a regular file, directory or link",
                relative.display()
            ));
        }
        if !seen.insert(relative.clone()) {
            return Err(format!(
                "archive contains duplicate path {}",
                relative.display()
            ));
        }
        let size = entry
            .header()
            .size()
            .map_err(|error| format!("invalid archive entry size: {error}"))?;
        bytes = bytes.saturating_add(size);
        if bytes > limits.max_bytes {
            return Err(format!(
                "archive exceeds the {} byte extracted limit",
                limits.max_bytes
            ));
        }
        let mode = entry.header().mode().unwrap_or(0o644);
        write_entry(&mut entry, &target, size, mode)?;
    }
    Ok(())
}

fn extract_zip(
    source: &Path,
    destination: &Path,
    strip_components: usize,
    limits: Limits,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file = File::open(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| format!("could not read the zip archive: {error}"))?;
    let mut entries = 0usize;
    let mut bytes = 0u64;
    let mut seen = std::collections::BTreeSet::new();
    for index in 0..archive.len() {
        if cancel.load(Ordering::SeqCst) {
            return Err("installation cancelled".into());
        }
        entries += 1;
        if entries > limits.max_entries {
            return Err(format!(
                "archive exceeds the {} entry limit",
                limits.max_entries
            ));
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("could not read a zip entry: {error}"))?;
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| format!("zip archive path escapes its root: {}", entry.name()))?;
        let relative = safe_path(&enclosed, strip_components, limits.max_path_bytes)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = destination.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|error| format!("could not create {}: {error}", target.display()))?;
            continue;
        }
        let mode = entry.unix_mode().unwrap_or(0o644);
        if mode & 0o170000 == 0o120000 {
            return Err(format!(
                "zip archive entry {} is a symbolic link",
                relative.display()
            ));
        }
        if !seen.insert(relative.clone()) {
            return Err(format!(
                "zip archive contains duplicate path {}",
                relative.display()
            ));
        }
        let size = entry.size();
        bytes = bytes.saturating_add(size);
        if bytes > limits.max_bytes {
            return Err(format!(
                "archive exceeds the {} byte extracted limit",
                limits.max_bytes
            ));
        }
        write_entry(&mut entry, &target, size, mode)?;
    }
    Ok(())
}

fn write_entry(reader: &mut impl Read, target: &Path, size: u64, mode: u32) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let mut output = File::create(target)
        .map_err(|error| format!("could not create {}: {error}", target.display()))?;
    let mut limited = reader.take(size.saturating_add(1));
    let copied = io::copy(&mut limited, &mut output)
        .map_err(|error| format!("could not extract {}: {error}", target.display()))?;
    if copied != size {
        return Err(format!(
            "archive entry {} changed while extracting",
            target.display()
        ));
    }
    output
        .flush()
        .map_err(|error| format!("could not write {}: {error}", target.display()))?;
    apply_mode(target, mode)
}

fn safe_path(
    path: &Path,
    strip_components: usize,
    max_path_bytes: usize,
) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Err(format!(
            "archive contains an absolute path: {}",
            path.display()
        ));
    }
    if path.to_string_lossy().len() > max_path_bytes {
        return Err("archive path is too long".into());
    }
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => components.push(part.to_os_string()),
            Component::CurDir => {}
            _ => {
                return Err(format!("archive path escapes its root: {}", path.display()));
            }
        }
    }
    if strip_components > components.len() {
        return Ok(PathBuf::new());
    }
    Ok(components
        .into_iter()
        .skip(strip_components)
        .collect::<PathBuf>())
}

fn create_link(target: &Path, link: &Path, relative: &Path) -> Result<(), String> {
    if link.is_absolute() {
        return Err(format!(
            "archive link {} has an absolute target",
            relative.display()
        ));
    }
    if !link_stays_inside(relative, link) {
        return Err(format!(
            "archive link {} escapes its root",
            relative.display()
        ));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(link, target)
            .map_err(|error| format!("could not create link {}: {error}", target.display()))
    }
    #[cfg(not(unix))]
    {
        // Windows archives in the catalog do not contain links.
        let _ = (target, link);
        Ok(())
    }
}

fn link_stays_inside(relative: &Path, link: &Path) -> bool {
    let mut stack: Vec<std::ffi::OsString> = relative
        .parent()
        .map(|parent| {
            parent
                .components()
                .filter_map(|component| match component {
                    Component::Normal(part) => Some(part.to_os_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    for component in link.components() {
        match component {
            Component::Normal(part) => stack.push(part.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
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

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::sync::atomic::AtomicBool;

    fn scratch() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/13-managed-connections/unit");
        fs::create_dir_all(&root).expect("test root");
        tempfile::Builder::new()
            .prefix("archive-")
            .tempdir_in(root)
            .expect("temporary archive root")
    }

    fn tar_archive(path: &Path, entries: &[(&str, &[u8])]) {
        let encoder = GzEncoder::new(File::create(path).unwrap(), Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, body) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, *body).unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();
    }

    #[test]
    fn tar_extraction_strips_components_and_keeps_modes() {
        let root = scratch();
        let archive = root.path().join("fixture.tar.gz");
        tar_archive(&archive, &[("package/bin/agent", b"#!/bin/sh\n")]);
        let destination = root.path().join("out");
        extract(
            &archive,
            &destination,
            ArchiveFormat::TarGz,
            1,
            MANAGED_LIMITS,
            &AtomicBool::new(false),
        )
        .expect("extract");
        let agent = destination.join("bin/agent");
        assert_eq!(fs::read(&agent).unwrap(), b"#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&agent).unwrap().permissions().mode() & 0o111,
                0
            );
        }
    }

    #[test]
    fn traversal_and_duplicate_entries_are_rejected() {
        let error = safe_path(Path::new("../escape"), 0, MANAGED_LIMITS.max_path_bytes)
            .expect_err("traversal");
        assert!(error.contains("escapes"), "{error}");
        let error = safe_path(Path::new("/absolute"), 0, MANAGED_LIMITS.max_path_bytes)
            .expect_err("absolute");
        assert!(error.contains("absolute"), "{error}");

        let root = scratch();
        let archive = root.path().join("dup.tar.gz");
        tar_archive(&archive, &[("same", b"a"), ("same", b"b")]);
        let error = extract(
            &archive,
            &root.path().join("dup"),
            ArchiveFormat::TarGz,
            0,
            MANAGED_LIMITS,
            &AtomicBool::new(false),
        )
        .expect_err("duplicate");
        assert!(error.contains("duplicate"), "{error}");
    }

    #[test]
    fn cancellation_stops_extraction() {
        let root = scratch();
        let archive = root.path().join("fixture.tar.gz");
        tar_archive(&archive, &[("agent", b"x")]);
        let cancel = AtomicBool::new(true);
        let error = extract(
            &archive,
            &root.path().join("out"),
            ArchiveFormat::TarGz,
            0,
            MANAGED_LIMITS,
            &cancel,
        )
        .expect_err("cancelled");
        assert!(error.contains("cancelled"), "{error}");
    }

    #[test]
    fn safe_links_stay_inside_and_escaping_links_do_not() {
        assert!(link_stays_inside(
            Path::new("bin/npm"),
            Path::new("../lib/node_modules/npm/bin/npm-cli.js")
        ));
        assert!(!link_stays_inside(
            Path::new("bin/agent"),
            Path::new("../../etc/passwd")
        ));
        assert!(!link_stays_inside(
            Path::new("bin/agent"),
            Path::new("/etc/passwd")
        ));
    }
}

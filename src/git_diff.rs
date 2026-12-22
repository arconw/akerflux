//! Read-only Git status and diff projection for an explicit workspace.
//!
//! Every Git call uses an argument vector with `git -C <workspace>`, never a
//! shell. Diffs disable external helpers and text conversion, and only
//! read-only plumbing is used. Results are bounded so a pathological working
//! tree cannot exhaust memory or freeze the caller.

use serde::Serialize;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;

/// Maximum changed files reported for one workspace.
pub const MAX_FILES: usize = 200;
/// Maximum bytes retained from one Git diff invocation.
pub const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;
/// Maximum display lines retained for one workspace.
pub const MAX_LINES: usize = 20_000;
/// Maximum bytes read from one untracked or added file.
pub const MAX_FILE_BYTES: u64 = 512 * 1024;

/// One line in a projected file diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Context,
    Added,
    Removed,
    Hunk,
}

/// One displayable diff line. Line numbers are one-based and absent for hunk
/// headers and synthetic notes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub text: String,
}

/// One changed file. `body` is the exact text joined by newlines so selection
/// byte offsets and line references refer to the displayed snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiffFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<DiffLine>,
    pub body: String,
    pub binary: bool,
    pub truncated: bool,
}

/// A workspace branch and its working-tree changes relative to HEAD.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WorkspaceDiff {
    pub branch: String,
    pub files: Vec<DiffFile>,
    pub error: Option<String>,
    pub truncated: bool,
}

impl WorkspaceDiff {
    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            error: Some(message.into()),
            ..Self::default()
        }
    }
}

/// Reads the branch and working-tree changes for `workspace`.
///
/// The function is blocking and performs no writes. Callers run it off the UI
/// thread and discard stale results by workspace and request generation.
#[must_use]
pub fn read(workspace: &Path) -> WorkspaceDiff {
    read_with(workspace, true)
}

/// Reads the branch and the names of changed files without their contents.
#[must_use]
pub fn read_summary(workspace: &Path) -> WorkspaceDiff {
    read_with(workspace, false)
}

fn read_with(workspace: &Path, contents: bool) -> WorkspaceDiff {
    if !workspace.is_absolute() {
        return WorkspaceDiff::unavailable("Workspace must be an absolute path");
    }
    let inside = match run(workspace, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim() == "true"
        }
        Ok(_) => false,
        Err(error) => return WorkspaceDiff::unavailable(error),
    };
    if !inside {
        return WorkspaceDiff::unavailable("Not a Git work tree");
    }
    let root = match run(workspace, &["rev-parse", "--show-toplevel"]) {
        Ok(output) if output.status.success() => match output_path(&output.stdout) {
            Some(root) if root.is_absolute() => root,
            _ => return WorkspaceDiff::unavailable("The Git work tree root is unavailable"),
        },
        Ok(_) => return WorkspaceDiff::unavailable("The Git work tree root is unavailable"),
        Err(error) => return WorkspaceDiff::unavailable(error),
    };

    let head =
        run(&root, &["rev-parse", "--verify", "HEAD"]).is_ok_and(|output| output.status.success());
    let branch = branch(&root, head);
    let (entries, truncated_status) = match status(&root) {
        Ok(entries) => entries,
        Err(error) => {
            return WorkspaceDiff {
                branch,
                ..WorkspaceDiff::unavailable(error)
            };
        }
    };
    let truncated_entries = entries.len() > MAX_FILES;
    let mut diff = WorkspaceDiff {
        branch,
        truncated: truncated_entries || truncated_status,
        ..WorkspaceDiff::default()
    };
    let mut remaining_lines = MAX_LINES;
    let mut remaining_bytes = MAX_DIFF_BYTES;
    for entry in entries.into_iter().take(MAX_FILES) {
        if !contents {
            diff.files.push(DiffFile {
                path: display_path(&entry.path),
                added: 0,
                removed: 0,
                lines: Vec::new(),
                body: String::new(),
                binary: false,
                truncated: false,
            });
            continue;
        }
        let Some(file) = file_diff(&root, &entry, head, remaining_lines, remaining_bytes) else {
            continue;
        };
        diff.truncated |= file.truncated;
        remaining_lines = remaining_lines.saturating_sub(file.lines.len());
        remaining_bytes = remaining_bytes.saturating_sub(file.body.len());
        diff.files.push(file);
        if remaining_lines == 0 || remaining_bytes == 0 {
            diff.truncated = true;
            break;
        }
    }
    diff
}

fn branch(workspace: &Path, head: bool) -> String {
    if let Ok(output) = run(workspace, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !name.is_empty() {
            return if head {
                name
            } else {
                format!("{name} (unborn)")
            };
        }
    }
    if let Ok(output) = run(workspace, &["rev-parse", "--short", "HEAD"])
        && output.status.success()
    {
        let hash = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !hash.is_empty() {
            return format!("detached @ {hash}");
        }
    }
    "no branch".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusEntry {
    pub path: Vec<u8>,
    pub original: Option<Vec<u8>>,
    pub index: u8,
    pub worktree: u8,
    pub untracked: bool,
}

pub(crate) fn status(root: &Path) -> Result<(Vec<StatusEntry>, bool), String> {
    let args = vec![
        OsString::from("-C"),
        root.as_os_str().to_owned(),
        OsString::from("status"),
        OsString::from("--porcelain=v2"),
        OsString::from("-z"),
        OsString::from("--untracked-files=all"),
        OsString::from("--ignored=no"),
    ];
    let (mut bytes, cut_off) = run_bounded(&args, MAX_DIFF_BYTES)?;
    if cut_off && let Some(last) = bytes.iter().rposition(|byte| *byte == 0) {
        bytes.truncate(last + 1);
    }
    Ok((parse_status(&bytes), cut_off))
}

fn parse_status(bytes: &[u8]) -> Vec<StatusEntry> {
    let mut entries = Vec::new();
    let mut records = bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        match record.first() {
            Some(b'1') => {
                if let (Some(xy), Some(path)) = (token(record, 1), rest_field(record, 9)) {
                    entries.push(StatusEntry {
                        path: path.to_vec(),
                        original: None,
                        index: xy.first().copied().unwrap_or(b'.'),
                        worktree: xy.get(1).copied().unwrap_or(b'.'),
                        untracked: false,
                    });
                }
            }
            Some(b'2') => {
                if let (Some(xy), Some(path)) = (token(record, 1), rest_field(record, 10)) {
                    entries.push(StatusEntry {
                        path: path.to_vec(),
                        original: records.next().map(<[u8]>::to_vec),
                        index: xy.first().copied().unwrap_or(b'.'),
                        worktree: xy.get(1).copied().unwrap_or(b'.'),
                        untracked: false,
                    });
                }
            }
            Some(b'u') => {
                if let (Some(xy), Some(path)) = (token(record, 1), rest_field(record, 11)) {
                    entries.push(StatusEntry {
                        path: path.to_vec(),
                        original: None,
                        index: xy.first().copied().unwrap_or(b'U'),
                        worktree: xy.get(1).copied().unwrap_or(b'U'),
                        untracked: false,
                    });
                }
            }
            Some(b'?') => {
                if let Some(path) = record.strip_prefix(b"? ") {
                    entries.push(StatusEntry {
                        path: path.to_vec(),
                        original: None,
                        index: b'?',
                        worktree: b'?',
                        untracked: true,
                    });
                }
            }
            _ => {}
        }
    }
    entries
}

fn token(record: &[u8], index: usize) -> Option<&[u8]> {
    record
        .split(|byte| *byte == b' ')
        .nth(index)
        .filter(|token| !token.is_empty())
}

fn rest_field(record: &[u8], count: usize) -> Option<&[u8]> {
    record
        .splitn(count, |byte| *byte == b' ')
        .nth(count - 1)
        .filter(|field| !field.is_empty())
}

fn file_diff(
    root: &Path,
    entry: &StatusEntry,
    head: bool,
    remaining_lines: usize,
    remaining_bytes: usize,
) -> Option<DiffFile> {
    let shown = display_path(&entry.path);
    let worktree = root.join(path_os(&entry.path));
    let renamed = entry
        .original
        .as_ref()
        .map(|original| display_path(original));
    if entry.untracked {
        return Some(untracked_diff(
            &worktree,
            shown,
            remaining_lines,
            remaining_bytes,
        ));
    }
    if !head && (!worktree.exists() || entry.worktree == b'D') {
        let mut args = vec![
            OsString::from("-C"),
            root.as_os_str().to_owned(),
            OsString::from("diff"),
            OsString::from("--no-ext-diff"),
            OsString::from("--no-color"),
            OsString::from("--no-textconv"),
            OsString::from("--unified=3"),
            OsString::from("--cached"),
            OsString::from("--"),
        ];
        args.push(literal_pathspec(&entry.path));
        return diff_for_paths(
            &args,
            shown,
            renamed.as_deref(),
            remaining_lines,
            remaining_bytes,
        );
    }
    if !head {
        return Some(untracked_diff(
            &worktree,
            shown,
            remaining_lines,
            remaining_bytes,
        ));
    }
    let mut args = vec![
        OsString::from("-C"),
        root.as_os_str().to_owned(),
        OsString::from("diff"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-color"),
        OsString::from("--no-textconv"),
        OsString::from("--find-renames"),
        OsString::from("--unified=3"),
        OsString::from("HEAD"),
        OsString::from("--"),
    ];
    if let Some(original) = &entry.original {
        args.push(literal_pathspec(original));
    }
    args.push(literal_pathspec(&entry.path));
    let file = diff_for_paths(
        &args,
        shown.clone(),
        renamed.as_deref(),
        remaining_lines,
        remaining_bytes,
    )?;
    if has_hunks(&file) || !matches!(entry.index, b'A' | b'D' | b'M' | b'R' | b'C' | b'T') {
        return Some(file);
    }
    // `git diff HEAD` compares HEAD with the worktree. A staged change that was
    // later reverted in the worktree would be invisible there, so fall back to
    // the index when the worktree comparison produced no hunk.
    let mut cached = vec![
        OsString::from("-C"),
        root.as_os_str().to_owned(),
        OsString::from("diff"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-color"),
        OsString::from("--no-textconv"),
        OsString::from("--find-renames"),
        OsString::from("--unified=3"),
        OsString::from("--cached"),
        OsString::from("HEAD"),
        OsString::from("--"),
    ];
    if let Some(original) = &entry.original {
        cached.push(literal_pathspec(original));
    }
    cached.push(literal_pathspec(&entry.path));
    let staged = diff_for_paths(
        &cached,
        shown,
        renamed.as_deref(),
        remaining_lines,
        remaining_bytes,
    );
    match staged {
        Some(staged) if has_hunks(&staged) => Some(staged),
        _ => Some(file),
    }
}

fn has_hunks(file: &DiffFile) -> bool {
    file.lines.iter().any(|line| {
        matches!(
            line.kind,
            LineKind::Hunk | LineKind::Added | LineKind::Removed
        )
    })
}

pub(crate) fn diff_for_paths(
    args: &[OsString],
    path: String,
    renamed: Option<&str>,
    remaining_lines: usize,
    remaining_bytes: usize,
) -> Option<DiffFile> {
    let (bytes, cut_off) = match run_diff(args) {
        Ok(result) => result,
        Err(error) => {
            return Some(note_file(path, error));
        }
    };
    let mut file = parse_diff(&bytes, path, renamed, remaining_lines, remaining_bytes);
    if cut_off {
        file.truncated = true;
        if !file.body.contains("[diff truncated]") {
            if !file.body.is_empty() {
                file.body.push('\n');
            }
            file.body.push_str("[diff truncated]");
            file.lines.push(DiffLine {
                kind: LineKind::Context,
                old_no: None,
                new_no: None,
                text: "[diff truncated]".to_owned(),
            });
        }
    }
    Some(file)
}

fn parse_diff(
    bytes: &[u8],
    path: String,
    renamed: Option<&str>,
    remaining_lines: usize,
    remaining_bytes: usize,
) -> DiffFile {
    let text = String::from_utf8_lossy(bytes);
    if let Some(binary) = text
        .lines()
        .find(|line| line.starts_with("Binary files ") || line.starts_with("GIT binary patch"))
    {
        return binary_file(path, binary.to_owned());
    }
    let mut file = DiffFile {
        path,
        added: 0,
        removed: 0,
        lines: Vec::new(),
        body: String::new(),
        binary: false,
        truncated: false,
    };
    let mut body_bytes = 0;
    let mut old_no = 0;
    let mut new_no = 0;
    let mut in_hunk = false;
    let mut mode_changed = false;
    let mut rename_noted = false;
    for line in text.lines() {
        if line.starts_with("old mode ") || line.starts_with("new mode ") {
            mode_changed = true;
            continue;
        }
        if line.starts_with("@@") {
            let Some((old, new)) = hunk_start(line) else {
                continue;
            };
            if let Some(original) = renamed.filter(|_| !rename_noted) {
                if !push_line(
                    &mut file,
                    &mut body_bytes,
                    remaining_lines,
                    remaining_bytes,
                    DiffLine {
                        kind: LineKind::Context,
                        old_no: None,
                        new_no: None,
                        text: format!("Renamed from {original}"),
                    },
                ) {
                    file.truncated = true;
                    break;
                }
                rename_noted = true;
            }
            old_no = old;
            new_no = new;
            in_hunk = true;
            if !push_line(
                &mut file,
                &mut body_bytes,
                remaining_lines,
                remaining_bytes,
                DiffLine {
                    kind: LineKind::Hunk,
                    old_no: None,
                    new_no: None,
                    text: line.to_owned(),
                },
            ) {
                file.truncated = true;
                break;
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        let (kind, number, text) = if let Some(text) = line.strip_prefix('+') {
            let number = new_no;
            new_no = new_no.saturating_add(1);
            (LineKind::Added, Some((None, Some(number))), text)
        } else if let Some(text) = line.strip_prefix('-') {
            let number = old_no;
            old_no = old_no.saturating_add(1);
            (LineKind::Removed, Some((Some(number), None)), text)
        } else if let Some(text) = line.strip_prefix(' ') {
            let old = old_no;
            let new = new_no;
            old_no = old_no.saturating_add(1);
            new_no = new_no.saturating_add(1);
            (LineKind::Context, Some((Some(old), Some(new))), text)
        } else if line.starts_with('\\') {
            (LineKind::Context, None, line)
        } else {
            continue;
        };
        let (old, new) = number.unwrap_or((None, None));
        let line = DiffLine {
            kind,
            old_no: old,
            new_no: new,
            text: text.to_owned(),
        };
        match kind {
            LineKind::Added => file.added += 1,
            LineKind::Removed => file.removed += 1,
            _ => {}
        }
        if !push_line(
            &mut file,
            &mut body_bytes,
            remaining_lines,
            remaining_bytes,
            line,
        ) {
            file.truncated = true;
            break;
        }
    }
    if file.lines.is_empty() {
        let note = if let Some(original) = renamed {
            format!("Renamed from {original}")
        } else if mode_changed {
            "File mode changed".to_owned()
        } else if text.trim().is_empty() {
            "Changed".to_owned()
        } else {
            text.lines()
                .find(|line| !line.starts_with("diff --git "))
                .map_or_else(|| "Changed".to_owned(), ToOwned::to_owned)
        };
        let _ = push_line(
            &mut file,
            &mut body_bytes,
            remaining_lines,
            remaining_bytes,
            DiffLine {
                kind: LineKind::Context,
                old_no: None,
                new_no: None,
                text: note,
            },
        );
    }
    if file.added == 0 && file.removed == 0 && renamed.is_none() && !mode_changed {
        // Rename-only and mode-only changes are still visible through the note
        // above, but a metadata-only difference has no added/removed count.
    }
    file
}

fn push_line(
    file: &mut DiffFile,
    body_bytes: &mut usize,
    remaining_lines: usize,
    remaining_bytes: usize,
    line: DiffLine,
) -> bool {
    let line_bytes = line.text.len().saturating_add(1);
    if file.lines.len() >= remaining_lines
        || body_bytes.saturating_add(line_bytes) > remaining_bytes
    {
        return false;
    }
    *body_bytes += line_bytes;
    if !file.body.is_empty() {
        file.body.push('\n');
    }
    file.body.push_str(&line.text);
    file.lines.push(line);
    true
}

fn hunk_start(header: &str) -> Option<(u32, u32)> {
    let rest = header.strip_prefix("@@ -")?;
    let mut parts = rest.split(' ');
    let old = parts.next()?.split(',').next()?.parse().ok()?;
    let new = parts
        .next()?
        .strip_prefix('+')?
        .split(',')
        .next()?
        .parse()
        .ok()?;
    Some((old, new))
}

pub(crate) fn untracked_diff(
    path: &Path,
    shown: String,
    remaining_lines: usize,
    remaining_bytes: usize,
) -> DiffFile {
    let metadata = fs::symlink_metadata(path);
    if let Ok(metadata) = &metadata
        && metadata.file_type().is_symlink()
    {
        let target = fs::read_link(path)
            .map(|target| target.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unreadable target".to_owned());
        return added_text(
            shown,
            vec![single_line(format!("Symlink to {target}"))],
            false,
            remaining_lines,
            remaining_bytes,
        );
    }
    let Ok(mut file) = fs::File::open(path) else {
        return note_file(shown, "Could not read untracked file".to_owned());
    };
    let mut bytes = Vec::new();
    let truncated = (&mut file)
        .take(MAX_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_FILE_BYTES;
    bytes.truncate(MAX_FILE_BYTES as usize);
    if bytes.iter().take(8000).any(|byte| *byte == 0) {
        return binary_file(shown, "Binary file (not shown)".to_owned());
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines = text.lines().map(ToOwned::to_owned).collect();
    added_text(shown, lines, truncated, remaining_lines, remaining_bytes)
}

fn added_text(
    path: String,
    lines: Vec<String>,
    truncated: bool,
    remaining_lines: usize,
    remaining_bytes: usize,
) -> DiffFile {
    let mut file = DiffFile {
        path,
        added: lines.len(),
        removed: 0,
        lines: Vec::new(),
        body: String::new(),
        binary: false,
        truncated,
    };
    let mut body_bytes = 0;
    if !push_line(
        &mut file,
        &mut body_bytes,
        remaining_lines,
        remaining_bytes,
        DiffLine {
            kind: LineKind::Hunk,
            old_no: None,
            new_no: None,
            text: format!("@@ -0,0 +1,{} @@", lines.len()),
        },
    ) {
        file.truncated = true;
        file.added = 0;
        return file;
    }
    for (index, text) in lines.into_iter().enumerate() {
        if !push_line(
            &mut file,
            &mut body_bytes,
            remaining_lines,
            remaining_bytes,
            DiffLine {
                kind: LineKind::Added,
                old_no: None,
                new_no: Some(index as u32 + 1),
                text,
            },
        ) {
            file.truncated = true;
            file.added = index;
            break;
        }
    }
    if truncated && !file.truncated {
        let _ = push_line(
            &mut file,
            &mut body_bytes,
            remaining_lines,
            remaining_bytes,
            DiffLine {
                kind: LineKind::Context,
                old_no: None,
                new_no: None,
                text: "[diff truncated]".to_owned(),
            },
        );
        file.truncated = true;
    }
    file
}

fn binary_file(path: String, text: String) -> DiffFile {
    let text = single_line(text);
    DiffFile {
        path,
        added: 0,
        removed: 0,
        lines: vec![DiffLine {
            kind: LineKind::Context,
            old_no: None,
            new_no: None,
            text: text.clone(),
        }],
        body: text,
        binary: true,
        truncated: false,
    }
}

fn note_file(path: String, text: String) -> DiffFile {
    let text = single_line(text);
    DiffFile {
        path,
        added: 0,
        removed: 0,
        lines: vec![DiffLine {
            kind: LineKind::Context,
            old_no: None,
            new_no: None,
            text: text.clone(),
        }],
        body: text,
        binary: false,
        truncated: false,
    }
}

fn single_line(text: String) -> String {
    text.replace(['\n', '\r'], " ")
}

fn run(workspace: &Path, args: &[&str]) -> Result<Output, String> {
    let output = command(workspace)
        .args(args)
        .output()
        .map_err(|error| format!("Git is not available: {error}"))?;
    Ok(output)
}

fn run_diff(args: &[OsString]) -> Result<(Vec<u8>, bool), String> {
    run_bounded(args, MAX_DIFF_BYTES)
}

pub(crate) fn run_bounded(args: &[OsString], limit: usize) -> Result<(Vec<u8>, bool), String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    sanitize_environment(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("Git is not available: {error}"))?;
    let mut stdout = child.stdout.take().ok_or("Git stdout is unavailable")?;
    let stderr = child.stderr.take().map(|stderr| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.take(64 * 1024).read_to_end(&mut bytes);
            bytes
        })
    });
    let mut bytes = Vec::new();
    let read = stdout
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes);
    let cut_off = bytes.len() > limit;
    bytes.truncate(limit);
    if cut_off {
        let _ = child.kill();
    }
    drop(stdout);
    let status = child
        .wait()
        .map_err(|error| format!("Git could not finish: {error}"))?;
    let stderr = stderr
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default();
    if read.is_err() {
        return Err("Could not read Git output".to_owned());
    }
    if !status.success() && !cut_off {
        let message = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(if message.is_empty() {
            format!("Git exited with {status}")
        } else {
            message
        });
    }
    Ok((bytes, cut_off))
}

pub(crate) fn command(workspace: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(workspace);
    sanitize_environment(&mut command);
    command
}

fn sanitize_environment(command: &mut Command) {
    command
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        command.env_remove(name);
    }
}

pub(crate) fn display_path(path: &[u8]) -> String {
    String::from_utf8_lossy(path).into_owned()
}

/// Converts a root-relative Git path into a literal pathspec anchored at the
/// repository top level, so glob or magic characters are never interpreted and
/// the meaning does not depend on the command's working directory.
#[cfg(unix)]
pub(crate) fn literal_pathspec(path: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt;
    let mut spec = b":(top,literal)".to_vec();
    spec.extend_from_slice(path);
    OsStr::from_bytes(&spec).to_owned()
}

#[cfg(not(unix))]
pub(crate) fn literal_pathspec(path: &[u8]) -> OsString {
    OsString::from(format!(":(top,literal){}", display_path(path)))
}

#[cfg(unix)]
pub(crate) fn path_os(path: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt;
    OsStr::from_bytes(path).to_owned()
}

#[cfg(not(unix))]
pub(crate) fn path_os(path: &[u8]) -> OsString {
    OsString::from(display_path(path))
}

#[cfg(unix)]
pub(crate) fn output_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
pub(crate) fn output_path(bytes: &[u8]) -> Option<PathBuf> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_end_matches(['\r', '\n']);
    (!text.is_empty()).then(|| PathBuf::from(text))
}

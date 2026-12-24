//! Native Git operations for the desktop panel. Paths and refs are passed as
//! arguments, and the bounded reads run on the panel's background worker.

use crate::git_diff::{self, DiffFile, DiffLine, LineKind, StatusEntry};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

const HISTORY_LIMIT: usize = 180;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const RESULT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Staged,
    Worktree,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub key: String,
    pub path: String,
    pub status: char,
    pub side: Side,
    pub added: usize,
    pub removed: usize,
    entry: StatusEntry,
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub id: String,
    pub short: String,
    pub parents: Vec<String>,
    pub author: String,
    pub date: String,
    pub title: String,
    pub refs: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub repository: Repository,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub branches: Vec<String>,
    pub files: Vec<Change>,
    pub changed_count: usize,
    pub staged_count: usize,
    pub commits: Vec<Commit>,
    pub stashes: bool,
    pub remote: bool,
    pub operation: Option<Operation>,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Merge,
    Rebase,
    Revert,
    CherryPick,
}

#[derive(Clone, Debug)]
pub struct Repository {
    root: PathBuf,
}

#[derive(Debug)]
pub enum Action {
    Stage(Change),
    Unstage(Change),
    StageAll,
    UnstageAll,
    Discard(Change),
    DiscardSelected(Vec<Change>),
    DiscardAll(Vec<Change>),
    Checkout(String),
    NewBranch {
        name: String,
        from: Option<String>,
    },
    Commit {
        message: String,
        amend: bool,
        all: bool,
        push: bool,
    },
    Fetch,
    Pull,
    Push,
    Sync,
    Stash,
    ApplyStash,
    Merge(String),
    Rebase(String),
    CherryPick(String),
    Revert(String),
    Reset(String),
    Squash {
        ids: Vec<String>,
        message: String,
    },
    Continue(Operation),
    Abort(Operation),
}

impl Repository {
    pub fn open(workspace: &Path) -> Result<Self, String> {
        if !workspace.is_absolute() {
            return Err("Workspace must be an absolute path.".into());
        }
        let bytes = read_git(workspace, &["rev-parse", "--show-toplevel"]).map_err(|error| {
            if error.contains("not a git repository") {
                "This workspace is outside a Git working tree.".to_owned()
            } else {
                error
            }
        })?;
        let root = git_diff::output_path(&bytes)
            .filter(|root| root.is_absolute())
            .ok_or("Git did not return a working tree root.")?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns tracked and non-ignored untracked paths, with their working-tree
    /// change state. For a commit, the list comes from that commit's tree and
    /// its change state comes from the already loaded commit diff.
    pub(crate) fn file_catalog(&self, commit: Option<&str>) -> Result<BTreeMap<String, bool>, String> {
        const PATH_LIMIT: usize = 16 * 1024 * 1024;
        let paths = |args: &[&str]| {
            let (bytes, clipped) = read_git_bounded(&self.root, args, PATH_LIMIT)?;
            if clipped {
                return Err("The repository file list exceeds the preview limit.".to_owned());
            }
            Ok(bytes.split(|byte| *byte == 0).filter(|path| !path.is_empty())
                .map(|path| String::from_utf8_lossy(path).into_owned()).collect::<Vec<_>>())
        };
        if let Some(commit) = commit {
            check_oid(commit)?;
            return Ok(paths(&["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit])?
                .into_iter().map(|path| (path, false)).collect());
        }
        let mut files: BTreeMap<_, _> = paths(&["ls-files", "-z", "--cached"])?
            .into_iter().map(|path| (path, false)).collect();
        for path in paths(&["ls-files", "-z", "--others", "--exclude-standard"])?
            .into_iter()
            .chain(paths(&["ls-files", "-z", "--modified", "--deleted"])?)
            .chain(paths(&["diff", "--cached", "--no-renames", "--name-only", "-z"])?)
        {
            files.insert(path, true);
        }
        Ok(files)
    }

    pub(crate) fn file_source(&self, path: &str, commit: Option<&str>) -> Result<DiffFile, String> {
        let limit = git_diff::MAX_FILE_BYTES;
        let (mut bytes, clipped) = if let Some(commit) = commit {
            check_oid(commit)?;
            read_git_bounded(&self.root, &["cat-file", "blob", &format!("{commit}:{path}")], limit as usize)?
        } else {
            let root = self.root.canonicalize().map_err(|error| error.to_string())?;
            let file = root.join(path).canonicalize().map_err(|error| error.to_string())?;
            if !file.starts_with(&root) || !file.is_file() {
                return Err("The file is unavailable in this repository.".into());
            }
            let mut bytes = Vec::new();
            std::fs::File::open(file).and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
                .map_err(|error| error.to_string())?;
            let clipped = bytes.len() as u64 > limit;
            (bytes, clipped)
        };
        bytes.truncate(limit as usize);
        if clipped {
            bytes.truncate(bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |last| last + 1));
        }
        if bytes.contains(&0) {
            return Err("This file cannot be previewed as text.".into());
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| "This file cannot be previewed as text.")?;
        let lines = text.lines().take(git_diff::MAX_LINES).enumerate().map(|(index, text)| DiffLine {
            kind: LineKind::Context,
            old_no: None,
            new_no: Some(index as u32 + 1),
            text: text.into(),
        }).collect::<Vec<_>>();
        let truncated = clipped || text.lines().count() > lines.len();
        let body = lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n");
        Ok(DiffFile { path: path.into(), added: 0, removed: 0, lines, body, binary: false, truncated })
    }

    pub(crate) fn image_preview(
        &self, path: &str, commit: Option<&str>, changed: bool,
    ) -> Result<ImagePreview, String> {
        if let Some(commit) = commit { check_oid(commit)?; }
        let revision = |revision: &str| {
            let (bytes, clipped) = read_git_bounded(&self.root, &["cat-file", "blob", &format!("{revision}:{path}")], IMAGE_PREVIEW_LIMIT)?;
            if clipped { return Err("Image preview exceeds the size limit.".to_owned()); }
            decode_preview(&bytes)
        };
        let after = match commit {
            Some(commit) => revision(commit),
            None => (|| {
                let root = self.root.canonicalize().map_err(|error| error.to_string())?;
                let file = root.join(path).canonicalize().map_err(|error| error.to_string())?;
                if !file.starts_with(&root) || !file.is_file() {
                    return Err("The file is unavailable in this repository.".to_owned());
                }
                read_image_preview(&file)
            })(),
        };
        let before = changed.then(|| revision(&commit.map_or_else(|| "HEAD".into(), |commit| format!("{commit}^"))).ok()).flatten();
        if before.is_none() && after.is_err() { return Err(after.err().unwrap_or_default()); }
        Ok(ImagePreview { before, after: after.ok() })
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let branch = self.maybe_value(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
        let head = self.maybe_value(&["rev-parse", "--verify", "HEAD"]);
        let upstream = self.maybe_value(&["rev-parse", "--abbrev-ref", "@{upstream}"]);
        let (ahead, behind) = upstream.as_ref().map_or((0, 0), |_| {
            let counts =
                self.maybe_value(&["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]);
            let mut numbers = counts.as_deref().unwrap_or("").split_whitespace();
            (
                numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0),
                numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0),
            )
        });
        let branches = self.ref_names("refs/heads")?;
        let staged_stats = self.stats(&["diff", "--cached"]);
        let worktree_stats = self.stats(&["diff"]);
        let (entries, cut) = git_diff::status(&self.root)?;
        let changed_count = entries.len();
        let staged_count = entries
            .iter()
            .filter(|entry| !entry.untracked && entry.index != b'.')
            .count();
        let mut files = Vec::new();
        for entry in entries.into_iter().take(git_diff::MAX_FILES) {
            if !entry.untracked && entry.index != b'.' {
                files.push(change(
                    &entry,
                    Side::Staged,
                    staged_stats.get(&entry.path).copied(),
                ));
            }
            if entry.untracked || entry.worktree != b'.' {
                let stats = if entry.untracked {
                    let file = self.untracked(&entry);
                    Some((file.added, 0))
                } else {
                    worktree_stats.get(&entry.path).copied()
                };
                files.push(change(&entry, Side::Worktree, stats));
            }
        }
        let commits = self.history(head.as_deref())?;
        let truncated = cut || changed_count > git_diff::MAX_FILES;
        Ok(Snapshot {
            repository: self.clone(),
            branch,
            head,
            upstream,
            ahead,
            behind,
            branches,
            files,
            changed_count,
            staged_count,
            commits,
            stashes: self
                .maybe_value(&["rev-parse", "--verify", "refs/stash"])
                .is_some(),
            remote: self.maybe_value(&["remote"]).is_some(),
            operation: self.operation(),
            truncated,
        })
    }

    pub fn file_diff(&self, change: &Change) -> Result<DiffFile, String> {
        if change.entry.untracked {
            return Ok(self.untracked(&change.entry));
        }
        let mut args = self.args(&[
            "diff",
            "--no-ext-diff",
            "--no-color",
            "--no-textconv",
            "--find-renames",
            "--unified=3",
        ]);
        if change.side == Side::Staged {
            args.push("--cached".into());
        }
        args.push("--".into());
        args.extend(change_paths(change));
        self.diff(&args, &change.entry)
    }

    pub fn commit_files(&self, id: &str) -> Result<Vec<Change>, String> {
        check_oid(id)?;
        let prefix = [
            "show",
            "--format=",
            "--first-parent",
            "--diff-merges=first-parent",
        ];
        let stats = self.stats(&[&prefix[..], &[id]].concat());
        let output = read_git(
            &self.root,
            &[
                &prefix[..],
                &["--find-renames", "--name-status", "-z", id, "--"],
            ]
            .concat(),
        )?;
        let mut fields = output
            .split(|byte| *byte == 0)
            .filter(|field| !field.is_empty());
        let mut files = Vec::new();
        while let (Some(kind), Some(first_path)) = (fields.next(), fields.next()) {
            let status = kind.first().copied().unwrap_or(b'M');
            let (path, original) = if matches!(status, b'R' | b'C') {
                let Some(path) = fields.next() else { break };
                (path, Some(first_path.to_vec()))
            } else {
                (first_path, None)
            };
            let entry = StatusEntry {
                path: path.to_vec(),
                original,
                index: status,
                worktree: b'.',
                untracked: false,
            };
            files.push(change(&entry, Side::Staged, stats.get(path).copied()));
            if files.len() == git_diff::MAX_FILES {
                break;
            }
        }
        Ok(files)
    }

    pub fn commit_diff(&self, id: &str, change: &Change) -> Result<DiffFile, String> {
        check_oid(id)?;
        let mut args = self.args(&[
            "show",
            "--format=",
            "--first-parent",
            "--diff-merges=first-parent",
            "--no-ext-diff",
            "--no-color",
            "--no-textconv",
            "--find-renames",
            id,
            "--",
        ]);
        args.extend(change_paths(change));
        self.diff(&args, &change.entry)
    }

    /// Describes the staged changes, or the working tree when the index is empty.
    pub fn suggestion_context(&self) -> Result<String, String> {
        let diff_args = ["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        let patch = |scope: &[&str]| {
            read_git_bounded(
                &self.root,
                &[&diff_args[..], scope, &["--unified=2"]].concat(),
                36 * 1024,
            )
        };
        let (staged, staged_clipped) = patch(&["--cached"])?;
        let use_worktree = staged.is_empty();
        let (heading, diff, clipped) = if use_worktree {
            let (worktree, clipped) = patch(&[])?;
            ("Working-tree changes", worktree, clipped)
        } else {
            ("Staged changes", staged, staged_clipped)
        };
        let mut untracked = String::new();
        if use_worktree {
            let (entries, cut) = git_diff::status(&self.root)?;
            for entry in entries.iter().filter(|entry| entry.untracked) {
                let path = format!("New file: {:?}\n", git_diff::display_path(&entry.path));
                if untracked.len() + path.len() > 4 * 1024 {
                    untracked.push_str("[additional file names omitted]\n");
                    break;
                }
                untracked.push_str(&path);
            }
            if cut {
                untracked.push_str("[file list truncated]\n");
            }
        }
        if diff.is_empty() && untracked.is_empty() {
            return Err("There are no changes to describe.".into());
        }
        Ok(format!(
            "{heading}\n{untracked}\n{}{}",
            String::from_utf8_lossy(&diff),
            if clipped { "\n[diff truncated]" } else { "" }
        ))
    }

    pub fn execute(&self, action: Action) -> Result<String, String> {
        use Action::*;
        let result = match action {
            Stage(change) => {
                let mut args = vec![OsString::from("add"), "-A".into(), "--".into()];
                args.extend(change_paths(&change));
                self.operate(args, None)?;
                "File staged."
            }
            Unstage(change) => {
                self.unstage(change_paths(&change))?;
                "File unstaged."
            }
            StageAll => {
                self.simple(&["add", "-A", "--", "."])?;
                "All changes staged."
            }
            UnstageAll => {
                self.unstage(vec![".".into()])?;
                "All changes unstaged."
            }
            Discard(change) => {
                self.discard(&change)?;
                "Changes discarded."
            }
            DiscardSelected(changes) => {
                self.discard_batch(&changes)?;
                "Selected changes discarded."
            }
            DiscardAll(changes) => {
                self.discard_batch(&changes)?;
                "All changes discarded."
            }
            Checkout(name) => {
                self.local_ref(&name)?;
                self.simple(&["switch", "--", &name])?;
                "Branch switched."
            }
            NewBranch { name, from } => {
                self.check_branch_name(&name)?;
                let mut args = vec!["switch", "-c", &name];
                if let Some(from) = &from {
                    check_oid(from)?;
                    args.push(from);
                }
                self.simple(&args)?;
                "Branch created and checked out."
            }
            Commit {
                message,
                amend,
                all,
                push,
            } => {
                if message.trim().is_empty() && (!all || amend || push) {
                    return Err("Enter a commit message.".into());
                }
                if all || (!amend && self.should_stage_for_commit()?) {
                    self.simple(&["add", "-A", "--", "."])?;
                }
                if message.trim().is_empty() {
                    return Ok("All changes staged. Enter a commit message.".into());
                }
                let mut args = vec!["commit", "--file=-"];
                if amend {
                    args.push("--amend");
                }
                self.operate(os(&args), Some(message.as_bytes()))?;
                if push {
                    self.push()
                        .map_err(|error| format!("Commit saved locally. Push failed: {error}"))?;
                    "Commit saved and pushed."
                } else if amend {
                    "Commit amended."
                } else {
                    "Commit saved locally."
                }
            }
            Fetch => {
                self.simple(&["fetch", "--all"])?;
                "Remote refs fetched."
            }
            Pull => {
                self.simple(&["pull", "--ff-only"])?;
                "Pull completed."
            }
            Push => {
                self.push()?;
                "Push completed."
            }
            Sync => {
                self.simple(&["pull", "--ff-only"])?;
                self.push()
                    .map_err(|error| format!("Pull completed. Push failed: {error}"))?;
                "Repository synced."
            }
            Stash => {
                self.simple(&["stash", "push", "--include-untracked"])?;
                "Changes stashed."
            }
            ApplyStash => {
                self.simple(&["stash", "apply", "--index", "stash@{0}"])?;
                "Latest stash applied."
            }
            Merge(name) => {
                self.simple(&["merge", "--no-edit", &self.other_branch(&name)?])?;
                "Branch merged."
            }
            Rebase(name) => {
                self.simple(&["rebase", &self.other_branch(&name)?])?;
                "Branch rebased."
            }
            CherryPick(id) => {
                self.apply_commit("cherry-pick", &id)?;
                "Commit cherry-picked."
            }
            Revert(id) => {
                self.apply_commit("revert", &id)?;
                "Revert committed."
            }
            Reset(id) => {
                check_oid(&id)?;
                self.simple(&["reset", "--mixed", &id, "--"])?;
                "HEAD moved. Working files were kept."
            }
            Squash { ids, message } => {
                self.squash(&ids, &message)?;
                "Commits squashed."
            }
            Continue(operation) => {
                self.finish_operation(operation, "--continue")?;
                "Git operation continued."
            }
            Abort(operation) => {
                self.finish_operation(operation, "--abort")?;
                "Git operation aborted."
            }
        };
        Ok(result.into())
    }

    fn args(&self, args: &[&str]) -> Vec<OsString> {
        let mut result = vec![OsString::from("-C"), self.root.as_os_str().to_owned()];
        result.extend(os(args));
        result
    }

    fn apply_commit(&self, command: &str, id: &str) -> Result<(), String> {
        check_oid(id)?;
        let parents = read_git(&self.root, &["rev-list", "--parents", "--max-count=1", id])?;
        let mut args = vec![command, "--no-edit"];
        if String::from_utf8_lossy(&parents).split_whitespace().count() > 2 {
            args.extend(["--mainline", "1"]);
        }
        args.push(id);
        self.simple(&args).map(|_| ())
    }

    fn should_stage_for_commit(&self) -> Result<bool, String> {
        let (entries, truncated) = git_diff::status(&self.root)?;
        Ok(!truncated
            && !entries.is_empty()
            && entries
                .iter()
                .all(|entry| entry.untracked || entry.index == b'.'))
    }

    fn diff(&self, args: &[OsString], entry: &StatusEntry) -> Result<DiffFile, String> {
        let original = entry.original.as_deref().map(git_diff::display_path);
        git_diff::diff_for_paths(
            args,
            git_diff::display_path(&entry.path),
            original.as_deref(),
            git_diff::MAX_LINES,
            git_diff::MAX_DIFF_BYTES,
        )
        .ok_or("Git did not return a diff.".into())
    }

    fn untracked(&self, entry: &StatusEntry) -> DiffFile {
        git_diff::untracked_diff(
            &self.root.join(git_diff::path_os(&entry.path)),
            git_diff::display_path(&entry.path),
            git_diff::MAX_LINES,
            git_diff::MAX_DIFF_BYTES,
        )
    }

    fn maybe_value(&self, args: &[&str]) -> Option<String> {
        let bytes = read_git(&self.root, args).ok()?;
        let result = String::from_utf8_lossy(&bytes).trim().to_owned();
        (!result.is_empty()).then_some(result)
    }

    fn ref_names(&self, namespace: &str) -> Result<Vec<String>, String> {
        let bytes = read_git(
            &self.root,
            &["for-each-ref", "--format=%(refname:strip=2)", namespace],
        )?;
        Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn stats(&self, prefix: &[&str]) -> HashMap<Vec<u8>, (usize, usize)> {
        let args = [
            prefix,
            &[
                "--numstat",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                "--",
            ],
        ]
        .concat();
        read_git(&self.root, &args).map_or_else(|_| HashMap::new(), |bytes| parse_stats(&bytes))
    }

    fn history(&self, head: Option<&str>) -> Result<Vec<Commit>, String> {
        let format = "--format=%H%x00%h%x00%P%x00%an%x00%ad%x00%s%x00%D";
        let count = format!("--max-count={HISTORY_LIMIT}");
        let mut args = vec![
            "log",
            "--branches",
            "--remotes",
            "--tags",
            "--topo-order",
            "--no-color",
            "--no-show-signature",
            "--date=short",
            "-z",
            format,
            &count,
        ];
        if let Some(head) = head {
            args.push(head);
        }
        let output = read_git(&self.root, &args)?;
        let text = String::from_utf8_lossy(&output);
        let fields: Vec<_> = text.split('\0').collect();
        let (commits, _) = fields.as_chunks::<7>();
        Ok(commits
            .iter()
            .filter(|fields| !fields[0].is_empty())
            .map(|fields| Commit {
                id: fields[0].to_owned(),
                short: fields[1].to_owned(),
                parents: fields[2].split_whitespace().map(str::to_owned).collect(),
                author: fields[3].to_owned(),
                date: fields[4].to_owned(),
                title: fields[5].to_owned(),
                refs: fields[6]
                    .split(", ")
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect(),
            })
            .collect())
    }

    fn simple(&self, args: &[&str]) -> Result<String, String> {
        self.operate(os(args), None)
    }

    fn operate(&self, args: Vec<OsString>, input: Option<&[u8]>) -> Result<String, String> {
        let mut command = git_diff::command(&self.root);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
            .args(args)
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = command
            .spawn()
            .map_err(|error| format!("Git could not start: {error}"))?;
        let stdout = child.stdout.take().map(drain);
        let stderr = child.stderr.take().map(drain);
        let writer = input.zip(child.stdin.take()).map(|(input, mut pipe)| {
            let input = input.to_vec();
            thread::spawn(move || pipe.write_all(&input))
        });
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
                result => {
                    #[cfg(unix)]
                    // This group was created for the Git command above.
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(match result {
                        Err(error) => format!("Git could not finish: {error}"),
                        _ => "Git timed out. Check the repository before retrying.".into(),
                    });
                }
            }
        };
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        let collect = |handle: Option<thread::JoinHandle<Vec<u8>>>| {
            String::from_utf8_lossy(
                &handle
                    .and_then(|handle| handle.join().ok())
                    .unwrap_or_default(),
            )
            .trim()
            .to_owned()
        };
        let stdout = collect(stdout);
        let stderr = collect(stderr);
        if status.success() {
            Ok(stdout)
        } else {
            let detail = [stderr.as_str(), stdout.as_str()]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            Err(if detail.is_empty() {
                format!("Git exited with {status}.")
            } else {
                detail
            })
        }
    }

    fn unstage(&self, paths: Vec<OsString>) -> Result<(), String> {
        let mut args = if self
            .maybe_value(&["rev-parse", "--verify", "HEAD"])
            .is_some()
        {
            os(&["restore", "--staged", "--"])
        } else {
            os(&["rm", "-r", "--cached", "-f", "--ignore-unmatch", "--"])
        };
        args.extend(paths);
        self.operate(args, None).map(|_| ())
    }

    fn discard(&self, change: &Change) -> Result<(), String> {
        let (entries, _) = git_diff::status(&self.root)?;
        if !entries.iter().any(|entry| entry == &change.entry) {
            return Err("The file status changed. Refresh and review it again.".into());
        }
        self.discard_checked(change)
    }

    fn discard_batch(&self, changes: &[Change]) -> Result<(), String> {
        if changes.is_empty() {
            return Err("No changed files selected.".into());
        }
        let (entries, _) = git_diff::status(&self.root)?;
        if changes
            .iter()
            .any(|change| !entries.iter().any(|entry| entry == &change.entry))
        {
            return Err("A file status changed. Refresh and review it again.".into());
        }
        let mut ordered = changes.iter().collect::<Vec<_>>();
        // Restore worktree rows first: discarding a staged row also rewrites the
        // worktree, so doing both sides in this order leaves the file at HEAD.
        ordered.sort_by_key(|change| match change.side {
            Side::Worktree => 0,
            Side::Staged => 1,
        });
        for change in ordered {
            self.discard_checked(change)?;
        }
        Ok(())
    }

    fn discard_checked(&self, change: &Change) -> Result<(), String> {
        let mut args = match (change.side, change.entry.untracked) {
            (_, true) => os(&["clean", "-f", "--"]),
            (Side::Worktree, false) => os(&["restore", "--worktree", "--"]),
            (Side::Staged, false)
                if self
                    .maybe_value(&["rev-parse", "--verify", "HEAD"])
                    .is_some() =>
            {
                os(&["restore", "--source=HEAD", "--staged", "--worktree", "--"])
            }
            (Side::Staged, false) => os(&["rm", "-f", "--"]),
        };
        args.extend(change_paths(change));
        self.operate(args, None).map(|_| ())
    }

    fn check_branch_name(&self, name: &str) -> Result<(), String> {
        if name.starts_with('-') || name.starts_with('@') || name.trim().is_empty() {
            return Err("Enter a valid branch name.".into());
        }
        read_git(&self.root, &["check-ref-format", "--branch", name]).map(|_| ())
    }

    fn local_ref(&self, name: &str) -> Result<String, String> {
        self.check_branch_name(name)?;
        let reference = format!("refs/heads/{name}");
        read_git(&self.root, &["show-ref", "--verify", "--", &reference])
            .map_err(|_| format!("Local branch {name} was not found."))?;
        Ok(reference)
    }

    fn other_branch(&self, name: &str) -> Result<String, String> {
        if self
            .maybe_value(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .as_deref()
            == Some(name)
        {
            return Err("Choose a different local branch.".into());
        }
        self.local_ref(name)
    }

    fn push(&self) -> Result<(), String> {
        let branch = self
            .maybe_value(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok_or("Check out a branch before pushing.")?;
        let reference = format!("refs/heads/{branch}");
        let upstream = self.maybe_value(&[
            "for-each-ref",
            "--format=%(upstream:remotename)%09%(upstream:remoteref)",
            &reference,
        ]);
        if let Some((remote, dest)) = upstream.as_deref().and_then(|value| value.split_once('\t'))
            && !remote.is_empty()
            && dest.starts_with("refs/heads/")
            && remote != "."
        {
            return self
                .simple(&["push", "--", remote, &format!("HEAD:{dest}")])
                .map(|_| ());
        }
        let remote_names = self
            .maybe_value(&["remote"])
            .ok_or("Add a Git remote before pushing.")?;
        let mut remotes = remote_names.lines();
        let first = remotes.next().unwrap();
        let remote = if remote_names.lines().any(|name| name == "origin") {
            "origin"
        } else if remotes.next().is_none() {
            first
        } else {
            return Err(
                "Set a branch upstream before pushing to a repository with multiple remotes."
                    .into(),
            );
        };
        self.simple(&[
            "push",
            "--set-upstream",
            "--",
            remote,
            &format!("HEAD:{reference}"),
        ])
        .map(|_| ())
    }

    fn operation(&self) -> Option<Operation> {
        for (marker, operation) in [
            ("rebase-merge", Operation::Rebase),
            ("rebase-apply", Operation::Rebase),
            ("MERGE_HEAD", Operation::Merge),
            ("REVERT_HEAD", Operation::Revert),
            ("CHERRY_PICK_HEAD", Operation::CherryPick),
        ] {
            let path = read_git(&self.root, &["rev-parse", "--git-path", marker])
                .ok()
                .and_then(|bytes| git_diff::output_path(&bytes));
            if path.is_some_and(|path| self.root.join(path).exists()) {
                return Some(operation);
            }
        }
        None
    }

    fn finish_operation(&self, operation: Operation, flag: &str) -> Result<(), String> {
        if self.operation() != Some(operation) {
            return Err("The Git operation has already changed.".into());
        }
        let command = match operation {
            Operation::Merge => "merge",
            Operation::Rebase => "rebase",
            Operation::Revert => "revert",
            Operation::CherryPick => "cherry-pick",
        };
        self.simple(&[command, flag]).map(|_| ())
    }

    fn squash(&self, ids: &[String], message: &str) -> Result<(), String> {
        if ids.len() < 2 || message.trim().is_empty() {
            return Err("Select at least two commits and enter a new commit message.".into());
        }
        if self.operation().is_some() || !git_diff::status(&self.root)?.0.is_empty() {
            return Err(
                "Finish the Git operation and clean the working tree before squashing.".into(),
            );
        }
        if self
            .maybe_value(&["symbolic-ref", "--quiet", "HEAD"])
            .is_none()
        {
            return Err("Check out a local branch before squashing.".into());
        }
        for id in ids {
            check_oid(id)?;
        }
        let count = format!("--max-count={}", HISTORY_LIMIT + 1);
        let rows = read_git(
            &self.root,
            &["rev-list", "--first-parent", "--parents", &count, "HEAD"],
        )?;
        let list = String::from_utf8_lossy(&rows);
        let lines: Vec<Vec<&str>> = list
            .lines()
            .map(|line| line.split_whitespace().collect())
            .collect();
        let selected: HashSet<_> = ids.iter().map(String::as_str).collect();
        let indices: Vec<_> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, row)| selected.contains(row[0]).then_some(i))
            .collect();
        let (Some(&first), Some(&last)) = (indices.first(), indices.last()) else {
            return Err("Select consecutive commits on the current branch.".into());
        };
        if indices.len() != selected.len() || last - first + 1 != indices.len() {
            return Err("Select consecutive commits on the current branch.".into());
        }
        if lines[..=last].iter().any(|row| row.len() > 2) {
            return Err("The rewritten range includes a merge commit.".into());
        }
        let unpublished = read_git(
            &self.root,
            &["rev-list", &count, "HEAD", "--not", "--remotes"],
        )?;
        let unpublished = String::from_utf8_lossy(&unpublished);
        let unpublished: HashSet<_> = unpublished.lines().collect();
        if lines[..=last]
            .iter()
            .any(|row| !unpublished.contains(row[0]))
        {
            return Err("The rewritten range includes commits already present on a remote.".into());
        }
        let top = lines[first][0];
        let tree = format!("{top}^{{tree}}");
        let mut args = vec!["commit-tree", &tree, "-F", "-"];
        if let Some(parent) = lines[last].get(1) {
            args.extend(["-p", parent]);
        }
        let squashed = self.operate(os(&args), Some(message.as_bytes()))?;
        check_oid(&squashed)?;
        if first == 0 {
            self.simple(&[
                "update-ref",
                "-m",
                "akerflux: squash commits",
                "HEAD",
                &squashed,
                top,
            ])?;
        } else {
            self.simple(&["rebase", "--onto", &squashed, top])?;
        }
        Ok(())
    }
}

const IMAGE_PREVIEW_LIMIT: usize = 20 * 1024 * 1024;

pub(crate) struct ImagePreview {
    pub before: Option<image::RgbaImage>,
    pub after: Option<image::RgbaImage>,
}

pub(crate) fn is_preview_image(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif")
    })
}

/// Audio and video files that open in the system player.
pub(crate) fn is_media_file(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "wav" | "mp3" | "ogg" | "oga" | "opus" | "flac" | "m4a" | "aac"
                | "mp4" | "m4v" | "webm" | "mkv" | "mov" | "avi" | "ogv"
        )
    })
}

pub(crate) fn read_image_preview(path: &Path) -> Result<image::RgbaImage, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(IMAGE_PREVIEW_LIMIT as u64 + 1).read_to_end(&mut bytes).map_err(|error| error.to_string())?;
    if bytes.len() > IMAGE_PREVIEW_LIMIT { return Err("Image preview exceeds the size limit.".into()); }
    decode_preview(&bytes)
}

fn decode_preview(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    let mut image = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(96 * 1024 * 1024);
    image.limits(limits);
    let preview = image.decode().map_err(|error| format!("Could not preview image: {error}"))?;
    Ok(preview.thumbnail(900, 600).to_rgba8())
}

fn change(entry: &StatusEntry, side: Side, stats: Option<(usize, usize)>) -> Change {
    let code = match side {
        Side::Staged => entry.index,
        Side::Worktree => entry.worktree,
    };
    let mut key = String::from(if side == Side::Staged { "s" } else { "w" });
    use std::fmt::Write as _;
    for byte in &entry.path {
        let _ = write!(key, "{byte:02x}");
    }
    let (added, removed) = stats.unwrap_or_default();
    Change {
        key,
        path: git_diff::display_path(&entry.path),
        status: code as char,
        side,
        added,
        removed,
        entry: entry.clone(),
    }
}

fn change_paths(change: &Change) -> Vec<OsString> {
    let mut paths = Vec::with_capacity(2);
    if matches!(change.status, 'R' | 'C')
        && let Some(original) = &change.entry.original
    {
        paths.push(git_diff::literal_pathspec(original));
    }
    paths.push(git_diff::literal_pathspec(&change.entry.path));
    paths
}

fn read_git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    read_git_bounded(root, args, git_diff::MAX_DIFF_BYTES).and_then(|(bytes, clipped)| {
        if clipped {
            Err("Git output exceeded the panel's read limit.".into())
        } else {
            Ok(bytes)
        }
    })
}

fn read_git_bounded(root: &Path, args: &[&str], limit: usize) -> Result<(Vec<u8>, bool), String> {
    let mut command = vec![OsString::from("-C"), root.as_os_str().to_owned()];
    command.extend(os(args));
    git_diff::run_bounded(&command, limit)
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsStr::new).map(OsStr::to_owned).collect()
}

fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe
            .by_ref()
            .take(RESULT_LIMIT as u64)
            .read_to_end(&mut bytes);
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        bytes
    })
}

fn check_oid(id: &str) -> Result<(), String> {
    if matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("Select a valid commit.".into())
    }
}

fn parse_stats(bytes: &[u8]) -> HashMap<Vec<u8>, (usize, usize)> {
    let mut records = bytes.split(|byte| *byte == 0);
    let mut result = HashMap::new();
    while let Some(record) = records.next() {
        let mut fields = record.splitn(3, |byte| *byte == b'\t');
        let (Some(added), Some(removed), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            let _old = records.next();
            let Some(new) = records.next() else { break };
            new
        } else {
            path
        };
        let number = |bytes| {
            std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(0)
        };
        result.insert(path.to_vec(), (number(added), number(removed)));
    }
    result
}

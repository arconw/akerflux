//! Read-only workspace diff checks against disposable local repositories.

use akerflux::git_diff::{self, DiffFile, WorkspaceDiff};
use std::path::Path;
use std::process::Command;

fn temp_dir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("temporary directory")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn repo() -> tempfile::TempDir {
    let dir = temp_dir("git-diff-repo-");
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["config", "user.email", "fixture@example.com"]);
    git(dir.path(), &["config", "user.name", "Fixture"]);
    dir
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn find<'a>(diff: &'a WorkspaceDiff, path: &str) -> &'a DiffFile {
    diff.files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("missing file {path:?}: {:?}", paths(diff)))
}

fn paths(diff: &WorkspaceDiff) -> Vec<&str> {
    diff.files.iter().map(|file| file.path.as_str()).collect()
}

#[test]
fn reports_branch_and_all_working_tree_change_kinds() {
    let dir = repo();
    std::fs::write(dir.path().join("tracked.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(dir.path().join("deleted.txt"), "gone\n").unwrap();
    std::fs::write(dir.path().join("old name.txt"), "rename body\nsecond\n").unwrap();
    std::fs::write(dir.path().join("hidden.txt"), "base\n").unwrap();
    commit(dir.path(), "initial");

    std::fs::write(dir.path().join("tracked.txt"), "one\nTWO\nthree\n").unwrap();
    git(dir.path(), &["add", "tracked.txt"]);
    std::fs::write(dir.path().join("tracked.txt"), "one\nTWO\nTHREE\n").unwrap();
    std::fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
    git(dir.path(), &["add", "staged.txt"]);
    std::fs::remove_file(dir.path().join("deleted.txt")).unwrap();
    git(dir.path(), &["mv", "old name.txt", "renamed name.txt"]);
    std::fs::write(dir.path().join("untracked file.txt"), "untracked\n").unwrap();
    std::fs::write(dir.path().join("line\nbreak.txt"), "newline path\n").unwrap();
    std::fs::write(dir.path().join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    std::fs::write(dir.path().join("; touch injected.txt"), "safe\n").unwrap();
    std::fs::write(dir.path().join("hidden.txt"), "changed\n").unwrap();
    git(dir.path(), &["add", "hidden.txt"]);
    std::fs::write(dir.path().join("hidden.txt"), "base\n").unwrap();

    let diff = git_diff::read(dir.path());
    assert!(diff.error.is_none(), "{:?}", diff.error);
    assert_eq!(
        diff.branch,
        git(dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"])
    );
    assert!(!diff.truncated);

    let tracked = find(&diff, "tracked.txt");
    assert!(tracked.added > 0 && tracked.removed > 0);
    assert!(tracked.body.contains("THREE"), "{}", tracked.body);
    assert!(tracked.lines.iter().any(|line| line.new_no == Some(3)));

    let staged = find(&diff, "staged.txt");
    assert_eq!(staged.added, 1);
    assert!(staged.body.contains("staged"));
    assert_eq!(staged.lines.last().and_then(|line| line.new_no), Some(1));

    let deleted = find(&diff, "deleted.txt");
    assert_eq!(deleted.removed, 1);
    assert_eq!(deleted.lines[1].old_no, Some(1));

    let renamed = find(&diff, "renamed name.txt");
    assert!(
        renamed.body.contains("old name.txt"),
        "rename must stay visible: {}",
        renamed.body
    );

    let untracked = find(&diff, "untracked file.txt");
    assert_eq!(untracked.added, 1);
    assert!(untracked.body.contains("untracked"));

    let newline = find(&diff, "line\nbreak.txt");
    assert!(newline.body.contains("newline path"));

    assert!(find(&diff, "blob.bin").binary);

    let hidden = find(&diff, "hidden.txt");
    assert!(
        hidden.body.contains("changed"),
        "a staged change reverted in the worktree must still show: {}",
        hidden.body
    );

    assert!(find(&diff, "; touch injected.txt").body.contains("safe"));
    assert!(
        !dir.path().join("injected.txt").exists(),
        "paths must not be interpreted by a shell"
    );
}

#[test]
fn renames_with_content_changes_keep_the_origin() {
    let dir = repo();
    std::fs::write(dir.path().join("old.txt"), "one\ntwo\nthree\n").unwrap();
    commit(dir.path(), "initial");

    git(dir.path(), &["mv", "old.txt", "new.txt"]);
    std::fs::write(dir.path().join("new.txt"), "one\nTWO\nthree\n").unwrap();

    let diff = git_diff::read(dir.path());
    assert!(diff.error.is_none(), "{:?}", diff.error);
    let renamed = find(&diff, "new.txt");
    assert!(renamed.added > 0 && renamed.removed > 0);
    assert!(
        renamed.body.contains("Renamed from old.txt"),
        "an edited rename must keep its origin: {}",
        renamed.body
    );
    assert!(
        renamed
            .lines
            .iter()
            .any(|line| line.text == "Renamed from old.txt"),
        "the origin is a selectable display line: {:?}",
        renamed.lines
    );
}

#[test]
fn non_repository_reports_a_clear_error() {
    // `/` is outside every work tree and needs no writable scratch directory.
    let diff = git_diff::read(Path::new("/"));
    assert!(diff.files.is_empty());
    assert_eq!(diff.error.as_deref(), Some("Not a Git work tree"));
}

#[test]
fn unborn_head_lists_staged_and_untracked_files() {
    let dir = repo();
    std::fs::write(dir.path().join("first.txt"), "first\n").unwrap();
    git(dir.path(), &["add", "first.txt"]);
    std::fs::write(dir.path().join("second.txt"), "second\n").unwrap();

    let diff = git_diff::read(dir.path());
    assert!(diff.error.is_none(), "{:?}", diff.error);
    assert!(diff.branch.ends_with("(unborn)"), "{}", diff.branch);
    assert_eq!(find(&diff, "first.txt").added, 1);
    assert_eq!(find(&diff, "second.txt").added, 1);
}

#[test]
fn detached_head_uses_a_stable_label() {
    let dir = repo();
    std::fs::write(dir.path().join("file.txt"), "base\n").unwrap();
    commit(dir.path(), "initial");
    git(dir.path(), &["checkout", "-q", "--detach", "HEAD"]);

    let diff = git_diff::read(dir.path());
    assert!(diff.error.is_none(), "{:?}", diff.error);
    assert!(diff.branch.starts_with("detached @ "), "{}", diff.branch);
}

#[test]
fn large_untracked_files_are_bounded() {
    let dir = repo();
    let mut body = vec![b'a'; git_diff::MAX_FILE_BYTES as usize + 1024];
    body.extend_from_slice(b"\n");
    std::fs::write(dir.path().join("large.txt"), body).unwrap();

    let diff = git_diff::read(dir.path());
    let file = find(&diff, "large.txt");
    assert!(file.truncated);
    assert!(file.body.len() <= git_diff::MAX_DIFF_BYTES);
}

#[test]
fn nested_workspace_uses_repository_root_paths_and_literal_pathspecs() {
    let dir = repo();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/tracked.txt"), "base\n").unwrap();
    std::fs::write(dir.path().join("sub/old name.txt"), "rename body\n").unwrap();
    std::fs::write(dir.path().join("sub/magic[1]*?.txt"), "base\n").unwrap();
    commit(dir.path(), "initial");
    git(dir.path(), &["config", "status.relativePaths", "true"]);

    let nested = dir.path().join("sub");
    std::fs::write(nested.join("tracked.txt"), "base\nnested\n").unwrap();
    git(
        dir.path(),
        &["mv", "sub/old name.txt", "sub/new [name].txt"],
    );
    std::fs::write(nested.join("magic[1]*?.txt"), "base\nliteral\n").unwrap();
    std::fs::write(nested.join("untracked [glob]*.txt"), "untracked\n").unwrap();

    let diff = git_diff::read(&nested);
    assert!(diff.error.is_none(), "{:?}", diff.error);
    let tracked = find(&diff, "sub/tracked.txt");
    assert!(tracked.body.contains("nested"), "{}", tracked.body);
    let renamed = find(&diff, "sub/new [name].txt");
    assert!(
        renamed.body.contains("sub/old name.txt"),
        "rename must stay visible: {}",
        renamed.body
    );
    let magic = find(&diff, "sub/magic[1]*?.txt");
    assert!(
        magic.body.contains("literal"),
        "literal pathspecs must not expand glob characters: {}",
        magic.body
    );
    let untracked = find(&diff, "sub/untracked [glob]*.txt");
    assert!(untracked.body.contains("untracked"), "{}", untracked.body);
}

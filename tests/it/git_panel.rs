use akerflux::git_panel::{Action, Operation, Repository, Side};
use std::fs;
use std::path::Path;
use std::process::Command;

fn scratch() -> tempfile::TempDir {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-git-panel");
    fs::create_dir_all(&path).unwrap();
    tempfile::Builder::new()
        .prefix("git-")
        .tempdir_in(path)
        .unwrap()
}

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Git Panel Tester")
        .env("GIT_AUTHOR_EMAIL", "git-panel@example.test")
        .env("GIT_COMMITTER_NAME", "Git Panel Tester")
        .env("GIT_COMMITTER_EMAIL", "git-panel@example.test")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn configure(path: &Path) {
    git(path, &["config", "user.name", "Git Panel Tester"]);
    git(path, &["config", "user.email", "git-panel@example.test"]);
    git(path, &["config", "commit.gpgSign", "false"]);
}

fn init(path: &Path) -> Repository {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "-b", "main"]);
    configure(path);
    Repository::open(path).unwrap()
}

fn commit(repo: &Repository, name: &str, content: &str, message: &str) -> String {
    fs::write(repo.root().join(name), content).unwrap();
    repo.execute(Action::Commit {
        message: message.into(),
        amend: false,
        all: true,
        push: false,
    })
    .unwrap();
    git(repo.root(), &["rev-parse", "HEAD"])
}

#[test]
fn separate_staged_and_worktree_diffs_keep_exact_paths() {
    let scratch = scratch();
    let repo = init(scratch.path());
    let root = repo.root();
    assert!(repo.snapshot().unwrap().head.is_none());
    fs::write(root.join("tracked.txt"), "one\n").unwrap();
    let context = repo.suggestion_context().unwrap();
    assert!(context.contains("New file: \"tracked.txt\""));
    assert!(!context.contains("one"));
    repo.execute(Action::StageAll).unwrap();
    assert_eq!(repo.snapshot().unwrap().staged_count, 1);
    repo.execute(Action::UnstageAll).unwrap();
    assert_eq!(repo.snapshot().unwrap().staged_count, 0);
    commit(&repo, "tracked.txt", "one\n", "Initial commit");
    fs::write(root.join("tracked.txt"), "one\nstaged\n").unwrap();
    let context = repo.suggestion_context().unwrap();
    assert!(context.starts_with("Working-tree changes"));
    assert!(context.contains("+staged"));
    let file = repo.snapshot().unwrap().files.remove(0);
    repo.execute(Action::Stage(file)).unwrap();
    fs::write(root.join("tracked.txt"), "one\nstaged\nworktree\n").unwrap();
    let special = "notes*[1].txt";
    fs::write(root.join(special), "literal path\n").unwrap();
    fs::write(root.join("notes-extra1.txt"), "other path\n").unwrap();

    let snap = repo.snapshot().unwrap();
    assert_eq!((snap.changed_count, snap.staged_count), (3, 1));
    let tracked: Vec<_> = snap
        .files
        .iter()
        .filter(|file| file.path == "tracked.txt")
        .collect();
    assert_eq!(tracked.len(), 2);
    assert_eq!((tracked[0].added, tracked[1].added), (1, 1));
    let staged = repo.file_diff(tracked[0]).unwrap();
    let unstaged = repo.file_diff(tracked[1]).unwrap();
    assert!(staged.body.contains("staged") && !staged.body.contains("worktree"));
    assert!(unstaged.body.contains("worktree"));
    let context = repo.suggestion_context().unwrap();
    assert!(context.starts_with("Staged changes"));
    assert!(context.contains("+staged"));
    assert!(!context.contains("worktree"));
    assert!(!context.contains(special));

    let untracked = snap.files.iter().find(|file| file.path == special).unwrap();
    repo.execute(Action::Stage(untracked.clone())).unwrap();
    let updated = repo.snapshot().unwrap();
    let file = updated
        .files
        .iter()
        .find(|file| file.path == special)
        .unwrap();
    assert_eq!(file.side, Side::Staged);
    assert_eq!(updated.staged_count, 2);
    repo.execute(Action::Unstage(file.clone())).unwrap();
    let updated = repo.snapshot().unwrap();
    let file = updated
        .files
        .iter()
        .find(|file| file.path == special)
        .unwrap();
    repo.execute(Action::Discard(file.clone())).unwrap();
    assert!(!root.join(special).exists());
    assert!(root.join("notes-extra1.txt").exists());

    repo.execute(Action::Discard(tracked[1].clone())).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "one\nstaged\n"
    );
    let commit = repo.snapshot().unwrap().commits.remove(0);
    assert_eq!(commit.title, "Initial commit");
    let files = repo.commit_files(&commit.id).unwrap();
    assert_eq!(files[0].added, 1);
    assert!(
        repo.commit_diff(&commit.id, &files[0])
            .unwrap()
            .body
            .contains("one")
    );
}

#[test]
fn commit_stages_pending_changes_when_the_index_is_empty() {
    let scratch = scratch();
    let repo = init(scratch.path());
    let root = repo.root();
    let save = |message: &str, amend| {
        repo.execute(Action::Commit {
            message: message.into(),
            amend,
            all: false,
            push: false,
        })
        .unwrap();
    };

    fs::write(root.join("tracked.txt"), "first\n").unwrap();
    save("Initial", false);
    fs::write(root.join("tracked.txt"), "second\n").unwrap();
    fs::write(root.join("new.txt"), "new\n").unwrap();
    assert_eq!(repo.snapshot().unwrap().staged_count, 0);
    save("Auto-stage changes", false);
    assert_eq!(git(root, &["show", "HEAD:tracked.txt"]), "second");
    assert_eq!(git(root, &["show", "HEAD:new.txt"]), "new");

    fs::write(root.join("picked.txt"), "picked\n").unwrap();
    fs::write(root.join("later.txt"), "later\n").unwrap();
    let snapshot = repo.snapshot().unwrap();
    let picked = snapshot
        .files
        .iter()
        .find(|file| file.path == "picked.txt")
        .unwrap()
        .clone();
    repo.execute(Action::Stage(picked)).unwrap();
    save("Only the selected file", false);
    assert_eq!(
        git(
            root,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
        ),
        "picked.txt"
    );
    assert_eq!(repo.snapshot().unwrap().files[0].path, "later.txt");

    let tree = git(root, &["rev-parse", "HEAD^{tree}"]);
    save("Update the commit message", true);
    assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(repo.snapshot().unwrap().files[0].path, "later.txt");
}

#[test]
fn branches_merge_rebase_recovery_and_commit_actions_use_real_history() {
    let scratch = scratch();
    let repo = init(scratch.path());
    let initial = commit(&repo, "base", "initial\n", "Initial");
    repo.execute(Action::NewBranch {
        name: "topic".into(),
        from: Some(initial.clone()),
    })
    .unwrap();
    let topic = commit(&repo, "feature", "topic content\n", "Topic commit");
    repo.execute(Action::Checkout("main".into())).unwrap();
    commit(&repo, "main", "main content\n", "Main commit");
    repo.execute(Action::Merge("topic".into())).unwrap();
    let snap = repo.snapshot().unwrap();
    assert_eq!(snap.commits[0].parents.len(), 2);
    assert!(snap.commits.iter().any(|commit| commit.id == topic));
    let merge = snap.head.unwrap();

    repo.execute(Action::NewBranch {
        name: "review".into(),
        from: Some(initial.clone()),
    })
    .unwrap();
    repo.execute(Action::CherryPick(topic.clone())).unwrap();
    assert!(repo.root().join("feature").exists());
    repo.execute(Action::Revert(topic)).unwrap();
    assert!(!repo.root().join("feature").exists());
    repo.execute(Action::CherryPick(merge.clone())).unwrap();
    assert!(repo.root().join("feature").exists());
    repo.execute(Action::Revert(merge)).unwrap();
    assert!(!repo.root().join("feature").exists());
    repo.execute(Action::Commit {
        message: "Amended revert".into(),
        amend: true,
        all: false,
        push: false,
    })
    .unwrap();
    assert_eq!(
        repo.snapshot()
            .unwrap()
            .commits
            .iter()
            .find(|commit| commit.refs.iter().any(|r| r == "HEAD -> review"))
            .unwrap()
            .title,
        "Amended revert"
    );

    commit(&repo, "base", "topic change\n", "Review change");
    repo.execute(Action::Checkout("main".into())).unwrap();
    commit(&repo, "base", "main change\n", "Change main");
    repo.execute(Action::Checkout("review".into())).unwrap();
    assert!(repo.execute(Action::Rebase("main".into())).is_err());
    assert_eq!(repo.snapshot().unwrap().operation, Some(Operation::Rebase));
    repo.execute(Action::Abort(Operation::Rebase)).unwrap();
    assert_eq!(repo.snapshot().unwrap().branch.as_deref(), Some("review"));
    repo.execute(Action::Reset(initial)).unwrap();
    assert_eq!(
        fs::read_to_string(repo.root().join("base")).unwrap(),
        "topic change\n"
    );
}

#[test]
fn push_fetch_pull_and_sync_use_a_disposable_bare_remote() {
    let scratch = scratch();
    let repo = init(&scratch.path().join("working"));
    let remote = scratch.path().join("origin.git");
    git(
        scratch.path(),
        &[
            "init",
            "--bare",
            "-q",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    git(
        repo.root(),
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    commit(&repo, "base", "base\n", "Initial");
    repo.execute(Action::Push).unwrap();
    assert_eq!(
        repo.snapshot().unwrap().upstream.as_deref(),
        Some("origin/main")
    );
    let colleague = scratch.path().join("colleague");
    git(
        scratch.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            colleague.to_str().unwrap(),
        ],
    );
    configure(&colleague);
    let collaborator = Repository::open(&colleague).unwrap();
    commit(&collaborator, "peer", "change\n", "Peer commit");
    collaborator.execute(Action::Push).unwrap();

    repo.execute(Action::Fetch).unwrap();
    assert_eq!(repo.snapshot().unwrap().behind, 1);
    repo.execute(Action::Pull).unwrap();
    assert!(repo.root().join("peer").exists());
    fs::write(repo.root().join("local"), "another change\n").unwrap();
    repo.execute(Action::Commit {
        message: "Local commit".into(),
        amend: false,
        all: true,
        push: true,
    })
    .unwrap();
    let mut snap = repo.snapshot().unwrap();
    assert_eq!((snap.ahead, snap.behind), (0, 0));
    commit(&repo, "last", "final change\n", "Last commit");
    repo.execute(Action::Sync).unwrap();
    snap = repo.snapshot().unwrap();
    assert_eq!((snap.ahead, snap.behind), (0, 0));
    assert_eq!(
        git(repo.root(), &["rev-parse", "HEAD"]),
        git(&remote, &["rev-parse", "HEAD"])
    );
    let ids = snap
        .commits
        .iter()
        .take(2)
        .map(|commit| commit.id.clone())
        .collect();
    let failure = repo
        .execute(Action::Squash {
            ids,
            message: "Published range".into(),
        })
        .unwrap_err();
    assert!(failure.contains("already present on a remote"));
}

#[test]
fn squash_rewrites_consecutive_local_commits_and_preserves_the_tree() {
    let scratch = scratch();
    let repo = init(scratch.path());
    let first = commit(&repo, "base", "base\n", "Initial");
    let second = commit(&repo, "one", "one\n", "One");
    let third = commit(&repo, "two", "two\n", "Two");
    let tip = commit(&repo, "three", "three\n", "Three");
    assert!(
        repo.execute(Action::Squash {
            ids: vec![second.clone(), tip.clone()],
            message: "Wrong range".into()
        })
        .is_err()
    );

    let old_tree = git(repo.root(), &["rev-parse", "HEAD^{tree}"]);
    repo.execute(Action::Squash {
        ids: vec![second, third],
        message: "Combined".into(),
    })
    .unwrap();
    assert_eq!(git(repo.root(), &["rev-parse", "HEAD^{tree}"]), old_tree);
    let snap = repo.snapshot().unwrap();
    assert_eq!(
        snap.commits
            .iter()
            .map(|commit| commit.title.as_str())
            .collect::<Vec<_>>(),
        ["Three", "Combined", "Initial"]
    );
    assert_eq!(snap.commits[1].parents, [first]);
    assert!(snap.files.is_empty());
    let ids = snap
        .commits
        .iter()
        .take(2)
        .map(|commit| commit.id.clone())
        .collect();
    repo.execute(Action::Squash {
        ids,
        message: "Combined tip".into(),
    })
    .unwrap();
    assert_eq!(git(repo.root(), &["rev-parse", "HEAD^{tree}"]), old_tree);

    fs::write(repo.root().join("stash-me"), "untracked\n").unwrap();
    repo.execute(Action::Stash).unwrap();
    assert!(!repo.root().join("stash-me").exists());
    repo.execute(Action::ApplyStash).unwrap();
    assert_eq!(
        fs::read_to_string(repo.root().join("stash-me")).unwrap(),
        "untracked\n"
    );
    assert!(repo.snapshot().unwrap().stashes);
}

#[test]
fn batch_discard_selected_and_all_respect_the_selection() {
    let scratch = scratch();
    let repo = init(scratch.path());
    let root = repo.root();
    commit(&repo, "tracked.txt", "one\n", "Initial");
    std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
    let staged = repo
        .snapshot()
        .unwrap()
        .files
        .into_iter()
        .find(|file| file.path == "tracked.txt")
        .unwrap();
    repo.execute(Action::Stage(staged)).unwrap();
    std::fs::write(root.join("tracked.txt"), "one\nthree\n").unwrap();
    std::fs::write(root.join("other.txt"), "other\n").unwrap();
    std::fs::write(root.join("keep.txt"), "keep\n").unwrap();

    let snapshot = repo.snapshot().unwrap();
    let both = snapshot
        .files
        .iter()
        .filter(|file| file.path == "tracked.txt")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(both.len(), 2, "tracked.txt has staged and worktree rows");
    repo.execute(Action::DiscardSelected(both)).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "one\n"
    );
    assert!(root.join("other.txt").exists());
    assert!(root.join("keep.txt").exists());

    std::fs::write(root.join("tracked.txt"), "one\nchanged\n").unwrap();
    let snapshot = repo.snapshot().unwrap();
    let selected = snapshot
        .files
        .iter()
        .find(|file| file.path == "tracked.txt")
        .cloned()
        .unwrap();
    repo.execute(Action::DiscardSelected(vec![selected])).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "one\n"
    );
    assert!(
        root.join("other.txt").exists(),
        "unchecked files are not discarded"
    );
    assert!(root.join("keep.txt").exists());

    let all = repo.snapshot().unwrap().files;
    repo.execute(Action::DiscardAll(all)).unwrap();
    assert!(!root.join("other.txt").exists());
    assert!(!root.join("keep.txt").exists());
    assert_eq!(repo.snapshot().unwrap().changed_count, 0);
}

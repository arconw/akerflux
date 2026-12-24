//! Shares one diff between the chats of a folder and decides when to read it.
//!
//! Switching between chats of one folder keeps its diff, unless a turn, a shell
//! or the user outside the window may have changed files since the read. A
//! switch to another folder always reads.
//!
//! A large working tree holds megabytes of lines. A desktop window needs them
//! for one folder at a time, and only with its Diff tab open. A headless host
//! keeps full snapshots for its API, and reads on every selection because it
//! has no window that shows when files may have changed.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffView {
    Full,
    OnDemand(Option<ThreadId>),
}

fn canonical(folder: &Path) -> PathBuf {
    if folder.is_absolute() {
        crate::store::ProjectSettings::workspace_key(folder)
    } else {
        // The reader reports a relative workspace instead of guessing its base.
        folder.to_owned()
    }
}

fn drop_contents(snapshot: &mut DiffSnapshot) {
    for file in &mut snapshot.files {
        file.added = 0;
        file.removed = 0;
        file.lines = Vec::new();
        file.body = String::new();
    }
    snapshot.summary_only = true;
}

/// The root of the repository that holds the folder, or the folder itself.
fn tree(folder: &Path) -> &Path {
    folder.ancestors().find(|path| path.join(".git").exists()).unwrap_or(folder)
}

/// Whether work in one folder can change the diff of the other: they share a
/// repository, or one contains the other.
fn trees_overlap(left: &Path, right: &Path) -> bool {
    let (left, right) = (tree(left), tree(right));
    left.starts_with(right) || right.starts_with(left)
}

impl Controller {
    /// Reads the diff of the chat's folder in the background, for every chat of
    /// that folder.
    pub fn refresh_diff(&mut self, id: ThreadId) -> bool {
        let Some(folder) = self.workspace_folder(id) else {
            return false;
        };
        if self.diff_folders.get(&id) != Some(&folder) {
            self.close_diff(id);
            self.diff_folders.insert(id, folder.clone());
        }
        if self.chat.selection == Some(id) {
            self.open_diff = Some(folder.clone());
            self.diff_outside_changes = false;
        }
        let contents = self.shows_contents(&folder);
        let request = DiffRequest {
            generation: self.next_diff,
            contents,
        };
        self.next_diff = self.next_diff.wrapping_add(1);
        self.diff_requests.insert(folder.clone(), request.clone());
        self.diffs.entry(folder.clone()).or_default().loading = true;
        let tx = self.diff_tx.clone();
        let target = folder.clone();
        let spawn = thread::Builder::new()
            .name(format!("akerflux-diff-{}", id.get()))
            .spawn(move || {
                let result = if contents {
                    crate::git_diff::read(&target)
                } else {
                    crate::git_diff::read_summary(&target)
                };
                let _ = tx.send(DiffEvent {
                    folder: target,
                    request,
                    result,
                });
            });
        if let Err(error) = spawn {
            let snapshot = self.diffs.entry(folder).or_default();
            snapshot.loading = false;
            snapshot.error = Some(format!("Could not start the diff job: {error}"));
            return false;
        }
        true
    }

    /// Shows the diff of a chat that was just selected. The state of the folder
    /// that is already open stays while nothing can have changed it.
    pub(super) fn open_diff(&mut self, id: ThreadId) {
        let Some(folder) = self.workspace_folder(id) else {
            return;
        };
        let same = self.open_diff.as_ref() == Some(&folder);
        if same && self.diff_is_current(&folder) {
            self.diff_folders.insert(id, folder);
            return;
        }
        self.refresh_diff(id);
        // An old state of another folder must not pass for the current one.
        if !same
            && self.diff_view != DiffView::Full
            && let Some(snapshot) = self.diffs.get_mut(&folder)
        {
            *snapshot = DiffSnapshot {
                loading: snapshot.loading,
                error: snapshot.error.take().filter(|_| !snapshot.loading),
                revision: snapshot.revision.wrapping_add(1),
                ..DiffSnapshot::default()
            };
        }
    }

    fn diff_is_current(&self, folder: &Path) -> bool {
        self.diff_view != DiffView::Full
            && !self.diff_outside_changes
            && self.diffs.get(folder).is_some_and(|diff| {
                diff.loading || (diff.read_at.is_some() && diff.error.is_none())
            })
            && !self.chat.threads.iter().any(|thread| {
                (thread.status != ThreadStatus::Idle || thread.active_turn().is_some())
                    && trees_overlap(&canonical(&thread.workspace), folder)
            })
    }

    /// Work of this chat may have changed files. Reads the open diff again when
    /// it covers them; other folders are read when they are opened.
    pub(crate) fn note_workspace_change(&mut self, id: ThreadId) -> bool {
        let (Some(folder), Some(selected)) = (self.workspace_folder(id), self.chat.selection) else {
            return false;
        };
        self.workspace_folder(selected).is_some_and(|open| trees_overlap(&folder, &open))
            && self.refresh_diff(selected)
    }

    /// Something other than a turn or a Git action may be changing files, so
    /// the next selection reads the diff again.
    pub(crate) fn expect_outside_changes(&mut self) {
        self.diff_outside_changes = true;
    }

    /// Whether work in `folder` can change the diff of the selected chat.
    pub(crate) fn selected_diff_covers(&self, folder: &Path) -> bool {
        self.open_diff.as_ref().is_some_and(|open| trees_overlap(&canonical(folder), open))
    }

    fn workspace_folder(&self, id: ThreadId) -> Option<PathBuf> {
        self.chat.thread(id).map(|thread| canonical(&thread.workspace))
    }

    /// The folder whose diff the chat shows.
    pub(crate) fn diff_folder(&self, id: ThreadId) -> Option<&Path> {
        self.diff_folders.get(&id).map(PathBuf::as_path)
    }

    /// Forgets the chat's folder, and its diff when no other chat uses it.
    pub(super) fn close_diff(&mut self, id: ThreadId) {
        if let Some(folder) = self.diff_folders.remove(&id)
            && !self.diff_folders.values().any(|other| *other == folder)
        {
            self.diffs.remove(&folder);
            self.diff_requests.remove(&folder);
        }
    }

    /// The latest diff for a thread, including whether it is loading.
    #[must_use]
    pub fn diff_snapshot(&self, id: ThreadId) -> Option<&DiffSnapshot> {
        self.diffs.get(self.diff_folders.get(&id)?)
    }

    fn shows_contents(&self, folder: &Path) -> bool {
        match self.diff_view {
            DiffView::Full => true,
            DiffView::OnDemand(shown) => {
                shown.and_then(|id| self.diff_folder(id)) == Some(folder)
            }
        }
    }

    pub(super) fn apply_diff(&mut self, event: DiffEvent) -> bool {
        if self.diff_requests.get(&event.folder) != Some(&event.request) {
            return false;
        }
        let shows_contents = self.shows_contents(&event.folder);
        let snapshot = self.diffs.entry(event.folder).or_default();
        snapshot.branch = event.result.branch;
        snapshot.files = event.result.files;
        snapshot.error = event.result.error;
        snapshot.truncated = event.result.truncated;
        snapshot.loading = false;
        snapshot.revision = snapshot.revision.wrapping_add(1);
        snapshot.summary_only = !event.request.contents;
        snapshot.read_at = Some(chrono::Local::now());
        // The view can have closed while the contents were being read.
        if !shows_contents {
            drop_contents(snapshot);
        }
        true
    }

    /// The chat whose diff contents a window keeps.
    #[must_use]
    pub fn shown_diff(&self) -> Option<ThreadId> {
        match self.diff_view {
            DiffView::Full => None,
            DiffView::OnDemand(shown) => shown,
        }
    }

    /// Names the chat whose diff is on screen, and releases the others.
    /// Returns whether a snapshot changed or started loading.
    pub fn show_diff(&mut self, shown: Option<ThreadId>) -> bool {
        let view = DiffView::OnDemand(shown);
        if self.diff_view == view {
            return false;
        }
        self.diff_view = view;
        let shown_folder = shown.and_then(|id| self.diff_folder(id)).map(Path::to_owned);
        let mut changed = false;
        for (folder, snapshot) in &mut self.diffs {
            if shown_folder.as_ref() != Some(folder) && !snapshot.summary_only {
                drop_contents(snapshot);
                snapshot.revision = snapshot.revision.wrapping_add(1);
                changed = true;
            }
        }
        if let Some(id) = shown {
            let has_contents = shown_folder.is_some_and(|folder| {
                self.diffs.get(&folder).is_some_and(|diff| {
                    if diff.loading {
                        self.diff_requests.get(&folder).is_some_and(|request| request.contents)
                    } else {
                        !diff.summary_only
                    }
                })
            });
            if !has_contents {
                changed |= self.refresh_diff(id);
            }
        }
        changed
    }

    /// The chat's diff with its contents, read now if they were released.
    #[must_use]
    pub fn full_diff(&self, id: ThreadId) -> Option<DiffSnapshot> {
        let mut snapshot = self.diff_snapshot(id)?.clone();
        if snapshot.summary_only {
            let diff = crate::git_diff::read(&self.thread(id)?.workspace);
            snapshot.branch = diff.branch;
            snapshot.files = diff.files;
            snapshot.error = diff.error;
            snapshot.truncated = diff.truncated;
            snapshot.summary_only = false;
            snapshot.loading = false;
            snapshot.revision = snapshot.revision.wrapping_add(1);
        }
        Some(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        tempfile::tempdir_in(scratch).unwrap()
    }

    fn repository(folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success(), "git init");
        std::fs::write(folder.join("new.txt"), "one\ntwo\n").unwrap();
    }

    fn controller() -> Controller {
        Controller::load(
            None,
            Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand)),
        )
    }

    fn settle(controller: &mut Controller) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while controller.diffs.values().any(|diff| diff.loading) {
            assert!(Instant::now() < deadline, "diff did not load");
            controller.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Selects the chat, as a window with the Diff tab open does, and returns
    /// how many reads that started.
    fn switch(controller: &mut Controller, chat: ThreadId) -> u64 {
        let before = controller.next_diff;
        assert!(controller.select(chat));
        controller.show_diff(Some(chat));
        let reads = controller.next_diff - before;
        settle(controller);
        reads
    }

    /// Two chats of one repository, with its diff read for the first one.
    fn shared_chats(folder: &Path) -> (Controller, ThreadId, ThreadId) {
        repository(folder);
        let mut controller = controller();
        let second = controller.create_thread(AgentId::Codex, folder);
        let first = controller.create_thread(AgentId::Codex, folder);
        controller.show_diff(Some(first));
        settle(&mut controller);
        (controller, first, second)
    }

    #[test]
    fn chats_of_one_folder_share_one_read() {
        let directory = scratch();
        let (mut controller, first, second) = shared_chats(&directory.path().join("work"));

        assert_eq!(switch(&mut controller, second), 0);
        assert_eq!(switch(&mut controller, first), 0);
        let state = |id| std::ptr::from_ref(controller.diff_snapshot(id).unwrap());
        assert_eq!(state(first), state(second));
        let shown = controller.diff_snapshot(first).unwrap();
        assert!(shown.files[0].body.contains("two") && shown.read_at.is_some());

        // A read that has not finished yet serves both chats too.
        controller.refresh_diff(first);
        let reads = controller.next_diff;
        controller.select(second);
        controller.show_diff(Some(second));
        assert_eq!(controller.next_diff, reads);
        settle(&mut controller);

        let third = controller.create_thread(AgentId::Codex, directory.path().join("work"));
        assert_eq!(controller.next_diff, reads, "a new chat of the folder");
        assert!(controller.diff_snapshot(third).is_some());
        assert!(controller.delete(third));
        settle(&mut controller);
        assert!(controller.diff_snapshot(first).is_some(), "other chats still use the diff");
        controller.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_shares_the_diff_of_its_target() {
        let directory = scratch();
        let folder = directory.path().join("work");
        let (mut controller, first, _) = shared_chats(&folder);
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        let linked = controller.create_thread(AgentId::Codex, link);
        settle(&mut controller);
        assert_eq!(switch(&mut controller, first), 0);
        assert_eq!(switch(&mut controller, linked), 0);
        controller.shutdown();
    }

    #[test]
    fn another_folder_is_read_on_every_switch_and_shows_nothing_old() {
        let directory = scratch();
        let (mut controller, first, _) = shared_chats(&directory.path().join("work"));
        let elsewhere = directory.path().join("elsewhere");
        repository(&elsewhere);
        let other = controller.create_thread(AgentId::Codex, &elsewhere);
        settle(&mut controller);
        assert!(switch(&mut controller, first) > 0);
        assert!(switch(&mut controller, other) > 0);

        std::fs::write(directory.path().join("work/later.txt"), "later\n").unwrap();
        controller.select(first);
        let opening = controller.diff_snapshot(first).unwrap();
        assert!(opening.loading && opening.files.is_empty() && opening.read_at.is_none());
        controller.show_diff(Some(first));
        settle(&mut controller);
        assert_eq!(controller.diff_snapshot(first).unwrap().files.len(), 2);
        assert!(!controller.diff_snapshot(first).unwrap().summary_only);
        controller.shutdown();
    }

    #[test]
    fn a_running_turn_in_the_repository_makes_every_switch_read() {
        let directory = scratch();
        let folder = directory.path().join("work");
        let (mut controller, first, second) = shared_chats(&folder);
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        let nested = controller.create_thread(AgentId::Codex, folder.join("nested"));
        let elsewhere = directory.path().join("elsewhere");
        repository(&elsewhere);
        let unrelated = controller.create_thread(AgentId::Codex, &elsewhere);
        switch(&mut controller, first);

        controller.test_mark_running(unrelated);
        assert_eq!(switch(&mut controller, second), 0, "another repository");
        controller.test_mark_running(nested);
        assert_eq!(switch(&mut controller, first), 1);
        assert_eq!(switch(&mut controller, second), 1);
        controller.test_finish_running(nested);
        assert_eq!(switch(&mut controller, first), 0);
        controller.shutdown();
    }

    #[test]
    fn a_change_by_any_chat_of_the_repository_reads_the_open_diff() {
        let directory = scratch();
        let folder = directory.path().join("work");
        let (mut controller, first, second) = shared_chats(&folder);
        let elsewhere = directory.path().join("elsewhere");
        repository(&elsewhere);
        let unrelated = controller.create_thread(AgentId::Codex, &elsewhere);
        switch(&mut controller, first);

        let reads = controller.next_diff;
        assert!(!controller.note_workspace_change(unrelated));
        assert_eq!(controller.next_diff, reads);
        std::fs::write(folder.join("later.txt"), "later\n").unwrap();
        assert!(controller.note_workspace_change(second));
        settle(&mut controller);
        assert_eq!(controller.diff_snapshot(first).unwrap().files.len(), 2);
        controller.shutdown();
    }

    #[test]
    fn outside_changes_and_failed_reads_are_read_on_the_next_switch() {
        let directory = scratch();
        let folder = directory.path().join("work");
        let (mut controller, first, second) = shared_chats(&folder);

        controller.expect_outside_changes();
        assert_eq!(switch(&mut controller, second), 1);
        assert_eq!(switch(&mut controller, first), 0, "the read covers the change");

        std::fs::rename(folder.join(".git"), folder.join("git")).unwrap();
        std::fs::write(folder.join(".git"), "broken").unwrap();
        controller.refresh_diff(first);
        settle(&mut controller);
        assert!(controller.diff_snapshot(first).unwrap().error.is_some());
        std::fs::remove_file(folder.join(".git")).unwrap();
        std::fs::rename(folder.join("git"), folder.join(".git")).unwrap();
        assert_eq!(switch(&mut controller, second), 1);
        assert_eq!(controller.diff_snapshot(second).unwrap().error, None);
        controller.shutdown();
    }

    #[test]
    fn refreshing_and_moving_a_chat_read_the_diff() {
        let directory = scratch();
        let folder = directory.path().join("work");
        let (mut controller, first, second) = shared_chats(&folder);
        std::fs::write(folder.join("later.txt"), "later\n").unwrap();
        assert!(controller.refresh_diff(first));
        assert!(controller.diff_snapshot(second).is_some_and(|diff| diff.loading));
        settle(&mut controller);
        assert_eq!(controller.diff_snapshot(second).unwrap().files.len(), 2);

        let elsewhere = directory.path().join("elsewhere");
        repository(&elsewhere);
        controller.set_workspace(first, &elsewhere).unwrap();
        settle(&mut controller);
        assert_eq!(controller.diff_snapshot(first).unwrap().files.len(), 1);
        assert_eq!(controller.diff_snapshot(second).unwrap().files.len(), 2);
        controller.shutdown();
    }

    #[test]
    fn a_headless_host_reads_on_every_selection() {
        let directory = scratch();
        let folder = directory.path().join("work");
        repository(&folder);
        let mut controller = controller();
        let first = controller.create_thread(AgentId::Codex, &folder);
        let second = controller.create_thread(AgentId::Codex, &folder);
        for chat in [first, second] {
            let reads = controller.next_diff;
            controller.select(chat);
            assert_eq!(controller.next_diff, reads + 1);
        }
        settle(&mut controller);
        controller.shutdown();
    }

    #[test]
    fn contents_are_kept_only_for_the_shown_chat() {
        let directory = scratch();
        let workspace = directory.path();
        repository(workspace);
        let mut controller = controller();
        let chat = controller.create_thread(AgentId::Codex, workspace);
        let body = |controller: &Controller| controller.diff_snapshot(chat).unwrap().files[0].body.clone();

        controller.show_diff(None);
        controller.refresh_diff(chat);
        settle(&mut controller);
        assert!(body(&controller).is_empty());
        assert!(controller.diff_snapshot(chat).unwrap().summary_only);
        assert_eq!(controller.full_diff(chat).unwrap().files[0].added, 2);
        assert!(body(&controller).is_empty(), "a one-off read keeps nothing");

        controller.show_diff(Some(chat));
        settle(&mut controller);
        assert!(body(&controller).contains("two"));

        controller.show_diff(None);
        assert!(body(&controller).is_empty());
        controller.shutdown();
    }
}

//! Keeps diff contents only while something shows them.
//!
//! A large working tree holds megabytes of lines. A desktop window needs them
//! for one chat at a time, and only with its Diff tab open. A headless host
//! keeps full snapshots for its API.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffView {
    Full,
    OnDemand(Option<ThreadId>),
}

impl DiffView {
    pub(super) fn wants(self, id: ThreadId) -> bool {
        match self {
            Self::Full => true,
            Self::OnDemand(shown) => shown == Some(id),
        }
    }
}

pub(super) fn drop_contents(snapshot: &mut DiffSnapshot) {
    for file in &mut snapshot.files {
        file.added = 0;
        file.removed = 0;
        file.lines = Vec::new();
        file.body = String::new();
    }
    snapshot.summary_only = true;
}

impl Controller {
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
        let mut changed = false;
        for (id, snapshot) in &mut self.diffs {
            if !view.wants(*id) && !snapshot.summary_only {
                drop_contents(snapshot);
                snapshot.revision = snapshot.revision.wrapping_add(1);
                changed = true;
            }
        }
        if let Some(id) = shown
            && self.diffs.get(&id).is_none_or(|diff| diff.summary_only)
        {
            changed |= self.refresh_diff(id);
        }
        changed
    }

    /// The chat's diff with its contents, read now if they were released.
    #[must_use]
    pub fn full_diff(&self, id: ThreadId) -> Option<DiffSnapshot> {
        let mut snapshot = self.diffs.get(&id)?.clone();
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

    #[test]
    fn contents_are_kept_only_for_the_shown_chat() {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let directory = tempfile::tempdir_in(scratch).unwrap();
        let workspace = directory.path();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(workspace)
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(workspace.join("new.txt"), "one\ntwo\n").unwrap();
        let mut controller = Controller::load(
            None,
            Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand)),
        );
        let chat = controller.create_thread(AgentId::Codex, workspace);
        let settle = |controller: &mut Controller| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while controller.diff_snapshot(chat).is_none_or(|diff| diff.loading) {
                assert!(Instant::now() < deadline, "diff did not load");
                controller.poll();
                std::thread::sleep(Duration::from_millis(5));
            }
        };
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

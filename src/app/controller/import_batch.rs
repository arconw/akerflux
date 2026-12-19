//! Batch import: per-row selection in the owner's picker and the sequential
//! import shared by the picker and `sessions.import` with several indexes.
//!
//! Selection is keyed by agent, session ID and workspace, never by row
//! position, so appended pages leave it intact. A row counts as imported only
//! on an exact adapter identity match with an existing chat.

use super::import::canonical_workspace;
use super::*;

/// The owner picker's selection and the last per-row failures.
#[derive(Default)]
pub(super) struct ImportBatch {
    selected: HashSet<ImportSessionKey>,
    errors: HashMap<ImportSessionKey, String>,
    opening: HashMap<ImportSessionKey, ImportConnection>,
    complete: bool,
}

/// How the picker shows one listed row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportRowMark {
    /// A chat already has this exact adapter session; the row cannot be selected.
    pub imported: bool,
    pub selected: bool,
    pub opening: bool,
    /// Why the last batch failed for this row.
    pub error: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct ImportConnection {
    thread: ThreadId,
    segment: SegmentId,
    worker: u64,
}

/// The result of importing one row of a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportBatchOutcome {
    /// The row's index in the listing it came from.
    pub index: usize,
    pub session_id: String,
    pub result: Result<ThreadId, String>,
}

fn selection_key(session: &ImportSession) -> ImportSessionKey {
    ImportSessionKey {
        agent: session.agent,
        session_id: session.session_id.clone(),
        workspace: canonical_workspace(&session.workspace)
            .unwrap_or_else(|| session.workspace.clone()),
    }
}

impl Controller {
    fn import_is_imported(&self, session: &ImportSession) -> bool {
        self.chat.threads.iter().any(|thread| {
            thread.segments.iter().any(|segment| {
                segment.agent == session.agent
                    && segment.session_id.as_deref() == Some(session.session_id.as_str())
            }) && canonical_workspace(&session.workspace)
                .is_some_and(|workspace| canonical_workspace(&thread.workspace) == Some(workspace))
        })
    }

    /// One mark per row of `import_state().sessions`, in the same order.
    #[must_use]
    pub fn import_marks(&self) -> Vec<ImportRowMark> {
        self.import
            .sessions
            .iter()
            .map(|session| {
                let key = selection_key(session);
                let opening = self.import_batch.opening.contains_key(&key);
                let error = self.import_batch.errors.get(&key).cloned();
                let imported = !opening && error.is_none() && self.import_is_imported(session);
                ImportRowMark {
                    imported,
                    selected: !imported && !opening && self.import_batch.selected.contains(&key),
                    opening,
                    error,
                }
            })
            .collect()
    }

    /// How many loaded rows are selected for the next batch.
    #[must_use]
    pub fn import_selected_count(&self) -> usize {
        self.import_marks()
            .iter()
            .filter(|mark| mark.selected)
            .count()
    }

    /// Flips one row. Returns false for an unknown or already-imported row.
    pub fn toggle_import_selection(&mut self, index: usize) -> bool {
        let Some(session) = self.import.sessions.get(index) else {
            return false;
        };
        let key = selection_key(session);
        if self.import_batch.opening.contains_key(&key)
            || (!self.import_batch.errors.contains_key(&key) && self.import_is_imported(session))
        {
            return false;
        }
        if !self.import_batch.selected.remove(&key) {
            self.import_batch.selected.insert(key);
        }
        true
    }

    /// Selects every loaded, not-yet-imported row; clears them when all are
    /// already selected.
    pub fn toggle_all_import_selection(&mut self) {
        let eligible = self
            .import
            .sessions
            .iter()
            .zip(self.import_marks())
            .filter(|(_, mark)| !mark.imported && !mark.opening)
            .map(|(session, _)| selection_key(session))
            .collect::<Vec<_>>();
        if !eligible.is_empty()
            && eligible
                .iter()
                .all(|key| self.import_batch.selected.contains(key))
        {
            for key in &eligible {
                self.import_batch.selected.remove(key);
            }
        } else {
            self.import_batch.selected.extend(eligible);
        }
    }

    /// Imports the selected rows in displayed order. A failed row keeps its
    /// selection and records its reason; the picker closes only when every row
    /// was imported.
    pub fn import_selected(&mut self) -> Vec<ImportBatchOutcome> {
        if !self.import_batch.opening.is_empty() {
            return Vec::new();
        }
        let marks = self.import_marks();
        let rows = self
            .import
            .sessions
            .iter()
            .cloned()
            .enumerate()
            .filter(|(index, _)| marks[*index].selected)
            .collect::<Vec<_>>();
        self.import_batch.complete = false;
        let outcomes = self.import_rows_in_order(rows.clone(), false);
        for ((_, session), outcome) in rows.iter().zip(&outcomes) {
            let key = selection_key(session);
            self.import_batch.errors.remove(&key);
            match &outcome.result {
                Ok(id) => {
                    if let Some(connection) = self.import_connection(*id) {
                        self.import_batch.opening.insert(key, connection);
                    } else {
                        self.import_batch.selected.remove(&key);
                    }
                }
                Err(error) => {
                    self.import_batch.errors.insert(key, error.clone());
                }
            }
        }
        self.import_batch.complete = !outcomes.is_empty()
            && self.import_batch.opening.is_empty()
            && self.import_batch.errors.is_empty()
            && self.import_batch.selected.is_empty();
        if self.import_batch.complete {
            self.close_import();
            self.import_batch.complete = true;
        }
        outcomes
    }

    pub fn import_batch_complete(&self) -> bool {
        self.import_batch.complete
    }

    pub(super) fn poll_import_batch(&mut self) -> bool {
        let settled = self
            .import_batch
            .opening
            .iter()
            .filter_map(|(key, connection)| {
                self.import_connection_result(*connection)
                    .map(|result| (key.clone(), result))
            })
            .collect::<Vec<_>>();
        if settled.is_empty() {
            return false;
        }
        for (key, result) in settled {
            self.import_batch.opening.remove(&key);
            match result {
                Ok(()) => {
                    self.import_batch.selected.remove(&key);
                }
                Err(error) => {
                    self.import_batch.errors.insert(key, error);
                }
            }
        }
        self.import_batch.complete = self.import_batch.opening.is_empty()
            && self.import_batch.errors.is_empty()
            && self.import_batch.selected.is_empty();
        if self.import_batch.complete {
            self.close_import();
            self.import_batch.complete = true;
        }
        true
    }

    pub(crate) fn import_connection(&self, thread: ThreadId) -> Option<ImportConnection> {
        let segment = self.chat.thread(thread)?.active_segment?;
        let worker = self.workers.get(&segment)?;
        (worker.state == RuntimeState::Alive && worker.setting_up).then_some(ImportConnection {
            thread,
            segment,
            worker: worker.worker,
        })
    }

    pub(crate) fn import_connection_result(
        &self,
        connection: ImportConnection,
    ) -> Option<Result<(), String>> {
        let Some(worker) = self
            .workers
            .get(&connection.segment)
            .filter(|worker| worker.worker == connection.worker)
        else {
            return Some(Err("The session connection was closed.".into()));
        };
        if worker.state != RuntimeState::Alive {
            let error = self
                .connection_notice(connection.thread)
                .unwrap_or("The adapter could not open this session.");
            return Some(Err(error.to_owned()));
        }
        (!worker.setting_up).then_some(Ok(()))
    }

    /// Resolves every requested index against one listing before anything is
    /// imported. Any stale listing, hidden row or missing index rejects the
    /// whole request and imports nothing.
    pub(crate) fn snapshot_listing_rows(
        &mut self,
        owner: &ImportOwner,
        listing_id: &str,
        indexes: &[usize],
        visible: &[ImportSession],
    ) -> Result<Vec<(usize, ImportSession)>, ImportListingError> {
        let Some((state, view)) = self.import_view_mut(owner) else {
            return Err(ImportListingError::Changed);
        };
        if state.listing_id.as_deref() != Some(listing_id) || view.retired {
            return Err(ImportListingError::Changed);
        }
        let keys = visible
            .iter()
            .map(ImportSessionKey::from)
            .collect::<Vec<_>>();
        if view.issued.len() > keys.len()
            || !view
                .issued
                .iter()
                .zip(&keys)
                .all(|(issued, current)| issued == current)
        {
            state.listing_id = None;
            view.retired = true;
            return Err(ImportListingError::Changed);
        }
        if indexes.is_empty() {
            return Err(ImportListingError::Invalid(
                "at least one index is required".into(),
            ));
        }
        let mut seen = HashSet::with_capacity(indexes.len());
        for &index in indexes {
            if !seen.insert(index) {
                return Err(ImportListingError::Invalid(format!(
                    "duplicate index {index}"
                )));
            }
        }
        let issued = view.issued.clone();
        indexes
            .iter()
            .map(|&index| {
                let key = issued.get(index).ok_or(ImportListingError::NotFound)?;
                let session = visible
                    .iter()
                    .find(|session| ImportSessionKey::from(*session) == *key)
                    .cloned()
                    .ok_or(ImportListingError::NotFound)?;
                Ok((index, session))
            })
            .collect()
    }

    /// Snapshots the requested rows, then imports them in request order. The
    /// listing is retired only when every row succeeded, like a single import.
    pub(crate) fn import_listing_batch(
        &mut self,
        owner: &ImportOwner,
        listing_id: &str,
        indexes: &[usize],
        visible: &[ImportSession],
        agent_created: bool,
    ) -> Result<Vec<ImportBatchOutcome>, ImportListingError> {
        let rows = self.snapshot_listing_rows(owner, listing_id, indexes, visible)?;
        let outcomes = self.import_rows_in_order(rows, agent_created);
        if outcomes.iter().all(|outcome| {
            outcome
                .result
                .as_ref()
                .is_ok_and(|id| self.import_connection(*id).is_none())
        }) {
            self.close_completed_import(owner, listing_id);
        }
        Ok(outcomes)
    }

    pub(crate) fn close_completed_import(&mut self, owner: &ImportOwner, listing_id: &str) {
        if !self
            .import_view_mut(owner)
            .is_some_and(|(state, _)| state.listing_id.as_deref() == Some(listing_id))
        {
            return;
        }
        match owner {
            ImportOwner::Owner => self.close_import(),
            ImportOwner::Chat(key) => self.close_chat_import(key),
        }
    }

    fn import_rows_in_order(
        &mut self,
        rows: Vec<(usize, ImportSession)>,
        agent_created: bool,
    ) -> Vec<ImportBatchOutcome> {
        let mut outcomes = Vec::with_capacity(rows.len());
        for (index, session) in rows {
            let session_id = session.session_id.clone();
            let result = self.import_row(session, agent_created);
            outcomes.push(ImportBatchOutcome {
                index,
                session_id,
                result,
            });
        }
        outcomes
    }

    fn import_row(
        &mut self,
        session: ImportSession,
        agent_created: bool,
    ) -> Result<ThreadId, String> {
        if !session.workspace.is_dir() {
            return Err(super::workspace::workspace_missing_message(
                &session.workspace,
            ));
        }
        let id = self.materialize_import(session, agent_created)?;
        self.connect(id)?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).expect("scratch root");
        tempfile::tempdir_in(root).expect("scratch directory")
    }

    fn controller() -> Controller {
        Controller::load(
            None,
            Arc::new(|_: AgentId| Err(crate::agents::LaunchError::MissingCommand)),
        )
    }

    fn row(id: &str, workspace: &Path) -> ImportSession {
        ImportSession {
            agent: AgentId::OpenCode,
            session_id: id.into(),
            workspace: workspace.to_path_buf(),
            title: Some(format!("Session {id}")),
            updated_at: None,
        }
    }

    fn listing(rows: Vec<ImportSession>) -> ImportState {
        ImportState {
            agent: Some(AgentId::OpenCode),
            listing_id: Some("listing".into()),
            sessions: rows,
            ..ImportState::default()
        }
    }

    /// Issues the listing ID the way the API does and returns it.
    fn issue(controller: &mut Controller) -> String {
        let visible = controller.import_state().sessions.clone();
        controller
            .issue_import_listing(&ImportOwner::Owner, &visible)
            .expect("listing id")
    }

    #[test]
    fn two_rows_import_in_order_and_a_failure_does_not_stop_the_batch() {
        let dir = scratch();
        let (a, c) = (dir.path().join("a"), dir.path().join("c"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        let missing = dir.path().join("gone");
        let mut controller = controller();
        controller.set_import_state_for_test(listing(vec![
            row("s-a", &a),
            row("s-b", &missing),
            row("s-c", &c),
        ]));

        controller.toggle_all_import_selection();
        assert_eq!(controller.import_selected_count(), 3);
        let outcomes = controller.import_selected();

        assert_eq!(
            outcomes.iter().map(|o| o.index).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert!(outcomes[0].result.is_ok());
        assert!(
            outcomes[1]
                .result
                .as_ref()
                .is_err_and(|error| error.contains("Workspace folder not found"))
        );
        assert!(outcomes[2].result.is_ok());
        assert_eq!(controller.threads().len(), 2);

        let marks = controller.import_marks();
        assert!(marks[0].opening && !marks[0].selected);
        assert!(!marks[1].imported && marks[1].selected && marks[1].error.is_some());
        assert!(marks[2].opening && !marks[2].selected);
        assert_eq!(
            controller.import_state().sessions.len(),
            3,
            "a failure keeps the picker open"
        );
        controller.shutdown();
    }

    #[test]
    fn selection_survives_pagination_and_skips_imported_rows() {
        let dir = scratch();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mut controller = controller();
        controller.set_import_state_for_test(listing(vec![row("one", &ws), row("two", &ws)]));
        assert!(controller.toggle_import_selection(1));
        assert!(!controller.toggle_import_selection(9));

        let mut more = controller.import_state().clone();
        more.sessions.push(row("three", &ws));
        controller.set_import_state_for_test(more);
        let marks = controller.import_marks();
        assert_eq!(
            marks.iter().map(|mark| mark.selected).collect::<Vec<_>>(),
            [false, true, false],
            "Load more keeps the earlier choice and adds nothing"
        );

        controller.toggle_all_import_selection();
        assert_eq!(controller.import_selected_count(), 3);
        controller.toggle_all_import_selection();
        assert_eq!(controller.import_selected_count(), 0);

        let mut state = controller.import_state().clone();
        let imported = controller
            .import_row(state.sessions.remove(0), false)
            .expect("import one");
        assert!(controller.thread(imported).is_some());
        controller.set_import_state_for_test(controller.import_state().clone());
        assert!(
            !controller.toggle_import_selection(0),
            "an exact adapter match is not selectable"
        );
        assert!(controller.import_marks()[0].imported);
        controller.toggle_all_import_selection();
        assert_eq!(controller.import_selected_count(), 2);

        let mut other_agent = row("one", &ws);
        other_agent.agent = AgentId::Codex;
        let mut state = controller.import_state().clone();
        state.sessions.push(other_agent);
        controller.set_import_state_for_test(state);
        assert!(
            !controller.import_marks()[3].imported,
            "the same ID under another adapter is a different session"
        );
        controller.shutdown();
    }

    #[test]
    fn batch_fences_reject_stale_foreign_missing_and_hidden_rows_before_importing() {
        let dir = scratch();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let rows = vec![row("one", &ws), row("two", &ws)];
        let mut controller = controller();
        controller.set_import_state_for_test(listing(rows.clone()));
        let id = issue(&mut controller);
        let owner = ImportOwner::Owner;

        let stale = controller.import_listing_batch(&owner, "other", &[0, 1], &rows, false);
        assert_eq!(stale, Err(ImportListingError::Changed));
        let chat = ImportOwner::Chat(ImportCallerKey {
            thread: ThreadId::new(1),
            credential: "grant".into(),
        });
        let foreign = controller.import_listing_batch(&chat, &id, &[0, 1], &rows, false);
        assert_eq!(foreign, Err(ImportListingError::Changed));
        let missing = controller.import_listing_batch(&owner, &id, &[0, 5], &rows, false);
        assert_eq!(missing, Err(ImportListingError::NotFound));
        assert!(controller.threads().is_empty(), "nothing imported yet");

        let shifted = controller.import_listing_batch(&owner, &id, &[0, 1], &rows[1..], false);
        assert_eq!(shifted, Err(ImportListingError::Changed));
        let retired = controller.import_listing_batch(&owner, &id, &[0], &rows, false);
        assert_eq!(
            retired,
            Err(ImportListingError::Changed),
            "a shifted view retires the listing"
        );
        assert!(controller.threads().is_empty());
        controller.shutdown();
    }

    #[test]
    fn listing_batch_snapshots_rows_and_retires_only_after_full_success() {
        let dir = scratch();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let missing = dir.path().join("gone");
        let rows = vec![row("one", &ws), row("two", &missing), row("three", &ws)];
        let mut controller = controller();
        controller.set_import_state_for_test(listing(rows.clone()));
        let id = issue(&mut controller);
        let owner = ImportOwner::Owner;

        let outcomes = controller
            .import_listing_batch(&owner, &id, &[2, 1, 0], &rows, false)
            .expect("batch");
        assert_eq!(
            outcomes.iter().map(|o| o.index).collect::<Vec<_>>(),
            [2, 1, 0],
            "request order"
        );
        assert!(outcomes[0].result.is_ok() && outcomes[1].result.is_err());
        assert!(outcomes[2].result.is_ok());
        assert_eq!(
            controller.import_state().listing_id.as_deref(),
            Some(id.as_str()),
            "a failed row keeps the listing for a retry"
        );

        for worker in controller.workers.values_mut() {
            worker.setting_up = false;
        }
        let done = controller
            .import_listing_batch(&owner, &id, &[0, 2], &rows, false)
            .expect("repeat");
        assert!(done.iter().all(|outcome| outcome.result.is_ok()));
        assert!(controller.import_state().sessions.is_empty());
        assert_eq!(
            controller.import_listing_batch(&owner, &id, &[0], &rows, false),
            Err(ImportListingError::Changed)
        );
        assert_eq!(controller.threads().len(), 2);
        controller.shutdown();
    }

    #[test]
    fn batch_rejects_empty_and_repeated_indexes_without_importing() {
        let dir = scratch();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let rows = vec![row("one", &ws), row("two", &ws)];
        let mut controller = controller();
        controller.set_import_state_for_test(listing(rows.clone()));
        let id = issue(&mut controller);
        let owner = ImportOwner::Owner;

        assert_eq!(
            controller.import_listing_batch(&owner, &id, &[], &rows, false),
            Err(ImportListingError::Invalid(
                "at least one index is required".into()
            ))
        );
        assert_eq!(
            controller.import_listing_batch(&owner, &id, &[1, 1], &rows, false),
            Err(ImportListingError::Invalid("duplicate index 1".into()))
        );
        assert!(controller.threads().is_empty());
        assert_eq!(
            controller.import_state().listing_id.as_deref(),
            Some(id.as_str()),
            "invalid indexes leave the listing usable"
        );
        controller.shutdown();
    }

    #[test]
    fn selected_rows_import_in_displayed_order_not_click_order() {
        let dir = scratch();
        let (a, c) = (dir.path().join("a"), dir.path().join("c"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        let mut controller = controller();
        controller.set_import_state_for_test(listing(vec![
            row("s-a", &a),
            row("s-b", &a),
            row("s-c", &c),
        ]));
        assert!(controller.toggle_import_selection(2));
        assert!(controller.toggle_import_selection(0));
        let outcomes = controller.import_selected();
        assert_eq!(
            outcomes.iter().map(|o| o.index).collect::<Vec<_>>(),
            [0, 2],
            "the picker imports in displayed row order"
        );
        assert!(outcomes.iter().all(|outcome| outcome.result.is_ok()));
        controller.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn canonical_workspace_alias_keeps_selection_and_import_mark() {
        let dir = scratch();
        let ws = dir.path().join("ws");
        let alias = dir.path().join("alias");
        std::fs::create_dir_all(&ws).unwrap();
        std::os::unix::fs::symlink(&ws, &alias).unwrap();
        let mut controller = controller();
        controller.set_import_state_for_test(listing(vec![row("same", &ws)]));
        assert!(controller.toggle_import_selection(0));

        controller.set_import_state_for_test(listing(vec![row("same", &alias)]));
        assert!(
            controller.import_marks()[0].selected,
            "the same canonical workspace keeps the selection"
        );
        let imported = controller
            .import_row(row("same", &alias), false)
            .expect("import through the alias");
        assert!(controller.thread(imported).is_some());
        controller.set_import_state_for_test(listing(vec![row("same", &alias)]));
        let marks = controller.import_marks();
        assert!(marks[0].imported && !marks[0].selected);
        assert!(!controller.toggle_import_selection(0));
        controller.shutdown();
    }
}

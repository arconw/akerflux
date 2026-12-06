use super::*;

pub(super) fn workspace_missing_message(workspace: &Path) -> String {
    format!("Workspace folder not found: {}", workspace.display())
}

impl Controller {
    pub(super) fn report_workspace_problem(&mut self, target: WorkspaceTarget, path: &Path) {
        let problem = WorkspaceProblem {
            target,
            path: path.to_path_buf(),
            message: workspace_missing_message(path),
        };
        if self.workspace_problem.as_ref() != Some(&problem) {
            self.workspace_problem = Some(problem);
            self.touch();
        }
    }

    /// The missing workspace waiting for a user-provided replacement, if any.
    #[must_use]
    pub fn workspace_problem(&self) -> Option<&WorkspaceProblem> {
        self.workspace_problem.as_ref()
    }

    /// Leaves the cached chat in place without a workspace change.
    pub fn dismiss_workspace_problem(&mut self) {
        if self.workspace_problem.take().is_some() {
            self.touch();
        }
    }

    /// Replaces the missing workspace and retries the pending connection or
    /// import. Moving a bound session's cwd is the one explicit exception to the
    /// rule that a workspace is fixed after its first session.
    pub fn relocate_workspace(&mut self, workspace: impl Into<PathBuf>) -> Result<(), String> {
        let workspace = workspace.into();
        if !workspace.is_absolute() {
            return Err("Choose an absolute workspace folder.".into());
        }
        if !workspace.is_dir() {
            return Err(workspace_missing_message(&workspace));
        }
        let Some(problem) = self.workspace_problem.clone() else {
            return Err("No workspace change is pending.".into());
        };
        self.workspace_problem = None;
        match problem.target {
            WorkspaceTarget::Thread(id) => {
                let Some(thread) = self.chat.thread_mut(id) else {
                    return Err("thread no longer exists".into());
                };
                if thread.workspace != workspace {
                    if thread
                        .segments
                        .iter()
                        .any(|segment| segment.session_id.is_some())
                        && thread.relocated_from.is_none()
                    {
                        thread.relocated_from = Some(thread.workspace.clone());
                    }
                    thread.set_workspace(workspace)?;
                    self.diffs.remove(&id);
                    self.diff_requests.remove(&id);
                    self.refresh_diff(id);
                    self.touch();
                }
                self.connect(id)?;
                Ok(())
            }
            WorkspaceTarget::Import {
                index,
                agent_created,
            } => {
                let Some(session) = self.import.sessions.get_mut(index) else {
                    return Err("the selected session is no longer listed".into());
                };
                session.workspace = workspace;
                self.select_import_with_origin(index, agent_created)?;
                self.touch();
                Ok(())
            }
        }
    }
}

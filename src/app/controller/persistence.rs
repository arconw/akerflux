use super::*;

impl Controller {
    /// Saves a snapshot with the latest persisted settings. Returns `Ok(false)`
    /// when saving is disabled or there is nothing to save.
    pub fn save(&mut self) -> Result<bool, crate::store::StoreError> {
        let background = self.finish_background_save();
        if self.startup_error.is_some() {
            return background;
        }
        let Some(store) = self.store.clone() else {
            self.dirty = false;
            return Ok(false);
        };
        let _ = self.poll();
        if !self.dirty {
            return background;
        }
        store.save(&self.persisted())?;
        self.dirty = false;
        Ok(true)
    }

    /// Writes the current state before a peer admission succeeds or reaches the
    /// adapter. A queued background snapshot finishes first, so an older
    /// snapshot cannot land after this one.
    pub(crate) fn persist_now(&mut self) -> Result<(), String> {
        let _ = self.finish_background_save();
        if let Some(error) = &self.startup_error {
            return Err(error.clone());
        }
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        store
            .save(&self.persisted())
            .map_err(|error| error.to_string())?;
        self.dirty = false;
        Ok(())
    }

    /// Starts at most one snapshot write at a time. Validation, JSON encoding
    /// and filesystem sync run on the writer thread.
    pub(crate) fn autosave(&mut self) -> Result<(), crate::store::StoreError> {
        if self
            .background_save
            .as_ref()
            .and_then(|save| save.task.as_ref())
            .is_some_and(|task| !task.is_finished())
        {
            return Ok(());
        }
        self.finish_background_save()?;
        if let Some(store) = self
            .store
            .as_ref()
            .filter(|_| self.dirty && self.startup_error.is_none())
            .cloned()
        {
            let path = store.path().to_path_buf();
            let snapshot = self.persisted();
            let task = thread::Builder::new()
                .name("akerflux-autosave".into())
                .spawn(move || store.save(&snapshot))
                .map_err(|error| crate::store::StoreError::Io {
                    path,
                    message: error.to_string(),
                })?;
            self.background_save = Some(BackgroundSave {
                revision: self.revision,
                task: Some(task),
            });
        }
        Ok(())
    }

    pub(super) fn finish_background_save(&mut self) -> Result<bool, crate::store::StoreError> {
        let Some(mut saving) = self.background_save.take() else {
            return Ok(false);
        };
        saving
            .task
            .take()
            .expect("pending save")
            .join()
            .map_err(|_| crate::store::StoreError::Io {
                path: self
                    .store
                    .as_ref()
                    .expect("autosave store")
                    .path()
                    .to_path_buf(),
                message: "autosave worker stopped unexpectedly".into(),
            })??;
        if self.revision == saving.revision {
            self.dirty = false;
        }
        Ok(true)
    }

    /// A snapshot for the store. Prepared CLI segments stay in memory until
    /// their target session is ready, so they never leak into the saved state.
    #[must_use]
    pub fn persisted(&self) -> PersistedState {
        let mut state = PersistedState::from_chat_with_managed(
            &self.chat,
            self.agents.clone(),
            self.managed.clone(),
            self.ui.clone(),
        );
        state.policy = self.policy.clone();
        state.voice = self.voice.clone();
        state.skills = self.skills.clone();
        for thread in &mut state.threads {
            let Some(pending) = self.pending_cli.get(&thread.id) else {
                continue;
            };
            thread
                .segments
                .retain(|segment| segment.id != pending.segment);
            if thread.active_segment == Some(pending.segment) {
                thread.active_segment = None;
            }
        }
        state
    }
}

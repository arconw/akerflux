use super::*;

impl Controller {
    #[must_use]
    pub fn managed_settings(&self) -> &ManagedSettings {
        &self.managed
    }

    /// Overrides the app-owned managed installation root. Production derives it
    /// from the selected profile; tests use a disposable directory.
    pub fn set_managed_root(&mut self, root: impl Into<PathBuf>) {
        self.managed_root = Some(root.into());
    }

    #[must_use]
    pub fn managed_status(&self, agent: AgentId) -> ManagedStatus {
        let record = agent
            .builtin_template()
            .and_then(|template| self.managed.get(template.template_key()));
        let selected = record.is_some_and(|record| {
            self.agents.get(agent).is_some_and(|setting| {
                setting.is_enabled()
                    && setting.command == record.command
                    && setting.args == record.args
            })
        });
        if let Some(job) = self.managed_jobs.get(&agent) {
            let mut status = job.status.clone();
            status.selected = selected;
            status.installed = record.is_some() || status.installed;
            if status.version.is_none() {
                status.version = record.map(|record| record.version.clone());
            }
            return status;
        }
        match record {
            Some(record) => ManagedStatus {
                agent: agent.as_str().into_owned(),
                state: "installed".into(),
                progress: 100,
                detail: if selected {
                    format!(
                        "{} {} is installed by Akerflux. Use Test to check the connection.",
                        agent.display_name(),
                        record.version
                    )
                } else {
                    format!(
                        "{} {} is installed by Akerflux. The previous launch configuration is still selected.",
                        agent.display_name(),
                        record.version
                    )
                },
                version: Some(record.version.clone()),
                installed: true,
                selected,
                check: None,
            },
            None => ManagedStatus::idle(agent),
        }
    }

    #[must_use]
    pub fn managed_statuses(&self) -> Vec<ManagedStatus> {
        crate::agents::SPECS
            .iter()
            .map(|spec| spec.id)
            .chain(self.agents.ids().filter(|agent| agent.is_profile()))
            .map(|agent| self.managed_status(agent))
            .collect()
    }

    /// Installs or reuses the template package and selects it for this connector.
    pub fn start_managed_install(&mut self, agent: AgentId) -> Result<ManagedStatus, String> {
        if self.agents.is_missing(agent) {
            return Err(LaunchError::MissingConnector.to_string());
        }
        let template = agent
            .builtin_template()
            .ok_or_else(|| "This connector has no managed package.".to_owned())?;
        let pinned = managed::catalog::entry(template).version;
        let root = self
            .managed_root
            .as_ref()
            .ok_or_else(|| "managed installation needs an Akerflux profile".to_owned())?
            .join("agents")
            .join(agent.template_key())
            .join(pinned);
        let target = crate::managed::Target::current().ok_or_else(|| {
            format!(
                "{} has no managed package for this host ({}).",
                agent.display_name(),
                managed::catalog::host_label()
            )
        })?;
        let plan = Plan::new(template, target, root).ok_or_else(|| {
            format!(
                "{} has no managed package for {}.",
                agent.display_name(),
                target
            )
        })?;
        let mut plan = plan;
        // Reinstall must not fall back from a downloaded update to the older
        // pinned package.
        if let Some(record) = self.managed.get(template.template_key())
            && managed::releases::is_newer(&record.version, pinned)
            && Path::new(&record.command).is_file()
            && let Some(mut reuse) = Plan::new(template, target, PathBuf::from(&record.dir))
        {
            reuse.version.clone_from(&record.version);
            reuse.artifacts.clear();
            plan = reuse;
        }
        self.start_managed_plan_for(agent, plan)
    }

    /// Starts an explicit plan. Catalog installations use this internally;
    /// disposable tests provide local artifact sources with the same digests.
    #[doc(hidden)]
    pub fn start_managed_plan(&mut self, plan: Plan) -> Result<ManagedStatus, String> {
        self.start_managed_plan_for(plan.agent, plan)
    }

    pub(super) fn start_managed_plan_for(
        &mut self,
        agent: AgentId,
        plan: Plan,
    ) -> Result<ManagedStatus, String> {
        if self.agents.is_missing(agent) {
            return Err(LaunchError::MissingConnector.to_string());
        }
        if self.managed_jobs.iter().any(|(other, job)| {
            other.builtin_template() == Some(plan.agent) && is_managed_running(&job.status.state)
        }) {
            return Err(format!(
                "a managed installation for {} is already running",
                plan.agent.display_name()
            ));
        }
        let job = self.next_managed;
        self.next_managed = self.next_managed.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let existing = self.managed.get(&plan.agent.as_str()).cloned();
        let connector = self.agents.get(agent).cloned().unwrap_or_default();
        let extra_env = self
            .agent_launch_env(agent)
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect::<Vec<_>>();
        let status = ManagedStatus {
            agent: agent.as_str().into_owned(),
            state: "downloading".into(),
            progress: 0,
            detail: format!("Preparing {} {}.", plan.agent.display_name(), plan.version),
            version: Some(plan.version.clone()),
            installed: existing.is_some(),
            selected: false,
            check: None,
        };
        let tx = self.managed_tx.clone();
        let cancel_for_worker = Arc::clone(&cancel);
        let join = match thread::Builder::new()
            .name(format!("akerflux-managed-{}", agent.as_str()))
            .spawn(move || {
                let progress_tx = tx.clone();
                let result = managed::install::install(
                    &plan,
                    existing.as_ref(),
                    &cancel_for_worker,
                    |phase, progress, detail| {
                        let _ = progress_tx.send(ManagedEvent {
                            agent,
                            job,
                            kind: ManagedEventKind::Progress {
                                state: phase.as_str().to_owned(),
                                progress,
                                detail,
                            },
                        });
                    },
                );
                let result = result.map(|install| {
                    let _ = tx.send(ManagedEvent {
                        agent,
                        job,
                        kind: ManagedEventKind::Progress {
                            state: Phase::Checking.as_str().to_owned(),
                            progress: 100,
                            detail: "Running the ACP initialize check.".into(),
                        },
                    });
                    let login_hint = managed::login_hint(plan.agent, &install);
                    let launch = agents::launch_from_fields(
                        &install.command,
                        &install.args,
                        managed_env(&connector, &install),
                    )
                    .map_err(agents::CheckError::Launch);
                    let check = match launch {
                        Ok(mut launch) => {
                            for (key, value) in &extra_env {
                                launch.env.push((key.into(), value.into()));
                            }
                            managed::check_status_with_login(
                                agents::check_launch(launch, Duration::from_secs(8)),
                                &login_hint,
                            )
                        }
                        Err(error) => managed::check_status_with_login(Err(error), &login_hint),
                    };
                    ManagedOutcome { install, check }
                });
                let _ = tx.send(ManagedEvent {
                    agent,
                    job,
                    kind: ManagedEventKind::Finished {
                        result: Box::new(result),
                    },
                });
            }) {
            Ok(join) => join,
            Err(error) => {
                return Err(format!("could not start the managed installer: {error}"));
            }
        };
        self.managed_jobs.insert(
            agent,
            ManagedJob {
                job,
                cancel,
                status: status.clone(),
                join: Some(join),
                replaces: None,
            },
        );
        self.touch();
        Ok(status)
    }

    /// Requests cancellation of one running managed installation.
    pub fn cancel_managed_install(&mut self, agent: AgentId) -> Result<ManagedStatus, String> {
        let Some(job) = self.managed_jobs.get_mut(&agent) else {
            return Err(format!(
                "no managed installation for {} is running",
                agent.display_name()
            ));
        };
        if !is_managed_running(&job.status.state) {
            return Err(format!(
                "the managed installation for {} already finished",
                agent.display_name()
            ));
        }
        job.cancel.store(true, Ordering::SeqCst);
        job.status.detail = "Cancelling the managed installation.".into();
        let status = job.status.clone();
        self.touch();
        Ok(status)
    }

    pub(super) fn apply_managed(&mut self, event: ManagedEvent) -> bool {
        let Some(mut job) = self.managed_jobs.remove(&event.agent) else {
            return false;
        };
        if job.job != event.job {
            self.managed_jobs.insert(event.agent, job);
            return false;
        }
        match event.kind {
            ManagedEventKind::Progress {
                state,
                progress,
                detail,
            } => {
                if is_managed_running(&job.status.state) {
                    job.status.state = state;
                    job.status.progress = progress;
                    job.status.detail = detail;
                }
            }
            ManagedEventKind::Finished { result } if job.replaces.is_some() => {
                let cancelled = job.cancel.load(Ordering::SeqCst);
                if let Some(join) = job.join.take() {
                    let _ = join.join();
                }
                // A cancelled update was already dismissed; keep the old one.
                if let Some(old) = job.replaces.take()
                    && !cancelled
                {
                    self.finish_adapter_update(event.agent, &old, *result);
                }
                self.touch();
                return true;
            }
            ManagedEventKind::Finished { result } => {
                let cancelled = job.cancel.load(Ordering::SeqCst);
                match *result {
                    Err(error) => {
                        let cancelled = cancelled || matches!(error, InstallError::Cancelled);
                        let persisted = self.managed.get(event.agent.template_key());
                        job.status.state = if cancelled {
                            "cancelled".into()
                        } else {
                            "failed".into()
                        };
                        job.status.progress = 0;
                        job.status.installed = persisted.is_some();
                        job.status.version = persisted.map(|record| record.version.clone());
                        job.status.detail = if cancelled {
                            "Installation cancelled. The previous connection and settings were kept."
                                .into()
                        } else {
                            format!(
                                "Installation failed: {error}. The previous connection and settings were kept."
                            )
                        };
                    }
                    Ok(outcome) => {
                        let record = outcome.install;
                        job.status.installed = true;
                        job.status.version = Some(record.version.clone());
                        if cancelled {
                            self.managed.upsert(record);
                            job.status.state = "cancelled".into();
                            job.status.progress = 0;
                            job.status.detail = "Installation completed after cancellation; the previous connection and settings were kept.".into();
                        } else if outcome.check.outcome == "available" {
                            self.managed.upsert(record.clone());
                            let previous = self.agent_setting(event.agent).unwrap_or_default();
                            self.upsert_agent_setting(AgentSetting {
                                id: event.agent.as_str().into_owned(),
                                enabled: true,
                                command: record.command.clone(),
                                args: record.args.clone(),
                                env: managed_env(&previous, &record).to_owned(),
                                ..previous
                            });
                            job.status.state = "installed".into();
                            job.status.progress = 100;
                            job.status.detail = format!(
                                "Installed {} {}. {}",
                                event.agent.display_name(),
                                record.version,
                                outcome.check.detail
                            );
                            job.status.selected = true;
                        } else {
                            self.managed.upsert(record);
                            job.status.state = outcome.check.outcome.clone();
                            job.status.progress = 100;
                            job.status.detail = format!(
                                "Installed, but the ACP check did not pass. {}",
                                outcome.check.detail
                            );
                        }
                        job.status.check = Some(outcome.check);
                    }
                }
                if let Some(join) = job.join.take() {
                    let _ = join.join();
                }
            }
        }
        self.managed_jobs.insert(event.agent, job);
        self.touch();
        true
    }
}

fn managed_env<'a>(setting: &'a AgentSetting, install: &'a managed::ManagedInstall) -> &'a str {
    if setting.env.is_empty() {
        &install.env
    } else {
        &setting.env
    }
}

fn is_managed_running(state: &str) -> bool {
    matches!(
        state,
        "downloading" | "verifying" | "installing" | "checking"
    )
}

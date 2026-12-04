use super::*;
use crate::agents::ConnectorTemplate;

impl Controller {
    pub fn create_connector(
        &mut self,
        template: ConnectorTemplate,
        name: String,
    ) -> Result<AgentId, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Enter a connector name.".into());
        }
        let agent = loop {
            let id = getrandom::u64().map_err(|error| error.to_string())?;
            let agent = AgentId::Connector { template, id };
            if self.agents.get(agent).is_none()
                && !self.threads().iter().any(|thread| {
                    thread.agent == agent
                        || thread.segments.iter().any(|segment| segment.agent == agent)
                })
                && !self.managed_jobs.contains_key(&agent)
            {
                break agent;
            }
        };
        // A managed adapter can live outside PATH. Reuse its executable and
        // bootstrap arguments, without copying another connector's environment.
        let managed = template
            .builtin()
            .and_then(|builtin| self.managed.get(builtin.template_key()));
        self.upsert_agent_setting(AgentSetting {
            id: agent.as_str().into_owned(),
            name: name.to_owned(),
            command: managed.map_or_else(
                || agent.adapter().to_owned(),
                |install| install.command.clone(),
            ),
            args: managed.map_or_else(
                || agent.default_args().to_owned(),
                |install| install.args.clone(),
            ),
            env: managed.map_or_else(String::new, |install| install.env.clone()),
            enabled: true,
            ..Default::default()
        });
        Ok(agent)
    }

    pub fn agent_setting(&self, agent: AgentId) -> Option<AgentSetting> {
        self.agents.get(agent).cloned().or_else(|| {
            (!self.agents.is_missing(agent)).then(|| AgentSetting {
                id: agent.as_str().into_owned(),
                command: agent.adapter().to_owned(),
                args: agent.default_args().to_owned(),
                enabled: agents::resolve(agent.cli()).is_some(),
                ..Default::default()
            })
        })
    }

    pub fn upsert_agent_setting(&mut self, setting: AgentSetting) {
        if setting.id.trim().is_empty()
            || AgentId::parse(&setting.id)
                .is_some_and(|id| self.agents.removed_builtins.contains(&id))
        {
            return;
        }
        match self
            .agents
            .agents
            .iter_mut()
            .find(|existing| existing.id == setting.id)
        {
            Some(existing) if *existing == setting => return,
            Some(existing) => *existing = setting,
            None => self.agents.agents.push(setting),
        }
        self.sync_launch_settings();
        self.touch();
    }

    pub fn remove_connector(&mut self, agent: AgentId) -> bool {
        if self.agents.get(agent).is_none() {
            return false;
        }
        let id = agent.as_str();
        self.agents.agents.retain(|setting| setting.id != id);
        if !agent.is_profile() {
            self.agents.removed_builtins.push(agent);
        }
        self.launch_env.remove(&agent);
        if self.ui.default_agent == Some(agent) {
            self.ui.default_agent = None;
        }
        self.sync_launch_settings();
        if self.import.agent == Some(agent) {
            self.close_import();
        }
        if let Some(job) = self.managed_jobs.get(&agent) {
            job.cancel.store(true, Ordering::SeqCst);
        }
        let live_segments = self
            .threads()
            .iter()
            .flat_map(|thread| &thread.segments)
            .filter(|segment| segment.agent == agent && self.workers.contains_key(&segment.id))
            .map(|segment| segment.id)
            .collect::<Vec<_>>();
        for segment in live_segments {
            self.handle_closed(segment, "the ACP connector was deleted".into());
            self.stop_worker(segment);
        }
        self.touch();
        true
    }
}

use super::{Controller, RuntimeState};
use crate::acp::wire::McpServer;
use crate::domain::{ThreadId, ThreadStatus};
use crate::mcp::connections::{Connection, ConnectionInput, Connections};

impl Controller {
    pub(crate) fn mcp_revision(&self) -> u64 {
        self.mcp_revision
    }

    pub(crate) fn mcp_connections(&self) -> Result<Connections, String> {
        let profile = self
            .profile_dir()
            .ok_or("No application profile is configured.")?;
        Connections::load(profile)
    }

    pub(crate) fn save_mcp_connection(
        &mut self,
        id: Option<&str>,
        input: ConnectionInput,
        operator: bool,
    ) -> Result<Connection, String> {
        let mut registry = self.mcp_connections()?;
        if !operator {
            let existing = id.and_then(|id| registry.get(id));
            let executable_change = existing.is_none_or(|entry| entry.input.config != input.config);
            let visibility_change =
                input.enabled_for_all != existing.is_some_and(|entry| entry.input.enabled_for_all);
            if visibility_change
                || executable_change && id.is_some_and(|id| self.mcp_is_in_use(&registry, id))
            {
                return Err("The owner must enable a connection for all agents or change an active connection's configuration.".into());
            }
        }
        if input.enabled_for_all {
            input.config.server(id.unwrap_or("new"))?;
        }
        let connection = registry.save_entry(id, input)?;
        registry.save(self.profile_dir().expect("profile checked"))?;
        self.mcp_revision = self.mcp_revision.wrapping_add(1);
        self.touch();
        Ok(connection)
    }

    pub(crate) fn remove_mcp_connection(&mut self, id: &str, operator: bool) -> Result<(), String> {
        let mut registry = self.mcp_connections()?;
        if !operator && self.mcp_is_in_use(&registry, id) {
            return Err("The owner must remove a connection that is assigned to an agent.".into());
        }
        registry.remove(id)?;
        registry.save(self.profile_dir().expect("profile checked"))?;
        for thread in &mut self.chat.threads {
            thread.mcp_connections.remove(id);
        }
        self.mcp_revision = self.mcp_revision.wrapping_add(1);
        self.touch();
        Ok(())
    }

    fn mcp_is_in_use(&self, registry: &Connections, id: &str) -> bool {
        registry
            .get(id)
            .is_some_and(|entry| entry.input.enabled_for_all)
            || self
                .threads()
                .iter()
                .any(|thread| thread.mcp_connections.contains(id))
    }

    pub(crate) fn assign_mcp_connection(
        &mut self,
        thread: ThreadId,
        id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let registry = self.mcp_connections()?;
        let entry = registry.get(id).ok_or("MCP connection not found.")?;
        if entry.input.enabled_for_all {
            return Err("This connection is enabled for all agents.".into());
        }
        let target = self
            .chat
            .thread_mut(thread)
            .ok_or("The chat is unavailable.")?;
        let previous = target.mcp_connections.clone();
        if enabled {
            entry.input.config.server(id)?;
            target.mcp_connections.insert(id.into());
        } else {
            target.mcp_connections.remove(id);
        }
        self.touch();
        if let Err(error) = self.persist_now() {
            if let Some(target) = self.chat.thread_mut(thread) {
                target.mcp_connections = previous;
            }
            return Err(error);
        }
        self.mcp_revision = self.mcp_revision.wrapping_add(1);
        if self.can_apply_mcp(thread) {
            self.apply_mcp_connections(thread)?;
        }
        Ok(())
    }

    pub(crate) fn can_apply_mcp(&self, thread: ThreadId) -> bool {
        self.thread(thread).is_some_and(|thread| {
            thread.status == ThreadStatus::Idle
                && thread.active_turn().is_none()
                && !self.pending_cli.contains_key(&thread.id)
                && thread.active_segment.is_none_or(|segment| {
                    self.workers
                        .get(&segment)
                        .is_none_or(|worker| !worker.setting_up)
                })
        })
    }

    pub(crate) fn mcp_changes_pending(&self, thread: ThreadId, registry: &Connections) -> bool {
        let Some(segment) = self.thread(thread).and_then(|thread| thread.active_segment) else {
            return false;
        };
        if !self
            .workers
            .get(&segment)
            .is_some_and(|worker| worker.state == RuntimeState::Alive)
        {
            return false;
        }
        self.applied_mcp
            .get(&thread)
            .is_some_and(|applied| *applied != self.mcp_servers_from(thread, registry))
    }

    pub(crate) fn apply_mcp_connections(&mut self, thread: ThreadId) -> Result<(), String> {
        if !self.can_apply_mcp(thread) {
            return Err("MCP connections can be applied when the chat is idle.".into());
        }
        if let Some(segment) = self.thread(thread).and_then(|thread| thread.active_segment) {
            self.stop_worker(segment);
        }
        self.connect(thread)
    }

    pub(super) fn mcp_servers_for(&self, thread: ThreadId) -> Vec<McpServer> {
        match self.mcp_connections() {
            Ok(registry) => self.mcp_servers_from(thread, &registry),
            Err(error) => {
                if self.profile_dir().is_some() {
                    eprintln!("[mcp] {error}");
                }
                self.mcp_servers.clone()
            }
        }
    }

    fn mcp_servers_from(&self, thread: ThreadId, registry: &Connections) -> Vec<McpServer> {
        let mut servers = self.mcp_servers.clone();
        if let Some(thread) = self.thread(thread) {
            servers.extend(
                registry
                    .effective(&thread.mcp_connections)
                    .filter_map(|entry| entry.input.config.server(&entry.id).ok()),
            );
        }
        servers
    }

    pub(super) fn mcp_description_hint(&self, thread: ThreadId) -> Option<String> {
        self.mcp_description_hint_for(thread, self.applied_mcp.get(&thread)?)
    }

    pub(super) fn mcp_description_hint_for(
        &self,
        thread: ThreadId,
        servers: &[McpServer],
    ) -> Option<String> {
        let registry = self.mcp_connections().ok()?;
        let assigned = &self.thread(thread)?.mcp_connections;
        let lines = registry
            .effective(assigned)
            .filter(|entry| {
                servers.iter().any(|server| match server {
                    McpServer::Stdio(server) => server.name == entry.id,
                    McpServer::Http(server) => server.name == entry.id,
                    McpServer::Sse(server) => server.name == entry.id,
                    _ => false,
                })
            })
            .map(|entry| {
                format!(
                    "- {} ({}): {}",
                    entry.input.name, entry.id, entry.input.short_description
                )
            })
            .collect::<Vec<_>>();
        (!lines.is_empty()).then(|| format!(
            "MCP connections configured for this chat:\n{}\nUse mcp.connections.show for detailed descriptions and mcp.connections.search to discover other profile entries on request.",
            lines.join("\n")
        ))
    }
}

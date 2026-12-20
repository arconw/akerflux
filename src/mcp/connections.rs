use crate::acp::wire::{
    EnvVariable, HttpHeader, McpServer, McpServerHttp, McpServerSse, McpServerStdio,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "mcp-connections.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConnectionConfig {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl ConnectionConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = |error: serde_json::Error| {
            format!(
                "Invalid MCP configuration at line {}, column {}.",
                error.line(),
                error.column()
            )
        };
        let value: serde_json::Value = serde_json::from_str(text).map_err(invalid)?;
        let config = match value.get("mcpServers").or_else(|| value.get("mcp_servers")) {
            Some(wrapper) => {
                let entries = wrapper
                    .as_object()
                    .filter(|entries| entries.len() == 1)
                    .ok_or("Paste the configuration for one MCP connection at a time.")?;
                entries.values().next().cloned().expect("single connection")
            }
            None => value,
        };
        let config: Self = serde_json::from_value(config).map_err(|_| {
            "Enter a stdio command or an HTTP/SSE URL with its connection fields.".to_owned()
        })?;
        config.validate()?;
        Ok(config)
    }

    fn kind(&self) -> &str {
        self.transport
            .as_deref()
            .unwrap_or(if self.url.is_some() { "http" } else { "stdio" })
    }

    fn validate(&self) -> Result<(), String> {
        match self.kind() {
            "stdio" if self.url.is_none() && self.headers.is_empty() => {
                if self.command.as_deref().is_none_or(|command| {
                    command.trim().is_empty() || command.chars().any(char::is_control)
                }) || self.args.iter().any(|arg| arg.contains('\0'))
                    || self.env.iter().any(|(name, value)| {
                        name.is_empty()
                            || name.contains(['=', '\0'])
                            || value.contains('\0')
                            || name.to_ascii_uppercase().starts_with("AKERFLUX_")
                    })
                {
                    return Err(
                        "Enter a stdio command and valid arguments and environment variables."
                            .into(),
                    );
                }
            }
            "http" | "sse"
                if self.command.is_none() && self.args.is_empty() && self.env.is_empty() =>
            {
                let url = self.url.as_deref().ok_or("Enter an HTTP or HTTPS URL.")?;
                crate::browser::validate_url(url)?;
                if self.headers.iter().any(|(name, value)| {
                    name.is_empty()
                        || !name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
                        })
                        || value.contains(['\r', '\n', '\0'])
                }) {
                    return Err("Enter valid HTTP headers.".into());
                }
            }
            _ => return Err("Choose one transport: stdio, HTTP or SSE.".into()),
        }
        Ok(())
    }

    pub fn server(&self, id: &str) -> Result<McpServer, String> {
        self.validate()?;
        if self.kind() == "stdio" {
            let command = self.command.as_deref().expect("validated stdio command");
            let path = crate::agents::resolve(command)
                .ok_or_else(|| format!("MCP server {id}: command not found"))?;
            let env = self
                .env
                .iter()
                .map(|(key, value)| EnvVariable::new(key, value))
                .collect();
            return Ok(McpServer::Stdio(
                McpServerStdio::new(id, path)
                    .args(self.args.clone())
                    .env(env),
            ));
        }
        let url = self.url.as_deref().expect("validated remote URL");
        let headers = self
            .headers
            .iter()
            .map(|(key, value)| HttpHeader::new(key, value))
            .collect();
        Ok(if self.kind() == "sse" {
            McpServer::Sse(McpServerSse::new(id, url).headers(headers))
        } else {
            McpServer::Http(McpServerHttp::new(id, url).headers(headers))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    #[serde(flatten)]
    pub input: ConnectionInput,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInput {
    pub name: String,
    pub short_description: String,
    #[serde(default)]
    pub long_description: String,
    pub config: ConnectionConfig,
    #[serde(default)]
    pub enabled_for_all: bool,
}

impl ConnectionInput {
    fn normalize(&mut self) -> Result<(), String> {
        self.name = self.name.trim().to_owned();
        self.short_description = self.short_description.trim().to_owned();
        self.long_description = self.long_description.trim().to_owned();
        if self.name.is_empty()
            || self.name.chars().count() > 80
            || self.name.chars().any(char::is_control)
        {
            return Err("Enter a name of up to 80 characters.".into());
        }
        if self.short_description.is_empty()
            || self.short_description.chars().count() > 240
            || self.short_description.chars().any(char::is_control)
            || self.long_description.len() > 16_384
        {
            return Err("Enter a short description of up to 240 characters and a long description of up to 16 KB.".into());
        }
        self.config.validate()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connections {
    version: u32,
    pub entries: Vec<Connection>,
}

impl Default for Connections {
    fn default() -> Self {
        Self { version: 1, entries: Vec::new() }
    }
}

impl Connections {
    pub fn path(profile: &Path) -> PathBuf {
        profile.join("config").join(FILE_NAME)
    }

    pub fn load(profile: &Path) -> Result<Self, String> {
        let path = Self::path(profile);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    entries: Vec::new(),
                });
            }
            Err(error) => return Err(error.to_string()),
        };
        let mut entries: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid MCP connections file: {error}"))?;
        if entries.version != 1 {
            return Err("Unsupported MCP connections file version.".into());
        }
        let mut ids = BTreeSet::new();
        for entry in &mut entries.entries {
            if entry.id.is_empty()
                || entry.id == "akerflux"
                || entry.id.len() > 64
                || !entry
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
                || !ids.insert(entry.id.clone())
            {
                return Err("The MCP connections file has an invalid or duplicate ID.".into());
            }
            entry.input.normalize()?;
        }
        Ok(entries)
    }

    pub fn save(&self, profile: &Path) -> Result<(), String> {
        crate::store::write_json(&Self::path(profile), self).map_err(|error| error.to_string())
    }

    pub fn get(&self, id: &str) -> Option<&Connection> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn save_entry(
        &mut self,
        id: Option<&str>,
        input: ConnectionInput,
    ) -> Result<Connection, String> {
        self.save_scoped_entry(id, input, "")
    }

    pub(crate) fn save_scoped_entry(
        &mut self,
        id: Option<&str>,
        mut input: ConnectionInput,
        prefix: &str,
    ) -> Result<Connection, String> {
        input.normalize()?;
        if self.entries.iter().any(|entry| {
            Some(entry.id.as_str()) != id
                && entry.input.name.to_lowercase() == input.name.to_lowercase()
        }) {
            return Err("An MCP connection with that name already exists.".into());
        }
        if let Some(id) = id {
            let entry = self
                .entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or("MCP connection not found.")?;
            entry.input = input;
            return Ok(entry.clone());
        }
        let slug: String = input
            .name
            .to_ascii_lowercase()
            .chars()
            .take(48)
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        let slug = slug.trim_matches('-');
        let base = if slug.is_empty() || slug == "akerflux" {
            "mcp-server"
        } else {
            slug
        };
        let base = if prefix.is_empty() {
            base.to_owned()
        } else {
            let nonce = getrandom::u32().map_err(|error| error.to_string())?;
            format!("{prefix}{nonce:08x}-{base}")
        };
        let id = (2..)
            .map(|suffix| format!("{base}-{suffix}"))
            .find(|id| self.get(id).is_none());
        let entry = Connection {
            id: if self.get(&base).is_none() {
                base
            } else {
                id.expect("unused MCP ID")
            },
            input,
        };
        self.entries.push(entry.clone());
        Ok(entry)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or("MCP connection not found.")?;
        self.entries.remove(index);
        Ok(())
    }

    pub fn effective<'a>(
        &'a self,
        assigned: &'a BTreeSet<String>,
    ) -> impl Iterator<Item = &'a Connection> {
        self.entries
            .iter()
            .filter(|entry| entry.input.enabled_for_all || assigned.contains(&entry.id))
    }
}

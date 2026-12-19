//! Standard stdio MCP server that proxies operations to the active Akerflux
//! host. Tool and resource exposure come from the profile policy.

use super::config::McpConfig;
use crate::api::{Client, Profile, RpcFailure, read_owner_token};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::{RequestContext, ServiceExt};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::sync::Mutex;

const MAX_RESOURCE_BYTES: usize = 256 * 1024;

struct Backend {
    client: Client,
}

impl Backend {
    fn connect(profile: &Profile, owner_mode: bool) -> Result<Self, String> {
        // An inherited credential always wins, regardless of caller markers.
        // Owner access requires an explicit operator flag and is unavailable
        // to an ACP agent that has lost its injected chat credential.
        let agent_context = std::env::var("AKERFLUX_CALLER").as_deref() == Ok("agent");
        let inherited = std::env::var_os("AKERFLUX_GRANT");
        if agent_context && inherited.is_none() {
            return Err("The Akerflux chat credential is missing.".into());
        }
        let mut client = Client::connect(profile).map_err(|error| error.to_string())?;
        let authenticated = if let Some(grant) = inherited {
            let grant = grant.into_string().map_err(|_| "The Akerflux credential is invalid.")?;
            client.authenticate(&grant)
        } else if owner_mode {
            let token = read_owner_token(profile).map_err(|error| error.to_string())?;
            client.authenticate(&token)
        } else {
            client.authenticate_local()
        };
        authenticated.map_err(|error| format!("MCP host authentication failed: {error}"))?;
        Ok(Self { client })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcFailure> {
        self.client.call(method, params)
    }
}

struct State {
    config: McpConfig,
    backend: Backend,
}

struct AkerfluxMcp {
    state: Mutex<State>,
}

#[derive(Clone, Debug)]
enum Route {
    Operation(String),
    Plugin {
        plugin: String,
        contribution: String,
    },
}

#[derive(Clone, Debug)]
struct Advertised {
    tool: Tool,
    route: Route,
}

impl ServerHandler for AkerfluxMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("akerflux", env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "Akerflux tools proxy operations to the active desktop or headless host. \
             MCP policy controls tool exposure; the host applies caller authority and approvals. \
             Plugin tools appear only while the plugin is running and opted in. \
             In chat replies, link to workspace code with an absolute path and a one-based line number, \
             for example [src/main.rs:42](/absolute/workspace/path/src/main.rs:42). \
             Use angle brackets around destinations containing spaces. \
             Clicking the link opens File Diff and highlights that line.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let mut state = self.lock()?;
        let tools =
            advertised_tools(&mut state).map_err(|error| McpError::internal_error(error, None))?;
        Ok(ListToolsResult::with_all_items(
            tools.into_iter().map(|entry| entry.tool).collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let mut state = self.lock()?;
        let tools =
            advertised_tools(&mut state).map_err(|error| McpError::internal_error(error, None))?;
        let name = request.name.as_ref();
        let route =
            if let Some(advertised) = tools.into_iter().find(|entry| entry.tool.name == name) {
                advertised.route
            } else if crate::api::catalog::operation(name).is_some() {
                Route::Operation(name.to_owned())
            } else {
                return Err(McpError::invalid_params(
                    format!("unknown or disabled MCP tool {name}"),
                    None,
                ));
            };
        let arguments = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let result = match route {
            Route::Operation(operation) => state.backend.call(&operation, arguments),
            Route::Plugin {
                plugin,
                contribution,
            } => {
                if !state.config.plugin_tools {
                    return Err(McpError::invalid_params(
                        "plugin tools are not enabled by the MCP policy",
                        None,
                    ));
                }
                state.backend.call(
                    "plugins.invoke",
                    json!({
                        "plugin": plugin,
                        "kind": "tool",
                        "contribution": contribution,
                        "input": arguments
                    }),
                )
            }
        };
        match result {
            Ok(value) => Ok(CallToolResult::structured(value).into()),
            Err(failure) => Ok(CallToolResult::structured_error(failure_json(&failure)).into()),
        }
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let mut state = self.lock()?;
        if !state.config.resources {
            return Ok(ListResourcesResult::default());
        }
        let mut resources = Vec::new();
        if state.config.allows("catalog.list") {
            resources.push(
                Resource::new("akerflux://catalog", "catalog")
                    .with_title("Akerflux operation catalog")
                    .with_description("Stable operation IDs, parameter schemas and errors.")
                    .with_mime_type("application/json"),
            );
        }
        if state.config.allows("threads.list") {
            resources.push(
                Resource::new("akerflux://threads", "threads")
                    .with_title("Akerflux threads")
                    .with_description("Locally known threads and the current selection.")
                    .with_mime_type("application/json"),
            );
            if state.config.allows("threads.read") {
                match state.backend.call("threads.list", json!({})) {
                    Ok(value) => {
                        for thread in value
                            .get("threads")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            let Some(id) = thread.get("id").and_then(Value::as_u64) else {
                                continue;
                            };
                            let title = thread
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or("Thread");
                            resources.push(
                                Resource::new(
                                    format!("akerflux://thread/{id}"),
                                    format!("thread-{id}"),
                                )
                                .with_title(title)
                                .with_mime_type("application/json"),
                            );
                        }
                    }
                    Err(failure) => {
                        return Err(McpError::internal_error(
                            format!("could not list threads: {}", failure.message),
                            None,
                        ));
                    }
                }
            }
        }
        if state.config.allows("plugins.list") {
            resources.push(
                Resource::new("akerflux://plugins", "plugins")
                    .with_title("Akerflux plugins")
                    .with_description("Installed plugins, capabilities and live contributions.")
                    .with_mime_type("application/json"),
            );
        }
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let mut state = self.lock()?;
        if !state.config.resources {
            return Err(McpError::invalid_params(
                "MCP resources are disabled by policy",
                None,
            ));
        }
        let (operation, params) = match request.uri.as_str() {
            "akerflux://catalog" => ("catalog.list", json!({})),
            "akerflux://threads" => ("threads.list", json!({})),
            "akerflux://plugins" => ("plugins.list", json!({})),
            uri => match uri.strip_prefix("akerflux://thread/") {
                Some(id) => {
                    let id = id.parse::<u64>().map_err(|_| {
                        McpError::invalid_params("the thread resource ID is invalid", None)
                    })?;
                    ("threads.read", json!({ "thread": id }))
                }
                None => {
                    return Err(McpError::resource_not_found(
                        format!("unknown Akerflux resource {}", request.uri),
                        None,
                    ));
                }
            },
        };
        let value = state
            .backend
            .call(operation, params)
            .map_err(|failure| McpError::internal_error(failure.message, None))?;
        let text = serde_json::to_string_pretty(&value)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        if text.len() > MAX_RESOURCE_BYTES {
            return Err(McpError::internal_error(
                "the resource exceeds the MCP output limit",
                None,
            ));
        }
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, request.uri).with_mime_type("application/json"),
        ])
        .into())
    }
}

impl AkerfluxMcp {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, McpError> {
        self.state
            .lock()
            .map_err(|_| McpError::internal_error("the MCP policy lock is poisoned", None))
    }
}

fn advertised_tools(state: &mut State) -> Result<Vec<Advertised>, String> {
    let mut tools = Vec::new();
    let mut names = BTreeSet::new();
    for spec in state.config.operations() {
        let schema = object_schema(&spec.params);
        let tool = Tool::new(
            unique_name(&format!("akerflux_{}", tool_component(spec.id)), &mut names),
            spec.summary,
            schema,
        )
        .with_title(spec.id.to_owned());
        tools.push(Advertised {
            tool,
            route: Route::Operation(spec.id.to_owned()),
        });
    }
    if state.config.plugin_tools {
        let listing = state
            .backend
            .call("plugins.list", json!({}))
            .map_err(|failure| failure.message)?;
        for plugin in listing
            .get("plugins")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if plugin.get("state").and_then(Value::as_str) != Some("running") {
                continue;
            }
            let Some(plugin_id) = plugin.get("id").and_then(Value::as_str) else {
                continue;
            };
            for contribution in plugin
                .get("contributions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if contribution.get("kind").and_then(Value::as_str) != Some("tool") {
                    continue;
                }
                let Some(id) = contribution.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let title = contribution
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(id);
                let description = contribution
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("Plugin-exported MCP tool");
                let name = plugin_tool_name(plugin_id, id);
                if !names.insert(name.clone()) {
                    continue;
                }
                let tool = Tool::new(
                    name,
                    format!("{title}: {description}"),
                    object_schema(&json!({ "type": "object", "additionalProperties": true })),
                )
                .with_title(title.to_owned());
                tools.push(Advertised {
                    tool,
                    route: Route::Plugin {
                        plugin: plugin_id.to_owned(),
                        contribution: id.to_owned(),
                    },
                });
            }
        }
    }
    Ok(tools)
}

fn object_schema(value: &Value) -> JsonObject {
    match value {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    }
}

fn tool_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn unique_name(candidate: &str, names: &mut BTreeSet<String>) -> String {
    if names.insert(candidate.to_owned()) {
        return candidate.to_owned();
    }
    let mut index = 2;
    loop {
        let name = format!("{candidate}_{index}");
        if names.insert(name.clone()) {
            return name;
        }
        index += 1;
    }
}

/// Encodes a plugin or contribution ID without collisions. Alphanumerics and
/// dashes stay readable; every other byte becomes `_xx` hex. Since `_` only
/// appears as an escape prefix, the `__` separator below cannot occur inside an
/// encoded component. Tool names therefore stay stable across lifecycle changes.
fn encode_tool_id(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' {
            encoded.push(char::from(byte));
        } else {
            encoded.push('_');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

fn plugin_tool_name(plugin_id: &str, contribution_id: &str) -> String {
    format!(
        "plugin_{}__{}",
        encode_tool_id(plugin_id),
        encode_tool_id(contribution_id)
    )
}

fn failure_json(failure: &RpcFailure) -> Value {
    let mut value = json!({
        "code": failure.machine.as_deref().unwrap_or("operation_failed"),
        "rpc_code": failure.code,
        "message": failure.message
    });
    if let Some(data) = failure.data.as_deref() {
        value["data"] = data.clone();
        for field in ["request_id", "grant_id"] {
            if let Some(detail) = data.get(field) {
                value[field] = detail.clone();
            }
        }
    }
    value
}

/// Runs the stdio MCP bridge for one profile. It connects to the active host
/// before speaking MCP, so a missing host fails fast on stderr.
pub fn serve(profile: &Profile, owner_mode: bool) -> Result<(), String> {
    let config = McpConfig::load(profile)?;
    if !config.enabled {
        return Err("MCP is disabled by the profile policy".into());
    }
    let backend = Backend::connect(profile, owner_mode)?;
    let handler = AkerfluxMcp {
        state: Mutex::new(State { config, backend }),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("could not start the MCP runtime: {error}"))?;
    runtime.block_on(async move {
        let service = handler
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|error| format!("could not initialize MCP over stdio: {error:?}"))?;
        service
            .waiting()
            .await
            .map_err(|error| format!("the MCP server task failed: {error}"))?;
        Ok(())
    })
}

/// The ACP `mcpServers` entry for new and reopened sessions. Invalid policy
/// disables MCP registration without blocking the rest of the application.
#[must_use]
pub fn acp_servers(profile: &Profile) -> Vec<crate::acp::wire::McpServer> {
    let config = match McpConfig::load(profile) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("[mcp] {error}");
            return Vec::new();
        }
    };
    if !config.enabled {
        return Vec::new();
    }
    let Ok(executable) = std::env::current_exe() else {
        eprintln!("[mcp] could not resolve the Akerflux executable for MCP registration");
        return Vec::new();
    };
    let server = crate::acp::wire::McpServerStdio::new("akerflux", executable).args(vec![
        "mcp".to_owned(),
        "serve".to_owned(),
        "--profile".to_owned(),
        profile.dir().display().to_string(),
    ]);
    vec![crate::acp::wire::McpServer::Stdio(server)]
}

/// Codex starts stdio MCP servers with an allowlist of inherited variables.
/// Its session configuration accepts variable names, while ACP stdio's `env`
/// field would put the grant value into the protocol messages.
pub(crate) fn configure_codex_launch(
    launch: &mut crate::acp::Launch,
    servers: &mut Vec<crate::acp::McpServer>,
) -> Result<(), String> {
    let Some((index, server)) = servers.iter().enumerate().find_map(|(index, server)| {
        match server {
            crate::acp::McpServer::Stdio(server)
                if server.name == "akerflux"
                    && server.env.is_empty()
                    && matches!(server.args.as_slice(), [mcp, serve, ..] if mcp == "mcp" && serve == "serve") =>
            {
                Some((index, server))
            }
            _ => None,
        }
    }) else {
        return Ok(());
    };
    let configured = launch
        .env
        .iter()
        .rev()
        .find(|(name, _)| name == "CODEX_CONFIG")
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var_os("CODEX_CONFIG"));
    let mut config = match configured.filter(|value| !value.is_empty()) {
        Some(value) => serde_json::from_slice::<JsonObject>(value.as_encoded_bytes())
            .map_err(|_| "CODEX_CONFIG must be a JSON object".to_owned())?,
        None => JsonObject::new(),
    };
    if config
        .keys()
        .any(|key| key == "mcp_servers.akerflux" || key.starts_with("mcp_servers.akerflux."))
    {
        return Ok(());
    }
    let configured_servers = config
        .entry("mcp_servers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "CODEX_CONFIG mcp_servers must be an object".to_owned())?;
    if configured_servers.contains_key("akerflux") {
        return Ok(());
    }
    let command = server.command.to_str().ok_or_else(|| {
        "Codex ACP requires a UTF-8 executable path for the Akerflux MCP server".to_owned()
    })?;
    configured_servers.insert(
        "akerflux".into(),
        json!({
            "command": command,
            "args": server.args,
            "env_vars": ["AKERFLUX_GRANT", "AKERFLUX_CALLER"],
        }),
    );
    launch.env.retain(|(name, _)| name != "CODEX_CONFIG");
    launch
        .env
        .push(("CODEX_CONFIG".into(), json!(config).to_string().into()));
    servers.remove(index);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{Launch, McpServer, McpServerStdio};

    fn test_server() -> McpServer {
        McpServer::Stdio(McpServerStdio::new("akerflux", "/bin/akerflux").args(vec![
            "mcp".into(),
            "serve".into(),
            "--profile".into(),
            "/test profile".into(),
        ]))
    }

    #[test]
    fn codex_mcp_inherits_the_chat_grant_by_name() {
        let mut launch = Launch::new("codex-acp")
            .env("AKERFLUX_GRANT", "fixture-grant")
            .env(
                "CODEX_CONFIG",
                r#"{"sandbox_mode":"read-only","mcp_servers":{"other":{"command":"/bin/other"}}}"#,
            );
        let other = McpServer::Stdio(McpServerStdio::new("external", "/bin/external"));
        let mut servers = vec![other.clone(), test_server()];

        configure_codex_launch(&mut launch, &mut servers).expect("add the Codex MCP server");

        assert_eq!(servers, vec![other]);
        let config = launch
            .env
            .iter()
            .find(|(name, _)| name == "CODEX_CONFIG")
            .unwrap();
        let raw = config.1.to_str().unwrap();
        assert!(!raw.contains("fixture-grant"));
        let config: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(config["sandbox_mode"], "read-only");
        assert_eq!(config["mcp_servers"]["other"]["command"], "/bin/other");
        assert_eq!(
            config["mcp_servers"]["akerflux"],
            json!({
                "command": "/bin/akerflux",
                "args": ["mcp", "serve", "--profile", "/test profile"],
                "env_vars": ["AKERFLUX_GRANT", "AKERFLUX_CALLER"],
            })
        );
    }

    #[test]
    fn codex_mcp_preserves_explicit_overrides_and_disabled_registration() {
        for config in [
            r#"{"mcp_servers":{"akerflux":{"enabled":false}}}"#,
            r#"{"mcp_servers.akerflux.enabled":false}"#,
        ] {
            let mut launch = Launch::new("codex-acp").env("CODEX_CONFIG", config);
            let original = launch.clone();
            let mut servers = vec![test_server()];
            configure_codex_launch(&mut launch, &mut servers).unwrap();
            assert_eq!(servers, vec![test_server()]);
            assert_eq!(launch, original);
        }

        let mut launch = Launch::new("codex-acp").env("CODEX_CONFIG", "{}");
        let original = launch.clone();
        configure_codex_launch(&mut launch, &mut Vec::new()).unwrap();
        assert_eq!(launch, original);
    }

    #[test]
    fn plugin_tool_names_are_stable_and_collision_free() {
        let dashed = plugin_tool_name("dev.example.a-b", "lookup");
        let dotted = plugin_tool_name("dev.example.a.b", "lookup");
        assert_ne!(dashed, dotted);
        assert_eq!(dashed, plugin_tool_name("dev.example.a-b", "lookup"));
        assert_eq!(dotted, plugin_tool_name("dev.example.a.b", "lookup"));

        let underscore_plugin = plugin_tool_name("dev.example.a_b", "lookup");
        let underscore_contribution = plugin_tool_name("dev.example.a", "b_lookup");
        assert_ne!(underscore_plugin, underscore_contribution);
        assert_ne!(dotted, underscore_plugin);

        for name in [dashed, dotted, underscore_plugin, underscore_contribution] {
            assert!(
                name.chars()
                    .all(|character| character.is_ascii_alphanumeric()
                        || character == '_'
                        || character == '-'),
                "{name}"
            );
        }
    }
}

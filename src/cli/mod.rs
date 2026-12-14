//! The `akerflux` terminal command tree. Human output goes to stdout; every
//! failure also writes a diagnostic to stderr, and `--json` keeps machine output
//! to one JSON value per line.

use crate::api::{Client, ClientError, Profile, RpcFailure, read_owner_token};
use crate::app::Controller;
use crate::store::Store;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
struct Globals {
    json: bool,
    profile: Option<PathBuf>,
    grant: Option<String>,
    owner: bool,
}

enum CliError {
    Usage(String),
    Unavailable(String),
    Permission,
    Remote(RpcFailure),
}

impl CliError {
    fn code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Unavailable(_) => 3,
            Self::Permission => 4,
            Self::Remote(failure) if failure.code == -32602 => 2,
            Self::Remote(failure) if matches!(failure.code, -32001 | -32011 | -32012 | -32013) => 4,
            Self::Remote(_) => 5,
        }
    }

    fn machine(&self) -> String {
        match self {
            Self::Usage(_) => "invalid_argument".into(),
            Self::Unavailable(_) => "host_unavailable".into(),
            Self::Permission => "permission_denied".into(),
            Self::Remote(failure) => failure
                .machine
                .clone()
                .unwrap_or_else(|| "operation_failed".into()),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Usage(message) | Self::Unavailable(message) => message.clone(),
            Self::Permission => "permission denied".into(),
            Self::Remote(failure) => failure.message.clone(),
        }
    }

    fn from_client(error: ClientError) -> Self {
        Self::Unavailable(error.to_string())
    }

    fn from_rpc(failure: RpcFailure) -> Self {
        let non_requestable_decision = failure.data.as_deref().is_some_and(|details| {
            details["decision_operation"] == true && details["requestable"] == false
        });
        if non_requestable_decision {
            Self::Remote(failure)
        } else if failure.is_permission_denied() {
            Self::Permission
        } else {
            Self::Remote(failure)
        }
    }
}

pub fn run(args: Vec<OsString>) -> i32 {
    let args = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let (globals, rest) = match split_globals(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            report(&Globals::default(), &error);
            return 2;
        }
    };
    match execute(&globals, &rest) {
        Ok(code) => code,
        Err(error) => {
            let code = error.code();
            report(&globals, &error);
            code
        }
    }
}

fn split_globals(args: &[String]) -> Result<(Globals, Vec<String>), CliError> {
    let mut globals = Globals::default();
    let mut rest = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => globals.json = true,
            "--owner" => globals.owner = true,
            "--profile" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| CliError::Usage("--profile requires a directory".into()))?;
                globals.profile = Some(PathBuf::from(value));
            }
            "--grant" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| CliError::Usage("--grant requires a token or @file".into()))?;
                globals.grant = Some(value.clone());
            }
            "--" => {
                rest.extend(args[index + 1..].iter().cloned());
                break;
            }
            value if value.starts_with("--profile=") => {
                globals.profile = Some(PathBuf::from(&value["--profile=".len()..]));
            }
            value if value.starts_with("--grant=") => {
                globals.grant = Some(value["--grant=".len()..].to_owned());
            }
            value => rest.push(value.to_owned()),
        }
        index += 1;
    }
    Ok((globals, rest))
}

fn execute(globals: &Globals, rest: &[String]) -> Result<i32, CliError> {
    if rest.is_empty() {
        print!("{HELP}");
        return Ok(0);
    }
    if rest
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        print!("{HELP}");
        return Ok(0);
    }
    if rest
        .iter()
        .any(|argument| argument == "--version" || argument == "-V")
    {
        println!("akerflux {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    match rest[0].as_str() {
        "help" => {
            print!("{HELP}");
            Ok(0)
        }
        "catalog" => command_catalog(globals, &rest[1..]),
        "version" | "status" => {
            let method = if rest[0] == "version" {
                "system.version"
            } else {
                "host.status"
            };
            let value = call(globals, method, json!({}))?;
            print_value(globals, &rest[0], &value);
            Ok(0)
        }
        "call" => command_call(globals, &rest[1..]),
        "host" => command_host(globals, &rest[1..]),
        "threads" => command_threads(globals, &rest[1..]),
        "queue" => command_queue(globals, &rest[1..]),
        "workspace" => command_workspace(globals, &rest[1..]),
        "sessions" => command_sessions(globals, &rest[1..]),
        "subagents" => command_subagents(globals, &rest[1..]),
        "agents" => command_agents(globals, &rest[1..]),
        "session" => command_session(globals, &rest[1..]),
        "preferences" => command_preferences(globals, &rest[1..]),
        "events" => command_events(globals, &rest[1..]),
        "permissions" => command_permissions(globals, &rest[1..]),
        "plugins" => command_plugins(globals, &rest[1..]),
        "grant" => command_grant(globals, &rest[1..]),
        "terminal" => command_terminal(globals, &rest[1..]),
        "mcp" => command_mcp(globals, &rest[1..]),
        "skill" => command_skill(globals, &rest[1..]),
        command => Err(CliError::Usage(format!("unknown command {command}"))),
    }
}

fn command_catalog(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let mut args = args.to_vec();
    let group = take_value(&mut args, "--group")?;
    if let Some(group) = &group {
        ensure_positional(&args, 0, "unexpected arguments")?;
        let _ = group;
    }
    let params = group.map_or_else(|| json!({}), |group| json!({ "group": group }));
    let value = call(globals, "catalog.list", params)?;
    print_value(globals, "catalog", &value);
    Ok(0)
}

fn command_call(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    if args.is_empty() {
        return Err(CliError::Usage("call requires an operation ID".into()));
    }
    let params = match args.get(1) {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|error| CliError::Usage(format!("invalid JSON params: {error}")))?,
        None => json!({}),
    };
    if args.len() > 2 {
        return Err(CliError::Usage("call accepts one params value".into()));
    }
    let value = call(globals, &args[0], params)?;
    print_value(globals, &args[0], &value);
    Ok(0)
}

fn command_host(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "host requires start, stop or status".into(),
        ));
    };
    match action {
        "start" | "run" => {
            if args.len() > 1 {
                return Err(CliError::Usage("host start takes no arguments".into()));
            }
            run_host(globals)
        }
        "stop" => {
            let value = call(globals, "host.stop", json!({}))?;
            print_value(globals, "host", &value);
            Ok(0)
        }
        "status" => {
            let value = call(globals, "host.status", json!({}))?;
            print_value(globals, "host", &value);
            Ok(0)
        }
        other => Err(CliError::Usage(format!("unknown host action {other}"))),
    }
}

fn run_host(globals: &Globals) -> Result<i32, CliError> {
    if std::env::var("AKERFLUX_CALLER").as_deref() == Ok("agent")
        || std::env::var_os("AKERFLUX_GRANT").is_some()
    {
        return Err(CliError::Permission);
    }
    crate::shell_env::import_login_shell_path();
    let profile = resolve_profile(globals)?;
    let mut server = crate::api::ApiServer::start(&profile).map_err(|error| match error {
        crate::api::HostStartError::AlreadyRunning { endpoint } => CliError::Unavailable(format!(
            "another Akerflux host is already running at {endpoint}"
        )),
        other => CliError::Unavailable(other.to_string()),
    })?;
    let store = Store::new(profile.store_path());
    let mut controller = Controller::production(Some(store));
    server.apply_launch_environment(&mut controller);
    controller.set_mcp_servers(crate::mcp::acp_servers(&profile));
    controller.refresh_selected_diff();
    if let Some(error) = controller.startup_error() {
        eprintln!("[store] {error}");
    }
    if globals.json {
        println!(
            "{}",
            json!({
                "event": "ready",
                "endpoint": server.endpoint(),
                "profile": profile.dir().display().to_string(),
                "pid": std::process::id(),
                "instance": server.instance()
            })
        );
        let _ = std::io::stdout().flush();
    } else {
        eprintln!(
            "akerflux host ready: profile={} endpoint={} pid={}",
            profile.dir().display(),
            server.endpoint(),
            std::process::id()
        );
    }
    let mut last_save = Instant::now();
    loop {
        let worker_changed = controller.poll();
        let api_changed = server.poll(&mut controller);
        if worker_changed || api_changed {
            server.publish(&mut controller);
        }
        if api_changed || last_save.elapsed() >= Duration::from_millis(500) {
            if let Err(error) = controller.autosave() {
                eprintln!("[store] {error}");
            }
            last_save = Instant::now();
        }
        if server.shutdown_requested() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Err(error) = controller.save() {
        eprintln!("[store] {error}");
    }
    controller.shutdown();
    drop(server);
    Ok(0)
}

fn command_threads(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "threads requires list, resolve, create, select, read, edit, rename, switch, fork, delete, send, stop or compact".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "list" => {
            let value = call(globals, "threads.list", json!({}))?;
            print_value(globals, "threads.list", &value);
        }
        "resolve" => {
            let thread = take_positional(&mut rest, "thread")?;
            ensure_positional(&rest, 0, "threads resolve takes one thread ID")?;
            let value = call(
                globals,
                "threads.resolve",
                json!({ "thread": parse_u64(&thread, "thread")? }),
            )?;
            print_value(globals, "threads.resolve", &value);
        }
        "create" => {
            let agent = take_positional(&mut rest, "agent")?;
            let workspace = rest.first().cloned().unwrap_or_else(current_directory);
            if rest.len() > 1 {
                return Err(CliError::Usage(
                    "threads create accepts one workspace".into(),
                ));
            }
            let value = call(
                globals,
                "threads.create",
                json!({ "agent": agent, "workspace": workspace }),
            )?;
            print_value(globals, "threads.create", &value);
        }
        "select" => {
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(globals, "threads.select", json!({ "thread": id }))?;
            print_value(globals, "threads.select", &value);
        }
        "read" => {
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(globals, "threads.read", json!({ "thread": id }))?;
            print_value(globals, "threads.read", &value);
        }
        "rename" => {
            let thread = take_positional(&mut rest, "thread")?;
            let title = take_text(&rest, "title")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(
                globals,
                "threads.rename",
                json!({ "thread": id, "title": title }),
            )?;
            print_value(globals, "threads.rename", &value);
        }
        "edit" => {
            let title = take_value(&mut rest, "--title")?;
            let agent = take_value(&mut rest, "--agent")?;
            let carry = !take_switch(&mut rest, "--no-carry");
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let title = title.unwrap_or_else(|| rest.join(" "));
            if title.trim().is_empty() {
                return Err(CliError::Usage("threads edit requires a title".into()));
            }
            let mut params = json!({ "thread": id, "title": title, "carry_context": carry });
            if let Some(agent) = agent {
                params["agent"] = json!(agent);
            }
            let value = call(globals, "threads.edit", params)?;
            print_value(globals, "threads.edit", &value);
        }
        "switch" => {
            let agent = take_value(&mut rest, "--agent")?;
            let carry = !take_switch(&mut rest, "--no-carry");
            let thread = take_positional(&mut rest, "thread")?;
            let agent = agent
                .or_else(|| rest.first().cloned())
                .ok_or_else(|| CliError::Usage("threads switch requires an agent".into()))?;
            if rest.len() > 1 {
                return Err(CliError::Usage("threads switch accepts one agent".into()));
            }
            let id = parse_u64(&thread, "thread")?;
            let value = call(
                globals,
                "threads.switch",
                json!({ "thread": id, "agent": agent, "carry_context": carry }),
            )?;
            print_value(globals, "threads.switch", &value);
        }
        "fork" => {
            let title = take_value(&mut rest, "--title")?;
            let agent = take_value(&mut rest, "--agent")?;
            let thread = take_positional(&mut rest, "thread")?;
            let anchor = take_positional(&mut rest, "anchor")?;
            let id = parse_u64(&thread, "thread")?;
            let anchor = parse_u64(&anchor, "anchor")?;
            let mut params = json!({ "thread": id, "anchor": anchor });
            if let Some(title) = title {
                params["title"] = json!(title);
            }
            if let Some(agent) = agent {
                params["agent"] = json!(agent);
            }
            let value = call(globals, "threads.fork", params)?;
            print_value(globals, "threads.fork", &value);
        }
        "delete" => {
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(globals, "threads.delete", json!({ "thread": id }))?;
            print_value(globals, "threads.delete", &value);
        }
        "send" => {
            let thread = take_positional(&mut rest, "thread")?;
            let text = take_text(&rest, "text")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(
                globals,
                "threads.send",
                json!({ "thread": id, "text": text }),
            )?;
            print_value(globals, "threads.send", &value);
        }
        "stop" => {
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(globals, "threads.stop", json!({ "thread": id }))?;
            print_value(globals, "threads.stop", &value);
        }
        "compact" => {
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(globals, "threads.compact", json!({ "thread": id }))?;
            print_value(globals, "threads.compact", &value);
        }
        other => return Err(CliError::Usage(format!("unknown threads action {other}"))),
    }
    Ok(0)
}

fn command_queue(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "queue requires list, edit, remove or send-now".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "list" => {
            let thread = take_positional(&mut rest, "thread")?;
            let id = parse_u64(&thread, "thread")?;
            let value = call(globals, "queue.list", json!({ "thread": id }))?;
            print_value(globals, "queue.list", &value);
        }
        "edit" => {
            let thread = take_positional(&mut rest, "thread")?;
            let entry = take_positional(&mut rest, "entry")?;
            let text = take_text(&rest, "text")?;
            let value = call(
                globals,
                "queue.edit",
                json!({
                    "thread": parse_u64(&thread, "thread")?,
                    "entry": parse_u64(&entry, "entry")?,
                    "text": text
                }),
            )?;
            print_value(globals, "queue.edit", &value);
        }
        "remove" => {
            let thread = take_positional(&mut rest, "thread")?;
            let entry = take_positional(&mut rest, "entry")?;
            let value = call(
                globals,
                "queue.remove",
                json!({
                    "thread": parse_u64(&thread, "thread")?,
                    "entry": parse_u64(&entry, "entry")?
                }),
            )?;
            print_value(globals, "queue.remove", &value);
        }
        "send-now" => {
            let thread = take_positional(&mut rest, "thread")?;
            let entry = take_positional(&mut rest, "entry")?;
            let value = call(
                globals,
                "queue.send_now",
                json!({
                    "thread": parse_u64(&thread, "thread")?,
                    "entry": parse_u64(&entry, "entry")?
                }),
            )?;
            print_value(globals, "queue.send_now", &value);
        }
        other => return Err(CliError::Usage(format!("unknown queue action {other}"))),
    }
    Ok(0)
}

fn command_workspace(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("workspace requires set or diff".into()));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "set" => {
            let thread = take_positional(&mut rest, "thread")?;
            let workspace = take_positional(&mut rest, "workspace")?;
            let value = call(
                globals,
                "workspace.set",
                json!({ "thread": parse_u64(&thread, "thread")?, "workspace": workspace }),
            )?;
            print_value(globals, "workspace.set", &value);
        }
        "diff" => {
            let refresh = take_switch(&mut rest, "--refresh");
            let thread = take_positional(&mut rest, "thread")?;
            let method = if refresh { "diff.refresh" } else { "diff.get" };
            let value = call(
                globals,
                method,
                json!({ "thread": parse_u64(&thread, "thread")? }),
            )?;
            print_value(globals, method, &value);
        }
        other => return Err(CliError::Usage(format!("unknown workspace action {other}"))),
    }
    Ok(0)
}

fn command_subagents(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "subagents requires connectors, list, create, read, send, stop, watch, wait or delete"
                .into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    if action == "wait" {
        return command_subagents_wait(globals, &rest);
    }
    let params = match action {
        "connectors" | "list" => {
            ensure_positional(&rest, 0, "unexpected subagent arguments")?;
            json!({})
        }
        "create" => {
            let model = take_value(&mut rest, "--model")?;
            let effort = take_value(&mut rest, "--effort")?;
            let agent = take_positional(&mut rest, "connector ID")?;
            let title = take_positional(&mut rest, "title")?;
            ensure_positional(&rest, 0, "subagents create takes a connector ID and title")?;
            let mut params = json!({"agent": agent, "title": title});
            if let Some(model) = model {
                params["model"] = json!(model);
            }
            if let Some(effort) = effort {
                params["effort"] = json!(effort);
            }
            params
        }
        "read" | "delete" => {
            let thread = parse_u64(&take_positional(&mut rest, "thread")?, "thread")?;
            ensure_positional(&rest, 0, "unexpected subagent arguments")?;
            json!({"thread": thread})
        }
        "stop" => {
            let all = take_switch(&mut rest, "--all");
            if all {
                ensure_positional(&rest, 0, "subagents stop --all takes no thread ID")?;
                json!({"all": true})
            } else {
                let thread = parse_u64(&take_positional(&mut rest, "thread")?, "thread")?;
                ensure_positional(&rest, 0, "unexpected subagent arguments")?;
                json!({"thread": thread})
            }
        }
        "send" => {
            let thread = parse_u64(&take_positional(&mut rest, "thread")?, "thread")?;
            let text = take_positional(&mut rest, "prompt")?;
            ensure_positional(&rest, 0, "subagents send takes a thread and one prompt")?;
            json!({"thread": thread, "text": text})
        }
        "watch" => {
            let thread = parse_u64(&take_positional(&mut rest, "thread")?, "thread")?;
            ensure_positional(&rest, 0, "subagents watch takes one thread")?;
            return command_events(
                globals,
                &["watch".into(), "--scope".into(), format!("thread:{thread}")],
            );
        }
        _ => return Err(CliError::Usage(format!("unknown subagent action {action}"))),
    };
    let operation = format!("subagents.{action}");
    let value = call(globals, &operation, params)?;
    print_value(globals, &operation, &value);
    Ok(0)
}

fn command_subagents_wait(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    const DEFAULT_TIMEOUT_SECS: u64 = 600;
    const TIMEOUT_CODE: i32 = 124;
    let mut rest = args.to_vec();
    let timeout = take_value(&mut rest, "--timeout")?
        .map(|value| parse_u64(&value, "timeout"))
        .transpose()?
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    if rest.is_empty() {
        return Err(CliError::Usage(
            "subagents wait requires at least one thread".into(),
        ));
    }
    let threads = rest
        .iter()
        .map(|value| parse_u64(value, "thread"))
        .collect::<Result<Vec<_>, _>>()?;
    let scopes = threads
        .iter()
        .map(|thread| format!("thread:{thread}"))
        .collect::<Vec<_>>();
    let mut client = open_client(globals)?;
    client
        .subscribe(&scopes, None, None)
        .map_err(CliError::from_rpc)?;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let (mut states, mut running) = subagent_wait_states(globals, &mut client, &threads)?;
    loop {
        if !running {
            print_subagent_wait(globals, &states, false);
            return Ok(0);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            print_subagent_wait(globals, &states, true);
            return Ok(TIMEOUT_CODE);
        }
        match client
            .next_event_timeout(remaining)
            .map_err(CliError::from_client)?
        {
            Some(_) => {
                client.drain_events();
                (states, running) = subagent_wait_states(globals, &mut client, &threads)?;
            }
            None => {
                print_subagent_wait(globals, &states, true);
                return Ok(TIMEOUT_CODE);
            }
        }
    }
}

fn subagent_wait_states(
    globals: &Globals,
    client: &mut Client,
    threads: &[u64],
) -> Result<(Vec<Value>, bool), CliError> {
    let listed = match client.call("subagents.list", json!({})) {
        Ok(value) => value,
        Err(failure) if globals.owner && failure.is_permission_denied() => {
            return subagent_wait_states_owner(client, threads);
        }
        Err(failure) => return Err(CliError::from_rpc(failure)),
    };
    let summaries = listed
        .get("threads")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut states = Vec::with_capacity(threads.len());
    let mut running = false;
    for &thread in threads {
        let summary = summaries
            .iter()
            .find(|summary| summary.get("id").and_then(Value::as_u64) == Some(thread));
        if let Some(summary) = summary {
            let state = summary
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            running |= matches!(state, "running" | "cancelling");
            states.push(json!({
                "id": thread,
                "state": state,
                "title": summary.get("title").and_then(Value::as_str).unwrap_or("")
            }));
        } else {
            states.push(json!({ "id": thread, "state": "deleted", "title": "" }));
        }
    }
    Ok((states, running))
}

fn subagent_wait_states_owner(
    client: &mut Client,
    threads: &[u64],
) -> Result<(Vec<Value>, bool), CliError> {
    let mut states = Vec::with_capacity(threads.len());
    let mut running = false;
    for &thread in threads {
        match client.call("threads.read", json!({ "thread": thread })) {
            Ok(value) => {
                let state = value
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                running |= matches!(state, "running" | "cancelling");
                states.push(json!({
                    "id": thread,
                    "state": state,
                    "title": value.pointer("/thread/title").and_then(Value::as_str).unwrap_or("")
                }));
            }
            Err(failure) if failure.code == crate::api::error::codes::NOT_FOUND => {
                states.push(json!({ "id": thread, "state": "deleted", "title": "" }));
            }
            Err(failure) => return Err(CliError::from_rpc(failure)),
        }
    }
    Ok((states, running))
}

fn print_subagent_wait(globals: &Globals, states: &[Value], timed_out: bool) {
    if globals.json {
        println!(
            "{}",
            serde_json::to_string(&json!({ "threads": states, "timed_out": timed_out }))
                .unwrap_or_default()
        );
    } else {
        for state in states {
            println!(
                "{}\t{}\t{}",
                state.get("id").and_then(Value::as_u64).unwrap_or(0),
                state.get("state").and_then(Value::as_str).unwrap_or(""),
                state.get("title").and_then(Value::as_str).unwrap_or("")
            );
        }
        if timed_out {
            println!("timed out waiting for subagents");
        }
    }
    let _ = std::io::stdout().flush();
}

fn command_sessions(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "sessions requires list, state, resolve, import or reconnect".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "list" => {
            let more = take_switch(&mut rest, "--more");
            let agent = take_positional(&mut rest, "agent")?;
            let value = call(
                globals,
                "sessions.list",
                json!({ "agent": agent, "more": more }),
            )?;
            print_value(globals, "sessions.list", &value);
        }
        "state" | "status" => {
            ensure_positional(&rest, 0, "sessions status takes no arguments")?;
            let value = call(globals, "sessions.state", json!({}))?;
            print_value(globals, "sessions.state", &value);
        }
        "resolve" => {
            let agent = take_positional(&mut rest, "agent")?;
            let session_id = take_positional(&mut rest, "session ID")?;
            let workspace = take_positional(&mut rest, "workspace")?;
            ensure_positional(
                &rest,
                0,
                "sessions resolve takes agent, session ID and workspace",
            )?;
            let value = call(
                globals,
                "sessions.resolve",
                json!({ "agent": agent, "session_id": session_id, "workspace": workspace }),
            )?;
            print_value(globals, "sessions.resolve", &value);
        }
        "import" => {
            let listing_id = take_value(&mut rest, "--listing-id")?.ok_or_else(|| {
                CliError::Usage("sessions import requires --listing-id ID".into())
            })?;
            let index = take_positional(&mut rest, "index")?;
            ensure_positional(&rest, 0, "sessions import takes INDEX --listing-id ID")?;
            let value = call(
                globals,
                "sessions.import",
                json!({
                    "index": parse_u64(&index, "index")?,
                    "listing_id": listing_id
                }),
            )?;
            print_value(globals, "sessions.import", &value);
        }
        "reconnect" => {
            let thread = take_positional(&mut rest, "thread")?;
            let value = call(
                globals,
                "sessions.reconnect",
                json!({ "thread": parse_u64(&thread, "thread")? }),
            )?;
            print_value(globals, "sessions.reconnect", &value);
        }
        other => return Err(CliError::Usage(format!("unknown sessions action {other}"))),
    }
    Ok(0)
}

fn command_agents(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "agents requires list, config, check, catalog, install, status or cancel".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "list" => {
            let value = call(globals, "agents.list", json!({}))?;
            print_value(globals, "agents.list", &value);
        }
        "catalog" => {
            ensure_positional(&rest, 0, "agents catalog takes no arguments")?;
            let value = call(globals, "agents.catalog", json!({}))?;
            print_value(globals, "agents.catalog", &value);
        }
        "install" => {
            let wait = take_switch(&mut rest, "--wait");
            let timeout = take_value(&mut rest, "--timeout-ms")?;
            let agent = take_positional(&mut rest, "agent")?;
            ensure_positional(&rest, 0, "agents install accepts one agent")?;
            let mut value = call(globals, "agents.install", json!({ "agent": agent }))?;
            if wait {
                let timeout = match timeout {
                    Some(value) => parse_u64(&value, "timeout")?,
                    None => 600_000,
                };
                let deadline = Instant::now() + Duration::from_millis(timeout);
                while is_managed_running(&value) {
                    if Instant::now() >= deadline {
                        return Err(CliError::Usage(
                            "timed out waiting for the managed installation".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    value = call(
                        globals,
                        "agents.install.status",
                        json!({ "agent": value["install"]["agent"].clone() }),
                    )?;
                }
            }
            print_value(globals, "agents.install", &value);
        }
        "status" => {
            let agent = take_positional(&mut rest, "agent")?;
            ensure_positional(&rest, 0, "agents status accepts one agent")?;
            let value = call(globals, "agents.install.status", json!({ "agent": agent }))?;
            print_value(globals, "agents.install", &value);
        }
        "cancel" => {
            let agent = take_positional(&mut rest, "agent")?;
            ensure_positional(&rest, 0, "agents cancel accepts one agent")?;
            let value = call(globals, "agents.install.cancel", json!({ "agent": agent }))?;
            print_value(globals, "agents.install", &value);
        }
        "config" => {
            let enabled = take_value(&mut rest, "--enabled")?;
            let command = take_value(&mut rest, "--command")?;
            let args_value = take_value(&mut rest, "--args")?;
            let env = take_value(&mut rest, "--env")?;
            let agent = take_positional(&mut rest, "agent")?;
            let mut params = json!({ "agent": agent });
            if let Some(enabled) = enabled {
                params["enabled"] = json!(match enabled.as_str() {
                    "true" | "1" | "yes" => true,
                    "false" | "0" | "no" => false,
                    _ => {
                        return Err(CliError::Usage("--enabled requires true or false".into()));
                    }
                });
            }
            if let Some(command) = command {
                params["command"] = json!(command);
            }
            if let Some(args_value) = args_value {
                params["args"] = json!(args_value);
            }
            if let Some(env) = env {
                params["env"] = json!(env);
            }
            let value = call(globals, "agents.config", params)?;
            print_value(globals, "agents.config", &value);
        }
        "check" => {
            let timeout = take_value(&mut rest, "--timeout-ms")?;
            let agent = take_positional(&mut rest, "agent")?;
            let mut params = json!({ "agent": agent });
            if let Some(timeout) = timeout {
                params["timeout_ms"] = json!(parse_u64(&timeout, "timeout")?);
            }
            let value = call(globals, "agents.check", params)?;
            print_value(globals, "agents.check", &value);
        }
        other => return Err(CliError::Usage(format!("unknown agents action {other}"))),
    }
    Ok(0)
}

fn is_managed_running(value: &Value) -> bool {
    matches!(
        value["install"]["state"].as_str(),
        Some("downloading" | "verifying" | "installing" | "checking")
    )
}

fn command_session(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "session requires options or configure".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "options" => {
            let thread = take_positional(&mut rest, "thread")?;
            let value = call(
                globals,
                "session.options",
                json!({ "thread": parse_u64(&thread, "thread")? }),
            )?;
            print_value(globals, "session.options", &value);
        }
        "configure" => {
            let thread = take_positional(&mut rest, "thread")?;
            let option = take_positional(&mut rest, "option")?;
            let raw = take_positional(&mut rest, "value")?;
            let value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
            let value = call(
                globals,
                "session.configure",
                json!({
                    "thread": parse_u64(&thread, "thread")?,
                    "option": option,
                    "value": value
                }),
            )?;
            print_value(globals, "session.configure", &value);
        }
        other => return Err(CliError::Usage(format!("unknown session action {other}"))),
    }
    Ok(0)
}

fn command_preferences(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("preferences requires get or set".into()));
    };
    let rest = &args[1..];
    match action {
        "get" => {
            ensure_positional(rest, 0, "preferences get takes no arguments")?;
            let value = call(globals, "preferences.get", json!({}))?;
            print_value(globals, "preferences.get", &value);
        }
        "set" => {
            let Some(key) = rest.first().cloned() else {
                return Err(CliError::Usage("preferences set requires a key".into()));
            };
            let raw = rest
                .get(1)
                .ok_or_else(|| CliError::Usage("preferences set requires a value".into()))?;
            if rest.len() > 2 {
                return Err(CliError::Usage(
                    "preferences set accepts one key and value".into(),
                ));
            }
            let value = serde_json::from_str(raw).unwrap_or(Value::String(raw.clone()));
            let value = call(
                globals,
                "preferences.set",
                json!({ "preferences": { key: value } }),
            )?;
            print_value(globals, "preferences.set", &value);
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown preferences action {other}"
            )));
        }
    }
    Ok(0)
}

fn command_events(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("events requires watch".into()));
    };
    if action != "watch" {
        return Err(CliError::Usage(format!("unknown events action {action}")));
    }
    let mut rest = args[1..].to_vec();
    let mut scopes = Vec::new();
    while let Some(index) = rest.iter().position(|value| value == "--scope") {
        if index + 1 >= rest.len() {
            return Err(CliError::Usage("--scope requires a value".into()));
        }
        scopes.push(rest.remove(index + 1));
        rest.remove(index);
    }
    if scopes.is_empty() {
        scopes.push("app".into());
    }
    let last_seq = take_value(&mut rest, "--last-seq")?
        .map(|value| parse_u64(&value, "last-seq"))
        .transpose()?;
    let instance = take_value(&mut rest, "--instance")?;
    ensure_positional(&rest, 0, "events watch accepts no positional arguments")?;
    let mut client = open_client(globals)?;
    let subscribed = client
        .subscribe(&scopes, last_seq, instance.as_deref())
        .map_err(CliError::from_rpc)?;
    if globals.json {
        println!("{}", serde_json::to_string(&subscribed).unwrap_or_default());
        let _ = std::io::stdout().flush();
    } else {
        println!(
            "subscribed seq={} instance={} resync={}",
            subscribed.get("seq").and_then(Value::as_u64).unwrap_or(0),
            subscribed
                .get("instance")
                .and_then(Value::as_str)
                .unwrap_or(""),
            subscribed
                .get("resync")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        );
        if let Some(replay) = subscribed.get("replay").and_then(Value::as_array) {
            for event in replay {
                println!("{event}");
            }
        }
        if let Some(state) = subscribed.get("state").filter(|state| !state.is_null()) {
            println!("resync state {state}");
        }
    }
    loop {
        let event = client.next_event().map_err(CliError::from_client)?;
        if globals.json {
            println!("{}", serde_json::to_string(&event).unwrap_or_default());
        } else {
            println!("{event}");
        }
        let _ = std::io::stdout().flush();
    }
}

fn command_permissions(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "permissions requires list, resolve, request, requests, status, pending, approve, deny or audit".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "list" => {
            let thread = rest
                .first()
                .map(|value| parse_u64(value, "thread"))
                .transpose()?;
            let value = call(
                globals,
                "permissions.list",
                thread.map_or_else(|| json!({}), |thread| json!({ "thread": thread })),
            )?;
            print_value(globals, "permissions.list", &value);
        }
        "resolve" => {
            let cancel = take_switch(&mut rest, "--cancel");
            let choice = take_value(&mut rest, "--choice")?;
            let thread = take_positional(&mut rest, "thread")?;
            let permission = take_positional(&mut rest, "permission")?;
            if cancel == choice.is_some() {
                return Err(CliError::Usage(
                    "permissions resolve requires either --choice N or --cancel".into(),
                ));
            }
            let mut params = json!({
                "thread": parse_u64(&thread, "thread")?,
                "permission": parse_u64(&permission, "permission")?
            });
            if let Some(choice) = choice {
                params["choice"] = json!(parse_u64(&choice, "choice")?);
            } else {
                params["cancel"] = json!(true);
            }
            let value = call(globals, "permissions.resolve", params)?;
            print_value(globals, "permissions.resolve", &value);
        }
        "request" => {
            let capability = take_value(&mut rest, "--capability")?.ok_or_else(|| {
                CliError::Usage("permissions request requires --capability".into())
            })?;
            let target = take_value(&mut rest, "--target")?
                .ok_or_else(|| CliError::Usage("permissions request requires --target".into()))?;
            let scope = take_value(&mut rest, "--scope")?
                .ok_or_else(|| CliError::Usage("permissions request requires --scope".into()))?;
            let reason = take_value(&mut rest, "--reason")?
                .ok_or_else(|| CliError::Usage("permissions request requires --reason".into()))?;
            ensure_positional(&rest, 0, "unexpected permissions request arguments")?;
            let value = call(
                globals,
                "permissions.request",
                json!({
                    "capability": capability,
                    "target": target,
                    "scope": scope,
                    "reason": reason
                }),
            )?;
            print_value(globals, "permissions.request", &value);
        }
        "requests" | "pending" | "audit" => {
            ensure_positional(&rest, 0, "unexpected permissions arguments")?;
            let method = match action {
                "requests" => "permissions.requests",
                "pending" => "permissions.pending",
                _ => "permissions.audit",
            };
            let value = call(globals, method, json!({}))?;
            print_value(globals, method, &value);
        }
        "status" => {
            let request_id = take_positional(&mut rest, "request ID")?;
            ensure_positional(&rest, 0, "permissions status accepts one request ID")?;
            let value = call(
                globals,
                "permissions.status",
                json!({ "request_id": request_id }),
            )?;
            print_value(globals, "permissions.status", &value);
        }
        "approve" | "deny" => {
            let scope = take_value(&mut rest, "--scope")?
                .ok_or_else(|| CliError::Usage(format!("permissions {action} requires --scope")))?;
            let request_id = take_positional(&mut rest, "request ID")?;
            ensure_positional(&rest, 0, "unexpected permissions decision arguments")?;
            let method = if action == "approve" {
                "permissions.approve"
            } else {
                "permissions.deny"
            };
            let value = call(
                globals,
                method,
                json!({ "request_id": request_id, "scope": scope }),
            )?;
            print_value(globals, method, &value);
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown permissions action {other}"
            )));
        }
    }
    Ok(0)
}

fn command_mcp(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("mcp requires serve or policy".into()));
    };
    match action {
        "serve" => {
            if args.len() > 1 {
                return Err(CliError::Usage("mcp serve takes no arguments".into()));
            }
            let profile = resolve_profile(globals)?;
            if let Err(error) = crate::mcp::serve(&profile, globals.owner) {
                // stdout belongs to the MCP transport; startup diagnostics must
                // never become a malformed protocol frame.
                eprintln!("{error}");
                return Ok(1);
            }
            Ok(0)
        }
        "policy" => {
            if args.len() > 1 {
                return Err(CliError::Usage("mcp policy takes no arguments".into()));
            }
            let profile = resolve_profile(globals)?;
            let path = crate::mcp::McpConfig::path(&profile);
            let mut policy = crate::mcp::McpConfig::load(&profile).map_err(CliError::Usage)?;
            policy.allow = policy
                .operations()
                .into_iter()
                .map(|operation| operation.id.to_owned())
                .collect();
            let exposed = policy
                .allow
                .iter()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>();
            print_value(
                globals,
                "mcp.policy",
                &json!({
                    "path": path.display().to_string(),
                    "not_exposed": crate::api::catalog::operations()
                        .into_iter()
                        .filter(|operation| !exposed.contains(operation.id))
                        .map(|operation| operation.id)
                        .collect::<Vec<_>>(),
                    "policy": policy
                }),
            );
            Ok(0)
        }
        other => Err(CliError::Usage(format!("unknown mcp action {other}"))),
    }
}

fn command_plugins(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "plugins requires list, inspect, install, configure, enable, disable, update, uninstall, invoke or health".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "list" => {
            ensure_positional(&rest, 0, "plugins list takes no arguments")?;
            let value = call(globals, "plugins.list", json!({}))?;
            print_value(globals, "plugins.list", &value);
        }
        "inspect" => {
            let digest = take_value(&mut rest, "--digest")?;
            let target = take_positional(&mut rest, "source or plugin id")?;
            ensure_positional(&rest, 0, "plugins inspect accepts one target")?;
            let mut params = if looks_like_source(&target) {
                json!({ "source": absolute_source(target) })
            } else {
                json!({ "plugin": target })
            };
            if let Some(digest) = digest {
                params["digest"] = json!(digest);
            }
            let value = call(globals, "plugins.inspect", params)?;
            print_value(globals, "plugins.inspect", &value);
        }
        "install" => {
            let digest = take_value(&mut rest, "--digest")?;
            let source = take_positional(&mut rest, "source")?;
            ensure_positional(&rest, 0, "plugins install accepts one source")?;
            let mut params = json!({ "source": absolute_source(source) });
            if let Some(digest) = digest {
                params["digest"] = json!(digest);
            }
            let value = call(globals, "plugins.install", params)?;
            print_value(globals, "plugins.install", &value);
        }
        "configure" => {
            let plugin = take_positional(&mut rest, "plugin")?;
            let raw = take_positional(&mut rest, "settings JSON")?;
            ensure_positional(&rest, 0, "plugins configure accepts one settings object")?;
            let settings: Value = serde_json::from_str(&raw)
                .map_err(|error| CliError::Usage(format!("invalid settings JSON: {error}")))?;
            if !settings.is_object() {
                return Err(CliError::Usage(
                    "plugins configure requires a JSON object".into(),
                ));
            }
            let value = call(
                globals,
                "plugins.configure",
                json!({ "plugin": plugin, "settings": settings }),
            )?;
            print_value(globals, "plugins.configure", &value);
        }
        "enable" => {
            let plugin = take_positional(&mut rest, "plugin")?;
            ensure_positional(&rest, 0, "plugins enable accepts one plugin")?;
            let value = call(globals, "plugins.enable", json!({ "plugin": plugin }))?;
            print_value(globals, "plugins.enable", &value);
        }
        "disable" => {
            let plugin = take_positional(&mut rest, "plugin")?;
            ensure_positional(&rest, 0, "plugins disable accepts one plugin")?;
            let value = call(globals, "plugins.disable", json!({ "plugin": plugin }))?;
            print_value(globals, "plugins.disable", &value);
        }
        "update" => {
            let digest = take_value(&mut rest, "--digest")?;
            let accept = take_switch(&mut rest, "--accept-capabilities");
            let plugin = take_positional(&mut rest, "plugin")?;
            let source = take_positional(&mut rest, "source")?;
            ensure_positional(&rest, 0, "plugins update accepts one source")?;
            let mut params = json!({
                "plugin": plugin,
                "source": absolute_source(source),
                "accept_capabilities": accept
            });
            if let Some(digest) = digest {
                params["digest"] = json!(digest);
            }
            let value = call(globals, "plugins.update", params)?;
            print_value(globals, "plugins.update", &value);
        }
        "uninstall" => {
            let plugin = take_positional(&mut rest, "plugin")?;
            ensure_positional(&rest, 0, "plugins uninstall accepts one plugin")?;
            let value = call(globals, "plugins.uninstall", json!({ "plugin": plugin }))?;
            print_value(globals, "plugins.uninstall", &value);
        }
        "invoke" => {
            let timeout = take_value(&mut rest, "--timeout-ms")?;
            let plugin = take_positional(&mut rest, "plugin")?;
            let kind = take_positional(&mut rest, "kind")?;
            let contribution = take_positional(&mut rest, "contribution")?;
            let input = rest
                .first()
                .map(|raw| {
                    serde_json::from_str(raw)
                        .map_err(|error| CliError::Usage(format!("invalid JSON input: {error}")))
                })
                .transpose()?
                .unwrap_or(Value::Null);
            if rest.len() > 1 {
                return Err(CliError::Usage(
                    "plugins invoke accepts one input value".into(),
                ));
            }
            let mut params = json!({
                "plugin": plugin,
                "kind": kind,
                "contribution": contribution,
                "input": input
            });
            if let Some(timeout) = timeout {
                params["timeout_ms"] = json!(parse_u64(&timeout, "timeout")?);
            }
            let value = call(globals, "plugins.invoke", params)?;
            print_value(globals, "plugins.invoke", &value);
        }
        "health" => {
            let plugin = take_positional(&mut rest, "plugin")?;
            ensure_positional(&rest, 0, "plugins health accepts one plugin")?;
            let value = call(globals, "plugins.health", json!({ "plugin": plugin }))?;
            print_value(globals, "plugins.health", &value);
        }
        other => return Err(CliError::Usage(format!("unknown plugins action {other}"))),
    }
    Ok(0)
}

fn looks_like_source(value: &str) -> bool {
    let path = std::path::Path::new(value);
    path.exists()
        || value.ends_with(".tar.gz")
        || value.ends_with(".tgz")
        || value.contains(std::path::MAIN_SEPARATOR)
}

fn absolute_source(value: String) -> String {
    let path = PathBuf::from(&value);
    if path.is_absolute() {
        return value;
    }
    std::env::current_dir()
        .map(|directory| directory.join(path).display().to_string())
        .unwrap_or(value)
}

fn command_grant(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "grant requires issue, list or revoke".into(),
        ));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "issue" => {
            let caller = take_value(&mut rest, "--caller")?
                .ok_or_else(|| CliError::Usage("grant issue requires --caller".into()))?;
            let agent = take_value(&mut rest, "--agent")?;
            let label = take_value(&mut rest, "--label")?;
            let expires = take_value(&mut rest, "--expires")?;
            let inject = take_switch(&mut rest, "--inject");
            let mut allow = Vec::new();
            while let Some(index) = rest.iter().position(|value| value == "--allow") {
                if index + 1 >= rest.len() {
                    return Err(CliError::Usage(
                        "--allow requires an operation or group".into(),
                    ));
                }
                allow.push(rest.remove(index + 1));
                rest.remove(index);
            }
            ensure_positional(&rest, 0, "unexpected grant arguments")?;
            if allow.is_empty() {
                return Err(CliError::Usage(
                    "grant issue requires at least one --allow".into(),
                ));
            }
            let mut params = json!({ "caller": caller, "allow": allow });
            if let Some(agent) = agent {
                params["agent"] = json!(agent);
            }
            if let Some(label) = label {
                params["label"] = json!(label);
            }
            if let Some(expires) = expires {
                params["expires_in"] = json!(parse_u64(&expires, "expires")?);
            }
            params["inject"] = json!(inject);
            let value = call(globals, "grant.issue", params)?;
            print_value(globals, "grant.issue", &value);
        }
        "list" => {
            let approvals = take_switch(&mut rest, "--approvals");
            ensure_positional(&rest, 0, "grant list takes no arguments")?;
            let value = call(globals, "grant.list", json!({ "approvals": approvals }))?;
            print_value(globals, "grant.list", &value);
        }
        "revoke" => {
            let id = take_positional(&mut rest, "grant")?;
            let value = call(globals, "grant.revoke", json!({ "grant": id }))?;
            print_value(globals, "grant.revoke", &value);
        }
        other => return Err(CliError::Usage(format!("unknown grant action {other}"))),
    }
    Ok(0)
}

fn command_terminal(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("terminal requires policy or set".into()));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "policy" => {
            ensure_positional(&rest, 0, "terminal policy takes no arguments")?;
            let value = call(globals, "terminal.policy", json!({}))?;
            print_value(globals, "terminal.policy", &value);
        }
        "set" => {
            let all = take_switch(&mut rest, "--all");
            if all && !rest.is_empty() {
                return Err(CliError::Usage(
                    "terminal set accepts --all or explicit groups/actions, not both".into(),
                ));
            }
            let allow = if all {
                vec!["*".to_owned()]
            } else {
                rest.clone()
            };
            let value = call(globals, "terminal.set", json!({ "allow": allow }))?;
            print_value(globals, "terminal.policy", &value);
        }
        other => return Err(CliError::Usage(format!("unknown terminal action {other}"))),
    }
    Ok(0)
}

fn command_skill(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("skill requires install or show".into()));
    };
    let mut rest = args[1..].to_vec();
    match action {
        "install" => {
            let force = take_switch(&mut rest, "--force");
            let project = rest.first().cloned().unwrap_or_else(current_directory);
            ensure_positional(&rest, 1, "skill install accepts one project directory")?;
            let project = PathBuf::from(project);
            if !project.is_absolute() {
                let project = current_directory_path().join(project);
                return install_skill(globals, &project, force);
            }
            install_skill(globals, &project, force)
        }
        "show" => {
            let content = match rest.as_slice() {
                [] => SKILL,
                [topic] if topic == "subagents" => SUBAGENT_SKILL,
                _ => {
                    return Err(CliError::Usage(
                        "skill show accepts the optional topic subagents".into(),
                    ));
                }
            };
            if globals.json {
                print_value(globals, "skill.show", &json!({ "content": content }));
            } else {
                print!("{content}");
                let _ = std::io::stdout().flush();
            }
            Ok(0)
        }
        other => Err(CliError::Usage(format!("unknown skill action {other}"))),
    }
}

fn install_skill(globals: &Globals, project: &Path, force: bool) -> Result<i32, CliError> {
    if !project.is_dir() {
        return Err(CliError::Usage(format!(
            "project directory {} does not exist",
            project.display()
        )));
    }
    let target = project.join(".agents/skills/akerflux/SKILL.md");
    if let Ok(metadata) = std::fs::symlink_metadata(&target) {
        if metadata.file_type().is_symlink() {
            return Err(CliError::Usage(format!(
                "refusing to replace the symlink {}",
                target.display()
            )));
        }
        if !force {
            return Err(CliError::Usage(format!(
                "{} already exists; pass --force to replace it",
                target.display()
            )));
        }
    }
    let Some(parent) = target.parent() else {
        return Err(CliError::Usage("skill target has no parent".into()));
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        CliError::Usage(format!("could not create {}: {error}", parent.display()))
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        CliError::Usage(format!(
            "could not create a temporary skill file in {}: {error}",
            parent.display()
        ))
    })?;
    temporary.write_all(SKILL.as_bytes()).map_err(|error| {
        CliError::Usage(format!("could not write {}: {error}", target.display()))
    })?;
    temporary.as_file().sync_all().map_err(|error| {
        CliError::Usage(format!("could not sync {}: {error}", target.display()))
    })?;
    temporary.persist(&target).map_err(|error| {
        CliError::Usage(format!(
            "could not replace {}: {}",
            target.display(),
            error.error
        ))
    })?;
    if globals.json {
        print_value(
            globals,
            "skill.install",
            &json!({ "installed": true, "path": target.display().to_string() }),
        );
    } else {
        println!("{}", target.display());
        let _ = std::io::stdout().flush();
    }
    Ok(0)
}

fn current_directory_path() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn call(globals: &Globals, method: &str, params: Value) -> Result<Value, CliError> {
    let mut client = open_client(globals)?;
    client.call(method, params).map_err(CliError::from_rpc)
}

fn open_client(globals: &Globals) -> Result<Client, CliError> {
    let profile = resolve_profile(globals)?;
    let mut client = Client::connect(&profile).map_err(CliError::from_client)?;
    let grant = grant_token(globals)?;
    let agent_context = std::env::var("AKERFLUX_CALLER").as_deref() == Ok("agent");
    let token = if globals.owner {
        if agent_context || grant.is_some() {
            return Err(CliError::Permission);
        }
        read_owner_token(&profile).map_err(CliError::from_client)?
    } else if let Some(token) = grant {
        token
    } else {
        return Err(CliError::Usage(
            "operator access requires --owner; agent calls use --grant or AKERFLUX_GRANT".into(),
        ));
    };
    client.authenticate(&token).map_err(CliError::from_rpc)?;
    Ok(client)
}

fn resolve_profile(globals: &Globals) -> Result<Profile, CliError> {
    Profile::resolve(globals.profile.as_deref()).map_err(CliError::Usage)
}

fn grant_token(globals: &Globals) -> Result<Option<String>, CliError> {
    let Some(value) = globals
        .grant
        .clone()
        .or_else(|| std::env::var("AKERFLUX_GRANT").ok())
    else {
        return Ok(None);
    };
    if let Some(path) = value.strip_prefix('@') {
        let token = std::fs::read_to_string(path).map_err(|error| {
            CliError::Usage(format!("could not read the grant token {path}: {error}"))
        })?;
        return Ok(Some(token.trim().to_owned()));
    }
    Ok(Some(value))
}

fn report(globals: &Globals, error: &CliError) {
    if globals.json {
        let mut detail = json!({
            "code": error.machine(),
            "message": error.message()
        });
        if let CliError::Remote(failure) = error {
            detail["rpc_code"] = json!(failure.code);
            if let Some(data) = failure.data.as_deref() {
                for field in ["request_id", "grant_id"] {
                    if let Some(value) = data.get(field) {
                        detail[field] = value.clone();
                    }
                }
            }
        }
        println!("{}", json!({ "error": detail }));
        let _ = std::io::stdout().flush();
    }
    eprintln!("{}", error.message());
}

fn print_value(globals: &Globals, command: &str, value: &Value) {
    if globals.json {
        println!("{}", serde_json::to_string(value).unwrap_or_default());
        let _ = std::io::stdout().flush();
        return;
    }
    match command {
        "catalog" => print_catalog(value),
        "threads.list" => print_threads(value),
        "threads.read" => print_thread(value),
        "queue.list" | "queue.edit" | "queue.remove" | "queue.send_now" => print_queue(value),
        "agents.list" => print_agents(value),
        "agents.catalog" => print_agents_catalog(value),
        "agents.install" => print_managed_install(value),
        "plugins.list" => print_plugins(value),
        "preferences.get" | "preferences.set" => print_preferences(value),
        "terminal.policy" => print_terminal_policy(value),
        "mcp.policy" => {
            if let Some(path) = value.get("path").and_then(Value::as_str) {
                println!("{path}");
            }
            if let Some(policy) = value.get("policy") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(policy).unwrap_or_default()
                );
            }
            if let Some(not_exposed) = value.get("not_exposed").and_then(Value::as_array) {
                println!(
                    "not exposed: {}",
                    not_exposed
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        "grant.issue" => {
            if let Some(token) = value.get("token").and_then(Value::as_str) {
                println!("token {token}");
            }
            println!(
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_default()
            );
        }
        _ => println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        ),
    }
    let _ = std::io::stdout().flush();
}

fn print_catalog(value: &Value) {
    println!(
        "Akerflux API v{} ({})",
        value.get("version").and_then(Value::as_u64).unwrap_or(0),
        value.get("protocol").and_then(Value::as_str).unwrap_or("")
    );
    if let Some(groups) = value.get("groups").and_then(Value::as_array) {
        println!(
            "groups: {}",
            groups
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let Some(operations) = value.get("operations").and_then(Value::as_array) {
        for operation in operations {
            let id = operation.get("id").and_then(Value::as_str).unwrap_or("");
            let group = operation.get("group").and_then(Value::as_str).unwrap_or("");
            let asynchronous = operation
                .get("async")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let owner = operation
                .get("owner_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let flags = match (asynchronous, owner) {
                (true, true) => " [async, owner]",
                (true, false) => " [async]",
                (false, true) => " [owner]",
                (false, false) => "",
            };
            println!("  {id:<24} {group:<12}{flags}");
        }
    }
}

fn print_threads(value: &Value) {
    let Some(threads) = value.get("threads").and_then(Value::as_array) else {
        return;
    };
    for thread in threads {
        println!(
            "{}\t{}\t{}\t{}",
            thread.get("id").and_then(Value::as_u64).unwrap_or(0),
            thread.get("title").and_then(Value::as_str).unwrap_or(""),
            thread.get("agent").and_then(Value::as_str).unwrap_or(""),
            thread.get("state").and_then(Value::as_str).unwrap_or("")
        );
    }
}

fn print_thread(value: &Value) {
    let Some(thread) = value.get("thread") else {
        return;
    };
    println!(
        "{}\t{}\t{}\t{}",
        thread.get("id").and_then(Value::as_u64).unwrap_or(0),
        thread.get("title").and_then(Value::as_str).unwrap_or(""),
        thread.get("agent").and_then(Value::as_str).unwrap_or(""),
        value.get("state").and_then(Value::as_str).unwrap_or("")
    );
    if let Some(messages) = thread.get("messages").and_then(Value::as_array) {
        for message in messages {
            println!(
                "[{}] {}",
                message.get("kind").and_then(Value::as_str).unwrap_or(""),
                message.get("text").and_then(Value::as_str).unwrap_or("")
            );
        }
    }
}

fn print_queue(value: &Value) {
    if let Some(queue) = value.get("queue").and_then(Value::as_array) {
        for entry in queue {
            println!(
                "{}\t{}",
                entry.get("id").and_then(Value::as_u64).unwrap_or(0),
                entry.get("text").and_then(Value::as_str).unwrap_or("")
            );
        }
    }
}

fn print_agents(value: &Value) {
    let Some(agents) = value.get("agents").and_then(Value::as_array) else {
        return;
    };
    for agent in agents {
        println!(
            "{}\t{}\t{}\tenabled={} available={}",
            agent.get("id").and_then(Value::as_str).unwrap_or(""),
            agent.get("name").and_then(Value::as_str).unwrap_or(""),
            agent.get("status").and_then(Value::as_str).unwrap_or(""),
            agent
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            agent
                .get("available")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        );
    }
}

fn print_agents_catalog(value: &Value) {
    let target = value.get("target").and_then(Value::as_str).unwrap_or("");
    println!("target: {target}");
    for agent in value
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let supported = agent
            .get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        println!(
            "{}\t{}\t{}\t{}",
            agent.get("agent").and_then(Value::as_str).unwrap_or(""),
            agent.get("version").and_then(Value::as_str).unwrap_or(""),
            if supported {
                "supported"
            } else {
                "unsupported"
            },
            agent
                .get("supported_targets")
                .and_then(Value::as_array)
                .map_or_else(String::new, |targets| {
                    targets
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
        );
    }
}

fn print_managed_install(value: &Value) {
    let Some(install) = value.get("install") else {
        return;
    };
    println!(
        "{}\t{}\t{}%\t{}\t{}",
        install.get("agent").and_then(Value::as_str).unwrap_or(""),
        install.get("state").and_then(Value::as_str).unwrap_or(""),
        install.get("progress").and_then(Value::as_i64).unwrap_or(0),
        install.get("version").and_then(Value::as_str).unwrap_or(""),
        install.get("detail").and_then(Value::as_str).unwrap_or("")
    );
}

fn print_plugins(value: &Value) {
    let Some(plugins) = value.get("plugins").and_then(Value::as_array) else {
        return;
    };
    for plugin in plugins {
        println!(
            "{}\t{}\t{}\tstate={}\tenabled={}",
            plugin.get("id").and_then(Value::as_str).unwrap_or(""),
            plugin.get("version").and_then(Value::as_str).unwrap_or(""),
            plugin.get("name").and_then(Value::as_str).unwrap_or(""),
            plugin.get("state").and_then(Value::as_str).unwrap_or(""),
            plugin
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        );
        if let Some(error) = plugin.get("last_error").and_then(Value::as_str) {
            println!("  error: {error}");
        }
    }
}

fn print_preferences(value: &Value) {
    let Some(preferences) = value.get("preferences").and_then(Value::as_object) else {
        return;
    };
    for (key, value) in preferences {
        println!("{key}={}", json_scalar(value));
    }
}

fn print_terminal_policy(value: &Value) {
    let Some(groups) = value.get("groups").and_then(Value::as_array) else {
        return;
    };
    for group in groups {
        let checked = group
            .get("checked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mixed = group.get("mixed").and_then(Value::as_bool).unwrap_or(false);
        let state = if mixed {
            "~"
        } else if checked {
            "x"
        } else {
            " "
        };
        println!(
            "[{state}] {:<22} {}/{}",
            group.get("label").and_then(Value::as_str).unwrap_or(""),
            group.get("allowed").and_then(Value::as_u64).unwrap_or(0),
            group.get("total").and_then(Value::as_u64).unwrap_or(0)
        );
        if let Some(actions) = group.get("actions").and_then(Value::as_array) {
            for action in actions {
                let checked = action
                    .get("checked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                println!(
                    "    [{}] {}",
                    if checked { "x" } else { " " },
                    action.get("id").and_then(Value::as_str).unwrap_or("")
                );
            }
        }
    }
    if let Some(entries) = value.get("default_deny").and_then(Value::as_array) {
        println!("default-deny entries:");
        for entry in entries {
            println!(
                "  {}",
                entry.get("id").and_then(Value::as_str).unwrap_or("")
            );
        }
    }
}

fn json_scalar(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn take_value(args: &mut Vec<String>, flag: &str) -> Result<Option<String>, CliError> {
    let Some(index) = args.iter().position(|value| value == flag) else {
        return Ok(None);
    };
    if index + 1 >= args.len() {
        return Err(CliError::Usage(format!("{flag} requires a value")));
    }
    let value = args.remove(index + 1);
    args.remove(index);
    Ok(Some(value))
}

fn take_switch(args: &mut Vec<String>, flag: &str) -> bool {
    let Some(index) = args.iter().position(|value| value == flag) else {
        return false;
    };
    args.remove(index);
    true
}

fn take_positional(args: &mut Vec<String>, name: &str) -> Result<String, CliError> {
    if args.is_empty() {
        return Err(CliError::Usage(format!("missing {name}")));
    }
    Ok(args.remove(0))
}

fn take_text(args: &[String], name: &str) -> Result<String, CliError> {
    let text = args.join(" ");
    if text.trim().is_empty() {
        return Err(CliError::Usage(format!("missing {name}")));
    }
    Ok(text)
}

fn ensure_positional(args: &[String], index: usize, message: &str) -> Result<(), CliError> {
    if args.len() > index {
        return Err(CliError::Usage(message.into()));
    }
    Ok(())
}

fn parse_u64(value: &str, name: &str) -> Result<u64, CliError> {
    value
        .parse::<u64>()
        .map_err(|error| CliError::Usage(format!("invalid {name}: {error}")))
}

fn current_directory() -> String {
    std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| ".".into())
}

const SKILL: &str = include_str!("../../.agents/skills/akerflux/SKILL.md");
const SUBAGENT_SKILL: &str = include_str!("../../.agents/skills/akerflux/subagents.md");

const HELP: &str = "\
Akerflux local application API and terminal

Usage: akerflux [GLOBAL OPTIONS] <COMMAND> [ARGUMENTS]

Global options (before or after the command):
  --json              Print one machine-readable JSON value per line to stdout
  --profile <dir>     Use this application profile directory
  --owner             Explicitly call with operator authority
  --grant <token|@file>
                      Call as an agent with a scoped terminal grant
                      (or set AKERFLUX_GRANT)
  -h, --help          Show this help
  -V, --version       Show the application version

Commands:
  help                              Show this help
  version                           Report API and application versions
  status                            Report the running host
  catalog [--group GROUP]           List stable operation IDs and schemas
  call <operation> [JSON]           Call any catalog operation
  host start                        Run the headless state-owning host
  host stop                         Ask the host to save and exit
  host status                       Report the running host
  threads list|resolve|create|select|read
                                    Thread metadata, transcript and control operations
  threads edit|rename|switch|fork|delete|send|stop|compact
  queue list|edit|remove|send-now   Queue operations
  workspace set|diff                Workspace and diff operations
  sessions list|state|resolve|import|reconnect
                                    Adapter session import and reconnect
  sessions import INDEX --listing-id ID
                                    Import a row from the listing that issued its index
  subagents connectors|list|create|read|send|stop|watch|wait|delete
                                    Manage this chat's Akerflux subagents
  subagents stop THREAD_ID|--all  Stop one or all direct child turns
  subagents wait THREAD_ID... [--timeout SECONDS]
                                    Block until listed subagents stop running
  agents list|config|check          Adapter discovery, launch config and checks
  agents catalog                    Pinned managed packages for this platform
  agents install <agent> [--wait]   Download, verify and install a managed agent
  agents status|cancel <agent>      Managed installation progress and cancellation
  session options|configure         Live adapter session options
  preferences get|set               Persisted application preferences
  events watch                      Stream scoped change events as JSON
  permissions list|resolve          List or explicitly resolve adapter approvals
  permissions request|requests|status|pending|approve|deny|audit
                                    Manage persisted exact-scope approvals
  grant issue|list|revoke           Manage scoped terminal grants
  terminal policy                   Show the agent terminal command policy
  terminal set [--all] [group|action ...]
                                    Replace the agent terminal command policy
  skill install [PROJECT] [--force] Install the agent skill in PROJECT/.agents/skills
  skill show [subagents]            Print a bundled agent skill
  mcp serve                         Run the scoped MCP stdio bridge for this profile
  mcp policy                        Show the MCP tool/resource policy and its path
  plugins list                      List installed plugins and runtime state
  plugins inspect <source|plugin>   Validate a package or inspect an installed plugin
  plugins install <source>          Install a local directory or .tar.gz package
  plugins configure <plugin> <json> Update typed plugin settings
  plugins enable|disable <plugin>   Start or stop a plugin and its contributions
  plugins update <plugin> <source>  Stage an update with capability review
  plugins uninstall <plugin>        Remove a plugin and its data
  plugins invoke <plugin> <kind> <id> [json]
                                    Invoke a registered contribution
  plugins health <plugin>           Run a bounded live health check

Examples:
  akerflux host start --profile ~/.config/akerflux
  akerflux --owner --json threads list
  akerflux --owner --json threads send 1 \"Summarize the repository\"
  akerflux --owner --json events watch --scope threads --last-seq 0
  akerflux --owner --json grant issue --caller my-agent --agent opencode \\
      --allow threads.list --allow threads.read
  akerflux --owner --json terminal set threads queue workspace
  akerflux --owner --json terminal set --all
  akerflux skill install /path/to/project
  akerflux --owner --json plugins install /path/to/package --digest <sha256>
  akerflux --owner --json plugins enable dev.example.notes
  akerflux --owner --json mcp policy
  akerflux --owner mcp serve
  akerflux mcp serve --profile ~/.config/akerflux
  akerflux --owner --json plugins update dev.example.notes /path/to/next \\
      --accept-capabilities

Agent callers use the inherited AKERFLUX_GRANT value. ACP-launched agents are
marked as agent callers and cannot opt into owner authority. The terminal policy
applies to agent callers on top of their individual grants.


Exit statuses:
  0 success, 2 usage or argument error, 3 host unavailable,
  4 permission denied, 5 operation failed
";

//! Deterministic ACP agent fixture used by the transport tests.
//!
//! This binary never talks to a real agent. It speaks newline-delimited
//! JSON-RPC on stdio and can emulate framing, ordering and failure cases.

use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PROMPT_MARKER_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_MARKER_POLL_INTERVAL: Duration = Duration::from_millis(10);
const PROMPT_MARKER_MODE: &str = "prompt-marker";
const LIST_MARKER_MODE: &str = "list-marker-pages";
const LIST_MARKER_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_ENDLESS_MODE: &str = "list-endless";
const LIST_REPEAT_MODE: &str = "list-repeat";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = flag(&args, "--mode").unwrap_or_else(|| "basic".to_owned());
    let profile = flag(&args, "--profile").unwrap_or_else(|| "basic".to_owned());
    let marker_arg = flag(&args, "--marker-arg");
    let marker_env = std::env::var("AKERFLUX_FIXTURE_MARKER").ok();
    let marker_file = flag(&args, "--marker-file");
    let marker = marker_file.as_deref();
    let prompt_release_file = flag(&args, "--prompt-release-file").map(PathBuf::from);
    let list_release_file = flag(&args, "--list-release-file").map(PathBuf::from);
    let list_cwd = flag(&args, "--list-cwd").map(PathBuf::from);
    let list_session_id =
        flag(&args, "--list-session-id").unwrap_or_else(|| "alias-session".to_owned());

    if mode == PROMPT_MARKER_MODE && prompt_release_file.is_none() {
        eprintln!("mode {PROMPT_MARKER_MODE} requires --prompt-release-file PATH");
        return;
    }
    if mode == LIST_MARKER_MODE && list_release_file.is_none() {
        eprintln!("mode {LIST_MARKER_MODE} requires --list-release-file PATH");
        return;
    }

    if mode == "helper" {
        let executable = std::env::current_exe().expect("fixture executable path");
        if let Ok(child) = std::process::Command::new(executable)
            .args(["--mode", "hold-pipes"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .spawn()
        {
            let stderr = io::stderr();
            let mut stderr = stderr.lock();
            let _ = writeln!(stderr, "helper-pid {}", child.id());
        }
    }
    if mode == "hold-pipes" {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    if mode == "stderr" {
        let stderr = io::stderr();
        let mut stderr = stderr.lock();
        for index in 0..200 {
            let _ = writeln!(stderr, "stderr-line-{index:03} {}", "x".repeat(600));
        }
        let _ = stderr.flush();
    }
    if mode == "stderr-unterminated" {
        let stderr = io::stderr();
        let mut stderr = stderr.lock();
        let _ = stderr.write_all(&vec![b'x'; 1024 * 1024]);
        let _ = stderr.flush();
        std::thread::sleep(Duration::from_millis(20));
        let _ = stderr.write_all(b"\n");
        let _ = stderr.flush();
    }
    if mode == "exit-at-start" {
        return;
    }

    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::stdout().lock();
    let mut held = Vec::new();
    let mut pending_prompt: Option<Value> = None;
    let mut pending_steer: Option<(Option<Value>, String)> = None;
    let (mut config_model, mut config_thought) = if mode == "subagent-child" {
        ("gpt-5".to_owned(), "low".to_owned())
    } else {
        ("claude-sonnet".to_owned(), "medium".to_owned())
    };
    let mut config_fast = false;
    let mut config_mode = "ask".to_owned();
    let mut config_verbosity = "normal".to_owned();
    let mut legacy_model = "legacy-a".to_owned();
    let mut config_settle = 0u64;
    let mut set_mode_requests = 0u64;
    let mut held_config: Vec<(Option<Value>, Value, String)> = Vec::new();
    let mut active_session = "fixture-session".to_owned();
    let mut prompt_count = 0u64;
    let mut loaded = false;
    let mut client_compaction = false;

    loop {
        let Some(message) = read_message(&mut reader) else {
            break;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        match method {
            "" => {}
            "initialize" => {
                client_compaction = message
                    .pointer("/params/clientCapabilities/session/compaction")
                    .is_some_and(|value| !value.is_null());
                if client_compaction {
                    mark(marker, "client-compaction");
                }
                if mode == "slow-init" {
                    mark(marker, "initialize");
                    std::thread::sleep(Duration::from_millis(500));
                }
                let response = initialize(
                    &profile,
                    &mode,
                    marker_env.as_deref(),
                    marker_arg.as_deref(),
                );
                respond(&mut writer, id, response);
            }
            "session/new" => {
                mark(marker, "session/new");
                if let Some(servers) = message.pointer("/params/mcpServers") {
                    mark(
                        marker,
                        &format!(
                            "session/new mcp:{}",
                            serde_json::to_string(servers).unwrap_or_default()
                        ),
                    );
                }
                active_session = "fixture-session".to_owned();
                if mode == "new-fail" {
                    respond_error(&mut writer, id, -32000, "fixture session setup failure");
                    continue;
                }
                if mode == "slow-new" {
                    std::thread::sleep(Duration::from_millis(500));
                }
                let mut result = json!({ "sessionId": "fixture-session" });
                if matches!(
                    mode.as_str(),
                    "config"
                        | "config-race"
                        | "config-fail"
                        | "config-running"
                        | "config-retry-fail"
                        | "config-retry-fail-both"
                        | "config-held-success"
                        | "config-notify-fail"
                        | "subagent-child"
                        | "slow-turn"
                        | "prompt-marker"
                ) {
                    result["configOptions"] = config_options(
                        &config_model,
                        &config_thought,
                        config_fast,
                        &config_mode,
                        &config_verbosity,
                    );
                    result["modes"] = config_modes();
                    result["models"] = legacy_models(&legacy_model);
                }
                if mode == "config-out-of-order-fail" {
                    result["configOptions"] = config_options_without_mode(
                        &config_model,
                        &config_thought,
                        config_fast,
                        &config_verbosity,
                    );
                    result["modes"] = config_modes();
                }
                if mode == "modes" {
                    result["modes"] = config_modes();
                }
                if mode == "legacy-model" {
                    result["models"] = legacy_models(&legacy_model);
                }
                if mode == "legacy-authority" {
                    result["modes"] = config_modes();
                    result["models"] = legacy_models(&legacy_model);
                }
                if mode == "legacy-retry-fail" {
                    result["modes"] = config_modes();
                }
                respond(&mut writer, id, result);
                if mode.starts_with("compact") {
                    send_available_commands(&mut writer, "fixture-session");
                }
                if matches!(
                    mode.as_str(),
                    "config"
                        | "config-race"
                        | "config-fail"
                        | "config-running"
                        | "config-out-of-order-fail"
                        | "config-retry-fail"
                        | "config-retry-fail-both"
                        | "config-held-success"
                        | "config-notify-fail"
                ) {
                    send_usage(&mut writer);
                }
                if mode == "stall" {
                    std::thread::sleep(Duration::from_secs(30));
                    return;
                }
                if mode == "stall-stream" {
                    loop {
                        send_update(&mut writer, "stream");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            "session/list" => {
                mark(marker, "session/list");
                if mode == "list-delay-pages" {
                    std::thread::sleep(Duration::from_millis(300));
                }
                if let Some(cwd) = message.pointer("/params/cwd").and_then(Value::as_str) {
                    mark(marker, &format!("session/list cwd:{cwd}"));
                }
                let cursor = message
                    .pointer("/params/cursor")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if mode == LIST_MARKER_MODE && cursor.is_empty() {
                    let release_file = list_release_file
                        .as_deref()
                        .expect("the list-marker mode requires a release file");
                    if !wait_for_file(release_file, LIST_MARKER_TIMEOUT) {
                        mark(marker, "session/list marker timed out");
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture session list release marker timed out",
                        );
                        continue;
                    }
                }
                let cwd = list_cwd
                    .clone()
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| PathBuf::from("/"));
                let cwd = cwd.display().to_string();
                if mode == "list-error" {
                    respond_error(&mut writer, id, -32601, "Method not found");
                    continue;
                }
                let result = match mode.as_str() {
                    "list-title" if prompt_count > 0 => json!({
                        "sessions": [
                            { "sessionId": "other", "cwd": cwd, "title": "Another session" },
                            { "sessionId": active_session, "cwd": cwd, "title": "Listed title" }
                        ]
                    }),
                    "list-alias" => json!({
                        "sessions": [{
                            "sessionId": list_session_id,
                            "cwd": cwd,
                            "title": "Authorized alias session"
                        }]
                    }),
                    "list-delay-pages" if cursor.is_empty() => json!({
                        "sessions": [{
                            "sessionId": "slow-page-a",
                            "cwd": cwd,
                            "title": "Slow page A"
                        }],
                        "nextCursor": "slow-page-2"
                    }),
                    "list-delay-pages" if cursor == "slow-page-2" => json!({
                        "sessions": [{
                            "sessionId": "slow-page-b",
                            "cwd": cwd,
                            "title": "Slow page B"
                        }]
                    }),
                    LIST_MARKER_MODE if cursor.is_empty() => json!({
                        "sessions": [{
                            "sessionId": "marker-page-a",
                            "cwd": cwd,
                            "title": "Marker page A"
                        }],
                        "nextCursor": "marker-page-2"
                    }),
                    LIST_MARKER_MODE if cursor == "marker-page-2" => json!({
                        "sessions": [{
                            "sessionId": "marker-page-b",
                            "cwd": cwd,
                            "title": "Marker page B"
                        }]
                    }),
                    LIST_ENDLESS_MODE => endless_session_page(cursor, &cwd),
                    LIST_REPEAT_MODE => repeated_session_page(&cwd),
                    "list-pages"
                    | "list-load"
                    | "list-load-partial"
                    | "list-load-resume"
                    | "list-load-resume-exit-after-turn"
                    | "list-load-tools"
                    | "list-load-compact"
                        if cursor.is_empty() =>
                    {
                        json!({
                            "sessions": [
                                {
                                    "sessionId": "list-a",
                                    "cwd": cwd,
                                    "title": "First imported",
                                    "updatedAt": "2026-01-01T00:00:00Z"
                                },
                                {
                                    "sessionId": "list-b",
                                    "cwd": cwd,
                                    "title": "Second imported",
                                    "updatedAt": "2026-01-02T00:00:00Z"
                                }
                            ],
                            "nextCursor": "page-2"
                        })
                    }
                    "list-pages" if cursor == "page-2" => json!({
                        "sessions": [
                            {
                                "sessionId": "list-b",
                                "cwd": cwd,
                                "title": "Second imported",
                                "updatedAt": "2026-01-02T00:00:00Z"
                            },
                            {
                                "sessionId": "list-c",
                                "cwd": cwd,
                                "updatedAt": "2026-01-03T00:00:00Z"
                            }
                        ]
                    }),
                    _ => json!({ "sessions": [] }),
                };
                respond(&mut writer, id, result);
            }
            "session/load" => {
                mark(marker, "session/load");
                if let Some(cwd) = message.pointer("/params/cwd").and_then(Value::as_str) {
                    mark(marker, &format!("session/load cwd:{cwd}"));
                }
                if let Some(servers) = message.pointer("/params/mcpServers") {
                    mark(
                        marker,
                        &format!(
                            "session/load mcp:{}",
                            serde_json::to_string(servers).unwrap_or_default()
                        ),
                    );
                }
                active_session = message
                    .pointer("/params/sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("fixture-session")
                    .to_owned();
                if mode == "list-load-partial" && active_session == "list-a" {
                    respond_error(&mut writer, id, -32602, "fixture refused the listed session");
                    continue;
                }
                match mode.as_str() {
                    "list-load-tools" => send_tools_replay(&mut writer, &active_session),
                    "load-middle" => send_middle_replay(&mut writer, &active_session),
                    "load-interleaved" => send_interleaved_replay(&mut writer, &active_session),
                    _ => send_load_replay(&mut writer, &active_session),
                }
                if mode == "list-load-compact" {
                    send_available_commands(&mut writer, &active_session);
                }
                loaded = true;
                if mode == "load-slow" {
                    std::thread::sleep(Duration::from_millis(300));
                }
                respond(&mut writer, id, json!({}));
            }
            "session/resume" => {
                mark(marker, "session/resume");
                if let Some(cwd) = message.pointer("/params/cwd").and_then(Value::as_str) {
                    mark(marker, &format!("session/resume cwd:{cwd}"));
                }
                if let Some(servers) = message.pointer("/params/mcpServers") {
                    mark(
                        marker,
                        &format!(
                            "session/resume mcp:{}",
                            serde_json::to_string(servers).unwrap_or_default()
                        ),
                    );
                }
                active_session = message
                    .pointer("/params/sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("fixture-session")
                    .to_owned();
                // A real adapter reports its settings, back at their defaults.
                let mut result = json!({});
                if mode == "subagent-child" {
                    result["configOptions"] =
                        config_options("gpt-5", "low", false, "ask", "normal");
                }
                respond(&mut writer, id, result);
            }
            "session/set_title" => {
                let title = message
                    .pointer("/params/title")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                mark(marker, &format!("set_title:{title}"));
                if mode == "titles" {
                    respond(&mut writer, id, json!({ "title": title }));
                } else {
                    respond_error(&mut writer, id, -32601, "Method not found");
                }
            }
            "session/prompt" => {
                let prompt = prompt_text(&message);
                mark(marker, &format!("prompt:{prompt}"));
                mark_prompt_blocks(&message, marker);
                prompt_count = prompt_count.saturating_add(1);
                if mode.starts_with("steer") {
                    if prompt_count == 1 {
                        send_update(&mut writer, &format!("working:{prompt}"));
                        pending_prompt = id;
                        continue;
                    }
                    send_update(&mut writer, &format!("reply:{prompt}"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode.starts_with("compact") && prompt.starts_with("/compact") {
                    if matches!(mode.as_str(), "compact-cancel" | "compact-cancel-error") {
                        pending_prompt = id;
                        continue;
                    }
                    if mode == "compact-fail" {
                        respond_error(&mut writer, id, -32000, "fixture compaction failure");
                        continue;
                    }
                    if client_compaction {
                        let final_status = match mode.as_str() {
                            "compact-report-fail" => "failed",
                            "compact-report-cancel" => "cancelled",
                            _ => "completed",
                        };
                        send_compaction_updates(&mut writer, final_status);
                    }
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "load-middle" {
                    if !loaded && prompt_count == 1 {
                        send_update_with_id(&mut writer, &active_session, "middle-a", "part-a");
                        send_update_with_id(&mut writer, &active_session, "middle-c", "part-c");
                    } else {
                        send_update_for(
                            &mut writer,
                            &active_session,
                            &format!("load-middle-reply:{prompt}"),
                        );
                    }
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "load-interleaved" {
                    if !loaded && prompt_count == 1 {
                        send_interleaved_updates(&mut writer, &active_session);
                    } else {
                        send_update_for(
                            &mut writer,
                            &active_session,
                            &format!("load-interleaved-reply:{prompt}"),
                        );
                    }
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "bulk" {
                    for index in 0..400 {
                        let text = if index % 20 < 10 {
                            format!("transcript row {index}")
                        } else {
                            format!(
                                "transcript row {index}\n\n{}",
                                "Wrapped text. ".repeat(index % 30)
                            )
                        };
                        send_update_with_id(
                            &mut writer,
                            &active_session,
                            &format!("bulk-{index}"),
                            &text,
                        );
                    }
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "hang" || mode == "config-running" {
                    pending_prompt = id;
                    continue;
                }
                if matches!(mode.as_str(), "config" | "config-race" | "config-fail") {
                    send_config_update(
                        &mut writer,
                        &config_options(
                            &config_model,
                            &config_thought,
                            config_fast,
                            &config_mode,
                            &config_verbosity,
                        ),
                    );
                    send_usage(&mut writer);
                }
                if mode == "config-out-of-order-fail" {
                    send_config_update(
                        &mut writer,
                        &config_options_without_mode(
                            &config_model,
                            &config_thought,
                            config_fast,
                            &config_verbosity,
                        ),
                    );
                    send_usage(&mut writer);
                }
                if mode == "config-retry-fail" {
                    config_model = "claude-sonnet".to_owned();
                    send_config_update(
                        &mut writer,
                        &config_options(
                            &config_model,
                            &config_thought,
                            config_fast,
                            &config_mode,
                            &config_verbosity,
                        ),
                    );
                    send_usage_value(&mut writer, 6000);
                }
                if mode == "exit" {
                    return;
                }
                if mode == "permission-exit" {
                    write_permission_request(&mut writer);
                    std::thread::sleep(Duration::from_millis(200));
                    return;
                }
                if mode == "list-load-resume-exit-after-turn" {
                    send_update_for(
                        &mut writer,
                        &active_session,
                        &format!("{mode}-reply:{prompt}"),
                    );
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    if prompt_count >= 2 {
                        return;
                    }
                    continue;
                }
                if matches!(
                    mode.as_str(),
                    "load"
                        | "load-slow"
                        | "resume"
                        | "no-reconnect"
                        | "list-load"
                        | "list-load-resume"
                        | "list-load-tools"
                        | "list-load-compact"
                ) {
                    send_update_for(
                        &mut writer,
                        &active_session,
                        &format!("{mode}-reply:{prompt}"),
                    );
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "chat" {
                    chat_turn(&mut writer, id, &prompt);
                    continue;
                }
                if prompt_count == 1 && mode.starts_with("unsolicited") {
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    pending_prompt = None;
                    std::thread::sleep(Duration::from_millis(700));
                    if mode == "unsolicited-usage" {
                        send_usage_value(&mut writer, 7777);
                        send_session_info(&mut writer, &active_session, "Unsolicited info");
                        mark(marker, "unsolicited-usage-sent");
                    } else {
                        send_unsolicited_updates(&mut writer, &active_session);
                        mark(marker, "unsolicited-sent");
                        if mode == "unsolicited-permission" {
                            let outcome = request_permission(&mut reader, &mut writer);
                            mark(marker, &format!("unsolicited-permission:{outcome}"));
                            send_update_with_id(
                                &mut writer,
                                &active_session,
                                "unsolicited-final",
                                &format!("permission:{outcome}"),
                            );
                        }
                    }
                    continue;
                }
                if mode == "launch-echo" {
                    send_update(
                        &mut writer,
                        &format!(
                            "launch:{}:{}",
                            marker_arg.as_deref().unwrap_or("no-arg"),
                            marker_env.as_deref().unwrap_or("no-env")
                        ),
                    );
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "subagent-parent" && prompt_count == 1 {
                    let child_result = fixture_subagent_command_result(&[
                        "subagents",
                        "create",
                        "codex",
                        "Review",
                        "--model",
                        "claude-sonnet",
                        "--effort",
                        "max",
                    ]);
                    let child = child_result
                        .as_ref()
                        .ok()
                        .and_then(|value| value["thread"]["id"].as_u64());
                    let Some(child) = child else {
                        let detail = child_result
                            .err()
                            .unwrap_or_else(|| "subagent response had no thread ID".into());
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            &format!("fixture could not create the subagent: {detail}"),
                        );
                        continue;
                    };
                    if fixture_subagent_command(&[
                        "subagents",
                        "send",
                        &child.to_string(),
                        "Review this change",
                    ])
                    .is_none()
                    {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not send to the subagent",
                        );
                        continue;
                    }
                    send_update(&mut writer, &format!("subagent:{child}"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if matches!(
                    mode.as_str(),
                    "subagent-parent-stop" | "subagent-parent-stop-immediate"
                ) && prompt_count == 1
                {
                    let child =
                        fixture_subagent_command(&["subagents", "create", "codex", "Review"])
                            .and_then(|value| value["thread"]["id"].as_u64());
                    let Some(child) = child else {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not create the subagent",
                        );
                        continue;
                    };
                    let sent = fixture_subagent_command(&[
                        "subagents",
                        "send",
                        &child.to_string(),
                        "Review this change",
                    ]);
                    if sent.is_none() {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not send to the subagent",
                        );
                        continue;
                    }
                    let status =
                        fixture_subagent_command(&["subagents", "stop", &child.to_string()])
                            .and_then(|value| value["status"].as_str().map(str::to_owned))
                            .unwrap_or_default();
                    if mode == "subagent-parent-stop-immediate"
                        && fixture_subagent_command(&[
                            "subagents",
                            "send",
                            &child.to_string(),
                            "Continue immediately after cancellation",
                        ])
                        .is_none()
                    {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not queue the immediate child resume",
                        );
                        continue;
                    }
                    send_update(&mut writer, &format!("stopped:{child}:{status}"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if matches!(
                    mode.as_str(),
                    "subagent-parent-stop" | "subagent-parent-stop-immediate"
                ) && prompt_count == 2
                {
                    let child = fixture_subagent_command(&["subagents", "list"])
                        .and_then(|value| value["threads"][0]["id"].as_u64());
                    let sent = child.is_some_and(|child| {
                        fixture_subagent_command(&[
                            "subagents",
                            "send",
                            &child.to_string(),
                            "Continue",
                        ])
                        .is_some()
                    });
                    send_update(&mut writer, &format!("resumed:{sent}"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "subagent-parent-stop-all" && prompt_count == 1 {
                    let mut children = Vec::new();
                    for title in ["Review A", "Review B", "Review C"] {
                        let child =
                            fixture_subagent_command(&["subagents", "create", "codex", title])
                                .and_then(|value| value["thread"]["id"].as_u64());
                        let Some(child) = child else {
                            break;
                        };
                        if fixture_subagent_command(&[
                            "subagents",
                            "send",
                            &child.to_string(),
                            "Review this change",
                        ])
                        .is_none()
                            || fixture_subagent_command(&[
                                "subagents",
                                "send",
                                &child.to_string(),
                                &format!("queued follow-up for {title}"),
                            ])
                            .is_none()
                        {
                            break;
                        }
                        children.push(child);
                    }
                    let Some(idle_child) =
                        fixture_subagent_command(&["subagents", "create", "codex", "Idle child"])
                            .and_then(|value| value["thread"]["id"].as_u64())
                    else {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not create an idle subagent",
                        );
                        continue;
                    };
                    let Some(first) = fixture_subagent_command(&["subagents", "stop", "--all"])
                    else {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not stop all subagents",
                        );
                        continue;
                    };
                    let Some(repeated) = fixture_subagent_command(&["subagents", "stop", "--all"])
                    else {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture could not repeat the all-child stop",
                        );
                        continue;
                    };
                    if first["results"].as_array().map(Vec::len) != Some(children.len()) {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "bulk stop omitted a running subagent",
                        );
                        continue;
                    }
                    send_update(
                        &mut writer,
                        &format!(
                            "stopped-all:{}",
                            serde_json::to_string(&json!({
                                "idle_child": idle_child,
                                "first": first,
                                "repeated": repeated
                            }))
                            .unwrap_or_default()
                        ),
                    );
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "subagent-parent-pair" && prompt_count == 1 {
                    let mut children = Vec::new();
                    let mut failure = None;
                    for title in ["Review A", "Review B"] {
                        let result = fixture_subagent_command_result(&[
                            "subagents",
                            "create",
                            "codex",
                            title,
                            "--model",
                            "gpt-5",
                            "--effort",
                            "low",
                        ]);
                        let child = result
                            .as_ref()
                            .ok()
                            .and_then(|value| value["thread"]["id"].as_u64());
                        let Some(child) = child else {
                            failure = result
                                .err()
                                .or_else(|| Some("subagent response had no thread ID".into()));
                            break;
                        };
                        if fixture_subagent_command(&[
                            "subagents",
                            "send",
                            &child.to_string(),
                            "Review this change",
                        ])
                        .is_none()
                        {
                            break;
                        }
                        children.push(child);
                    }
                    if children.len() != 2 {
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            &format!(
                                "fixture could not create or send to the subagents: {}",
                                failure.unwrap_or_else(|| "child send failed".into())
                            ),
                        );
                        continue;
                    }
                    send_update(
                        &mut writer,
                        &format!("subagents:{}:{}", children[0], children[1]),
                    );
                    pending_prompt = id;
                    continue;
                }
                if matches!(mode.as_str(), "launch-auth" | "subagent-child") {
                    let caller = std::env::var("AKERFLUX_CALLER").unwrap_or_default();
                    let grant = std::env::var_os("AKERFLUX_GRANT").is_some();
                    let endpoint = std::env::var_os("AKERFLUX_ENDPOINT").is_some();
                    let profile = std::env::var_os("AKERFLUX_PROFILE").is_some();
                    let api_caller = fixture_cli_command(&["version"])
                        .filter(|output| output.status.success())
                        .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
                        .map(|value| {
                            format!(
                                "api-caller={}:chat={}",
                                value["caller"]["kind"].as_str().unwrap_or("unknown"),
                                value["caller"]["thread"]
                                    .as_u64()
                                    .map_or_else(|| "none".into(), |id| id.to_string())
                            )
                        })
                        .unwrap_or_else(|| "api-caller=unavailable:chat=none".into());
                    let model = if mode == "subagent-child" {
                        &config_model
                    } else {
                        &legacy_model
                    };
                    send_update(
                        &mut writer,
                        &format!(
                            "launch-auth:caller={caller}:grant={grant}:endpoint={endpoint}:profile={profile}:model={model}:effort={config_thought}:{api_caller}"
                        ),
                    );
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if matches!(mode.as_str(), "paced" | "no-embedded") {
                    send_update(&mut writer, &format!("reply:{prompt}:1"));
                    std::thread::sleep(Duration::from_millis(40));
                    send_update(&mut writer, &format!("reply:{prompt}:2"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "slow-turn" {
                    std::thread::sleep(Duration::from_millis(600));
                    send_update(&mut writer, &format!("slow-reply:{prompt}"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == PROMPT_MARKER_MODE {
                    let release_file = prompt_release_file
                        .as_deref()
                        .expect("the prompt-marker mode requires a release file");
                    if wait_for_file(release_file, PROMPT_MARKER_TIMEOUT) {
                        send_update(&mut writer, &format!("slow-reply:{prompt}"));
                        respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    } else {
                        mark(marker, "prompt marker timed out");
                        respond_error(
                            &mut writer,
                            id,
                            -32000,
                            "fixture prompt release marker timed out",
                        );
                    }
                    continue;
                }
                if mode == "fail" {
                    send_update(&mut writer, "before failure");
                    respond_error(&mut writer, id, -32000, "fixture prompt failure");
                    continue;
                }
                if mode == "late" {
                    send_update(&mut writer, "late-before");
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    send_update(&mut writer, "late-after");
                    return;
                }
                if mode == "foreign" {
                    send_update_for(&mut writer, "other-session", "foreign");
                    send_update(&mut writer, "local");
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                if mode == "oversized" {
                    let oversized = vec![b'x'; akerflux::acp::MAX_FRAME_BYTES + 1];
                    let _ = writer.write_all(&oversized);
                    let _ = writer.write_all(b"\n");
                    let _ = writer.flush();
                    send_update(&mut writer, "after-oversized");
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    pending_prompt = None;
                    continue;
                }
                if mode == "post" {
                    send_update(&mut writer, "before");
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                    send_update(&mut writer, "after");
                    pending_prompt = None;
                    continue;
                }
                if mode == "permission" {
                    let outcome = request_permission(&mut reader, &mut writer);
                    send_update(&mut writer, &format!("permission:{outcome}"));
                }
                if mode == "inbound-unknown" {
                    let response = request_unknown(&mut reader, &mut writer);
                    send_update(&mut writer, &format!("unknown:{response}"));
                }
                if mode == "malformed" {
                    let _ = writer.write_all(b"this is not json-rpc\n");
                    let _ = writer.flush();
                }
                if mode == "framing" {
                    send_framed_updates(&mut writer);
                } else if mode != "permission" && mode != "inbound-unknown" {
                    send_update(&mut writer, "Hel");
                    send_update(&mut writer, "lo");
                }
                if mode == "titles" {
                    send_session_info(&mut writer, &active_session, "Generated title");
                }
                if mode == "cancel" && prompt.contains("cancel") {
                    pending_prompt = id;
                    continue;
                }
                respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                pending_prompt = None;
            }
            "session/set_config_option" => {
                let config_id = message
                    .pointer("/params/configId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let value = message
                    .pointer("/params/value")
                    .cloned()
                    .unwrap_or(Value::Null);
                if mode == "config-fail" && config_id == "model" && value == json!("gpt-5") {
                    respond_error(&mut writer, id, -32602, "value is not allowed");
                    settle_config(&mut writer, marker, &mut config_settle, "model-failed");
                    continue;
                }
                if mode == "config-notify-fail" && config_id == "model" {
                    if value == json!("claude-haiku") {
                        config_model = "claude-haiku".to_owned();
                        let options = config_options(
                            &config_model,
                            &config_thought,
                            config_fast,
                            &config_mode,
                            &config_verbosity,
                        );
                        send_config_update(&mut writer, &options);
                        send_usage_value(&mut writer, 4001);
                        held_config.push((id, json!({}), config_id.to_owned()));
                        mark(marker, "config-held:model");
                        continue;
                    }
                    if value == json!("gpt-5") {
                        respond_error(&mut writer, id, -32602, "value is not allowed");
                        settle_config(&mut writer, marker, &mut config_settle, "model-failed");
                        if let Some((held_id, held_result, held_name)) = held_config.pop() {
                            respond(&mut writer, held_id, held_result);
                            settle_config(&mut writer, marker, &mut config_settle, &held_name);
                        }
                        continue;
                    }
                }
                if matches!(
                    mode.as_str(),
                    "config-retry-fail" | "config-retry-fail-both"
                ) && config_id == "model"
                {
                    if value == json!("claude-haiku") {
                        config_model = "claude-haiku".to_owned();
                        let options = config_options(
                            &config_model,
                            &config_thought,
                            config_fast,
                            &config_mode,
                            &config_verbosity,
                        );
                        held_config.push((
                            id,
                            json!({ "configOptions": options }),
                            config_id.to_owned(),
                        ));
                        mark(marker, "config-held:model");
                        continue;
                    }
                    if value == json!("gpt-5") {
                        let held = held_config.pop();
                        if mode == "config-retry-fail" {
                            if let Some((held_id, held_result, held_name)) = held {
                                respond(&mut writer, held_id, held_result);
                                settle_config(&mut writer, marker, &mut config_settle, &held_name);
                            }
                        } else if let Some((held_id, _, held_name)) = held {
                            respond_error(&mut writer, held_id, -32602, "value is not allowed");
                            settle_config(
                                &mut writer,
                                marker,
                                &mut config_settle,
                                &format!("{held_name}-failed"),
                            );
                        }
                        respond_error(&mut writer, id, -32602, "value is not allowed");
                        settle_config(&mut writer, marker, &mut config_settle, "model-failed");
                        continue;
                    }
                }
                if mode == "config-held-success" && config_id == "model" && value == json!("gpt-5")
                {
                    held_config.push((id, json!({}), config_id.to_owned()));
                    mark(marker, "config-held:model");
                    continue;
                }
                if mode == "config-held-success"
                    && config_id == "thought_level"
                    && value == json!("minimal")
                {
                    respond_error(&mut writer, id, -32602, "value is not allowed");
                    settle_config(&mut writer, marker, &mut config_settle, "thought-failed");
                    continue;
                }
                match config_id {
                    "model" => {
                        config_model = value.as_str().unwrap_or(&config_model).to_owned();
                        if config_model == "gpt-5"
                            && !matches!(config_thought.as_str(), "minimal" | "low" | "high")
                        {
                            config_thought = "high".to_owned();
                        } else if config_model != "gpt-5"
                            && !matches!(config_thought.as_str(), "low" | "medium" | "high" | "max")
                        {
                            config_thought = "medium".to_owned();
                        }
                    }
                    "thought_level" => {
                        config_thought = value.as_str().unwrap_or(&config_thought).to_owned();
                    }
                    "fast" => {
                        config_fast = value.as_bool().unwrap_or(config_fast);
                    }
                    "mode" => {
                        config_mode = value.as_str().unwrap_or(&config_mode).to_owned();
                    }
                    "verbosity" => {
                        config_verbosity = value.as_str().unwrap_or(&config_verbosity).to_owned();
                    }
                    _ => {
                        respond_error(&mut writer, id, -32602, "unknown configId");
                        settle_config(&mut writer, marker, &mut config_settle, "unknown");
                        continue;
                    }
                }
                let options = config_options(
                    &config_model,
                    &config_thought,
                    config_fast,
                    &config_mode,
                    &config_verbosity,
                );
                if mode == "subagent-child" && config_id == "model" {
                    send_config_update(&mut writer, &options);
                }
                if mode == "config-held-success" {
                    send_config_update(&mut writer, &options);
                    respond(&mut writer, id, json!({ "configOptions": options }));
                    settle_config(&mut writer, marker, &mut config_settle, config_id);
                    if config_id == "thought_level"
                        && let Some((held_id, _, _)) = held_config.pop()
                    {
                        config_model = "gpt-5".to_owned();
                        let held_options = config_options(
                            &config_model,
                            &config_thought,
                            config_fast,
                            &config_mode,
                            &config_verbosity,
                        );
                        respond(
                            &mut writer,
                            held_id,
                            json!({ "configOptions": held_options }),
                        );
                        settle_config(&mut writer, marker, &mut config_settle, "model");
                    }
                    continue;
                }
                if mode == "config-race" {
                    send_config_update(&mut writer, &options);
                    if held_config.is_empty() {
                        held_config.push((
                            id,
                            json!({ "configOptions": options }),
                            config_id.to_owned(),
                        ));
                        mark(marker, &format!("config-held:{config_id}"));
                        continue;
                    }
                    respond(&mut writer, id, json!({ "configOptions": options }));
                    settle_config(&mut writer, marker, &mut config_settle, config_id);
                    if let Some((held_id, held_result, held_name)) = held_config.pop() {
                        respond(&mut writer, held_id, held_result);
                        settle_config(&mut writer, marker, &mut config_settle, &held_name);
                    }
                    continue;
                }
                if mode == "config-out-of-order-fail"
                    && config_id == "model"
                    && value == json!("gpt-5")
                {
                    held_config.push((
                        id,
                        json!({ "error": { "code": -32602, "message": "value is not allowed" } }),
                        config_id.to_owned(),
                    ));
                    mark(marker, "config-held:model");
                    continue;
                }
                respond(&mut writer, id, json!({ "configOptions": options }));
                settle_config(&mut writer, marker, &mut config_settle, config_id);
            }
            "session/set_mode" => {
                set_mode_requests += 1;
                if mode == "legacy-retry-fail" && set_mode_requests > 1 {
                    respond_error(&mut writer, id, -32602, "mode is not allowed");
                    settle_config(&mut writer, marker, &mut config_settle, "mode-failed");
                    continue;
                }
                let mode_id = message
                    .pointer("/params/modeId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if mode_id.is_empty() {
                    respond_error(&mut writer, id, -32602, "modeId is required");
                    continue;
                }
                config_mode = if mode == "legacy-authority" {
                    if mode_id == "code" { "ask" } else { "code" }.to_owned()
                } else {
                    mode_id.to_owned()
                };
                send_value(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "fixture-session",
                            "update": {
                                "sessionUpdate": "current_mode_update",
                                "currentModeId": config_mode
                            }
                        }
                    }),
                );
                respond(&mut writer, id, json!({}));
                settle_config(&mut writer, marker, &mut config_settle, "mode");
                if mode == "config-out-of-order-fail"
                    && let Some((held_id, held_result, held_name)) = held_config.pop()
                {
                    let error = held_result
                        .get("error")
                        .cloned()
                        .unwrap_or_else(|| json!({ "code": -32602, "message": "failed" }));
                    respond_value_error(&mut writer, held_id, error);
                    settle_config(
                        &mut writer,
                        marker,
                        &mut config_settle,
                        &format!("{held_name}-failed"),
                    );
                }
            }
            "session/set_model" => {
                let model_id = message
                    .pointer("/params/modelId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if model_id.is_empty() {
                    respond_error(&mut writer, id, -32602, "modelId is required");
                    settle_config(&mut writer, marker, &mut config_settle, "model-failed");
                    continue;
                }
                legacy_model = if mode == "legacy-authority" {
                    if model_id == "legacy-b" {
                        "legacy-a"
                    } else {
                        "legacy-b"
                    }
                    .to_owned()
                } else {
                    model_id.to_owned()
                };
                send_value(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "fixture-session",
                            "update": {
                                "sessionUpdate": "current_model_update",
                                "currentModelId": legacy_model
                            }
                        }
                    }),
                );
                respond(&mut writer, id, json!({}));
                settle_config(&mut writer, marker, &mut config_settle, "model");
            }
            "_session/steering" => {
                let text = prompt_text(&message);
                mark(marker, &format!("steer:{text}"));
                let idle = message
                    .pointer("/params/_meta/steering/idleBehavior")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                mark(marker, &format!("steer-idle:{idle}"));
                mark_steering_blocks(&message, marker);
                if idle != "promptRequired" {
                    respond_error(
                        &mut writer,
                        id,
                        -32602,
                        "idleBehavior must be promptRequired",
                    );
                    continue;
                }
                if mode == "steer-close" {
                    mark(marker, "steer-close");
                    return;
                }
                match mode.as_str() {
                    "steer" => {
                        send_update(&mut writer, &format!("steer-applied:{text}"));
                        respond(&mut writer, id, json!({ "outcome": "injected" }));
                    }
                    "steer-cancel-late-injected" | "steer-cancel-late-required" => {
                        pending_steer = Some((id, text));
                        mark(marker, "steer-held");
                    }
                    "steer-late-required" => {
                        if let Some(prompt_id) = pending_prompt.take() {
                            respond(
                                &mut writer,
                                Some(prompt_id),
                                json!({ "stopReason": "end_turn" }),
                            );
                        }
                        respond(
                            &mut writer,
                            id,
                            json!({ "outcome": "promptRequired", "reason": "noRunningTurn" }),
                        );
                    }
                    "steer-failed" => {
                        if let Some(prompt_id) = pending_prompt.take() {
                            respond(
                                &mut writer,
                                Some(prompt_id),
                                json!({ "stopReason": "end_turn" }),
                            );
                        }
                        respond(
                            &mut writer,
                            id,
                            json!({ "outcome": "failed", "message": "fixture steer failure" }),
                        );
                    }
                    "steer-started-new" => {
                        if let Some(prompt_id) = pending_prompt.take() {
                            respond(
                                &mut writer,
                                Some(prompt_id),
                                json!({ "stopReason": "end_turn" }),
                            );
                        }
                        respond(&mut writer, id, json!({ "outcome": "startedNewTurn" }));
                    }
                    "steer-error" => {
                        if let Some(prompt_id) = pending_prompt.take() {
                            respond(
                                &mut writer,
                                Some(prompt_id),
                                json!({ "stopReason": "end_turn" }),
                            );
                        }
                        respond_error(&mut writer, id, -32000, "fixture steering failure");
                    }
                    "steer-malformed" => {
                        if let Some(prompt_id) = pending_prompt.take() {
                            respond(
                                &mut writer,
                                Some(prompt_id),
                                json!({ "stopReason": "end_turn" }),
                            );
                        }
                        respond(&mut writer, id, json!({}));
                    }
                    _ => {
                        respond(
                            &mut writer,
                            id,
                            json!({ "outcome": "promptRequired", "reason": "noRunningTurn" }),
                        );
                    }
                }
            }
            "session/cancel" => {
                if mode.starts_with("unsolicited") {
                    mark(marker, "unsolicited-cancel");
                }
                if let Some(prompt_id) = pending_prompt.take() {
                    if mode == "compact-cancel-error" {
                        respond_error(
                            &mut writer,
                            Some(prompt_id),
                            -32000,
                            "fixture compaction cancel failure",
                        );
                    } else {
                        respond(
                            &mut writer,
                            Some(prompt_id),
                            json!({ "stopReason": "cancelled" }),
                        );
                    }
                }
                if let Some((steer_id, _)) = pending_steer.take() {
                    if mode == "steer-cancel-late-injected" {
                        respond(&mut writer, steer_id, json!({ "outcome": "injected" }));
                    } else {
                        respond(
                            &mut writer,
                            steer_id,
                            json!({ "outcome": "promptRequired", "reason": "noRunningTurn" }),
                        );
                    }
                }
            }
            "test/correlate" => {
                let value = message
                    .pointer("/params/value")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if value == "one" {
                    held.push(message);
                } else if value == "two" {
                    respond(&mut writer, id, json!({ "value": "two" }));
                    if let Some(first) = held.pop() {
                        respond(
                            &mut writer,
                            first.get("id").cloned(),
                            json!({ "value": "one" }),
                        );
                    }
                }
            }
            "test/echo" => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                respond(&mut writer, id, params);
            }
            _ => {
                if id.is_some() {
                    respond_error(&mut writer, id, -32601, "Method not found");
                }
            }
        }
    }
    mark(marker, "closed");
}

fn mark(path: Option<&str>, line: &str) {
    let Some(path) = path else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if path.is_file() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(PROMPT_MARKER_POLL_INTERVAL));
    }
}

fn fixture_subagent_command(args: &[&str]) -> Option<Value> {
    fixture_subagent_command_result(args).ok()
}

fn fixture_subagent_command_result(args: &[&str]) -> Result<Value, String> {
    let deadline = Instant::now() + PROMPT_MARKER_TIMEOUT;
    loop {
        let output = fixture_cli_command(args)
            .ok_or_else(|| "could not run the CLI operation".to_owned())?;
        let value: Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("CLI returned invalid JSON: {error}"))?;
        if output.status.success() {
            return Ok(value);
        }
        if value["error"]["code"] != "permission_request_pending" {
            return Err(format!("CLI rejected the request: {value}"));
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for the owner approval".into());
        }
        std::thread::sleep(PROMPT_MARKER_POLL_INTERVAL);
    }
}

fn fixture_cli_command(args: &[&str]) -> Option<std::process::Output> {
    std::process::Command::new(std::env::var_os("AKERFLUX_CLI")?)
        .arg("--json")
        .args(args)
        .output()
        .ok()
}

fn prompt_text(message: &Value) -> String {
    let blocks = message
        .pointer("/params/prompt")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let text = blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .find(|text| {
            !text.contains("historical transcript from an earlier conversation")
                && !text.starts_with("Historical transcript:")
        })
        .or_else(|| {
            message
                .pointer("/params/prompt/0/text")
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    text.chars().take(80).collect()
}

fn mark_steering_blocks(message: &Value, marker: Option<&str>) {
    let Some(blocks) = message.pointer("/params/prompt").and_then(Value::as_array) else {
        return;
    };
    let mut kinds = Vec::with_capacity(blocks.len());
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        kinds.push(kind.to_owned());
        if kind == "image"
            && let Some(mime) = block.get("mimeType").and_then(Value::as_str)
            && block
                .get("data")
                .and_then(Value::as_str)
                .is_some_and(|data| !data.is_empty())
        {
            mark(marker, &format!("steer-image:{mime}"));
        }
    }
    mark(marker, &format!("steer-blocks:{}", kinds.join(",")));
}

fn mark_prompt_blocks(message: &Value, marker: Option<&str>) {
    let Some(blocks) = message.pointer("/params/prompt").and_then(Value::as_array) else {
        return;
    };
    let mut kinds = Vec::with_capacity(blocks.len());
    let mut handoff = false;
    let mut embedded = false;
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        kinds.push(kind.to_owned());
        match kind {
            "text" => {
                let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                if text.contains("Akerflux supports subagents across connectors.") {
                    mark(
                        marker,
                        &format!(
                            "prompt-hint:{}",
                            serde_json::to_string(text).unwrap_or_default()
                        ),
                    );
                }
                if text.contains("Akerflux skills are available in this profile.") {
                    mark(
                        marker,
                        &format!(
                            "prompt-skills:{}",
                            serde_json::to_string(text).unwrap_or_default()
                        ),
                    );
                }
                if text.contains("historical transcript from an earlier conversation") {
                    handoff = true;
                } else if text.starts_with("Historical transcript:") {
                    mark(
                        marker,
                        &format!(
                            "prompt-fallback-text:{}",
                            serde_json::to_string(text).unwrap_or_default()
                        ),
                    );
                }
            }
            "resource" => {
                embedded = true;
                let text = block
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                mark(
                    marker,
                    &format!(
                        "prompt-resource:{}",
                        serde_json::to_string(text).unwrap_or_default()
                    ),
                );
            }
            "image" => {
                if let Some(mime) = block.get("mimeType").and_then(Value::as_str)
                    && block
                        .get("data")
                        .and_then(Value::as_str)
                        .is_some_and(|data| !data.is_empty())
                {
                    mark(marker, &format!("prompt-image:{mime}"));
                }
            }
            "resource_link" => {
                if let Some(uri) = block.get("uri").and_then(Value::as_str) {
                    let mime = block.get("mimeType").and_then(Value::as_str).unwrap_or("");
                    mark(marker, &format!("prompt-link:{uri}:{mime}"));
                }
            }
            _ => {}
        }
    }
    mark(marker, &format!("prompt-blocks:{}", kinds.join(",")));
    if handoff {
        mark(
            marker,
            if embedded {
                "prompt-handoff:embedded"
            } else {
                "prompt-handoff:fallback"
            },
        );
    }
}

fn chat_turn(writer: &mut impl Write, id: Option<Value>, prompt: &str) {
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": "thought-1",
                    "content": { "type": "text", "text": "reasoning about the request\n" }
                }
            }
        }),
    );
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "plan",
                    "entries": [
                        { "content": "Inspect the request", "priority": "high", "status": "in_progress" },
                        { "content": "Report the result", "priority": "medium", "status": "pending" }
                    ]
                }
            }
        }),
    );
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tool-a",
                    "title": "Read file",
                    "kind": "read",
                    "status": "in_progress",
                    "rawInput": { "path": "file.txt" }
                }
            }
        }),
    );
    write_value(writer, &update_with_id("message-a", "Hello "));
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tool-b",
                    "title": "Search",
                    "kind": "search",
                    "status": "pending"
                }
            }
        }),
    );
    write_value(writer, &update_with_id("message-a", "world"));
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tool-a",
                    "status": "completed",
                    "rawOutput": { "bytes": 9 },
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "file body" } }
                    ]
                }
            }
        }),
    );
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tool-b",
                    "status": "failed",
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "not found" } }
                    ]
                }
            }
        }),
    );
    write_value(
        writer,
        &update_with_id("message-b", &format!("Done: {prompt}")),
    );
    respond(writer, id, json!({ "stopReason": "end_turn" }));
}

fn update_with_id(message_id: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "fixture-session",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": message_id,
                "content": { "type": "text", "text": text }
            }
        }
    })
}

fn send_available_commands(writer: &mut impl Write, session_id: &str) {
    send_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [
                        { "name": "compact", "description": "Compact the session" },
                        { "name": "review", "description": "Review the current changes" }
                    ]
                }
            }
        }),
    );
}

fn send_compaction_updates(writer: &mut impl Write, final_status: &str) {
    for update in [
        json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "fixture-compaction",
            "status": "in_progress"
        }),
        json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "fixture-compaction",
            "content": { "type": "text", "text": "fixture summary" }
        }),
        if final_status == "failed" {
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "fixture-compaction",
                "status": "failed",
                "error": "fixture compaction failed"
            })
        } else if final_status == "cancelled" {
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "fixture-compaction",
                "status": "cancelled"
            })
        } else {
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "fixture-compaction",
                "status": "completed",
                "summary": [{ "type": "text", "text": "fixture summary" }]
            })
        },
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "fixture-session",
                    "update": update
                }
            }),
        );
    }
}

fn config_modes() -> Value {
    json!({
        "currentModeId": "ask",
        "availableModes": [
            { "id": "ask", "name": "Ask" },
            { "id": "code", "name": "Code" }
        ]
    })
}

fn legacy_models(current: &str) -> Value {
    json!({
        "currentModelId": current,
        "availableModels": [
            { "modelId": "legacy-a", "name": "Legacy A" },
            { "modelId": "legacy-b", "name": "Legacy B" }
        ]
    })
}

fn config_options(model: &str, thought: &str, fast: bool, mode: &str, verbosity: &str) -> Value {
    let thought_options = if model == "gpt-5" {
        json!([
            {
                "group": "openai-reasoning",
                "name": "OpenAI reasoning",
                "options": [
                    { "value": "minimal", "name": "Minimal" },
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" }
                ]
            }
        ])
    } else {
        json!([
            {
                "group": "anthropic-reasoning",
                "name": "Anthropic reasoning",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" },
                    { "value": "max", "name": "Max" }
                ]
            }
        ])
    };
    json!([
        {
            "id": "mode",
            "name": "Mode",
            "description": "How the agent treats tool calls.",
            "category": "mode",
            "type": "select",
            "currentValue": mode,
            "options": [
                { "value": "ask", "name": "Ask" },
                { "value": "code", "name": "Code" }
            ]
        },
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": model,
            "options": [
                {
                    "group": "anthropic",
                    "name": "Anthropic",
                    "options": [
                        { "value": "claude-sonnet", "name": "Claude Sonnet" },
                        { "value": "claude-haiku", "name": "Claude Haiku" }
                    ]
                },
                {
                    "group": "openai",
                    "name": "OpenAI",
                    "options": [
                        { "value": "gpt-5", "name": "GPT-5" }
                    ]
                }
            ]
        },
        {
            "id": "thought_level",
            "name": "Reasoning",
            "description": "Model-dependent reasoning effort.",
            "category": "thought_level",
            "type": "select",
            "currentValue": thought,
            "options": thought_options
        },
        {
            "id": "fast",
            "name": "Fast mode",
            "description": "Prefer lower latency responses.",
            "category": "speed",
            "type": "boolean",
            "currentValue": fast
        },
        {
            "id": "verbosity",
            "name": "Verbosity",
            "category": "style",
            "type": "select",
            "currentValue": verbosity,
            "options": [
                { "value": "quiet", "name": "Quiet" },
                { "value": "normal", "name": "Normal" },
                { "value": "detailed", "name": "Detailed" }
            ]
        }
    ])
}

fn config_options_without_mode(model: &str, thought: &str, fast: bool, verbosity: &str) -> Value {
    let mut options = config_options(model, thought, fast, "ask", verbosity);
    if let Some(options) = options.as_array_mut() {
        options.retain(|option| option.get("category") != Some(&json!("mode")));
    }
    options
}

fn send_update_with_id(writer: &mut impl Write, session_id: &str, message_id: &str, text: &str) {
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message_id,
                    "content": { "type": "text", "text": text }
                }
            }
        }),
    );
}

fn send_unsolicited_updates(writer: &mut impl Write, session_id: &str) {
    for update in [
        json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": "unsolicited-thought",
            "content": { "type": "text", "text": "Background reasoning\n" }
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "unsolicited-answer",
            "content": { "type": "text", "text": "Background " }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "unsolicited-tool",
            "title": "Background task",
            "kind": "execute",
            "status": "in_progress"
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "unsolicited-tool",
            "status": "completed",
            "content": [
                { "type": "content", "content": { "type": "text", "text": "Background tool output" } }
            ]
        }),
        json!({
            "sessionUpdate": "plan",
            "entries": [
                { "content": "Background step", "priority": "high", "status": "completed" }
            ]
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "unsolicited-answer",
            "content": { "type": "text", "text": "result" }
        }),
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            }),
        );
    }
}

fn send_tools_replay(writer: &mut impl Write, session_id: &str) {
    for update in [
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "history-tool",
            "title": "History tool",
            "kind": "search",
            "status": "in_progress",
            "content": [
                { "type": "content", "content": { "type": "text", "text": "first output" } }
            ]
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "between-tools",
            "content": { "type": "text", "text": "between tool updates" }
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "history-tool",
            "status": "completed"
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "history-tool",
            "title": "Completed tool"
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "history-tool",
            "content": [
                { "type": "content", "content": { "type": "text", "text": "final output" } }
            ]
        }),
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            }),
        );
    }
}

fn send_middle_replay(writer: &mut impl Write, session_id: &str) {
    for update in [
        json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "seed" }
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "middle-a",
            "content": { "type": "text", "text": "part-a" }
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "middle-b",
            "content": { "type": "text", "text": "part-b" }
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "middle-c",
            "content": { "type": "text", "text": "part-c" }
        }),
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            }),
        );
    }
}

fn send_interleaved_replay(writer: &mut impl Write, session_id: &str) {
    for update in [
        json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "seed" }
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "interleaved-answer",
            "content": { "type": "text", "text": "Hello " }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "interleaved-tool",
            "title": "Interleaved tool",
            "kind": "read",
            "status": "completed"
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "interleaved-answer",
            "content": { "type": "text", "text": "world" }
        }),
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            }),
        );
    }
}

fn send_interleaved_updates(writer: &mut impl Write, session_id: &str) {
    for update in [
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "interleaved-answer",
            "content": { "type": "text", "text": "Hello " }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "interleaved-tool",
            "title": "Interleaved tool",
            "kind": "read",
            "status": "completed"
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "interleaved-answer",
            "content": { "type": "text", "text": "world" }
        }),
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            }),
        );
    }
}

fn send_load_replay(writer: &mut impl Write, session_id: &str) {
    for update in [
        json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "history question" }
        }),
        json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": "history-thought",
            "content": { "type": "text", "text": "history reasoning" }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "history-tool",
            "title": "History tool",
            "kind": "read",
            "status": "completed",
            "content": [
                { "type": "content", "content": { "type": "text", "text": "history tool output" } }
            ]
        }),
        json!({
            "sessionUpdate": "plan",
            "entries": [
                { "content": "Replayed step", "priority": "high", "status": "completed" }
            ]
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "history-answer",
            "content": { "type": "text", "text": "history answer" }
        }),
    ] {
        write_value(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            }),
        );
    }
}

fn send_usage(writer: &mut impl Write) {
    send_usage_value(writer, 1234);
}

fn send_session_info(writer: &mut impl Write, session_id: &str, title: &str) {
    send_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "session_info_update",
                    "title": title
                }
            }
        }),
    );
}

fn send_usage_value(writer: &mut impl Write, used: u64) {
    send_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": used,
                    "size": 200000
                }
            }
        }),
    );
}

/// Records that a config request was answered and then emits a distinguishable
/// usage update, so tests can wait until the controller consumed the response.
fn settle_config(writer: &mut impl Write, marker: Option<&str>, counter: &mut u64, id: &str) {
    *counter += 1;
    mark(marker, &format!("config-settled:{}:{id}", *counter));
    send_usage_value(writer, 5000 + *counter);
}

fn send_config_update(writer: &mut impl Write, config_options: &Value) {
    send_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fixture-session",
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": config_options
                }
            }
        }),
    );
}

fn send_value(writer: &mut impl Write, value: &Value) {
    write_value(writer, value);
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
}

fn read_message(reader: &mut impl BufRead) -> Option<Value> {
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                return serde_json::from_str(line).ok();
            }
        }
    }
}

fn write_value(writer: &mut impl Write, value: &Value) {
    let Ok(text) = serde_json::to_string(value) else {
        return;
    };
    let _ = writer.write_all(text.as_bytes());
    let _ = writer.write_all(b"\n");
    let _ = writer.flush();
}

fn respond(writer: &mut impl Write, id: Option<Value>, result: Value) {
    let Some(id) = id else { return };
    write_value(
        writer,
        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    );
}

fn respond_error(writer: &mut impl Write, id: Option<Value>, code: i32, message: &str) {
    respond_value_error(writer, id, json!({ "code": code, "message": message }));
}

fn respond_value_error(writer: &mut impl Write, id: Option<Value>, error: Value) {
    let Some(id) = id else { return };
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": error,
        }),
    );
}

fn wait_for_response(reader: &mut impl BufRead, id: &str) -> Option<Value> {
    loop {
        let message = read_message(reader)?;
        if message.get("id").and_then(Value::as_str) == Some(id) {
            return Some(message);
        }
    }
}

fn write_permission_request(writer: &mut impl Write) {
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": "perm-1",
            "method": "session/request_permission",
            "params": {
                "sessionId": "fixture-session",
                "toolCall": {
                    "toolCallId": "call-1",
                    "title": "Write fixture file",
                    "kind": "edit",
                    "status": "pending"
                },
                "options": [
                    { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" }
                ]
            }
        }),
    );
}

fn request_permission(reader: &mut impl BufRead, writer: &mut impl Write) -> String {
    write_permission_request(writer);
    let Some(response) = wait_for_response(reader, "perm-1") else {
        return "closed".to_owned();
    };
    let outcome = response
        .pointer("/result/outcome/outcome")
        .and_then(Value::as_str)
        .unwrap_or("missing");
    let option = response
        .pointer("/result/outcome/optionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    match outcome {
        "selected" => format!("selected:{option}"),
        other => other.to_owned(),
    }
}

fn request_unknown(reader: &mut impl BufRead, writer: &mut impl Write) -> String {
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": "unknown-1",
            "method": "fixture/unknown",
            "params": {}
        }),
    );
    let Some(response) = wait_for_response(reader, "unknown-1") else {
        return "closed".to_owned();
    };
    response
        .pointer("/error/code")
        .and_then(Value::as_i64)
        .map(|code| code.to_string())
        .unwrap_or_else(|| "no-error".to_owned())
}

fn initialize(
    profile: &str,
    mode: &str,
    marker_env: Option<&str>,
    marker_arg: Option<&str>,
) -> Value {
    match profile {
        "claude" => json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true, "embeddedContext": true }
            },
            "authMethods": [
                {
                    "id": "claude-login",
                    "name": "Claude login",
                    "type": "agent",
                    "description": "Fixture only"
                },
                {
                    "id": "claude-terminal",
                    "name": "Login in terminal",
                    "type": "terminal",
                    "args": ["--login"]
                }
            ],
            "agentInfo": { "name": "claude-agent-acp-fixture", "version": "0.0.0-fixture" }
        }),
        "v2" => json!({
            "protocolVersion": 2,
            "agentCapabilities": {},
            "authMethods": [],
            "agentInfo": { "name": "fixture-v2", "version": "2.0.0" }
        }),
        "env" => json!({
            "protocolVersion": 1,
            "agentCapabilities": {},
            "authMethods": [
                {
                    "id": marker_arg.unwrap_or("no-arg"),
                    "name": marker_env.unwrap_or("no-env")
                }
            ],
            "agentInfo": { "name": "fixture-env", "version": marker_env.unwrap_or("missing") }
        }),
        _ => {
            let embedded = mode != "no-embedded";
            let (load_session, list, resume) = match mode {
                "load" | "load-slow" | "load-middle" | "load-interleaved" => (true, false, false),
                "resume" => (false, false, true),
                "no-reconnect" => (false, false, false),
                "list-load" | "list-load-partial" | "list-load-tools" | "list-load-compact" => {
                    (true, true, false)
                }
                "list-load-resume" | "list-load-resume-exit-after-turn" => (true, true, true),
                "list-pages" | "list-empty" | "list-error" | "list-title" | "list-alias"
                | "list-delay-pages" | LIST_MARKER_MODE | LIST_ENDLESS_MODE | LIST_REPEAT_MODE => {
                    (false, true, false)
                }
                "list-unsupported" => (false, false, false),
                _ => (false, false, true),
            };
            let mut session_capabilities = serde_json::Map::new();
            if list {
                session_capabilities.insert("list".into(), json!({}));
            }
            if resume {
                session_capabilities.insert("resume".into(), json!({}));
            }
            if mode == "titles" {
                session_capabilities.insert("title".into(), json!({}));
            }
            let mut response = json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": load_session,
                    "promptCapabilities": { "image": mode != "no-images", "embeddedContext": embedded },
                    "sessionCapabilities": Value::Object(session_capabilities)
                },
                "authMethods": [
                    { "id": "fixture-login", "name": "Fixture login" }
                ],
                "agentInfo": { "name": "fixture-agent", "version": "1.0.0" }
            });
            if mode.starts_with("steer") {
                response["_meta"] = json!({ "steering": { "supported": true } });
            }
            response
        }
    }
}

fn endless_session_page(cursor: &str, cwd: &str) -> Value {
    let previous = cursor
        .strip_prefix("endless-cursor-")
        .and_then(|page| page.parse::<u64>().ok())
        .unwrap_or(0);
    let page = previous.saturating_add(1);
    json!({
        "sessions": [{
            "sessionId": format!("endless-session-{page}"),
            "cwd": cwd,
            "title": format!("Endless page {page}")
        }],
        "nextCursor": format!("endless-cursor-{page}")
    })
}

fn repeated_session_page(cwd: &str) -> Value {
    json!({
        "sessions": [{
            "sessionId": "repeat-session",
            "cwd": cwd,
            "title": "Repeated session"
        }],
        "nextCursor": "repeat-cursor"
    })
}

fn update(text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "fixture-session",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            }
        }
    })
}

fn send_update(writer: &mut impl Write, text: &str) {
    write_value(writer, &update(text));
}

fn send_update_for(writer: &mut impl Write, session_id: &str, text: &str) {
    let mut value = update(text);
    value["params"]["sessionId"] = json!(session_id);
    write_value(writer, &value);
}

fn send_framed_updates(writer: &mut impl Write) {
    let first = serde_json::to_string(&update("split-")).unwrap();
    let second = serde_json::to_string(&update("frame")).unwrap();
    let _ = writer.write_all(first.as_bytes());
    let _ = writer.flush();
    std::thread::sleep(Duration::from_millis(20));
    let _ = writer.write_all(b"\n");
    let _ = writer.write_all(second.as_bytes());
    let _ = writer.write_all(b"\n\n");
    let _ = writer.flush();
}

#[cfg(test)]
mod tests {
    use super::{endless_session_page, repeated_session_page, wait_for_file};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn list_endless_advances_rows_and_cursors() {
        let first = endless_session_page("", "/workspace");
        let second = endless_session_page(
            first["nextCursor"].as_str().expect("first cursor"),
            "/workspace",
        );

        assert_eq!(first["sessions"][0]["sessionId"], "endless-session-1");
        assert_eq!(second["sessions"][0]["sessionId"], "endless-session-2");
        assert_ne!(first["nextCursor"], second["nextCursor"]);
    }

    #[test]
    fn list_repeat_keeps_the_same_row_and_cursor() {
        let first = repeated_session_page("/workspace");
        let second = repeated_session_page("/workspace");

        assert_eq!(first["sessions"][0], second["sessions"][0]);
        assert_eq!(first["nextCursor"], "repeat-cursor");
        assert_eq!(second["nextCursor"], first["nextCursor"]);
    }

    #[test]
    fn prompt_marker_wait_times_out_when_the_file_never_appears() {
        let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).expect("create fixture scratch root");
        let directory = tempfile::Builder::new()
            .prefix("acp-fixture-prompt-marker-timeout-")
            .tempdir_in(scratch)
            .expect("create fixture scratch directory");
        let release_file = directory.path().join("release");

        assert!(!wait_for_file(&release_file, Duration::from_millis(20)));
    }
}

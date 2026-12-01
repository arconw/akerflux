//! Deterministic ACP agent fixture used by the transport tests.
//!
//! This binary never talks to a real agent. It speaks newline-delimited
//! JSON-RPC on stdio and can emulate framing, ordering and failure cases.

use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = flag(&args, "--mode").unwrap_or_else(|| "basic".to_owned());
    let profile = flag(&args, "--profile").unwrap_or_else(|| "basic".to_owned());
    let marker_arg = flag(&args, "--marker-arg");
    let marker_env = std::env::var("AKERFLUX_FIXTURE_MARKER").ok();
    let marker_file = flag(&args, "--marker-file");
    let marker = marker_file.as_deref();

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

    loop {
        let Some(message) = read_message(&mut reader) else {
            break;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        match method {
            "" => {}
            "initialize" => {
                if mode == "slow-init" {
                    mark(marker, "initialize");
                    std::thread::sleep(Duration::from_millis(500));
                }
                let response = initialize(&profile, marker_env.as_deref(), marker_arg.as_deref());
                respond(&mut writer, id, response);
            }
            "session/new" => {
                mark(marker, "session/new");
                if mode == "slow-new" {
                    std::thread::sleep(Duration::from_millis(500));
                }
                respond(&mut writer, id, json!({ "sessionId": "fixture-session" }));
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
            "session/prompt" => {
                let prompt = prompt_text(&message);
                mark(marker, &format!("prompt:{prompt}"));
                if mode == "hang" {
                    pending_prompt = id;
                    continue;
                }
                if mode == "exit" {
                    return;
                }
                if mode == "permission-exit" {
                    write_permission_request(&mut writer);
                    std::thread::sleep(Duration::from_millis(200));
                    return;
                }
                if mode == "chat" {
                    chat_turn(&mut writer, id, &prompt);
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
                if mode == "paced" {
                    send_update(&mut writer, &format!("reply:{prompt}:1"));
                    std::thread::sleep(Duration::from_millis(40));
                    send_update(&mut writer, &format!("reply:{prompt}:2"));
                    respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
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
                if mode == "cancel" && prompt.contains("cancel") {
                    pending_prompt = id;
                    continue;
                }
                respond(&mut writer, id, json!({ "stopReason": "end_turn" }));
                pending_prompt = None;
            }
            "session/cancel" => {
                if let Some(prompt_id) = pending_prompt.take() {
                    respond(
                        &mut writer,
                        Some(prompt_id),
                        json!({ "stopReason": "cancelled" }),
                    );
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

fn prompt_text(message: &Value) -> String {
    message
        .pointer("/params/prompt/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(80)
        .collect()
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
                    "status": "in_progress"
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
    let Some(id) = id else { return };
    write_value(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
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

fn initialize(profile: &str, marker_env: Option<&str>, marker_arg: Option<&str>) -> Value {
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
        _ => json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": false,
                "promptCapabilities": { "image": true, "embeddedContext": true },
                "sessionCapabilities": { "resume": {} }
            },
            "authMethods": [
                { "id": "fixture-login", "name": "Fixture login" }
            ],
            "agentInfo": { "name": "fixture-agent", "version": "1.0.0" }
        }),
    }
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

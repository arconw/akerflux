//! Deterministic plugin fixture for the extension-host tests.
//!
//! It speaks the newline-delimited plugin protocol and never performs any real
//! work. Failure modes are selected with `--mode`.

use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = flag(&args, "--mode").unwrap_or_else(|| "normal".to_owned());
    let marker = flag(&args, "--marker-file");
    let delay = flag(&args, "--delay-ms")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(500);
    mark(marker.as_deref(), &format!("start {}", std::process::id()));

    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::stdout().lock();
    let mut line = String::new();
    loop {
        line.clear();
        let read = match reader.read_line(&mut line) {
            Ok(read) => read,
            Err(_) => break,
        };
        if read == 0 {
            break;
        }
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        match method {
            "initialize" => {
                if mode == "fail-init-once" {
                    let flag = marker
                        .as_deref()
                        .map(|path| PathBuf::from(format!("{path}.failed-once")));
                    let failed_before = flag.as_ref().is_some_and(|path| path.exists());
                    if !failed_before {
                        if let Some(flag) = &flag {
                            let _ = std::fs::write(flag, b"failed\n");
                        }
                        mark(marker.as_deref(), "initialize failed-once");
                        respond_error(&mut writer, id, -32000, "fixture first initialize failure");
                        continue;
                    }
                }
                mark(marker.as_deref(), "initialize");
                if mode == "fail-init" {
                    respond_error(&mut writer, id, -32000, "fixture initialize failure");
                    continue;
                }
                let protocol_version = if mode == "bad-protocol" { 2 } else { 1 };
                respond(
                    &mut writer,
                    id,
                    json!({
                        "protocol_version": protocol_version,
                        "plugin": {
                            "id": message.pointer("/params/plugin/id"),
                            "version": message.pointer("/params/plugin/version")
                        },
                        "capabilities": message.pointer("/params/capabilities")
                            .cloned()
                            .unwrap_or_else(|| json!([]))
                    }),
                );
                if mode == "exit-after-init" {
                    break;
                }
            }
            "health" => {
                mark(marker.as_deref(), "health");
                if mode == "fail-health" {
                    respond_error(&mut writer, id, -32000, "fixture health failure");
                } else {
                    respond(&mut writer, id, json!({ "status": "ok" }));
                }
                if mode == "no-read" {
                    let _ = writer.flush();
                    std::thread::sleep(Duration::from_secs(10));
                    break;
                }
            }
            "view" => {
                let contribution = message
                    .pointer("/params/id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let action = message
                    .pointer("/params/action")
                    .and_then(Value::as_str)
                    .unwrap_or("open");
                let view_message = message
                    .pointer("/params/message")
                    .cloned()
                    .unwrap_or(Value::Null);
                mark(
                    marker.as_deref(),
                    &format!(
                        "view {contribution} {action} {}",
                        serde_json::to_string(&view_message).unwrap_or_default()
                    ),
                );
                if view_message.as_str() == Some("push") {
                    let _ = writeln!(
                        writer,
                        "{}",
                        json!({
                            "jsonrpc": "2.0",
                            "method": "view.event",
                            "params": {
                                "view": contribution,
                                "message": { "pushed": true, "panel": contribution }
                            }
                        })
                    );
                }
                let content = if action == "message" {
                    json!({ "panel": contribution, "echo": view_message })
                } else {
                    json!({ "panel": contribution, "greeting": "hello", "items": [1, 2] })
                };
                respond(
                    &mut writer,
                    id,
                    json!({
                        "schema": {
                            "type": "object",
                            "properties": {
                                "panel": { "type": "string" },
                                "greeting": { "type": "string" }
                            }
                        },
                        "content": content
                    }),
                );
            }
            "command" | "query" | "update" | "tool" => {
                if mode == "exit-on-command" {
                    break;
                }
                let contribution = message
                    .pointer("/params/id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                mark(
                    marker.as_deref(),
                    &format!("{method} {contribution} request={}", id_value(&id)),
                );
                if mode == "oversized-command" {
                    let _ = writeln!(writer, "{}", "x".repeat(300_000));
                    let _ = writer.flush();
                    continue;
                }
                if contribution == "fail" {
                    respond_error(&mut writer, id, -32000, "fixture command failure");
                    continue;
                }
                if contribution == "ask-host" {
                    let _ = writeln!(
                        writer,
                        "{}",
                        json!({
                            "jsonrpc": "2.0",
                            "method": "host.log",
                            "params": { "level": "info", "message": "fixture asked the host" }
                        })
                    );
                }
                if contribution == "slow" || mode == "slow" {
                    std::thread::sleep(Duration::from_millis(delay));
                }
                respond(
                    &mut writer,
                    id,
                    json!({
                        "output": {
                            "kind": method,
                            "id": contribution,
                            "input": message.pointer("/params/input").cloned().unwrap_or(Value::Null),
                            "request": message.get("id").cloned().unwrap_or(Value::Null)
                        }
                    }),
                );
            }
            "hook" => {
                let hook = message
                    .pointer("/params/hook")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let action = message
                    .pointer("/params/action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                mark(marker.as_deref(), &format!("hook {hook} {action}"));
                if mode == "deny-hook" {
                    respond(
                        &mut writer,
                        id,
                        json!({ "decision": "deny", "message": "fixture denied the action" }),
                    );
                } else if mode == "timeout-hook" {
                    std::thread::sleep(Duration::from_millis(delay.max(1_000)));
                    respond(
                        &mut writer,
                        id,
                        json!({ "decision": "continue", "message": "late fixture hook" }),
                    );
                } else if mode == "invalid-hook" {
                    respond(&mut writer, id, json!({ "decision": "maybe" }));
                } else {
                    respond(&mut writer, id, json!({ "decision": "continue" }));
                }
            }
            "event" => {
                let seq = message
                    .pointer("/params/seq")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let event = message
                    .pointer("/params/event")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                mark(marker.as_deref(), &format!("event {seq} {event}"));
            }
            "settings" => {
                mark(marker.as_deref(), "settings");
            }
            "cancel" => {
                let cancelled = message
                    .pointer("/params/id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                mark(marker.as_deref(), &format!("cancel {cancelled}"));
            }
            "shutdown" => {
                mark(marker.as_deref(), "shutdown");
                if let Some(id) = id {
                    respond(&mut writer, Some(id), json!({ "ok": true }));
                }
                break;
            }
            "" => {}
            other => {
                if let Some(id) = id {
                    respond_error(
                        &mut writer,
                        Some(id),
                        -32601,
                        &format!("unknown fixture method {other}"),
                    );
                }
            }
        }
        let _ = writer.flush();
    }
    mark(marker.as_deref(), "exit");
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).cloned()
}

fn id_value(id: &Option<Value>) -> String {
    id.as_ref().map_or_else(|| "-".to_owned(), Value::to_string)
}

fn respond(writer: &mut impl Write, id: Option<Value>, result: Value) {
    if let Some(id) = id {
        let _ = writeln!(
            writer,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        );
    }
}

fn respond_error(writer: &mut impl Write, id: Option<Value>, code: i64, message: &str) {
    if let Some(id) = id {
        let _ = writeln!(
            writer,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": message }
            })
        );
    }
}

fn mark(path: Option<&str>, line: &str) {
    let Some(path) = path else {
        return;
    };
    let path = PathBuf::from(path);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

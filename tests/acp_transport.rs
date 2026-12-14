//! Headless ACP transport checks against the deterministic agent fixture.

use akerflux::acp::{
    self, ClientRequest, Connection, ContentBlock, Event, EventRecvError, Launch, PromptResponse,
    ProtocolVersion, RequestId, RequestPermissionOutcome, RpcError, SelectedPermissionOutcome,
    SessionId, StopReason,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(3);

fn connection(args: &[&str]) -> Connection {
    Connection::spawn(Launch::new(FIXTURE).args(args.iter().copied())).expect("spawn fixture")
}

fn initialized(args: &[&str]) -> Connection {
    let connection = connection(args);
    connection.initialize(TIMEOUT).expect("initialize");
    connection
}

fn new_session(connection: &Connection) -> SessionId {
    connection
        .new_session(std::env::current_dir().expect("current dir"), TIMEOUT)
        .expect("session/new")
        .session_id
}

fn update_text(event: Event) -> String {
    match event {
        Event::SessionUpdate(notification) => match notification.update {
            acp::SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                ContentBlock::Text(text) => text.text,
                other => panic!("unexpected content: {other:?}"),
            },
            other => panic!("unexpected update: {other:?}"),
        },
        other => panic!("unexpected event: {other:?}"),
    }
}

fn next_response(connection: &Connection, id: &RequestId) -> std::result::Result<Value, RpcError> {
    match connection.recv_event(TIMEOUT).expect("response event") {
        Event::Response(response) => {
            assert_eq!(&response.id, id);
            response.result
        }
        other => panic!("unexpected event before terminal response: {other:?}"),
    }
}

fn prompt_result(connection: &Connection, id: &RequestId) -> PromptResponse {
    let value = next_response(connection, id).expect("prompt result");
    serde_json::from_value(value).expect("prompt response schema")
}

#[test]
fn initialize_reports_protocol_capabilities_and_auth() {
    let connection = connection(&["--profile", "claude"]);
    let response = connection.initialize(TIMEOUT).expect("initialize");

    assert_eq!(response.protocol_version, ProtocolVersion::V1);
    assert!(response.agent_capabilities.load_session);
    assert_eq!(
        response.agent_info.as_ref().expect("agent info").name,
        "claude-agent-acp-fixture"
    );
    assert_eq!(response.auth_methods.len(), 2);
    assert_eq!(response.auth_methods[0].name(), "Claude login");
    assert_eq!(response.auth_methods[1].name(), "Login in terminal");
    connection.shutdown().expect("shutdown");
}

#[test]
fn version_mismatch_is_a_structured_error() {
    let connection = connection(&["--profile", "v2"]);
    let error = connection
        .initialize(TIMEOUT)
        .expect_err("version must be rejected");
    assert!(
        matches!(
            error,
            acp::Error::VersionMismatch {
                expected: 1,
                got: 2
            }
        ),
        "{error:?}"
    );
    connection.shutdown().expect("shutdown");
}

#[test]
fn framing_and_update_order_before_prompt_response() {
    let connection = initialized(&["--mode", "framing"]);
    let session = new_session(&connection);

    let id = connection
        .start_prompt_text(&session, "prompt data that must not be logged")
        .expect("start prompt");
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("first update")),
        "split-"
    );
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("second update")),
        "frame"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
    assert!(matches!(
        connection.recv_event(Duration::from_millis(50)),
        Err(EventRecvError::Timeout)
    ));
    connection.shutdown().expect("shutdown");
}

#[test]
fn streaming_terminal_response_follows_its_updates() {
    let connection = initialized(&["--mode", "post"]);
    let session = new_session(&connection);

    let id = connection
        .start_prompt_text(&session, "ordered prompt")
        .expect("start prompt");
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("before update")),
        "before"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("after update")),
        "after"
    );
    connection.shutdown().expect("shutdown");
}

#[test]
fn marker_gated_prompt_waits_for_release_then_completes() {
    let scratch = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&scratch).expect("create fixture scratch root");
    let directory = tempfile::Builder::new()
        .prefix("acp-fixture-prompt-marker-")
        .tempdir_in(scratch)
        .expect("create fixture scratch directory");
    let release_file = directory.path().join("release");
    let release_path = release_file.to_str().expect("marker path is UTF-8");
    let connection = initialized(&[
        "--mode",
        "prompt-marker",
        "--prompt-release-file",
        release_path,
    ]);
    let session = new_session(&connection);
    let id = connection
        .start_prompt_text(&session, "wait for release")
        .expect("start prompt");

    assert!(matches!(
        connection.recv_event(Duration::from_millis(50)),
        Err(EventRecvError::Timeout)
    ));
    std::fs::write(&release_file, "release").expect("release gated prompt");

    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("prompt update")),
        "slow-reply:wait for release"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
    connection.shutdown().expect("shutdown");
}

#[test]
fn overlapping_requests_match_their_own_ids() {
    let connection = initialized(&["--mode", "correlate"]);
    let one = connection
        .start_request("test/correlate", &json!({ "value": "one" }))
        .expect("first request");
    std::thread::sleep(Duration::from_millis(50));
    let two = connection
        .start_request("test/correlate", &json!({ "value": "two" }))
        .expect("second request");

    assert_eq!(
        next_response(&connection, &two).expect("two"),
        json!({ "value": "two" })
    );
    assert_eq!(
        next_response(&connection, &one).expect("one"),
        json!({ "value": "one" })
    );
}

#[test]
fn permission_request_round_trips_through_the_client() {
    let connection = initialized(&["--mode", "permission"]);
    let session = new_session(&connection);
    let id = connection
        .start_prompt_text(&session, "permission")
        .expect("start prompt");

    let request = next_client_request(&connection);
    assert_eq!(request.method(), "session/request_permission");
    let permission = request.permission_request().expect("permission params");
    assert_eq!(permission.options.len(), 2);
    assert_eq!(permission.options[0].option_id.to_string(), "allow-once");
    request
        .respond_permission(RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new("allow-once"),
        ))
        .expect("permission response");

    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("permission update")),
        "permission:selected:allow-once"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
}

#[test]
fn unknown_client_method_is_answered_for_the_adapter() {
    let connection = initialized(&["--mode", "inbound-unknown"]);
    let session = new_session(&connection);
    let id = connection
        .start_prompt_text(&session, "unknown")
        .expect("start prompt");

    let request = next_client_request(&connection);
    assert_eq!(request.method(), "fixture/unknown");
    request
        .respond_method_not_found()
        .expect("method not found");

    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("unknown update")),
        "unknown:-32601"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
}

#[test]
fn cancel_ends_the_pending_prompt() {
    let connection = initialized(&["--mode", "cancel"]);
    let session = new_session(&connection);
    let id = connection
        .start_prompt_text(&session, "cancel me")
        .expect("start prompt");

    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("first update")),
        "Hel"
    );
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("second update")),
        "lo"
    );
    connection.cancel(&session).expect("cancel");

    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::Cancelled
    );
}

#[test]
fn malformed_messages_are_reported_without_stopping_the_stream() {
    let connection = initialized(&["--mode", "malformed"]);
    let session = new_session(&connection);
    let id = connection
        .start_prompt_text(&session, "malformed")
        .expect("start prompt");

    match connection.recv_event(TIMEOUT).expect("protocol error") {
        Event::ProtocolError(error) => {
            assert_eq!(error.count, 1);
            assert_eq!(error.message, "malformed JSON-RPC message");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("first update")),
        "Hel"
    );
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("second update")),
        "lo"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
}

#[test]
fn unknown_request_method_returns_a_structured_rpc_error() {
    let connection = initialized(&["--mode", "basic"]);
    let id = connection
        .start_request("fixture/unknown", &json!({}))
        .expect("request");
    let error = next_response(&connection, &id).expect_err("unknown method must fail");
    assert_eq!(error.code, -32601);
}

#[test]
fn event_timeout_is_bounded_and_shutdown_reaps_the_child() {
    let connection = initialized(&["--mode", "hang"]);
    let session = new_session(&connection);

    let _id = connection
        .start_prompt_text(&session, "never answered")
        .expect("prompt write is acknowledged");
    let started = Instant::now();
    let error = connection
        .recv_event(Duration::from_millis(150))
        .expect_err("no response may arrive");
    assert!(matches!(error, EventRecvError::Timeout), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(2));

    let pid = connection.process_id().expect("child pid");
    connection.shutdown().expect("shutdown");
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "child was not reaped"
    );
}

#[test]
fn write_timeout_bounds_a_non_reading_child() {
    let connection = initialized(&["--mode", "stall"]);
    let session = new_session(&connection);
    let pid = connection.process_id().expect("child pid");

    let started = Instant::now();
    let error = connection
        .start_prompt_with_timeout(
            &session,
            vec![ContentBlock::from("x".repeat(2 * 1024 * 1024))],
            Duration::from_millis(200),
        )
        .expect_err("a non-reading child must not block the caller");
    assert!(
        matches!(&error, acp::Error::Timeout { method, .. } if method == "session/prompt"),
        "{error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "write blocked past the deadline: {:?}",
        started.elapsed()
    );

    connection.shutdown().expect("shutdown");
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "child was not reaped"
    );
}

#[test]
fn abort_while_streaming_ends_the_event_stream() {
    let connection = initialized(&["--mode", "stall-stream"]);
    let session = new_session(&connection);

    match connection.recv_event(TIMEOUT).expect("streaming update") {
        Event::SessionUpdate(_) => {}
        other => panic!("unexpected event before abort: {other:?}"),
    }

    // The fixture streams updates without reading stdin, so this write reaches
    // its deadline and aborts the connection while updates are in flight.
    let error = connection
        .start_prompt_with_timeout(
            &session,
            vec![ContentBlock::from("x".repeat(2 * 1024 * 1024))],
            Duration::from_millis(200),
        )
        .expect_err("a non-reading streaming child must time out");
    assert!(
        matches!(&error, acp::Error::Timeout { method, .. } if method == "session/prompt"),
        "{error:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match connection.recv_event(Duration::from_millis(100)) {
            Ok(Event::SessionUpdate(_)) => {}
            Ok(Event::Closed(_)) => break,
            Ok(other) => panic!("unexpected event: {other:?}"),
            Err(EventRecvError::Closed) => panic!("stream closed without a Closed event"),
            Err(EventRecvError::Timeout) if Instant::now() < deadline => {}
            Err(EventRecvError::Timeout) => panic!("no Closed event after abort"),
        }
    }

    // `Closed` is terminal: a late update or protocol error must never follow.
    for _ in 0..10 {
        assert!(
            matches!(
                connection.recv_event(Duration::from_millis(50)),
                Err(EventRecvError::Closed)
            ),
            "event observed after Closed"
        );
    }
    connection.shutdown().expect("shutdown");
}

#[test]
fn eof_closes_the_ordered_event_stream() {
    let connection = initialized(&["--mode", "exit"]);
    let session = new_session(&connection);

    let _id = connection
        .start_prompt_text(&session, "will never answer")
        .expect("prompt write is acknowledged");
    match connection.recv_event(TIMEOUT).expect("closed event") {
        Event::Closed(acp::CloseReason::Eof) => {}
        other => panic!("unexpected event: {other:?}"),
    }
    connection.shutdown().expect("shutdown");
}

#[test]
fn stderr_diagnostics_are_bounded() {
    let connection = initialized(&["--mode", "stderr"]);
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut diagnostics = connection.diagnostics();
    while !diagnostics.truncated && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        diagnostics = connection.diagnostics();
    }

    assert!(diagnostics.truncated);
    assert!(diagnostics.lines.len() <= 64);
    assert!(
        diagnostics
            .lines
            .iter()
            .all(|line| line.chars().count() <= 513)
    );
    assert!(diagnostics.lines.iter().map(String::len).sum::<usize>() <= 8 * 1024);
}

#[test]
fn unterminated_stderr_line_is_bounded() {
    let connection = initialized(&["--mode", "stderr-unterminated"]);
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut diagnostics = connection.diagnostics();
    while !diagnostics.truncated && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        diagnostics = connection.diagnostics();
    }

    assert!(diagnostics.truncated);
    assert!(diagnostics.lines.len() <= 64);
    assert!(
        diagnostics
            .lines
            .iter()
            .all(|line| line.chars().count() <= 513)
    );
    assert!(diagnostics.lines.iter().map(String::len).sum::<usize>() <= 8 * 1024);
}

#[test]
fn oversized_stdout_frame_is_rejected_without_losing_the_stream() {
    let connection = initialized(&["--mode", "oversized"]);
    let session = new_session(&connection);

    let id = connection
        .start_prompt_text(&session, "oversized")
        .expect("start prompt");
    match connection.recv_event(TIMEOUT).expect("protocol error") {
        Event::ProtocolError(error) => {
            assert!(error.message.contains("exceeds"), "{error:?}");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(
        update_text(connection.recv_event(TIMEOUT).expect("later update")),
        "after-oversized"
    );
    assert_eq!(
        prompt_result(&connection, &id).stop_reason,
        StopReason::EndTurn
    );
    connection.shutdown().expect("shutdown");
}

#[test]
fn launch_arguments_and_environment_are_passed_separately() {
    let connection = Connection::spawn(
        Launch::new(FIXTURE)
            .args(["--profile", "env", "--marker-arg", "arg-ok"])
            .env("AKERFLUX_FIXTURE_MARKER", "env-ok"),
    )
    .expect("spawn fixture");
    let response = connection.initialize(TIMEOUT).expect("initialize");

    assert_eq!(
        response.agent_info.as_ref().expect("info").version,
        "env-ok"
    );
    assert_eq!(response.auth_methods[0].name(), "env-ok");
    assert_eq!(response.auth_methods[0].id().to_string(), "arg-ok");
    connection.shutdown().expect("shutdown");
}

#[test]
fn relative_session_cwd_is_rejected_locally() {
    let connection = initialized(&["--mode", "basic"]);
    let error = connection
        .new_session("relative", TIMEOUT)
        .expect_err("cwd must be absolute");
    assert!(
        matches!(error, acp::Error::InvalidArgument { .. }),
        "{error:?}"
    );
    let session = new_session(&connection);
    assert_eq!(session.to_string(), "fixture-session");
}

#[cfg(target_os = "linux")]
#[test]
fn shutdown_terminates_descendants_holding_the_pipes() {
    let connection = initialized(&["--mode", "helper"]);
    let helper = poll_helper_pid(&connection);

    let started = Instant::now();
    connection.shutdown().expect("shutdown");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "shutdown waited for a descendant holding the pipes"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while std::path::Path::new(&format!("/proc/{helper}")).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !std::path::Path::new(&format!("/proc/{helper}")).exists(),
        "helper process escaped process-group termination"
    );
}

fn poll_helper_pid(connection: &Connection) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(pid) = connection
            .diagnostics()
            .lines
            .iter()
            .find_map(|line| line.strip_prefix("helper-pid "))
            .and_then(|pid| pid.trim().parse().ok())
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "fixture did not report helper pid"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn next_client_request(connection: &Connection) -> ClientRequest {
    loop {
        match connection.recv_event(TIMEOUT).expect("client request") {
            Event::ClientRequest(request) => return request,
            Event::SessionUpdate(_) => continue,
            other => panic!("unexpected event: {other:?}"),
        }
    }
}

#[test]
fn session_list_returns_pages_and_cursor() {
    let connection = initialized(&["--mode", "list-pages"]);
    let first = connection
        .list_sessions(None, None, TIMEOUT)
        .expect("first session page");
    assert_eq!(
        first
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        ["list-a", "list-b"]
    );
    assert_eq!(first.next_cursor.as_deref(), Some("page-2"));
    let second = connection
        .list_sessions(None, first.next_cursor.as_deref(), TIMEOUT)
        .expect("second session page");
    assert_eq!(
        second
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        ["list-b", "list-c"]
    );
    assert!(second.next_cursor.is_none());
    connection.shutdown().expect("shutdown");
}

#[test]
fn load_replays_history_before_its_terminal_response() {
    let connection = initialized(&["--mode", "load"]);
    let session = new_session(&connection);
    let id = connection
        .start_load_session(&session, std::env::current_dir().expect("current dir"))
        .expect("start session/load");

    let mut texts = Vec::new();
    let mut kinds = Vec::new();
    loop {
        match connection.recv_event(TIMEOUT).expect("load event") {
            Event::SessionUpdate(notification) => {
                kinds.push(match &notification.update {
                    acp::SessionUpdate::UserMessageChunk(_) => "user",
                    acp::SessionUpdate::AgentThoughtChunk(_) => "thinking",
                    acp::SessionUpdate::ToolCall(_) => "tool",
                    acp::SessionUpdate::Plan(_) => "plan",
                    acp::SessionUpdate::AgentMessageChunk(_) => "agent",
                    other => panic!("unexpected replay update: {other:?}"),
                });
                if let acp::SessionUpdate::AgentMessageChunk(chunk) = &notification.update
                    && let ContentBlock::Text(text) = &chunk.content
                {
                    texts.push(text.text.clone());
                }
            }
            Event::Response(response) => {
                assert_eq!(response.id, id);
                let result = response.result.expect("load result");
                let _: acp::LoadSessionResponse =
                    serde_json::from_value(result).expect("load response schema");
                break;
            }
            other => panic!("unexpected load event: {other:?}"),
        }
    }
    assert_eq!(kinds, ["user", "thinking", "tool", "plan", "agent"]);
    assert_eq!(texts, ["history answer"]);
    connection.shutdown().expect("shutdown");
}

#[test]
fn resume_reconnects_without_replaying_history() {
    let connection = initialized(&["--mode", "resume"]);
    let session = new_session(&connection);
    let response = connection
        .resume_session(
            &session,
            std::env::current_dir().expect("current dir"),
            TIMEOUT,
        )
        .expect("session/resume");
    assert!(response.config_options.is_none());
    assert!(
        matches!(
            connection.recv_event(Duration::from_millis(50)),
            Err(EventRecvError::Timeout)
        ),
        "resume must not stream replay updates"
    );
    connection.shutdown().expect("shutdown");
}

#[test]
fn session_list_rejects_a_relative_cwd_locally() {
    let connection = initialized(&["--mode", "list-pages"]);
    let error = connection
        .list_sessions(Some(std::path::Path::new("relative")), None, TIMEOUT)
        .expect_err("relative cwd must be rejected");
    assert!(
        matches!(error, acp::Error::InvalidArgument { .. }),
        "{error:?}"
    );
    connection.shutdown().expect("shutdown");
}

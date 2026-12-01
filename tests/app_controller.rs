//! Headless controller checks against the deterministic ACP fixture.

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::domain::{MessageKind, TurnOutcome};
use akerflux::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(8);

fn fixture(mode: &'static str) -> LaunchProvider {
    Arc::new(move |_agent| Ok(Launch::new(FIXTURE).args(["--mode", mode])))
}

fn fixture_with_marker(mode: &'static str, marker: PathBuf) -> LaunchProvider {
    Arc::new(move |_agent| {
        Ok(Launch::new(FIXTURE).args([
            OsString::from("--mode"),
            OsString::from(mode),
            OsString::from("--marker-file"),
            marker.clone().into_os_string(),
        ]))
    })
}

fn controller(dir: &tempfile::TempDir, mode: &'static str) -> Controller {
    Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture(mode),
    )
}

fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("akerflux-app-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("temporary directory")
}

fn workspace(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::create_dir_all(&path).expect("workspace directory");
    path
}

fn pump_until(
    controller: &mut Controller,
    timeout: Duration,
    mut condition: impl FnMut(&Controller) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        controller.poll();
        if condition(controller) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for controller state"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_marker(path: &std::path::Path, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fixture marker {needle:?} in {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn texts(
    controller: &Controller,
    thread: akerflux::domain::ThreadId,
    kind: MessageKind,
) -> Vec<String> {
    controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == kind)
        .map(|message| message.text.clone())
        .collect()
}

fn joined(
    controller: &Controller,
    thread: akerflux::domain::ThreadId,
    kind: MessageKind,
) -> String {
    texts(controller, thread, kind).join("\n")
}

fn outcomes(controller: &Controller, thread: akerflux::domain::ThreadId) -> Vec<TurnOutcome> {
    controller
        .thread(thread)
        .expect("thread")
        .completed_turns
        .iter()
        .map(|turn| turn.outcome)
        .collect()
}

#[test]
fn interleaved_segments_keep_their_streams_separate() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "paced");
    let first = controller.create_thread(AgentId::OpenCode, workspace(&dir, "one"));
    let second = controller.create_thread(AgentId::Codex, workspace(&dir, "two"));

    assert!(controller.send(first, "one"));
    assert!(controller.send(second, "two"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(first) == "idle"
            && controller.thread_state(second) == "idle"
            && joined(controller, first, MessageKind::Agent).contains("reply:one:2")
            && joined(controller, second, MessageKind::Agent).contains("reply:two:2")
    });

    let first_text = joined(&controller, first, MessageKind::Agent);
    assert!(first_text.contains("reply:one:1"));
    assert!(!first_text.contains("reply:two"));
    let second_text = joined(&controller, second, MessageKind::Agent);
    assert!(second_text.contains("reply:two:1"));
    assert!(!second_text.contains("reply:one"));
    assert_eq!(
        outcomes(&controller, first),
        [TurnOutcome::Completed],
        "first turn completes"
    );
    assert_eq!(outcomes(&controller, second), [TurnOutcome::Completed]);
    controller.shutdown();
}

#[test]
fn thinking_plan_and_tool_updates_reconcile_by_identity() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "chat");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));

    assert!(controller.send(thread, "inspect"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("Done: inspect")
    });

    let thinking = joined(&controller, thread, MessageKind::Thinking);
    assert!(thinking.contains("reasoning about the request"));
    let plan = joined(&controller, thread, MessageKind::Plan);
    assert!(plan.contains("[~] Inspect the request"), "{plan}");
    assert!(plan.contains("[ ] Report the result"), "{plan}");

    let tools = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Tool)
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 2, "one entry per tool call ID");
    let read = tools
        .iter()
        .find(|message| message.stream_id.as_deref() == Some("tool-a"))
        .expect("tool-a");
    assert_eq!(read.text, "file body");
    let state = read.tool.as_ref().expect("tool state");
    assert_eq!(state.title, "Read file");
    assert_eq!(state.status, akerflux::domain::ToolStatus::Completed);
    let search = tools
        .iter()
        .find(|message| message.stream_id.as_deref() == Some("tool-b"))
        .expect("tool-b");
    assert_eq!(search.text, "not found");
    assert_eq!(
        search.tool.as_ref().expect("tool state").status,
        akerflux::domain::ToolStatus::Failed
    );

    let agent = texts(&controller, thread, MessageKind::Agent);
    assert_eq!(agent, ["Hello world", "Done: inspect"]);
    controller.shutdown();
}

#[test]
fn late_updates_and_foreign_sessions_are_ignored() {
    let dir = temp_dir();
    let mut late = controller(&dir, "late");
    let thread = late.create_thread(AgentId::OpenCode, workspace(&dir, "late"));
    assert!(late.send(thread, "late"));
    pump_until(&mut late, TIMEOUT, |controller| {
        controller.thread_state(thread) == "disconnected"
    });
    let text = joined(&late, thread, MessageKind::Agent);
    assert!(text.contains("late-before"));
    assert!(!text.contains("late-after"), "stale stream must be dropped");
    late.shutdown();

    let mut foreign = controller(&dir, "foreign");
    let thread = foreign.create_thread(AgentId::OpenCode, workspace(&dir, "foreign"));
    assert!(foreign.send(thread, "foreign"));
    pump_until(&mut foreign, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("local")
    });
    let text = joined(&foreign, thread, MessageKind::Agent);
    assert!(text.contains("local"));
    assert!(
        !text.contains("foreign"),
        "another session's update must be ignored"
    );
    foreign.shutdown();
}

#[test]
fn cancel_and_send_now_start_the_queued_entry_once() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "cancel");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));
    assert!(controller.send(thread, "cancel me"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
            && !texts(controller, thread, MessageKind::Agent).is_empty()
    });
    assert!(controller.send(thread, "after"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.send_now(thread, entry));
    assert_eq!(
        controller.thread_state(thread),
        "cancelling",
        "send now cancels the active prompt first"
    );

    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|t| t.queue.is_empty())
    });
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Cancelled, TurnOutcome::Completed]
    );
    assert!(
        joined(&controller, thread, MessageKind::Notice)
            .contains("Interrupted to send a queued message")
    );
    let last_user = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .rev()
        .find(|message| message.kind == MessageKind::User)
        .expect("user prompt");
    assert_eq!(last_user.text, "after");
    controller.shutdown();
}

#[test]
fn queue_edit_preserves_position_and_send_now_uses_it() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "cancel");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));
    assert!(controller.send(thread, "cancel me"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(controller.send(thread, "first"));
    assert!(controller.send(thread, "second"));
    let (first, second) = {
        let queue = &controller.thread(thread).expect("thread").queue;
        (queue[0].id, queue[1].id)
    };
    assert!(controller.edit_queue(thread, second, "second edited"));
    assert!(controller.remove_queue(thread, first));
    {
        let queue = &controller.thread(thread).expect("thread").queue;
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].id, second);
        assert_eq!(queue[0].text, "second edited");
    }
    assert!(controller.send_now(thread, second));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|t| t.queue.is_empty())
    });
    let last_user = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .rev()
        .find(|message| message.kind == MessageKind::User)
        .expect("user prompt");
    assert_eq!(last_user.text, "second edited");
    controller.shutdown();
}

#[test]
fn permissions_use_offered_options_and_never_auto_approve() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "permission");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));
    assert!(controller.send(thread, "permission"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.permission_for(thread).is_some()
    });
    let permission = controller.permission_for(thread).expect("permission");
    assert_eq!(permission.options, ["Allow once", "Reject"]);
    assert!(
        !joined(&controller, thread, MessageKind::Agent).contains("permission:selected"),
        "nothing may be approved before the user chooses"
    );
    assert!(controller.resolve_permission(permission.id, Some(0)));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    assert!(controller.permission_for(thread).is_none());
    assert!(
        joined(&controller, thread, MessageKind::Agent).contains("permission:selected:allow-once")
    );
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Completed]);
    controller.shutdown();
}

#[test]
fn stop_cancels_a_pending_permission() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "permission");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));
    assert!(controller.send(thread, "permission"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.permission_for(thread).is_some()
    });
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    assert!(controller.permission_for(thread).is_none());
    assert!(
        joined(&controller, thread, MessageKind::Agent).contains("permission:cancelled"),
        "the worker must answer the pending request with cancelled"
    );
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Cancelled]);
    controller.shutdown();
}

#[test]
fn disconnect_and_turn_end_dismiss_permissions() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "permission-exit");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));
    assert!(controller.send(thread, "permission"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.permission_for(thread).is_some()
    });
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "disconnected"
    });
    assert!(controller.permission_for(thread).is_none());
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Interrupted]);
    assert!(joined(&controller, thread, MessageKind::Error).contains("Disconnected"));
    controller.shutdown();
}

#[test]
fn failed_and_disconnected_turns_keep_actionable_state() {
    let dir = temp_dir();
    let mut failed = controller(&dir, "fail");
    let thread = failed.create_thread(AgentId::OpenCode, workspace(&dir, "failed"));
    assert!(failed.send(thread, "fail"));
    pump_until(&mut failed, TIMEOUT, |controller| {
        controller.thread_state(thread) == "failed"
    });
    assert_eq!(outcomes(&failed, thread), [TurnOutcome::Failed]);
    assert!(joined(&failed, thread, MessageKind::Error).contains("fixture prompt failure"));
    assert!(
        failed.thread(thread).expect("thread").dispatch_paused,
        "a failed turn pauses automatic dispatch"
    );
    failed.shutdown();

    let mut disconnected = controller(&dir, "exit");
    let thread = disconnected.create_thread(AgentId::OpenCode, workspace(&dir, "exit"));
    assert!(disconnected.send(thread, "exit"));
    pump_until(&mut disconnected, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(disconnected.send(thread, "later"));
    pump_until(&mut disconnected, TIMEOUT, |controller| {
        controller.thread_state(thread) == "disconnected"
    });
    let thread_state = disconnected.thread(thread).expect("thread");
    assert_eq!(
        thread_state
            .queue
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["later"],
        "pending work stays recoverable"
    );
    assert!(thread_state.dispatch_paused);
    assert_eq!(
        disconnected
            .thread(thread)
            .expect("thread")
            .completed_turns
            .last()
            .expect("turn")
            .outcome,
        TurnOutcome::Interrupted
    );
    disconnected.shutdown();
}

#[test]
fn saved_transcript_restores_without_dispatching() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture("paced"));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "workspace"));
    assert!(controller.send(thread, "restore"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("reply:restore:2")
    });
    assert!(controller.save().expect("save"));
    let messages = controller.thread(thread).expect("thread").messages.clone();
    controller.shutdown();
    drop(controller);

    let mut restored = Controller::load(Some(store), fixture("paced"));
    let loaded = restored.thread(thread).expect("restored thread");
    assert_eq!(loaded.messages, messages);
    assert_eq!(loaded.status, akerflux::domain::ThreadStatus::Idle);
    assert_eq!(restored.thread_state(thread), "idle");
    assert!(restored.selection() == Some(thread));
    restored.poll();
    assert_eq!(
        restored.thread(thread).expect("thread").messages,
        messages,
        "loading must not send or restart a prompt"
    );
    let state = restored.persisted();
    assert_eq!(state.ui, UiSettings::default());
    restored.shutdown();
}

#[test]
fn claude_code_uses_the_fixture_client_contract() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "chat");
    let thread = controller.create_thread(AgentId::ClaudeCode, workspace(&dir, "claude"));
    assert!(controller.send(thread, "claude"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("Done: claude")
    });
    assert!(
        !joined(&controller, thread, MessageKind::Error)
            .to_lowercase()
            .contains("claude-agent-acp"),
        "no real Claude Code adapter may be started"
    );
    controller.shutdown();
}

#[test]
fn new_select_and_delete_keep_stable_identities() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "chat");
    assert!(controller.threads().is_empty());
    assert_eq!(controller.selection(), None);

    let first = controller.create_thread(AgentId::OpenCode, workspace(&dir, "first"));
    let second = controller.create_thread(AgentId::Codex, workspace(&dir, "second"));
    assert_eq!(controller.selection(), Some(second));
    assert_eq!(
        controller
            .threads()
            .iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>(),
        [second, first]
    );

    assert!(controller.select(first));
    assert_eq!(controller.selection(), Some(first));
    assert!(controller.delete(second));
    assert_eq!(controller.selection(), Some(first));
    assert!(controller.delete(first));
    assert_eq!(controller.selection(), None);
    assert!(controller.threads().is_empty());
    controller.shutdown();
}

fn assert_delete_during_setup_never_prompts(mode: &'static str, signal: &str) {
    let dir = temp_dir();
    let marker = dir.path().join("fixture-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker(mode, marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "connecting"));
    assert!(controller.send(thread, "must not be sent"));
    wait_for_marker(&marker, signal, TIMEOUT);
    assert!(controller.delete(thread));
    let log = wait_for_marker(&marker, "closed", TIMEOUT);
    assert!(
        !log.lines().any(|line| line.starts_with("prompt:")),
        "a deleted chat still sent its prompt: {log}"
    );
    controller.shutdown();
}

#[test]
fn deleting_a_chat_while_initializing_never_prompts() {
    assert_delete_during_setup_never_prompts("slow-init", "initialize");
}

#[test]
fn deleting_a_chat_while_creating_a_session_never_prompts() {
    assert_delete_during_setup_never_prompts("slow-new", "session/new");
}

#[test]
fn production_launch_uses_saved_agent_fields() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut state = PersistedState::empty(UiSettings::default());
    state.agents = AgentSettings {
        agents: vec![AgentSetting {
            id: AgentId::OpenCode.as_str().into(),
            enabled: true,
            command: FIXTURE.into(),
            args: "--mode launch-echo --marker-arg saved-args".into(),
            env: "AKERFLUX_FIXTURE_MARKER=saved-env".into(),
        }],
    };
    store.save(&state).expect("save agent settings");
    let mut controller = Controller::production(Some(store));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "saved"));
    assert!(controller.send(thread, "launch"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent)
                .contains("launch:saved-args:saved-env")
    });
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Completed]);
    controller.shutdown();
}

#[test]
fn edited_agent_fields_reach_the_next_chat_launch() {
    let dir = temp_dir();
    let mut controller = Controller::production(None);
    controller.upsert_agent_setting(AgentSetting {
        id: AgentId::OpenCode.as_str().into(),
        enabled: true,
        command: FIXTURE.into(),
        args: "--mode launch-echo --marker-arg edited-args".into(),
        env: "AKERFLUX_FIXTURE_MARKER=edited-env".into(),
    });
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "edited"));
    assert!(controller.send(thread, "launch"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent)
                .contains("launch:edited-args:edited-env")
    });
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Completed]);
    controller.shutdown();
}

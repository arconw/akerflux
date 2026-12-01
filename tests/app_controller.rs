//! Headless controller checks against the deterministic ACP fixture.

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{ConfigControl, ConfigSelection, Controller, LaunchProvider};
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

fn config_option(
    controller: &Controller,
    thread: akerflux::domain::ThreadId,
    id: &str,
) -> Option<akerflux::app::ConfigOption> {
    controller
        .session_config(thread)
        .options
        .into_iter()
        .find(|option| option.id == id)
}

fn config_current(
    controller: &Controller,
    thread: akerflux::domain::ThreadId,
    id: &str,
) -> Option<String> {
    config_option(controller, thread, id).and_then(|option| match option.control {
        ConfigControl::Select { current, .. } => Some(current),
        ConfigControl::Boolean { .. } => None,
    })
}

#[test]
fn session_config_comes_from_the_adapter_and_changes_by_stable_id() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "config");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "config"));
    assert!(controller.session_config(thread).options.is_empty());
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        let state = controller.session_config(thread);
        controller.thread_state(thread) == "idle"
            && state.options.len() == 5
            && state.usage.is_some()
    });

    let state = controller.session_config(thread);
    let ids = state
        .options
        .iter()
        .map(|option| option.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        ["mode", "model", "thought_level", "fast", "verbosity"],
        "adapter labels and IDs are preserved"
    );
    let mode = state
        .options
        .iter()
        .find(|option| option.category == "mode")
        .expect("mode");
    assert_eq!(mode.label, "Mode");
    assert!(
        !mode.legacy_mode,
        "configOptions take precedence over legacy modes"
    );
    let model = state
        .options
        .iter()
        .find(|option| option.id == "model")
        .expect("model");
    assert_eq!(model.label, "Model");
    match &model.control {
        ConfigControl::Select { current, choices } => {
            assert_eq!(current, "claude-sonnet");
            assert!(choices.iter().any(|choice| choice.group == "Anthropic"));
            assert!(choices.iter().any(|choice| choice.group == "OpenAI"));
        }
        other => panic!("model must be selectable: {other:?}"),
    }
    let usage = state.usage.expect("reported usage");
    assert_eq!((usage.used, usage.size), (1234, 200_000));
    assert_eq!(
        state
            .options
            .iter()
            .filter(|option| option.category == "mode")
            .count(),
        1
    );

    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    pump_until(&mut controller, TIMEOUT, |controller| {
        let Some(thought) = config_option(controller, thread, "thought_level") else {
            return false;
        };
        let ConfigControl::Select { choices, .. } = thought.control else {
            return false;
        };
        config_current(controller, thread, "model").as_deref() == Some("gpt-5")
            && choices.iter().any(|choice| choice.value == "minimal")
            && !choices.iter().any(|choice| choice.value == "medium")
            && controller.session_config(thread).usage
                == Some(akerflux::app::ContextUsage {
                    used: 5001,
                    size: 200_000,
                })
    });
    assert_eq!(
        config_current(&controller, thread, "thought_level").as_deref(),
        Some("high")
    );

    assert!(controller.configure(thread, "fast", ConfigSelection::Boolean(true)));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_option(controller, thread, "fast").is_some_and(|option| {
            matches!(option.control, ConfigControl::Boolean { current: true })
        }) && controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
    });
    assert_eq!(
        controller.session_config(thread).usage,
        Some(akerflux::app::ContextUsage {
            used: 5002,
            size: 200_000
        }),
        "usage is reconciled with the authoritative response"
    );

    let other = controller.create_thread(AgentId::Codex, workspace(&dir, "other"));
    assert!(other != thread);
    assert!(controller.select(thread));
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("gpt-5")
    );
    controller.shutdown();
}

#[test]
fn config_race_applies_the_latest_authoritative_snapshot() {
    let dir = temp_dir();
    let marker = dir.path().join("race-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-race", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "race"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.session_config(thread).options.is_empty()
    });

    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    assert!(controller.configure(
        thread,
        "thought_level",
        ConfigSelection::Value("low".into())
    ));
    wait_for_marker(&marker, "config-held:model", TIMEOUT);
    wait_for_marker(&marker, "config-settled:2:model", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("gpt-5")
    );
    assert_eq!(
        config_current(&controller, thread, "thought_level").as_deref(),
        Some("low"),
        "the stale first response must not roll back the later snapshot"
    );
    assert!(
        !joined(&controller, thread, MessageKind::Error).contains("Could not change"),
        "a stale snapshot must not be reported as a failure"
    );
    controller.shutdown();
}

#[test]
fn held_success_survives_later_snapshot_from_another_option() {
    let dir = temp_dir();
    let marker = dir.path().join("held-success-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-held-success", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "held-success"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 5
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
    });

    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    wait_for_marker(&marker, "config-held:model", TIMEOUT);
    assert!(controller.configure(
        thread,
        "thought_level",
        ConfigSelection::Value("low".into())
    ));
    wait_for_marker(&marker, "config-settled:1:thought_level", TIMEOUT);
    wait_for_marker(&marker, "config-settled:2:model", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("gpt-5"),
        "the held model response must win over the earlier pre-change snapshot"
    );
    assert_eq!(
        config_current(&controller, thread, "thought_level").as_deref(),
        Some("low")
    );
    let thought = config_option(&controller, thread, "thought_level").expect("thought level");
    let ConfigControl::Select { current, choices } = thought.control else {
        panic!("thought level must stay selectable");
    };
    assert_eq!(current, "low");
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.value.as_str())
            .collect::<Vec<_>>(),
        ["minimal", "low", "high"],
        "the held model response carries the newest model-dependent choices"
    );
    assert!(
        choices
            .iter()
            .all(|choice| choice.group == "OpenAI reasoning"),
        "choice groups follow the held authoritative snapshot"
    );
    assert!(
        !joined(&controller, thread, MessageKind::Error).contains("Could not change"),
        "a successful held response must not be reported as a failure"
    );

    assert!(controller.configure(
        thread,
        "thought_level",
        ConfigSelection::Value("minimal".into())
    ));
    wait_for_marker(&marker, "config-settled:3:thought-failed", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5003,
                size: 200_000,
            })
            && joined(controller, thread, MessageKind::Error).contains("Could not change Reasoning")
    });
    let thought = config_option(&controller, thread, "thought_level").expect("thought level");
    let ConfigControl::Select { current, choices } = thought.control else {
        panic!("thought level must stay selectable");
    };
    assert_eq!(
        current, "low",
        "the rejected edit rolls back to the last applied value"
    );
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.value.as_str())
            .collect::<Vec<_>>(),
        ["minimal", "low", "high"],
        "rollback keeps the newest advertised model-dependent choices"
    );
    controller.shutdown();
}

#[test]
fn rejected_config_change_reverts_and_reports_support() {
    let dir = temp_dir();
    let marker = dir.path().join("fail-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-fail", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "fail"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.session_config(thread).options.is_empty()
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("claude-sonnet")
    );
    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    wait_for_marker(&marker, "config-settled:1:model-failed", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5001,
                size: 200_000,
            })
            && joined(controller, thread, MessageKind::Error).contains("Could not change Model")
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("claude-sonnet"),
        "the optimistic value is reverted"
    );
    assert!(
        joined(&controller, thread, MessageKind::Error).contains("value is not allowed"),
        "the adapter failure is retained"
    );
    controller.shutdown();
}

#[test]
fn legacy_modes_are_used_only_without_config_options() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "modes");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "modes"));
    assert!(controller.send(thread, "mode"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.session_config(thread).options.is_empty()
    });
    let state = controller.session_config(thread);
    assert_eq!(state.options.len(), 1);
    let mode = &state.options[0];
    assert!(mode.legacy_mode);
    assert_eq!(mode.category, "mode");
    assert_eq!(mode.label, "Mode");
    let ConfigControl::Select { current, choices } = &mode.control else {
        panic!("legacy mode must be a select");
    };
    assert_eq!(current, "ask");
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.value.as_str())
            .collect::<Vec<_>>(),
        ["ask", "code"]
    );

    let id = mode.id.clone();
    assert!(controller.configure(thread, &id, ConfigSelection::Value("code".into())));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, thread, &id).as_deref() == Some("code")
            && controller.session_config(thread).usage
                == Some(akerflux::app::ContextUsage {
                    used: 5001,
                    size: 200_000,
                })
    });
    controller.shutdown();
}

#[test]
fn config_changes_work_while_a_prompt_is_running() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "config-running");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "running"));
    assert!(controller.send(thread, "hold"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
            && !controller.session_config(thread).options.is_empty()
    });
    assert!(controller.configure(thread, "fast", ConfigSelection::Boolean(true)));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_option(controller, thread, "fast").is_some_and(|option| {
            matches!(option.control, ConfigControl::Boolean { current: true })
        }) && controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5001,
                size: 200_000,
            })
    });
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    controller.shutdown();
}

#[test]
fn legacy_models_fall_back_only_without_config_options() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "legacy-model");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "legacy-model"));
    assert!(controller.send(thread, "mode"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller.session_config(thread).options.len() == 1
    });
    let model = config_option(&controller, thread, "$legacy-model").expect("legacy model");
    assert!(model.legacy_model);
    assert!(!model.legacy_mode);
    assert_eq!(model.category, "model");
    assert_eq!(model.label, "Model");
    let ConfigControl::Select { current, choices } = &model.control else {
        panic!("legacy model must be a select");
    };
    assert_eq!(current, "legacy-a");
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.value.as_str())
            .collect::<Vec<_>>(),
        ["legacy-a", "legacy-b"]
    );

    assert!(controller.configure(
        thread,
        "$legacy-model",
        ConfigSelection::Value("legacy-b".into())
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, thread, "$legacy-model").as_deref() == Some("legacy-b")
            && controller.session_config(thread).usage
                == Some(akerflux::app::ContextUsage {
                    used: 5001,
                    size: 200_000,
                })
    });
    controller.shutdown();
}

#[test]
fn out_of_order_mode_success_then_model_failure_reverts() {
    let dir = temp_dir();
    let marker = dir.path().join("out-of-order-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-out-of-order-fail", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "out-of-order"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 5
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
    });
    let mode = controller
        .session_config(thread)
        .options
        .into_iter()
        .find(|option| option.category == "mode")
        .expect("legacy mode");
    assert!(mode.legacy_mode);

    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    assert!(controller.configure(thread, &mode.id, ConfigSelection::Value("code".into())));
    wait_for_marker(&marker, "config-settled:2:model-failed", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
            && config_current(controller, thread, &mode.id).as_deref() == Some("code")
    });
    assert!(
        joined(&controller, thread, MessageKind::Error).contains("Could not change Model"),
        "the later model failure must be reported even after the mode succeeded"
    );
    controller.shutdown();
}

#[test]
fn repeated_failing_edits_roll_back_to_the_last_authoritative_value() {
    let dir = temp_dir();
    let marker = dir.path().join("retry-fail-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-retry-fail-both", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "retry-fail"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 5
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
    });

    assert!(controller.configure(
        thread,
        "model",
        ConfigSelection::Value("claude-haiku".into())
    ));
    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    wait_for_marker(&marker, "config-settled:1:model-failed", TIMEOUT);
    wait_for_marker(&marker, "config-settled:2:model-failed", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
            && joined(controller, thread, MessageKind::Error).contains("Could not change Model")
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("claude-sonnet"),
        "two rejected edits must not restore the intermediate optimistic value"
    );
    controller.shutdown();
}

#[test]
fn same_option_success_then_failure_keeps_authority_and_accepts_updates() {
    let dir = temp_dir();
    let marker = dir.path().join("retry-success-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-retry-fail", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "retry-success"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 5
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
    });

    assert!(controller.configure(
        thread,
        "model",
        ConfigSelection::Value("claude-haiku".into())
    ));
    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    wait_for_marker(&marker, "config-settled:1:model", TIMEOUT);
    wait_for_marker(&marker, "config-settled:2:model-failed", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
            && joined(controller, thread, MessageKind::Error).contains("Could not change Model")
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("claude-haiku"),
        "the accepted first edit is the authority for the rejected second edit"
    );

    assert!(controller.send(thread, "notify"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller.session_config(thread).usage
                == Some(akerflux::app::ContextUsage {
                    used: 6000,
                    size: 200_000,
                })
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
    });
    controller.shutdown();
}

#[test]
fn config_notification_is_the_rollback_authority_for_a_later_rejection() {
    let dir = temp_dir();
    let marker = dir.path().join("notify-authority-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("config-notify-fail", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "notify-authority"));
    assert!(controller.send(thread, "config"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 5
            && config_current(controller, thread, "model").as_deref() == Some("claude-sonnet")
    });

    assert!(controller.configure(
        thread,
        "model",
        ConfigSelection::Value("claude-haiku".into())
    ));
    wait_for_marker(&marker, "config-held:model", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 4001,
                size: 200_000,
            })
    });
    assert!(controller.configure(thread, "model", ConfigSelection::Value("gpt-5".into())));
    wait_for_marker(&marker, "config-settled:1:model-failed", TIMEOUT);
    wait_for_marker(&marker, "config-settled:2:model", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
            && joined(controller, thread, MessageKind::Error).contains("Could not change Model")
    });
    assert_eq!(
        config_current(&controller, thread, "model").as_deref(),
        Some("claude-haiku"),
        "the notification for the accepted first edit remains the rollback authority"
    );
    controller.shutdown();
}

#[test]
fn legacy_selection_updates_adopt_authoritative_adapter_values() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "legacy-authority");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "legacy-authority"));
    assert!(controller.send(thread, "mode"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 2
            && config_current(controller, thread, "$legacy-mode").as_deref() == Some("ask")
            && config_current(controller, thread, "$legacy-model").as_deref() == Some("legacy-a")
    });

    assert!(controller.configure(
        thread,
        "$legacy-mode",
        ConfigSelection::Value("code".into())
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, thread, "$legacy-mode").as_deref() == Some("ask")
            && controller.session_config(thread).usage
                == Some(akerflux::app::ContextUsage {
                    used: 5001,
                    size: 200_000,
                })
    });

    assert!(controller.configure(
        thread,
        "$legacy-model",
        ConfigSelection::Value("legacy-b".into())
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, thread, "$legacy-model").as_deref() == Some("legacy-a")
            && controller.session_config(thread).usage
                == Some(akerflux::app::ContextUsage {
                    used: 5002,
                    size: 200_000,
                })
    });
    controller.shutdown();
}

#[test]
fn legacy_notification_does_not_hide_a_later_failure() {
    let dir = temp_dir();
    let marker = dir.path().join("legacy-retry-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("legacy-retry-fail", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "legacy-retry"));
    assert!(controller.send(thread, "mode"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).options.len() == 1
            && config_current(controller, thread, "$legacy-mode").as_deref() == Some("ask")
    });

    assert!(controller.configure(
        thread,
        "$legacy-mode",
        ConfigSelection::Value("code".into())
    ));
    assert!(controller.configure(thread, "$legacy-mode", ConfigSelection::Value("ask".into())));
    wait_for_marker(&marker, "config-settled:2:mode-failed", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(thread).usage
            == Some(akerflux::app::ContextUsage {
                used: 5002,
                size: 200_000,
            })
            && joined(controller, thread, MessageKind::Error).contains("Could not change Mode")
    });
    assert_eq!(
        config_current(&controller, thread, "$legacy-mode").as_deref(),
        Some("code"),
        "the notification for the accepted first edit remains authoritative"
    );
    assert!(
        joined(&controller, thread, MessageKind::Error).contains("mode is not allowed"),
        "the rejected second request is reported"
    );
    controller.shutdown();
}

#[test]
fn workspace_must_be_absolute_and_persists_with_the_thread() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture("chat"));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "first"));
    assert!(
        controller.set_workspace(thread, "relative/path").is_err(),
        "relative workspaces are rejected"
    );
    let next = workspace(&dir, "second");
    controller
        .set_workspace(thread, &next)
        .expect("absolute workspace");
    assert_eq!(controller.thread(thread).expect("thread").workspace, next);
    assert!(controller.save().expect("save workspace"));
    controller.shutdown();
    drop(controller);

    let restored = Store::new(store.path()).load().expect("restore workspace");
    assert_eq!(
        restored
            .threads
            .iter()
            .find(|candidate| candidate.id == thread)
            .expect("thread")
            .workspace,
        next
    );
}

fn fixture_with_list_cwd(mode: &'static str, cwd: PathBuf) -> LaunchProvider {
    Arc::new(move |_agent| {
        Ok(Launch::new(FIXTURE).args([
            OsString::from("--mode"),
            OsString::from(mode),
            OsString::from("--list-cwd"),
            cwd.clone().into_os_string(),
        ]))
    })
}

fn fixture_with_list_cwd_marker(
    mode: &'static str,
    cwd: PathBuf,
    marker: PathBuf,
) -> LaunchProvider {
    Arc::new(move |_agent| {
        Ok(Launch::new(FIXTURE).args([
            OsString::from("--mode"),
            OsString::from(mode),
            OsString::from("--list-cwd"),
            cwd.clone().into_os_string(),
            OsString::from("--marker-file"),
            marker.clone().into_os_string(),
        ]))
    })
}

#[test]
fn import_pages_deduplicate_and_materialize_sessions() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "imported");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-pages", list_cwd.clone()),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        let state = controller.import_state();
        state.status() == "ready" && state.next_cursor.is_some() && state.sessions.len() == 2
    });
    {
        let state = controller.import_state();
        assert_eq!(
            state
                .sessions
                .iter()
                .map(|session| session.session_id.as_str())
                .collect::<Vec<_>>(),
            ["list-a", "list-b"]
        );
        assert_eq!(state.sessions[0].title.as_deref(), Some("First imported"));
        assert_eq!(state.sessions[0].workspace, list_cwd);
    }

    assert!(controller.import_more());
    pump_until(&mut controller, TIMEOUT, |controller| {
        let state = controller.import_state();
        state.next_cursor.is_none() && state.sessions.len() == 3
    });
    assert_eq!(
        controller
            .import_state()
            .sessions
            .iter()
            .map(|session| session.session_id.as_str())
            .collect::<Vec<_>>(),
        ["list-a", "list-b", "list-c"],
        "the duplicated second-page session must be merged"
    );

    let imported = controller
        .import_session(2)
        .expect("import untitled session");
    {
        let thread = controller.thread(imported).expect("imported thread");
        assert_eq!(thread.title, "OpenCode session");
        assert_eq!(thread.workspace, list_cwd);
        assert_eq!(thread.agent, AgentId::OpenCode);
        assert_eq!(
            thread
                .current_segment()
                .expect("segment")
                .session_id
                .as_deref(),
            Some("list-c")
        );
    }
    assert!(controller.rename(imported, "Local title"));
    assert_eq!(
        controller.import_session(2).expect("repeated import"),
        imported
    );
    assert_eq!(
        controller.thread(imported).expect("thread").title,
        "Local title",
        "a repeated import must not replace the user's title"
    );
    assert_eq!(controller.threads().len(), 1);

    let first = controller.import_session(0).expect("import titled session");
    assert_ne!(first, imported);
    assert_eq!(
        controller.thread(first).expect("thread").title,
        "First imported"
    );
    assert_eq!(controller.threads().len(), 2);
    controller.shutdown();
}

#[test]
fn import_selection_closes_the_picker_from_a_shared_controller() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let dir = temp_dir();
    let list_cwd = workspace(&dir, "import-action");
    let controller = Rc::new(RefCell::new(Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-pages", list_cwd),
    )));
    assert!(controller.borrow_mut().start_import(AgentId::OpenCode));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.borrow_mut().poll();
        if controller.borrow().import_state().status() == "ready" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the import picker"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let imported = controller
        .borrow_mut()
        .select_import(0)
        .expect("select imported session");
    {
        let controller = controller.borrow();
        assert!(
            controller.import_state().sessions.is_empty(),
            "a successful selection closes the picker"
        );
        assert_eq!(controller.selection(), Some(imported));
    }
    controller.borrow_mut().shutdown();
}

#[test]
fn import_reports_empty_error_and_unsupported_states() {
    for (mode, expected, needle) in [
        ("list-empty", "empty", None),
        (
            "list-error",
            "unsupported",
            Some("does not support session listing"),
        ),
        (
            "list-unsupported",
            "unsupported",
            Some("does not advertise session listing"),
        ),
    ] {
        let mut controller = Controller::load(None, fixture(mode));
        assert!(controller.start_import(AgentId::OpenCode));
        pump_until(&mut controller, TIMEOUT, |controller| {
            controller.import_state().status() == expected
        });
        let state = controller.import_state();
        assert!(state.sessions.is_empty());
        if let Some(needle) = needle {
            assert!(
                state
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains(needle)),
                "unexpected import error: {:?}",
                state.error
            );
        }
        controller.shutdown();
    }
}

#[test]
fn imported_session_loads_history_before_the_live_turn() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "load-history");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-load", list_cwd.clone()),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller.import_session(0).expect("import session");
    assert!(controller.send(thread, "continue"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("list-load-reply:continue")
    });

    let messages = &controller.thread(thread).expect("thread").messages;
    let position = |kind: MessageKind, needle: &str| {
        messages
            .iter()
            .position(|message| message.kind == kind && message.text.contains(needle))
            .unwrap_or_else(|| panic!("missing {kind:?} entry containing {needle:?}"))
    };
    let history_user = position(MessageKind::User, "history question");
    let history_thought = position(MessageKind::Thinking, "history reasoning");
    let history_tool = position(MessageKind::Tool, "history tool output");
    let history_plan = position(MessageKind::Plan, "Replayed step");
    let history_answer = position(MessageKind::Agent, "history answer");
    let live_prompt = position(MessageKind::User, "continue");
    let live_answer = position(MessageKind::Agent, "list-load-reply:continue");
    assert!(
        history_user < history_thought
            && history_thought < history_tool
            && history_tool < history_plan
            && history_plan < history_answer
            && history_answer < live_prompt
            && live_prompt < live_answer,
        "replay must precede the live prompt in wire order: {messages:?}"
    );
    let thread = controller.thread(thread).expect("thread");
    assert_eq!(thread.completed_turns.len(), 1);
    assert_eq!(thread.completed_turns[0].outcome, TurnOutcome::Completed);
    let tool = thread
        .messages
        .iter()
        .find(|message| message.kind == MessageKind::Tool)
        .and_then(|message| message.tool.as_ref())
        .expect("replayed tool");
    assert_eq!(tool.title, "History tool");
    assert_eq!(tool.status, akerflux::domain::ToolStatus::Completed);
    controller.shutdown();
}

#[test]
fn imported_session_prefers_load_when_resume_is_advertised() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "load-resume");
    let marker = dir.path().join("load-resume-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd_marker("list-load-resume", list_cwd.clone(), marker.clone()),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller.import_session(0).expect("import session");
    assert!(controller.send(thread, "continue"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent)
                .contains("list-load-resume-reply:continue")
    });

    let log = wait_for_marker(&marker, "session/load", TIMEOUT);
    assert!(!log.contains("session/resume"), "{log}");
    assert!(!log.contains("session/new"), "{log}");
    let messages = &controller.thread(thread).expect("thread").messages;
    let position = |kind: MessageKind, needle: &str| {
        messages
            .iter()
            .position(|message| message.kind == kind && message.text.contains(needle))
            .unwrap_or_else(|| panic!("missing {kind:?} entry containing {needle:?}"))
    };
    assert!(
        position(MessageKind::User, "history question")
            < position(MessageKind::Agent, "history answer")
    );
    assert!(
        position(MessageKind::Agent, "history answer") < position(MessageKind::User, "continue")
    );
    controller.shutdown();
}

#[test]
fn imported_tool_replay_merges_updates_by_tool_call_identity() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "load-tools");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-load-tools", list_cwd.clone()),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller.import_session(0).expect("import session");
    assert!(controller.send(thread, "continue"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent)
                .contains("list-load-tools-reply:continue")
    });

    let thread = controller.thread(thread).expect("thread");
    let tools = thread
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Tool)
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 1, "tool updates must merge by tool-call id");
    let tool = tools[0].tool.as_ref().expect("tool state");
    assert_eq!(
        tool.title, "Completed tool",
        "a status update keeps the title"
    );
    assert_eq!(
        tool.status,
        akerflux::domain::ToolStatus::Completed,
        "a title-only update keeps the completed status"
    );
    assert_eq!(tools[0].text, "final output");
    assert!(
        joined(&controller, thread.id, MessageKind::Agent).contains("between tool updates"),
        "an interleaved notification must not duplicate the tool"
    );
    controller.shutdown();
}

#[test]
fn partial_middle_history_keeps_replay_order() {
    let dir = temp_dir();
    let marker = dir.path().join("middle-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("load-middle", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "middle"));
    assert!(controller.send(thread, "seed"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("part-c")
    });
    assert!(controller.save().expect("save partial history"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("load-middle-reply:second")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/load"), "{log}");

    let messages = &controller.thread(thread).expect("thread").messages;
    let position = |kind: MessageKind, needle: &str| {
        messages
            .iter()
            .position(|message| message.kind == kind && message.text.contains(needle))
            .unwrap_or_else(|| panic!("missing {kind:?} entry containing {needle:?}"))
    };
    let first = position(MessageKind::Agent, "part-a");
    let middle = position(MessageKind::Agent, "part-b");
    let last = position(MessageKind::Agent, "part-c");
    assert!(
        first < middle && middle < last,
        "missing middle history must stay between its neighbours: {messages:?}"
    );
    assert!(
        last < position(MessageKind::User, "second"),
        "replay must precede the live prompt"
    );
    controller.shutdown();
}

#[test]
fn interleaved_replay_chunks_do_not_duplicate_live_text() {
    let dir = temp_dir();
    let marker = dir.path().join("interleaved-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("load-interleaved", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "interleaved"));
    assert!(controller.send(thread, "seed"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("Hello world")
    });
    assert_eq!(
        texts(&controller, thread, MessageKind::Agent),
        ["Hello world"],
        "live chunks sharing a message ID merge across the tool update"
    );
    assert!(controller.save().expect("save live transcript"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent)
                .contains("load-interleaved-reply:second")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/load"), "{log}");
    assert!(!log.contains("session/resume"), "{log}");

    let agents = texts(&controller, thread, MessageKind::Agent);
    assert_eq!(
        agents
            .iter()
            .filter(|text| text.as_str() == "Hello world")
            .count(),
        1,
        "replayed chunks must merge into the existing live message: {agents:?}"
    );
    assert!(
        !agents
            .iter()
            .any(|text| text == "Hello " || text == "world"),
        "replayed chunks must not duplicate the live message: {agents:?}"
    );
    let tools = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Tool)
        .count();
    assert_eq!(
        tools, 1,
        "the interleaved tool replay must match its anchor"
    );
    controller.shutdown();
}

#[test]
fn reconnect_uses_resume_and_keeps_the_local_transcript() {
    let dir = temp_dir();
    let marker = dir.path().join("resume-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("resume", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "resume"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("resume-reply:first")
    });
    let session = controller
        .thread(thread)
        .and_then(|thread| thread.current_segment())
        .and_then(|segment| segment.session_id.clone())
        .expect("session id");
    assert!(controller.save().expect("save resumed transcript"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("resume-reply:second")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/resume"), "{log}");
    assert!(!log.contains("session/new"), "{log}");
    assert!(!log.contains("session/load"), "{log}");
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(
        thread_state
            .current_segment()
            .and_then(|segment| segment.session_id.as_deref()),
        Some(session.as_str())
    );
    let agent = joined(&controller, thread, MessageKind::Agent);
    assert!(agent.contains("resume-reply:first"), "{agent}");
    assert!(agent.contains("resume-reply:second"), "{agent}");
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Completed, TurnOutcome::Completed]
    );
    controller.shutdown();
}

#[test]
fn failed_reconnect_keeps_cached_chat_and_never_creates_a_session() {
    let dir = temp_dir();
    let marker = dir.path().join("no-reconnect-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("no-reconnect", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "no-reconnect"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("no-reconnect-reply:first")
    });
    assert!(controller.save().expect("save cached transcript"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "failed"
    });
    let log = wait_for_marker(&marker, "closed", TIMEOUT);
    assert!(!log.contains("session/new"), "{log}");
    assert!(
        !log.lines().any(|line| line.starts_with("prompt:")),
        "{log}"
    );
    let thread_state = controller.thread(thread).expect("thread");
    assert!(
        thread_state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::Agent
                && message.text.contains("no-reconnect-reply:first")),
        "the cached transcript must stay available"
    );
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Failed)
    );
    assert!(
        joined(&controller, thread, MessageKind::Error).contains("cannot reopen this session"),
        "{:?}",
        joined(&controller, thread, MessageKind::Error)
    );
    controller.shutdown();
}

#[test]
fn deleting_a_chat_while_loading_never_prompts() {
    let dir = temp_dir();
    let marker = dir.path().join("load-delete-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("load-slow", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "load-delete"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("load-slow-reply:first")
    });
    assert!(controller.save().expect("save loaded transcript"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(controller.send(thread, "must not be sent"));
    wait_for_marker(&marker, "session/load", TIMEOUT);
    assert!(controller.delete(thread));
    let log = wait_for_marker(&marker, "closed", TIMEOUT);
    assert!(
        !log.lines().any(|line| line.starts_with("prompt:")),
        "a deleted chat still sent its prompt during load: {log}"
    );
    controller.shutdown();
}

#[test]
fn load_reconciliation_preserves_anchors_and_queued_work() {
    let dir = temp_dir();
    let marker = dir.path().join("load-preserve-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("load", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "load-preserve"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(controller.send(thread, "queued while running"));
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    assert_eq!(
        controller
            .thread(thread)
            .expect("thread")
            .queue
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["queued while running"]
    );
    let anchors = controller
        .thread(thread)
        .expect("thread")
        .completed_turns
        .clone();
    assert!(controller.save().expect("save cached load state"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("load-reply:second")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/load"), "{log}");
    assert!(!log.contains("session/new"), "{log}");
    let load = log.find("session/load").expect("load marker");
    let prompt = log.find("prompt:second").expect("second prompt marker");
    assert!(
        load < prompt,
        "history must load before the live prompt: {log}"
    );

    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(
        &thread_state.completed_turns[..anchors.len()],
        anchors.as_slice(),
        "existing turn anchors must survive reconciliation"
    );
    assert_eq!(
        thread_state
            .queue
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["queued while running"],
        "queued work must stay pending"
    );
    assert!(
        thread_state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::User && message.text == "first"),
        "the cached local prompt must survive reconciliation"
    );
    let agent = joined(&controller, thread, MessageKind::Agent);
    assert!(agent.contains("history answer"), "{agent}");
    assert!(agent.contains("load-reply:second"), "{agent}");
    controller.shutdown();
}

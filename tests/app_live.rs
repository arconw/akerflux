//! Opt-in live controller prompts against real adapters.
//!
//! `AKERFLUX_LIVE_ACP=opencode cargo test --test app_live -- --ignored --nocapture`
//!
//! Scratch workspaces stay under `.tmp/akerflux-acp/03-live-chat`, and import
//! reopen checks use `.tmp/akerflux-acp/05-import-resume`. Claude Code is never
//! launched; its contract is covered by the fixture tests.

use akerflux::agents::{self, AgentId};
use akerflux::app::Controller;
use akerflux::domain::{MessageKind, ThreadId, TurnOutcome};
use akerflux::store::Store;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LIVE_ENV: &str = "AKERFLUX_LIVE_ACP";
const TIMEOUT: Duration = Duration::from_secs(120);

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_reads_a_file_and_completes() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    let workspace = scratch("opencode");
    std::fs::write(workspace.join("readme.txt"), "akerflux-live-ok\n").expect("fixture file");
    let store = Store::new(workspace.join("state.json"));
    let mut controller =
        Controller::load(Some(store.clone()), std::sync::Arc::new(agents::launch_for));
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    assert!(controller.send(
        thread,
        "Read the file readme.txt in the current directory. Reply with exactly its contents and nothing else. Do not modify any files."
    ));

    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if controller.permission_for(thread).is_some() {
            panic!("a read-only prompt unexpectedly requested permission");
        }
        if controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .and_then(|thread| thread.completed_turns.last())
                .is_some_and(|turn| turn.outcome == TurnOutcome::Completed)
        {
            break;
        }
        assert!(
            controller.thread_state(thread) != "failed"
                && controller.thread_state(thread) != "disconnected",
            "OpenCode turn did not complete: {:?}",
            controller
                .thread(thread)
                .map(|thread| thread.messages.clone())
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the OpenCode response"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let text = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Agent)
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.to_lowercase().contains("akerflux-live-ok"),
        "response did not contain the file contents: {text:?}"
    );
    assert_eq!(controller.thread_state(thread), "idle");
    assert!(controller.save().expect("save live transcript"));
    controller.shutdown();

    let restored = Controller::load(Some(store), std::sync::Arc::new(agents::launch_for));
    assert!(
        restored
            .thread(thread)
            .is_some_and(|thread| thread.messages.iter().any(|message| {
                message.kind == MessageKind::Agent
                    && message.text.to_lowercase().contains("akerflux-live-ok")
            })),
        "the completed transcript must survive a restart"
    );
    drop(restored);
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=codex (or all) and run with --ignored"]
fn codex_reads_a_file_when_its_adapter_is_available() {
    assert!(
        live_enabled("codex"),
        "{LIVE_ENV} must list `codex` or `all` when this ignored check is run"
    );
    if agents::resolve(AgentId::Codex.adapter()).is_none() {
        eprintln!("codex-acp is not installed; no supported Codex adapter to exercise");
        return;
    }
    let workspace = scratch("codex");
    std::fs::write(workspace.join("readme.txt"), "akerflux-live-ok\n").expect("fixture file");
    let mut controller = Controller::load(None, std::sync::Arc::new(agents::launch_for));
    let thread = controller.create_thread(AgentId::Codex, workspace);
    assert!(controller.send(
        thread,
        "Read the file readme.txt in the current directory. Reply with exactly its contents and nothing else. Do not modify any files."
    ));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .and_then(|thread| thread.completed_turns.last())
                .is_some_and(|turn| turn.outcome == TurnOutcome::Completed)
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for Codex");
        std::thread::sleep(Duration::from_millis(50));
    }
    let text = controller
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Agent)
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.to_lowercase().contains("akerflux-live-ok"), "{text:?}");
    controller.shutdown();
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_lists_and_reopens_a_session_across_restart() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    lists_and_reopens_a_session(AgentId::OpenCode, scratch_import("opencode"), "OpenCode");
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=codex (or all) and run with --ignored"]
fn codex_lists_and_reopens_a_session_when_its_adapter_is_available() {
    assert!(
        live_enabled("codex"),
        "{LIVE_ENV} must list `codex` or `all` when this ignored check is run"
    );
    if agents::resolve(AgentId::Codex.adapter()).is_none() {
        eprintln!("codex-acp is not installed; no supported Codex adapter to exercise");
        return;
    }
    lists_and_reopens_a_session(AgentId::Codex, scratch_import("codex"), "Codex");
}

fn lists_and_reopens_a_session(agent: AgentId, workspace: PathBuf, label: &str) {
    let store = Store::new(workspace.join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), Arc::new(agents::launch_for));
    let thread = controller.create_thread(agent, workspace.clone());
    assert!(controller.send(
        thread,
        "Reply with exactly: akerflux-import-first. Do not use tools."
    ));
    wait_for_completion(&mut controller, thread);
    let session_id = controller
        .thread(thread)
        .and_then(|thread| thread.current_segment())
        .and_then(|segment| segment.session_id.clone())
        .unwrap_or_else(|| panic!("{label} session id"));
    assert!(controller.save().expect("save live import transcript"));
    controller.shutdown();
    drop(controller);

    let mut reopened = Controller::load(Some(store), Arc::new(agents::launch_for));
    assert!(reopened.start_import(agent));
    let index = wait_for_listed_session(&mut reopened, label, &session_id, &workspace);
    assert_eq!(
        reopened
            .import_session(index)
            .expect("import listed session"),
        thread,
        "the stored thread must be selected instead of duplicated"
    );
    assert!(reopened.send(
        thread,
        "Reply with exactly: akerflux-import-second. Do not use tools."
    ));
    wait_for_completion(&mut reopened, thread);
    let text = reopened
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Agent)
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.to_lowercase().contains("akerflux-import-first"),
        "the pre-restart transcript must remain: {text:?}"
    );
    assert!(
        text.to_lowercase().contains("akerflux-import-second"),
        "the resumed turn must complete: {text:?}"
    );
    let thread_state = reopened.thread(thread).expect("thread");
    assert_eq!(
        thread_state
            .current_segment()
            .and_then(|segment| segment.session_id.as_deref()),
        Some(session_id.as_str())
    );
    assert_eq!(thread_state.segments.len(), 1);
    reopened.shutdown();
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_imports_and_loads_a_listed_session() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    let workspace = scratch_import("opencode-load");
    let mut source = Controller::load(None, Arc::new(agents::launch_for));
    let thread = source.create_thread(AgentId::OpenCode, workspace.clone());
    assert!(source.send(
        thread,
        "Reply with exactly: akerflux-load-first. Do not use tools."
    ));
    wait_for_completion(&mut source, thread);
    let session_id = source
        .thread(thread)
        .and_then(|thread| thread.current_segment())
        .and_then(|segment| segment.session_id.clone())
        .expect("OpenCode session id");
    source.shutdown();
    drop(source);

    let mut reopened = Controller::load(None, Arc::new(agents::launch_for));
    assert!(reopened.start_import(AgentId::OpenCode));
    let index = wait_for_listed_session(&mut reopened, "OpenCode", &session_id, &workspace);
    let imported = reopened
        .import_session(index)
        .expect("import listed session");
    assert_eq!(
        reopened
            .thread(imported)
            .expect("imported thread")
            .workspace,
        workspace
    );
    assert!(
        !reopened
            .thread(imported)
            .expect("imported thread")
            .title
            .is_empty()
    );
    assert!(reopened.send(
        imported,
        "Reply with exactly: akerflux-load-second. Do not use tools."
    ));
    wait_for_completion(&mut reopened, imported);
    let text = reopened
        .thread(imported)
        .expect("thread")
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Agent)
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.to_lowercase().contains("akerflux-load-first"),
        "the listed session history must load before the live turn: {text:?}"
    );
    assert!(
        text.to_lowercase().contains("akerflux-load-second"),
        "the loaded session must accept a live turn: {text:?}"
    );
    assert_eq!(
        reopened
            .thread(imported)
            .and_then(|thread| thread.current_segment())
            .and_then(|segment| segment.session_id.as_deref()),
        Some(session_id.as_str())
    );
    reopened.shutdown();
}

fn wait_for_completion(controller: &mut Controller, thread: ThreadId) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .and_then(|thread| thread.completed_turns.last())
                .is_some_and(|turn| turn.outcome == TurnOutcome::Completed)
        {
            return;
        }
        assert!(
            controller.thread_state(thread) != "failed"
                && controller.thread_state(thread) != "disconnected",
            "live turn did not complete: {:?}",
            controller
                .thread(thread)
                .map(|thread| thread.messages.clone())
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the live turn"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_listed_session(
    controller: &mut Controller,
    label: &str,
    session_id: &str,
    workspace: &std::path::Path,
) -> usize {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        let state = controller.import_state();
        if let Some(index) = state
            .sessions
            .iter()
            .position(|session| session.session_id == session_id && session.workspace == workspace)
        {
            return index;
        }
        if state.can_load_more() {
            controller.import_more();
        } else if !state.loading {
            panic!(
                "{label} did not list the disposable session: {:?}",
                state.error
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label} session listing"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn live_enabled(name: &str) -> bool {
    let Ok(value) = std::env::var(LIVE_ENV) else {
        return false;
    };
    value
        .split(|character: char| character == ',' || character.is_whitespace())
        .any(|item| item.eq_ignore_ascii_case(name) || item.eq_ignore_ascii_case("all"))
}

fn scratch(name: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp/akerflux-acp/03-live-chat")
        .join(name);
    std::fs::create_dir_all(&directory).expect("create scratch directory");
    directory
}

fn scratch_import(name: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp/akerflux-acp/05-import-resume/live")
        .join(name);
    std::fs::create_dir_all(&directory).expect("create import scratch directory");
    directory
}

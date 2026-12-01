//! Opt-in live controller prompts against real adapters.
//!
//! `AKERFLUX_LIVE_ACP=opencode cargo test --test app_live -- --ignored --nocapture`
//!
//! Scratch workspaces stay under `.tmp/akerflux-acp/03-live-chat`. Claude Code is
//! never launched; its contract is covered by the fixture tests.

use akerflux::agents::{self, AgentId};
use akerflux::app::Controller;
use akerflux::domain::{MessageKind, TurnOutcome};
use akerflux::store::Store;
use std::path::PathBuf;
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

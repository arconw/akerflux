//! Opt-in live controller prompts against real adapters.
//!
//! Select one flow per run, for example:
//! `AKERFLUX_LIVE_ACP=opencode cargo test --test app_live opencode_reads_a_file_and_completes -- --ignored --nocapture`
//! Run the whole target with `AKERFLUX_LIVE_ACP=all` only when both adapters are
//! installed; every test asserts that its own agent is enabled.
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
    let directory = scratch_root(".tmp/akerflux-acp/03-live-chat").join(name);
    std::fs::create_dir_all(&directory).expect("create scratch directory");
    directory
}

fn scratch_import(name: &str) -> PathBuf {
    let directory = scratch_root(".tmp/akerflux-acp/05-import-resume/live").join(name);
    std::fs::create_dir_all(&directory).expect("create import scratch directory");
    directory
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_forks_at_a_completed_turn_with_context_handoff() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    let workspace = scratch_edit("opencode-fork");
    let handoffs = workspace.join("handoffs");
    let store = Store::new(workspace.join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), Arc::new(agents::launch_for));
    controller.set_handoff_directory(&handoffs);
    let parent = controller.create_thread(AgentId::OpenCode, workspace.clone());
    assert!(controller.send(
        parent,
        "Reply with exactly: akerflux-fork-first. Do not use tools or modify files."
    ));
    wait_for_completion(&mut controller, parent);
    let anchor = controller
        .fork_anchors(parent)
        .last()
        .map(|anchor| anchor.id)
        .expect("completed turn anchor");
    let child = controller
        .fork(parent, "OpenCode fork", AgentId::OpenCode, anchor)
        .expect("fork");
    assert_eq!(controller.selection(), Some(child));
    assert!(controller.send(
        child,
        "Read the attached historical transcript, then reply with exactly: akerflux-fork-second. Do not use tools or modify files."
    ));
    wait_for_completion(&mut controller, child);

    let child_state = controller.thread(child).expect("child");
    assert_eq!(child_state.branch.parent, Some(parent));
    assert_eq!(child_state.branch.anchor, Some(anchor));
    assert!(child_state.handoff.is_none(), "delivery is verified");
    let text = child_state
        .messages
        .iter()
        .filter(|message| message.kind == MessageKind::Agent)
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.to_lowercase().contains("akerflux-fork-first"),
        "the fork keeps the local prefix: {text:?}"
    );
    assert!(
        text.to_lowercase().contains("akerflux-fork-second"),
        "the forked session accepts a live turn: {text:?}"
    );
    assert!(
        std::fs::read_dir(&handoffs)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the private handoff file is removed"
    );
    let parent_state = controller.thread(parent).expect("parent");
    assert_eq!(parent_state.queue.len(), 0);
    assert!(
        !parent_state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::User
                && message.text.contains("akerflux-fork-second"))
    );
    assert!(controller.save().expect("save live fork"));
    controller.shutdown();
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode,codex (or all) and run with --ignored"]
fn opencode_switches_to_codex_with_handoff_when_its_adapter_is_available() {
    assert!(
        live_enabled("opencode") && live_enabled("codex"),
        "{LIVE_ENV} must list `opencode` and `codex` (or `all`) for this check"
    );
    if agents::resolve(AgentId::Codex.adapter()).is_none() {
        eprintln!("codex-acp is not installed; no supported Codex adapter to exercise");
        return;
    }
    let workspace = scratch_edit("opencode-to-codex");
    let handoffs = workspace.join("handoffs");
    let mut controller = Controller::load(None, Arc::new(agents::launch_for));
    controller.set_handoff_directory(&handoffs);
    let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
    assert!(controller.send(
        thread,
        "Reply with exactly: akerflux-switch-first. Do not use tools or modify files."
    ));
    wait_for_completion(&mut controller, thread);
    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("prepare Codex binding");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if !controller.cli_change_pending(thread) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out preparing Codex");
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(error) = controller.cli_change_error(thread) {
        eprintln!("Codex CLI switch could not be prepared: {error}");
        controller.shutdown();
        return;
    }
    assert!(controller.send(
        thread,
        "Read the attached historical transcript, then reply with exactly: akerflux-switch-second. Do not use tools or modify files."
    ));
    wait_for_completion(&mut controller, thread);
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
        text.to_lowercase().contains("akerflux-switch-first"),
        "the old transcript stays local: {text:?}"
    );
    assert!(
        text.to_lowercase().contains("akerflux-switch-second"),
        "the Codex turn completes: {text:?}"
    );
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(thread_state.agent, AgentId::Codex);
    assert_eq!(thread_state.segments.len(), 2);
    assert!(thread_state.handoff.is_none());
    controller.shutdown();
}

fn scratch_edit(name: &str) -> PathBuf {
    let directory = scratch_root(".tmp/akerflux-acp/06-edit-fork-handoff/live").join(name);
    std::fs::create_dir_all(&directory).expect("create edit/fork scratch directory");
    directory
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_compacts_a_session_with_the_advertised_command() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    compacts_when_the_adapter_advertises_it(
        AgentId::OpenCode,
        "OpenCode 1.19.6",
        scratch_compaction("opencode-compact"),
    );
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=codex (or all) and run with --ignored"]
fn codex_compacts_a_session_when_its_adapter_is_available() {
    assert!(
        live_enabled("codex"),
        "{LIVE_ENV} must list `codex` or `all` when this ignored check is run"
    );
    if agents::resolve(AgentId::Codex.adapter()).is_none() {
        eprintln!("codex-acp is not installed; no supported Codex adapter to exercise");
        return;
    }
    compacts_when_the_adapter_advertises_it(
        AgentId::Codex,
        "codex-acp",
        scratch_compaction("codex-compact"),
    );
}

fn compacts_when_the_adapter_advertises_it(agent: AgentId, label: &str, workspace: PathBuf) {
    let mut controller = Controller::load(None, Arc::new(agents::launch_for));
    let thread = controller.create_thread(agent, workspace);
    assert!(controller.send(
        thread,
        "Reply with exactly: akerflux-compact-ready. Do not use tools."
    ));
    wait_for_completion(&mut controller, thread);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !controller.can_compact(thread) && Instant::now() < deadline {
        controller.poll();
        std::thread::sleep(Duration::from_millis(50));
    }
    if !controller.can_compact(thread) {
        eprintln!("{label} did not advertise a compact command; the button stays disabled");
        controller.shutdown();
        return;
    }
    let before = controller.thread(thread).expect("thread").messages.clone();
    controller.compact(thread).expect("advertised compact");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label} compaction"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(&thread_state.messages[..before.len()], before.as_slice());
    assert!(
        thread_state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::Compacted),
        "successful compaction must be confirmed, not fabricated: {:?}",
        thread_state.messages
    );
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Completed)
    );
    controller.shutdown();
}

#[test]
#[ignore = "set AKERFLUX_LIVE_ACP=opencode (or all) and run with --ignored"]
fn opencode_cancels_a_streaming_turn() {
    assert!(
        live_enabled("opencode"),
        "{LIVE_ENV} must list `opencode` or `all` when this ignored check is run"
    );
    let workspace = scratch_cancel("opencode-cancel");
    let mut controller = Controller::load(None, Arc::new(agents::launch_for));
    let thread = controller.create_thread(AgentId::OpenCode, workspace);
    assert!(controller.send(
        thread,
        "Write a detailed 3000-word essay about the history of computing, one paragraph at a time. Do not use tools."
    ));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        let streaming = controller.thread(thread).is_some_and(|thread| {
            thread.messages.iter().any(|message| {
                matches!(message.kind, MessageKind::Agent | MessageKind::Thinking)
                    && !message.text.is_empty()
            })
        });
        if controller.thread_state(thread) == "running" && streaming {
            break;
        }
        assert!(
            controller.thread_state(thread) != "idle",
            "the live turn completed before cancellation could be observed"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the live turn to stream"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(controller.stop(thread));
    assert_eq!(controller.thread_state(thread), "cancelling");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| !thread.completed_turns.is_empty())
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for OpenCode cancellation"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let state = controller.thread(thread).expect("thread");
    assert_eq!(
        state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Cancelled)
    );
    assert!(
        state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::Notice
                && message.text.contains("Stopped by user")),
        "the cancellation must be reported as a user stop"
    );
    assert!(state.queue.is_empty());
    controller.shutdown();
}

fn scratch_cancel(name: &str) -> PathBuf {
    let directory = scratch_root(".tmp/akerflux-acp/08-integration/live").join(name);
    std::fs::create_dir_all(&directory).expect("create cancel scratch directory");
    directory
}

fn scratch_compaction(name: &str) -> PathBuf {
    let directory = scratch_root(".tmp/akerflux-acp/07-compaction-diff").join(name);
    std::fs::create_dir_all(&directory).expect("create scratch directory");
    directory
}

fn scratch_root(default: &str) -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = std::env::var_os("AKERFLUX_LIVE_SCRATCH")
        .map_or_else(|| manifest.join(default), PathBuf::from);
    if root.is_absolute() {
        root
    } else {
        manifest.join(root)
    }
}

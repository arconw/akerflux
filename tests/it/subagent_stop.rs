//! Subagent stops against the deterministic ACP fixture. Children hang until
//! cancelled; the parent answers at once.

use akerflux::acp::Launch;
use akerflux::agents::{AgentId, ConnectorTemplate};
use akerflux::app::{Controller, LaunchProvider};
use akerflux::domain::ThreadId;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(8);
const UPDATE: &str = "[Akerflux] Subagent update:";

fn controller() -> Controller {
    let launch: LaunchProvider = Arc::new(|agent| {
        let mode = if matches!(agent, AgentId::OpenCode) {
            "basic"
        } else {
            "hang"
        };
        Ok(Launch::new(FIXTURE).args(["--mode", mode]))
    });
    Controller::load(None, launch)
}

fn pump_until(controller: &mut Controller, mut condition: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        controller.poll();
        if condition(controller) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the controller"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn updates(controller: &Controller, parent: ThreadId) -> Vec<String> {
    let thread = controller.thread(parent).expect("parent");
    thread
        .messages
        .iter()
        .map(|message| message.text.as_str())
        .chain(thread.queue.iter().map(|entry| entry.text.as_str()))
        .filter(|text| text.contains(UPDATE))
        .map(str::to_owned)
        .collect()
}

#[test]
fn user_stop_keeps_the_child_and_notifies_the_parent_once() {
    let root = tempfile::Builder::new()
        .prefix("akerflux-subagent-stop-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("temporary directory");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut controller = controller();
    let parent = controller.create_thread(AgentId::OpenCode, &workspace);
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Review", None, None)
        .expect("child");
    assert!(
        controller
            .send_subagent(child, "Review this change".into())
            .unwrap()
    );
    pump_until(&mut controller, |controller| {
        controller.thread_state(child) == "running"
    });
    pump_until(&mut controller, |controller| {
        controller
            .thread(child)
            .and_then(|thread| thread.active_segment)
            .and_then(|segment| controller.thread(child)?.segment(segment))
            .and_then(|segment| segment.session_id.as_ref())
            .is_some()
    });
    let session_id = controller
        .thread(child)
        .and_then(|thread| thread.active_segment)
        .and_then(|segment| controller.thread(child)?.segment(segment))
        .and_then(|segment| segment.session_id.clone())
        .expect("connected child session");

    assert!(controller.stop(child));
    assert!(
        controller
            .send_subagent(child, "Resume immediately".into())
            .unwrap()
    );
    pump_until(&mut controller, |controller| {
        controller.thread_state(child) == "running" && updates(controller, parent).len() == 1
    });
    let update = updates(&controller, parent).remove(0);
    assert!(
        update.contains(&format!("- #{} \"Review\" (codex:", child.get()))
            && update.contains("): turn stopped by the user. Wait for the user's instructions"),
        "{update}"
    );

    assert_eq!(controller.thread_state(child), "running");
    assert!(
        controller
            .thread(child)
            .and_then(|thread| thread.subagent.as_ref())
            .is_some_and(|child| child.stopped_by.is_none())
    );
    assert_eq!(
        controller
            .thread(child)
            .and_then(|thread| thread.active_segment)
            .and_then(|segment| controller.thread(child)?.segment(segment))
            .and_then(|segment| segment.session_id.as_deref()),
        Some(session_id.as_str()),
        "resume must reuse the child's ACP session"
    );
    for _ in 0..20 {
        controller.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        updates(&controller, parent).len(),
        1,
        "one update per user stop"
    );
}

/// The launcher stands in for the agent CLI: a helper it starts with the
/// session, and a detached command it runs after the first tool call.
#[cfg(target_os = "linux")]
#[test]
fn stopping_an_idle_child_ends_only_the_command_it_left_running() {
    let root = tempfile::Builder::new()
        .prefix("akerflux-subagent-processes-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("temporary directory");
    let dir = root.path().to_path_buf();
    let script = dir.join("adapter.sh");
    std::fs::write(
        &script,
        format!(
            "cd '{}'\nsleep 60 & echo $! > helper\n\
             ( for i in $(seq 200); do [ -f go ] && break; sleep 0.05; done; setsid sleep 60 & echo $! > command ) &\n\
             '{FIXTURE}' --mode chat\n",
            dir.display()
        ),
    )
    .expect("launcher");
    let launch: LaunchProvider = Arc::new(move |agent| {
        Ok(if matches!(agent, AgentId::OpenCode) {
            Launch::new(FIXTURE).args(["--mode", "basic"])
        } else {
            Launch::new("sh").args([script.as_os_str()])
        })
    });
    let mut controller = Controller::load(None, launch);
    let parent = controller.create_thread(AgentId::OpenCode, &dir);
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Images".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Images", None, None)
        .expect("child");
    let running = |file: &str| {
        let pid = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
        !pid.trim().is_empty() && stat.is_ok_and(|stat| !stat.contains(") Z "))
    };
    pump_until(&mut controller, |_| running("helper"));
    // The helper must be clearly older than the first tool call.
    std::thread::sleep(Duration::from_millis(2200));
    assert!(controller.send_subagent(child, "Generate".into()).unwrap());
    pump_until(&mut controller, |controller| {
        let thread = controller.thread(child).expect("child");
        !thread.completed_turns.is_empty() && thread.messages.iter().any(|row| row.tool.is_some())
    });
    std::fs::write(dir.join("go"), "").expect("signal the command");
    pump_until(&mut controller, |_| running("command"));

    controller.stop(child);
    pump_until(&mut controller, |_| !running("command"));
    assert!(running("helper"), "the session's own helper keeps running");
    assert!(
        controller
            .thread(child)
            .expect("child")
            .messages
            .iter()
            .any(|row| row.text.starts_with("Stopped processes this subagent started:"))
    );
    controller.shutdown();
}

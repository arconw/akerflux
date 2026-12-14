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

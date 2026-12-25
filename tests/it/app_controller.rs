//! Headless controller checks against the deterministic ACP fixture.

use akerflux::acp::Launch;
use akerflux::agents::{AgentId, ConnectorTemplate};
use akerflux::app::{ConfigControl, ConfigSelection, Controller, LaunchProvider, WorkspaceTarget};
use akerflux::domain::{MessageKind, Screenshot, TurnOutcome};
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

#[test]
fn parent_stop_pauses_coalesced_child_updates_until_an_explicit_send() {
    let dir = temp_dir();
    let launch: LaunchProvider = Arc::new(|agent| {
        let mode = if agent == AgentId::OpenCode {
            "cancel"
        } else {
            "hang"
        };
        Ok(Launch::new(FIXTURE).args(["--mode", mode]))
    });
    let mut controller = Controller::load(None, launch);
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "parent"));
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let children = ["Review A", "Review B"]
        .into_iter()
        .map(|title| {
            controller
                .create_subagent(parent, agent, title, None, None)
                .expect("child")
        })
        .collect::<Vec<_>>();
    for child in &children {
        assert!(
            controller
                .send_subagent(*child, "Review this change".into())
                .unwrap()
        );
    }
    assert!(controller.send(parent, "cancel parent"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(parent)
            .is_some_and(|thread| thread.status == akerflux::domain::ThreadStatus::Running)
            && children.iter().all(|child| {
                controller
                    .thread(*child)
                    .is_some_and(|thread| thread.status == akerflux::domain::ThreadStatus::Running)
            })
    });

    assert!(controller.send(parent, "first queued"));
    assert!(controller.send(parent, "second queued"));

    assert!(controller.stop(parent));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.dispatch_paused
                && thread.queue.len() == 1
                && thread.queue[0].text == "second queued"
        })
    });
    assert!(
        children
            .iter()
            .all(|child| controller.thread_state(*child) == "running")
    );

    for child in &children {
        assert!(controller.stop(*child));
    }
    pump_until(&mut controller, TIMEOUT, |controller| {
        children.iter().all(|child| {
            controller.thread_state(*child) == "idle"
                && controller
                    .thread(*child)
                    .and_then(|thread| thread.subagent.as_ref())
                    .and_then(|subagent| subagent.stopped_by)
                    == Some(akerflux::domain::StoppedBy::User)
        }) && controller.thread(parent).is_some_and(|thread| {
            thread.queue.len() == 2
                && thread.queue[0].text == "second queued"
                && thread.queue.iter().filter(|entry| entry.host).count() == 1
                && thread.queue.iter().any(|entry| {
                    entry.host
                        && children
                            .iter()
                            .all(|child| entry.text.contains(&format!("#{}", child.get())))
                })
        })
    });
    let parent_state = controller.thread(parent).expect("parent");
    assert!(parent_state.dispatch_paused);
    assert_eq!(
        parent_state.queue.iter().filter(|entry| entry.host).count(),
        1,
        "child notices coalesce"
    );
    assert!(
        parent_state
            .queue
            .iter()
            .find(|entry| entry.host)
            .unwrap()
            .text
            .contains("stopped by the user")
    );

    assert!(controller.send(parent, "third explicit"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && !thread.dispatch_paused
                && thread.messages.iter().any(|message| {
                    message.host
                        && children
                            .iter()
                            .all(|child| message.text.contains(&format!("#{}", child.get())))
                })
        })
    });
    let parent_state = controller.thread(parent).expect("parent");
    for prompt in [
        "cancel parent",
        "first queued",
        "second queued",
        "third explicit",
    ] {
        assert_eq!(
            parent_state
                .messages
                .iter()
                .filter(|message| message.kind == MessageKind::User && !message.host)
                .filter(|message| message.text == prompt)
                .count(),
            1,
            "user prompt {prompt:?} must be delivered exactly once"
        );
    }
    assert_eq!(
        parent_state
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User && message.host)
            .count(),
        1,
        "the coalesced child notice must be delivered once"
    );
    for child in &children {
        assert!(joined(&controller, *child, MessageKind::Notice).contains("Stopped by user"));
    }
    controller.shutdown();
}

#[test]
fn child_notices_arriving_after_send_survive_a_second_parent_stop() {
    let dir = temp_dir();
    let launch: LaunchProvider = Arc::new(|agent| {
        let mode = if agent == AgentId::OpenCode {
            "cancel"
        } else {
            "hang"
        };
        Ok(Launch::new(FIXTURE).args(["--mode", mode]))
    });
    let mut controller = Controller::load(None, launch);
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "parent-after-send"));
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let children = ["Review A", "Review B"]
        .into_iter()
        .map(|title| {
            controller
                .create_subagent(parent, agent, title, None, None)
                .expect("child")
        })
        .collect::<Vec<_>>();
    for child in &children {
        assert!(
            controller
                .send_subagent(*child, "Review this change".into())
                .unwrap()
        );
    }
    assert!(controller.send(parent, "cancel parent"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(parent) == "running"
            && children
                .iter()
                .all(|child| controller.thread_state(*child) == "running")
    });
    assert!(controller.send(parent, "first queued"));
    assert!(controller.send(parent, "second queued"));
    assert!(controller.stop(parent));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.dispatch_paused
                && thread.queue.len() == 1
                && thread.queue[0].text == "second queued"
        })
    });

    // This send lifts the pause while no child notice exists. The older queued
    // user message starts first, followed by this held turn.
    assert!(controller.send(parent, "cancel explicit"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Running
                && thread.messages.iter().any(|message| {
                    message.kind == MessageKind::User && message.text == "cancel explicit"
                })
        })
    });
    assert!(controller.thread(parent).unwrap().queue.is_empty());
    for child in &children {
        assert!(controller.stop(*child));
    }
    pump_until(&mut controller, TIMEOUT, |controller| {
        children
            .iter()
            .all(|child| controller.thread_state(*child) == "idle")
            && controller.thread(parent).is_some_and(|thread| {
                thread.queue.len() == 1
                    && thread.queue[0].host
                    && children
                        .iter()
                        .all(|child| thread.queue[0].text.contains(&format!("#{}", child.get())))
            })
    });

    assert!(controller.stop(parent));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.dispatch_paused
                && thread.queue.len() == 1
                && thread.queue[0].host
        })
    });
    assert!(controller.send(parent, "resume after second stop"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(parent).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && !thread.dispatch_paused
                && thread.messages.iter().any(|message| {
                    message.host
                        && children
                            .iter()
                            .all(|child| message.text.contains(&format!("#{}", child.get())))
                })
        })
    });
    let parent_state = controller.thread(parent).expect("parent");
    for prompt in [
        "cancel parent",
        "first queued",
        "second queued",
        "cancel explicit",
        "resume after second stop",
    ] {
        assert_eq!(
            parent_state
                .messages
                .iter()
                .filter(|message| message.kind == MessageKind::User && !message.host)
                .filter(|message| message.text == prompt)
                .count(),
            1,
            "user prompt {prompt:?} must be delivered exactly once"
        );
    }
    assert_eq!(
        parent_state
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User && message.host)
            .count(),
        1,
        "the child notice must be delivered once after the later Send"
    );
    for child in &children {
        assert!(joined(&controller, *child, MessageKind::Notice).contains("Stopped by user"));
    }
    controller.shutdown();
}

fn enable_steering(controller: &mut Controller, agent: AgentId, enabled: bool) {
    let mut setting = controller
        .agent_setting(agent)
        .expect("connector setting available");
    setting.enabled = true;
    setting.archived = false;
    setting.steering = enabled;
    controller.upsert_agent_setting(setting);
}

#[test]
fn steering_requires_opt_in_and_advertised_capability_then_injects_once() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-marker");
    let mut controller = Controller::load(None, fixture_with_marker("steer", marker.clone()));
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-inject"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    assert!(controller.send(thread, "adjust plan"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;

    assert!(
        !controller.can_steer(thread, entry),
        "steering is off by default"
    );
    assert!(!controller.steer(thread, entry));
    enable_steering(&mut controller, AgentId::Codex, true);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.can_steer(thread, entry)
    });
    assert!(controller.steer(thread, entry));
    assert!(!controller.can_steer(thread, entry));
    assert!(
        controller.thread(thread).expect("thread").queue[0]
            .steer
            .is_some(),
        "the queue row stays present until injection is confirmed"
    );
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.queue.is_empty()
                && thread.messages.iter().any(|message| {
                    message.kind == MessageKind::User && message.text == "adjust plan"
                })
        })
    });
    let state = controller.thread(thread).expect("thread");
    assert_eq!(state.status, akerflux::domain::ThreadStatus::Running);
    let active = state.active_turn().expect("turn remains running");
    let injected = state
        .messages
        .iter()
        .find(|message| message.kind == MessageKind::User && message.text == "adjust plan")
        .expect("injected message");
    assert_eq!(injected.turn, Some(active.id));
    assert!(outcomes(&controller, thread).is_empty());
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.lines().any(|line| line == "steer:adjust plan"), "{log}");
    assert!(
        log.lines().any(|line| line == "steer-idle:promptRequired"),
        "steering opts into host-owned idle fallback: {log}"
    );
    assert!(log.lines().any(|line| line == "steer-blocks:text"), "{log}");
    assert!(!log.contains("prompt:adjust plan"), "{log}");
}

#[test]
fn steering_sends_normal_prompt_content_blocks() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-blocks-marker");
    let mut controller = Controller::load(None, fixture_with_marker("steer", marker.clone()));
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-blocks"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    use image::ImageEncoder as _;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .expect("encode synthetic screenshot");
    assert!(
        controller
            .send_with_screenshots(
                thread,
                "inspect this".into(),
                vec![Screenshot::from_png(&png)]
            )
            .unwrap()
    );
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.can_steer(thread, entry));
    assert!(controller.steer(thread, entry));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .is_some_and(|thread| thread.queue.is_empty())
    });
    controller.stop(thread);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(
        log.lines().any(|line| line == "steer-blocks:text,image"),
        "{log}"
    );
    assert!(
        log.lines().any(|line| line == "steer-image:image/png"),
        "{log}"
    );
}

#[test]
fn opencode_and_unsupported_adapters_never_steer() {
    let dir = temp_dir();
    let marker = dir.path().join("opencode-steer-marker");
    let mut controller = Controller::load(None, fixture_with_marker("steer", marker.clone()));
    enable_steering(&mut controller, AgentId::OpenCode, true);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "opencode-steer"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    assert!(controller.send(thread, "ordinary queue"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(!controller.can_steer(thread, entry));
    assert!(!controller.steer(thread, entry));
    controller.stop(thread);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(!log.contains("steer:"), "{log}");

    let marker = dir.path().join("unsupported-steer-marker");
    let mut controller = Controller::load(None, fixture_with_marker("cancel", marker.clone()));
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "unsupported-steer"));
    assert!(controller.send(thread, "cancel me"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
            && !texts(controller, thread, MessageKind::Agent).is_empty()
    });
    assert!(controller.send(thread, "queued"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(!controller.can_steer(thread, entry));
    assert!(!controller.steer(thread, entry));
    controller.stop(thread);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(!log.contains("steer:"), "{log}");
}

#[test]
fn steering_prompt_required_falls_back_to_normal_prompt_once() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-required-marker");
    let mut controller = Controller::load(
        None,
        fixture_with_marker("steer-late-required", marker.clone()),
    );
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-required"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    assert!(controller.send(thread, "follow up"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.can_steer(thread, entry));
    assert!(controller.steer(thread, entry));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && thread.completed_turns.len() == 2
                && joined(controller, thread.id, MessageKind::Agent).contains("reply:follow up")
        })
    });
    let state = controller.thread(thread).expect("thread");
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Completed, TurnOutcome::Completed]
    );
    for prompt in ["first task", "follow up"] {
        assert_eq!(
            state
                .messages
                .iter()
                .filter(|message| message.kind == MessageKind::User && message.text == prompt)
                .count(),
            1,
            "user prompt {prompt:?} must be delivered once"
        );
    }
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:first task")
            .count(),
        1
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "steer:follow up")
            .count(),
        1
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:follow up")
            .count(),
        1
    );
    assert!(!log.contains("concurrent"), "{log}");
}

#[test]
fn uncertain_steer_results_pause_without_duplicating_the_next_prompt() {
    for mode in [
        "steer-failed",
        "steer-error",
        "steer-started-new",
        "steer-malformed",
    ] {
        let dir = temp_dir();
        let marker = dir.path().join(format!("{mode}-marker"));
        let mut controller = Controller::load(None, fixture_with_marker(mode, marker.clone()));
        enable_steering(&mut controller, AgentId::Codex, true);
        let thread = controller.create_thread(AgentId::Codex, workspace(&dir, mode));
        assert!(controller.send(thread, "first task"));
        pump_until(&mut controller, TIMEOUT, |controller| {
            joined(controller, thread, MessageKind::Agent).contains("working:first task")
        });
        assert!(controller.send(thread, "queued follow up"));
        let entry = controller.thread(thread).expect("thread").queue[0].id;
        assert!(controller.can_steer(thread, entry), "{mode}");
        assert!(controller.steer(thread, entry), "{mode}");
        pump_until(&mut controller, TIMEOUT, |controller| {
            controller.thread(thread).is_some_and(|thread| {
                thread.status == akerflux::domain::ThreadStatus::Idle
                    && thread.dispatch_paused
                    && thread.queue.len() == 1
                    && thread.queue[0].steer_error.is_some()
            })
        });
        for _ in 0..10 {
            controller.poll();
            std::thread::sleep(Duration::from_millis(5));
            let state = controller.thread(thread).expect("thread");
            assert_eq!(state.queue.len(), 1, "{mode}");
            assert_eq!(state.completed_turns.len(), 1, "{mode}");
            assert!(
                !state
                    .messages
                    .iter()
                    .any(|message| message.kind == MessageKind::User
                        && message.text == "queued follow up"),
                "{mode} must not silently duplicate the queued prompt"
            );
        }
        controller.shutdown();
        let log = std::fs::read_to_string(&marker).expect("fixture marker");
        assert_eq!(
            log.lines()
                .filter(|line| *line == "prompt:first task")
                .count(),
            1
        );
        assert_eq!(
            log.lines()
                .filter(|line| *line == "steer:queued follow up")
                .count(),
            1
        );
        assert!(!log.contains("prompt:queued follow up"), "{mode}: {log}");
    }
}

#[test]
fn uncertain_steer_waits_for_user_action_before_normal_delivery() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-failed-user-marker");
    let mut controller =
        Controller::load(None, fixture_with_marker("steer-failed", marker.clone()));
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-failed-user"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    assert!(controller.send(thread, "queued follow up"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.steer(thread, entry));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue[0].steer_error.is_some()
        })
    });
    assert!(controller.send_now(thread, entry));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && thread.completed_turns.len() == 2
                && thread.messages.iter().any(|message| {
                    message.kind == MessageKind::User && message.text == "queued follow up"
                })
        })
    });
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:queued follow up")
            .count(),
        1
    );
    assert!(
        log.lines().any(|line| line == "prompt:queued follow up"),
        "{log}"
    );
}

#[test]
fn late_injected_steer_after_cancel_targets_the_original_turn_once() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-late-injected-marker");
    let mut controller = Controller::load(
        None,
        fixture_with_marker("steer-cancel-late-injected", marker.clone()),
    );
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-late-injected"));
    assert!(controller.send(thread, "long task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:long task")
    });
    assert!(controller.send(thread, "adjust after cancel"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.steer(thread, entry));
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && thread.completed_turns.len() == 1
                && thread.messages.iter().any(|message| {
                    message.kind == MessageKind::User && message.text == "adjust after cancel"
                })
        })
    });
    let state = controller.thread(thread).expect("thread");
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Cancelled]);
    let original_turn = state.completed_turns[0].id;
    let injected = state
        .messages
        .iter()
        .find(|message| message.kind == MessageKind::User && message.text == "adjust after cancel")
        .expect("confirmed message");
    assert_eq!(injected.turn, Some(original_turn));
    assert_eq!(
        state
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User
                && message.text == "adjust after cancel")
            .count(),
        1
    );
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:long task")
            .count(),
        1
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "steer:adjust after cancel")
            .count(),
        1
    );
    assert!(!log.contains("prompt:adjust after cancel"), "{log}");
}

#[test]
fn late_prompt_required_after_cancel_delivers_the_queued_fallback_once() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-late-required-cancel-marker");
    let mut controller = Controller::load(
        None,
        fixture_with_marker("steer-cancel-late-required", marker.clone()),
    );
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-late-required"));
    assert!(controller.send(thread, "long task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:long task")
    });
    assert!(controller.send(thread, "fallback after cancel"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.steer(thread, entry));
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && thread.completed_turns.len() == 2
                && thread.messages.iter().any(|message| {
                    message.kind == MessageKind::User && message.text == "fallback after cancel"
                })
        })
    });
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Cancelled, TurnOutcome::Completed]
    );
    let state = controller.thread(thread).expect("thread");
    assert_eq!(
        state
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User
                && message.text == "fallback after cancel")
            .count(),
        1
    );
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.lines()
            .filter(|line| *line == "steer:fallback after cancel")
            .count(),
        1
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:fallback after cancel")
            .count(),
        1
    );
}

#[test]
fn closed_connection_during_steer_marks_delivery_uncertain() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-close-marker");
    let mut controller = Controller::load(None, fixture_with_marker("steer-close", marker.clone()));
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-close"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    assert!(controller.send(thread, "queued follow up"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.can_steer(thread, entry));
    assert!(controller.steer(thread, entry));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.dispatch_paused
                && thread.queue.len() == 1
                && thread.queue[0].steer_error.is_some()
                && thread.completed_turns.len() == 1
        })
    });
    let state = controller.thread(thread).expect("thread");
    assert_eq!(outcomes(&controller, thread), [TurnOutcome::Interrupted]);
    assert_eq!(
        state
            .messages
            .iter()
            .filter(
                |message| message.kind == MessageKind::User && message.text == "queued follow up"
            )
            .count(),
        0
    );
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:first task")
            .count(),
        1
    );
    assert_eq!(
        log.lines()
            .filter(|line| *line == "steer:queued follow up")
            .count(),
        1
    );
    assert!(!log.contains("prompt:queued follow up"), "{log}");
}

#[test]
fn opt_in_keeps_send_now_as_an_interrupt() {
    let dir = temp_dir();
    let marker = dir.path().join("steer-send-now-marker");
    let mut controller = Controller::load(None, fixture_with_marker("steer", marker.clone()));
    enable_steering(&mut controller, AgentId::Codex, true);
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "steer-send-now"));
    assert!(controller.send(thread, "first task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("working:first task")
    });
    assert!(controller.send(thread, "send now prompt"));
    let entry = controller.thread(thread).expect("thread").queue[0].id;
    assert!(controller.send_now(thread, entry));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.status == akerflux::domain::ThreadStatus::Idle
                && thread.queue.is_empty()
                && thread.completed_turns.len() == 2
                && joined(controller, thread.id, MessageKind::Agent)
                    .contains("reply:send now prompt")
        })
    });
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Cancelled, TurnOutcome::Completed]
    );
    controller.shutdown();
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(!log.contains("steer:"), "{log}");
    assert_eq!(
        log.lines()
            .filter(|line| *line == "prompt:send now prompt")
            .count(),
        1
    );
}


fn subagent_provider(open_code: &'static str, codex: &'static str) -> LaunchProvider {
    Arc::new(move |agent| {
        let mode = if agent.template_key() == "codex" {
            codex
        } else {
            open_code
        };
        Ok(Launch::new(FIXTURE).args(["--mode", mode]))
    })
}

fn host_updates(controller: &Controller, parent: akerflux::domain::ThreadId) -> Vec<String> {
    let thread = controller.thread(parent).expect("parent");
    thread
        .messages
        .iter()
        .map(|message| message.text.clone())
        .chain(thread.queue.iter().map(|entry| entry.text.clone()))
        .filter(|text| text.contains("[Akerflux] Subagent update"))
        .collect()
}

#[test]
fn user_option_changes_on_child_notify_parent_once_and_coalesce() {
    let dir = temp_dir();
    let mut controller = Controller::load(None, subagent_provider("hang", "subagent-child"));
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "child-options-parent"));
    controller.rename(parent, "Orchestrator Akerflux");
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Dev B1 (Luna)", None, None)
        .expect("child");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(child).options.len() == 5
    });
    assert!(controller.send(parent, "hold"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(parent) == "running"
    });

    assert!(controller.configure_from_user(
        child,
        "thought_level",
        ConfigSelection::Value("high".into()),
    ));
    assert!(controller.configure_from_user(
        child,
        "model",
        ConfigSelection::Value("claude-sonnet".into()),
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, child, "model").as_deref() == Some("claude-sonnet")
            && config_current(controller, child, "thought_level").as_deref() == Some("high")
            && host_updates(controller, parent)
                .first()
                .is_some_and(|text| text.contains("model gpt-5 → claude sonnet."))
    });
    let updates = host_updates(&controller, parent);
    assert_eq!(updates.len(), 1, "option notices share one host update");
    let update = &updates[0];
    assert!(
        update.contains(&format!(
            "the user changed #{} \"Dev B1 (Luna)\" options: reasoning low → high.",
            child.get()
        )),
        "{update}"
    );
    assert!(
        update.contains("options: model gpt-5 → claude sonnet."),
        "{update}"
    );
    assert!(
        update.contains(
            "If this conflicts with an agreed setup, ask the user whether to apply it to all children, only to this kind of task, or only to this child. Otherwise, continue."
        ),
        "{update}"
    );
    assert_eq!(
        update.matches("If this conflicts with an agreed setup").count(),
        1
    );

    assert!(controller.configure(
        child,
        "thought_level",
        ConfigSelection::Value("low".into()),
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, child, "thought_level").as_deref() == Some("low")
    });
    for _ in 0..10 {
        controller.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    let updates = host_updates(&controller, parent);
    assert_eq!(updates.len(), 1);
    assert!(
        !updates[0].contains("high → low"),
        "CLI-originated option changes must not notify the parent: {}",
        updates[0]
    );
    controller.shutdown();
}

#[test]
fn rejected_noop_and_cli_child_options_do_not_notify_parent() {
    let dir = temp_dir();
    let mut controller = Controller::load(None, subagent_provider("basic", "config-fail"));
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "child-options-silent"));
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Silent options", None, None)
        .expect("child");
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, child, "model").as_deref() == Some("claude-sonnet")
    });

    assert!(controller.configure_from_user(
        child,
        "model",
        ConfigSelection::Value("gpt-5".into()),
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, child, "model").as_deref() == Some("claude-sonnet")
            && joined(controller, child, MessageKind::Error).contains("Could not change Model")
    });
    assert!(
        controller.configure_from_user(
            child,
            "model",
            ConfigSelection::Value("claude-sonnet".into()),
        )
    );
    assert!(controller.configure(
        child,
        "thought_level",
        ConfigSelection::Value("high".into()),
    ));
    pump_until(&mut controller, TIMEOUT, |controller| {
        config_current(controller, child, "thought_level").as_deref() == Some("high")
    });
    for _ in 0..15 {
        controller.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        host_updates(&controller, parent).is_empty(),
        "rejected, no-op and CLI option changes must not notify the parent"
    );
    assert_eq!(controller.thread_state(parent), "idle");
    controller.shutdown();
}

#[test]
fn user_started_child_completion_notice_marks_the_turn() {
    let dir = temp_dir();
    let mut controller = Controller::load(None, subagent_provider("hang", "subagent-child"));
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "child-user-turn"));
    let agent = controller
        .create_connector(ConnectorTemplate::Codex, "Reviewer".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, agent, "Dev B1 (Luna)", None, None)
        .expect("child");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(child).options.len() == 5
    });
    assert!(controller.send(parent, "hold"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(parent) == "running"
    });

    assert!(
        controller
            .send_child_from_user(child, "Direct request")
            .expect("user child send")
    );
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(child) == "idle"
            && !host_updates(controller, parent).is_empty()
    });
    let mut updates = host_updates(&controller, parent);
    let update = updates.remove(0);
    assert!(
        update.contains(&format!("- #{} \"Dev B1 (Luna)\"", child.get()))
            && update.contains("turn completed; started by the user directly."),
        "{update}"
    );
    assert!(
        !controller.send(child, "API must stay blocked") && {
            controller.send_checked(child, "API must stay blocked".to_owned())
                == Err(akerflux::app::SendRejection::Rejected)
        },
        "non-parent child sends keep the existing gate"
    );

    assert!(
        controller
            .send_subagent(child, "Parent request".into())
            .expect("parent child send")
    );
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(child) == "idle"
            && controller
                .thread(child)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    for _ in 0..10 {
        controller.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    let updates = host_updates(&controller, parent);
    assert_eq!(updates.len(), 1);
    assert_eq!(
        updates[0].matches("started by the user directly").count(),
        1,
        "only the user-started turn carries the clause: {}",
        updates[0]
    );
    assert!(updates[0].matches("turn completed").count() == 2);
    controller.shutdown();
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
    assert_eq!(
        state.raw_input.as_deref(),
        Some("{\n  \"path\": \"file.txt\"\n}")
    );
    assert_eq!(state.raw_output.as_deref(), Some("{\n  \"bytes\": 9\n}"));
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
fn unsolicited_output_opens_an_agent_initiated_turn_and_finishes_after_silence() {
    let dir = temp_dir();
    let marker = dir.path().join("unsolicited-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("unsolicited", marker.clone()),
    );
    controller.set_agent_turn_idle(Duration::from_millis(200));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "unsolicited"));
    assert!(controller.send(thread, "kick off"));

    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, thread).len() == 2
            && joined(controller, thread, MessageKind::Agent).contains("Background result")
    });
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Completed, TurnOutcome::Completed]
    );
    let prompt = controller.thread(thread).expect("thread").completed_turns[1].id;
    let thread = controller.thread(thread).expect("thread");
    assert_eq!(
        thread
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User)
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["kick off"]
    );
    assert!(thread.messages.iter().any(|message| {
        message.turn == Some(prompt)
            && message.kind == MessageKind::Agent
            && message.text.contains("Background result")
    }));
    assert!(thread.messages.iter().any(|message| {
        message.turn == Some(prompt)
            && message.kind == MessageKind::Thinking
            && message.text.contains("Background reasoning")
    }));
    assert!(thread.messages.iter().any(|message| {
        message.turn == Some(prompt)
            && message.kind == MessageKind::Tool
            && message.stream_id.as_deref() == Some("unsolicited-tool")
    }));
    assert!(
        thread
            .messages
            .iter()
            .any(|message| { message.turn == Some(prompt) && message.kind == MessageKind::Plan })
    );
    let log = std::fs::read_to_string(&marker).expect("fixture log");
    assert!(log.lines().any(|line| line == "unsolicited-sent"));
    controller.shutdown();
}

#[test]
fn prompt_during_unsolicited_turn_finishes_it_and_starts_the_prompt() {
    let dir = temp_dir();
    let marker = dir.path().join("unsolicited-send-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("unsolicited", marker.clone()),
    );
    controller.set_agent_turn_idle(Duration::from_secs(5));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "unsolicited-send"));
    assert!(controller.send(thread, "kick off"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
            && joined(controller, thread, MessageKind::Agent).contains("Background result")
    });

    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, thread).len() == 3 && controller.thread_state(thread) == "idle"
    });
    assert_eq!(
        outcomes(&controller, thread),
        [
            TurnOutcome::Completed,
            TurnOutcome::Completed,
            TurnOutcome::Completed
        ]
    );
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(
        thread_state
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::User)
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["kick off", "second"]
    );
    let log = wait_for_marker(&marker, "prompt:second", TIMEOUT);
    assert!(log.lines().any(|line| line == "prompt:kick off"));
    controller.shutdown();
}

#[test]
fn stop_cancels_an_agent_initiated_turn() {
    let dir = temp_dir();
    let marker = dir.path().join("unsolicited-stop-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("unsolicited-stop", marker.clone()),
    );
    controller.set_agent_turn_idle(Duration::from_secs(5));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "unsolicited-stop"));
    assert!(controller.send(thread, "kick off"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
            && joined(controller, thread, MessageKind::Agent).contains("Background result")
    });

    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Completed, TurnOutcome::Cancelled]
    );
    assert!(
        wait_for_marker(&marker, "unsolicited-cancel", TIMEOUT)
            .lines()
            .any(|line| line == "unsolicited-cancel")
    );
    assert_eq!(texts(&controller, thread, MessageKind::User), ["kick off"]);
    controller.shutdown();
}

#[test]
fn non_transcript_unsolicited_updates_do_not_open_a_turn() {
    let dir = temp_dir();
    let marker = dir.path().join("unsolicited-usage-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("unsolicited-usage", marker.clone()),
    );
    controller.set_agent_turn_idle(Duration::from_millis(100));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "unsolicited-usage"));
    assert!(controller.send(thread, "kick off"));
    wait_for_marker(&marker, "unsolicited-usage-sent", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .session_config(thread)
            .usage
            .is_some_and(|usage| usage.used == 7777)
    });

    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        controller.poll();
        assert_eq!(controller.thread_state(thread), "idle");
        assert_eq!(outcomes(&controller, thread), [TurnOutcome::Completed]);
        std::thread::sleep(Duration::from_millis(5));
    }
    controller.shutdown();
}

#[test]
fn unsolicited_permission_attaches_to_the_agent_turn_and_blocks_silence() {
    let dir = temp_dir();
    let marker = dir.path().join("unsolicited-permission-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("unsolicited-permission", marker.clone()),
    );
    controller.set_agent_turn_idle(Duration::from_millis(200));
    let thread =
        controller.create_thread(AgentId::OpenCode, workspace(&dir, "unsolicited-permission"));
    assert!(controller.send(thread, "kick off"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.permission_for(thread).is_some()
    });
    let permission = controller.permission_for(thread).expect("permission");
    assert_eq!(permission.title, "Write fixture file");
    assert_eq!(controller.thread_state(thread), "running");

    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        controller.poll();
        assert!(controller.permission_for(thread).is_some());
        assert_eq!(controller.thread_state(thread), "running");
        assert_eq!(outcomes(&controller, thread), [TurnOutcome::Completed]);
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(controller.resolve_permission(permission.id, Some(0)));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, thread).len() == 2
            && joined(controller, thread, MessageKind::Agent)
                .contains("permission:selected:allow-once")
    });
    assert_eq!(
        outcomes(&controller, thread),
        [TurnOutcome::Completed, TurnOutcome::Completed]
    );
    assert!(
        wait_for_marker(
            &marker,
            "unsolicited-permission:selected:allow-once",
            TIMEOUT
        )
        .lines()
        .any(|line| line == "unsolicited-permission:selected:allow-once")
    );
    controller.shutdown();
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
fn screenshot_only_prompt_survives_queue_and_store() {
    let dir = temp_dir();
    let marker = dir.path().join("screenshot-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = fixture_with_marker("cancel", marker.clone());
    let mut controller = Controller::load(Some(store.clone()), launch.clone());
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "screenshots"));
    assert!(controller.send(thread, "cancel me"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        !texts(controller, thread, MessageKind::Agent).is_empty()
    });

    use image::ImageEncoder as _;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .expect("encode synthetic screenshot");
    let screenshot = Screenshot::from_png(&png);
    assert_eq!(
        controller.send_with_screenshots(thread, String::new(), vec![screenshot.clone()]),
        Ok(true)
    );
    let entry = &controller.thread(thread).expect("thread").queue[0];
    assert_eq!(entry.screenshots, [screenshot.clone()]);
    assert!(controller.send_now(thread, entry.id));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, thread) == [TurnOutcome::Cancelled, TurnOutcome::Completed]
    });
    let log = std::fs::read_to_string(marker).expect("fixture log");
    assert!(log.lines().any(|line| line == "prompt-blocks:image"));
    assert!(log.lines().any(|line| line == "prompt-image:image/png"));
    assert!(controller.save().expect("save transcript"));
    controller.shutdown();

    let restored = Controller::load(Some(store), launch);
    let prompt = restored
        .thread(thread)
        .expect("thread")
        .messages
        .iter()
        .rev()
        .find(|message| message.kind == MessageKind::User)
        .expect("screenshot prompt");
    assert!(prompt.text.is_empty());
    assert_eq!(prompt.screenshots, [screenshot]);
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
fn claude_code_fork_uses_the_fixture_handoff_contract() {
    let dir = temp_dir();
    let marker = dir.path().join("claude-fork-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "paced", marker.clone()),
    );
    controller.set_handoff_directory(&handoff_dir);
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "claude-fork-parent"));
    assert!(controller.send(parent, "claude parent"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:claude parent:2")
            && controller.thread_state(parent) == "idle"
    });
    let anchor = controller.fork_anchors(parent)[0].id;
    let child = controller
        .fork(parent, "Claude child", AgentId::ClaudeCode, anchor)
        .expect("fork to Claude Code");
    assert_eq!(
        controller.thread(child).expect("child").agent,
        AgentId::ClaudeCode
    );
    assert!(controller.send(child, "claude child"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, child, MessageKind::Agent).contains("reply:claude child:2")
            && controller.thread_state(child) == "idle"
    });
    assert!(controller.thread(child).expect("child").handoff.is_none());
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("prompt-handoff:embedded"), "{log}");
    assert!(
        !log.to_lowercase().contains("claude-agent-acp"),
        "the real Claude Code adapter must not start: {log}"
    );
    let resources = marker_json(&log, "prompt-resource:");
    assert_eq!(resources.len(), 1, "{log}");
    assert!(resources[0].contains("claude parent"), "{}", resources[0]);
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the Claude Code fork handoff is removed after delivery"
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
            ..Default::default()
        }],
        ..Default::default()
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
fn named_connectors_keep_separate_launch_settings_and_thread_bindings() {
    use akerflux::agents::ConnectorTemplate;

    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::production(Some(store.clone()));
    assert_eq!(controller.agent_settings().ids().count(), 0);
    let mut profiles = Vec::new();
    for label in ["Private", "Teams"] {
        let agent = controller
            .create_connector(
                ConnectorTemplate::ClaudeCode,
                format!("Claude Code {label}"),
            )
            .expect("create named connector");
        let mut settings = controller.agent_setting(agent).expect("new configuration");
        settings.command = FIXTURE.into();
        settings.args = format!("--mode launch-echo --marker-arg {label}-args");
        settings.env = format!("AKERFLUX_FIXTURE_MARKER={label}-env");
        controller.upsert_agent_setting(settings);
        let thread = controller.create_thread(agent, workspace(&dir, label));
        assert!(controller.send(thread, "launch"));
        profiles.push((agent, thread, label));
    }

    for &(agent, thread, label) in &profiles {
        let marker = format!("launch:{label}-args:{label}-env");
        pump_until(&mut controller, TIMEOUT, |controller| {
            controller.thread_state(thread) == "idle"
                && joined(controller, thread, MessageKind::Agent).contains(&marker)
        });
        assert_eq!(
            controller
                .thread(thread)
                .unwrap()
                .current_segment()
                .unwrap()
                .agent,
            agent
        );
    }
    let (agent, thread, _) = profiles[1];
    let mut settings = controller.agent_setting(agent).unwrap();
    settings.name = "Claude Code Work".into();
    settings.enabled = false;
    controller.upsert_agent_setting(settings);
    controller.save().expect("persist connectors and chat");
    controller.shutdown();

    let mut controller = Controller::production(Some(store.clone()));
    assert_eq!(controller.agent_settings().name(agent), "Claude Code Work");
    assert!(!controller.agent_settings().available_for_new(agent));
    assert_eq!(controller.thread(thread).unwrap().agent, agent);
    let anchor = controller
        .thread(thread)
        .unwrap()
        .latest_anchor()
        .expect("completed turn");
    let fork = controller
        .fork(thread, "Work fork", agent, anchor)
        .expect("retain the fork's original connector");
    assert_eq!(controller.thread(fork).unwrap().agent, agent);
    let turns_before = outcomes(&controller, fork).len();
    let mut settings = controller.agent_setting(agent).unwrap();
    settings.enabled = true;
    controller.upsert_agent_setting(settings);
    assert!(controller.send(fork, "verify launch after re-enabling"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, fork).len() == turns_before + 1
    });
    assert_eq!(
        outcomes(&controller, fork).last(),
        Some(&TurnOutcome::Completed),
        "{}",
        joined(&controller, fork, MessageKind::Error)
    );
    assert_eq!(
        joined(&controller, fork, MessageKind::Agent)
            .matches("launch:Teams-args:Teams-env")
            .count(),
        2
    );
    assert!(controller.remove_connector(agent));
    assert_eq!(controller.thread_state(fork), "disconnected");
    assert!(
        controller
            .connect(fork)
            .unwrap_err()
            .contains("no longer configured")
    );
    assert!(!controller.send(fork, "a removed connector cannot send"));
    assert_eq!(
        controller.agent_settings().ids().collect::<Vec<_>>(),
        [profiles[0].0]
    );
    assert!(joined(&controller, fork, MessageKind::Agent).contains("launch:Teams-args:Teams-env"));
    controller.save().unwrap();
    assert!(
        store
            .load()
            .unwrap()
            .threads
            .iter()
            .any(|thread| thread.id == fork)
    );
    controller.shutdown();
}

#[test]
fn legacy_connector_from_an_existing_chat_can_be_deleted() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::production(Some(store.clone()));
    let agent = AgentId::OpenCode;
    let thread = controller.create_thread(agent, workspace(&dir, "legacy"));
    assert_eq!(controller.agent_settings().ids().count(), 0);
    controller.save().unwrap();
    controller.shutdown();

    let mut controller = Controller::production(Some(store.clone()));
    assert_eq!(
        controller.agent_settings().ids().collect::<Vec<_>>(),
        [agent]
    );
    assert!(controller.remove_connector(agent));
    controller.save().unwrap();
    controller.shutdown();

    let controller = Controller::production(Some(store));
    assert_eq!(controller.agent_settings().ids().count(), 0);
    assert_eq!(controller.thread(thread).unwrap().agent, agent);
    assert_eq!(controller.thread_state(thread), "disconnected");
    assert!(!controller.agent_settings().available_for_new(agent));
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
        ..Default::default()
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
    let marker = dir.path().join("import-pages-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd_marker("list-pages", list_cwd.clone(), marker.clone()),
    );
    assert!(controller.start_import_in(AgentId::OpenCode, Some(list_cwd.clone())));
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
    let scoped_request = format!("session/list cwd:{}", list_cwd.display());
    let log = std::fs::read_to_string(marker).unwrap();
    assert_eq!(
        log.lines().filter(|line| *line == scoped_request).count(),
        2
    );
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
fn imported_session_loads_history_without_a_prompt() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "load-without-prompt");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-load", list_cwd),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller
        .select_import(0)
        .expect("select imported session");
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("history answer")
    });
    assert!(
        joined(&controller, thread, MessageKind::Agent).contains("history answer"),
        "the imported history must arrive without sending a prompt"
    );
    assert_eq!(
        texts(&controller, thread, MessageKind::User),
        ["history question"]
    );
    assert!(
        controller
            .thread(thread)
            .expect("thread")
            .completed_turns
            .is_empty()
    );
    assert_eq!(
        controller
            .thread(thread)
            .unwrap()
            .updated_at
            .unwrap()
            .to_rfc3339(),
        "2026-01-01T00:00:00+00:00"
    );
    let anchors = controller.fork_anchors(thread);
    assert_eq!(anchors.len(), 1);
    assert!(anchors[0].label.contains("history question"));
    let history_anchor = anchors[0].id;
    assert!(controller.send(thread, "later question"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle" && controller.fork_anchors(thread).len() == 2
    });
    let child = controller
        .fork(thread, "Imported fork", AgentId::Codex, history_anchor)
        .expect("fork from replayed history");
    assert_eq!(
        texts(&controller, child, MessageKind::User),
        ["history question"]
    );
    assert_eq!(
        texts(&controller, child, MessageKind::Agent),
        ["history answer"]
    );
    let child_state = controller.thread(child).unwrap();
    assert_eq!(child_state.branch.parent, Some(thread));
    assert_eq!(child_state.branch.anchor, Some(history_anchor));
    let handoff = child_state.handoff.as_ref().unwrap();
    assert_eq!(handoff.source, child);
    assert_eq!(
        child_state.transcript_through(handoff.anchor),
        child_state.messages
    );
    controller.shutdown();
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
fn picker_import_reopens_the_same_session_after_restart_without_a_local_turn() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "import-restart");
    let marker = dir.path().join("import-restart-marker");
    let store = Store::new(dir.path().join("state.json"));
    let load_controller = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_list_cwd_marker("list-load-resume", list_cwd.clone(), marker.clone()),
        )
    };
    let mut controller = load_controller();
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller.select_import(0).expect("import from picker");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .and_then(|thread| thread.current_segment())
            .is_some_and(|segment| segment.history_known)
            && joined(controller, thread, MessageKind::Agent).contains("history answer")
    });
    let imported = controller.thread(thread).expect("imported chat");
    assert!(imported.completed_turns.is_empty());
    let original = imported.current_segment().unwrap().session_id.clone();
    assert!(original.is_some());
    controller.save().expect("save import");
    controller.shutdown();
    std::fs::remove_file(&marker).expect("reset fixture marker");

    let mut controller = load_controller();
    assert_eq!(
        controller
            .thread(thread)
            .unwrap()
            .current_segment()
            .unwrap()
            .session_id,
        original
    );
    controller.connect(thread).expect("reopen imported chat");
    let log = wait_for_marker(&marker, "session/resume", TIMEOUT);
    assert!(!log.contains("session/new"), "{log}");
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
    let launch = |mode| {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker(mode, marker.clone()),
        )
    };
    let mut controller = launch("cancel");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "load-preserve"));
    let child_agent = controller
        .create_connector(ConnectorTemplate::Codex, "Child".into())
        .expect("child connector");
    controller
        .create_subagent(thread, child_agent, "Child", None, None)
        .expect("child keeps the parent backlog paused");
    assert!(controller.send(thread, "cancel first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(controller.send(thread, "queued while running"));
    assert!(controller.send(thread, "queued behind it"));
    assert!(controller.stop(thread));
    // The first user message is handed off when cancellation settles; repeat
    // Stop preserves that handoff and leaves the rest paused.
    controller.stop(thread);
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
        ["queued behind it"]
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

    let mut controller = launch("load");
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
        Vec::<&str>::new(),
        "an explicit Send to the idle paused thread drains older queued work"
    );
    assert!(
        thread_state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::User && message.text == "cancel first"),
        "the cached local prompt must survive reconciliation"
    );
    assert!(
        thread_state
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::User
                && message.text == "queued while running")
    );
    let agent = joined(&controller, thread, MessageKind::Agent);
    assert!(agent.contains("history answer"), "{agent}");
    assert!(agent.contains("load-reply:second"), "{agent}");
    controller.shutdown();
}

fn fixture_agents(open_code: &'static str, codex: &'static str, marker: PathBuf) -> LaunchProvider {
    Arc::new(move |agent| {
        let mode = match agent {
            AgentId::Codex => codex,
            _ => open_code,
        };
        Ok(Launch::new(FIXTURE).args([
            OsString::from("--mode"),
            OsString::from(mode),
            OsString::from("--marker-file"),
            marker.clone().into_os_string(),
        ]))
    })
}

fn marker_json(log: &str, prefix: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| line.strip_prefix(prefix))
        .filter_map(|value| serde_json::from_str::<String>(value).ok())
        .collect()
}

fn active_segment_id(
    controller: &Controller,
    thread: akerflux::domain::ThreadId,
) -> akerflux::domain::SegmentId {
    controller
        .thread(thread)
        .and_then(|thread| thread.active_segment)
        .expect("active segment")
}

#[test]
fn rename_is_local_and_never_contacts_the_adapter() {
    let dir = temp_dir();
    let marker = dir.path().join("rename-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("chat", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "rename"));
    assert!(controller.rename(thread, "Local title"));
    assert_eq!(
        controller.thread(thread).expect("thread").title,
        "Local title"
    );
    assert!(!marker.exists(), "rename must not start an adapter");
    assert!(controller.rename(thread, "Another"));
    assert!(
        !controller.rename(thread, "Another"),
        "unchanged titles are ignored"
    );
    controller.shutdown();
}

#[test]
fn adapter_title_updates_an_untouched_chat() {
    let dir = temp_dir();
    let mut controller = Controller::load(None, fixture("titles"));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "title"));
    assert!(controller.send(thread, "hello"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.title == "Generated title")
    });
    let thread = controller.thread(thread).expect("thread");
    assert!(!thread.title_edited);
    controller.shutdown();
}

#[test]
fn title_can_be_listed_after_the_first_turn_and_respects_a_manual_rename() {
    let dir = temp_dir();
    let mut controller = Controller::load(None, fixture("list-title"));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "listed-title"));
    controller
        .edit_thread(thread, "New thread", AgentId::OpenCode, false)
        .expect("save unchanged edit");
    assert!(controller.send(thread, "hello"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .is_some_and(|thread| thread.title == "Listed title" && !thread.title_edited)
    });

    let local = controller.create_thread(AgentId::OpenCode, workspace(&dir, "local-title"));
    assert!(controller.rename(local, "New thread"));
    assert!(controller.send(local, "hello"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(local) == "idle"
    });
    let local = controller.thread(local).expect("thread");
    assert_eq!(local.title, "New thread");
    assert!(local.title_edited);
    controller.shutdown();
}

#[test]
fn queued_prompt_dispatches_before_background_title_lookup() {
    let dir = temp_dir();
    let marker = dir.path().join("queue-title-marker");
    let mut controller = Controller::load(None, fixture_with_marker("list-title", marker.clone()));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "queue-title"));
    assert!(controller.send(thread, "first"));
    assert!(controller.send(thread, "queued second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread(thread).is_some_and(|thread| {
            thread.completed_turns.len() == 2 && thread.title == "Listed title"
        })
    });
    let log = std::fs::read_to_string(marker).expect("fixture log");
    assert!(
        log.find("prompt:queued second").expect("queued prompt")
            < log.find("session/list").expect("title lookup")
    );
    controller.shutdown();
}

#[test]
fn local_rename_syncs_to_the_adapter_and_sticks() {
    let dir = temp_dir();
    let marker = dir.path().join("title-marker");
    let mut controller = Controller::load(None, fixture_with_marker("titles", marker.clone()));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "rename-title"));
    assert!(controller.send(thread, "hello"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.title == "Generated title")
    });
    assert!(controller.rename(thread, "My title"));
    wait_for_marker(&marker, "set_title:My title", TIMEOUT);
    assert!(controller.send(thread, "again"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread = controller.thread(thread).expect("thread");
    assert_eq!(thread.title, "My title");
    assert!(thread.title_edited);
    controller.shutdown();
}

#[test]
fn unturned_sessions_are_not_resumed_after_restart() {
    let dir = temp_dir();
    let marker = dir.path().join("unturned-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("resume", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::Codex, workspace(&dir, "unturned"));
    controller.connect(thread).expect("open an empty session");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .and_then(|thread| thread.current_segment())
            .and_then(|segment| segment.session_id.as_ref())
            .is_some()
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/new"), "{log}");
    assert!(controller.save().expect("save empty session"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_file(&marker).expect("clear first-run marker");

    let mut controller = launch();
    assert!(
        controller
            .thread(thread)
            .and_then(|thread| thread.current_segment())
            .and_then(|segment| segment.session_id.as_ref())
            .is_none(),
        "a session that never produced a turn must not be resumed"
    );
    controller.connect(thread).expect("open a fresh session");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .and_then(|thread| thread.current_segment())
            .and_then(|segment| segment.session_id.as_ref())
            .is_some()
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/new"), "{log}");
    assert!(!log.contains("session/resume"), "{log}");
    assert!(
        controller
            .thread(thread)
            .expect("thread")
            .messages
            .is_empty()
    );
    controller.shutdown();
}

#[test]
fn cli_change_without_history_prepares_then_commits() {
    let dir = temp_dir();
    let marker = dir.path().join("switch-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("chat", "chat", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch"));
    assert!(
        controller
            .thread(thread)
            .expect("thread")
            .active_segment
            .is_none(),
        "a new chat has no binding yet"
    );
    controller
        .change_cli(thread, AgentId::Codex, false)
        .expect("start CLI change");
    assert!(controller.cli_change_pending(thread));
    {
        let thread = controller.thread(thread).expect("thread");
        assert_eq!(thread.agent, AgentId::OpenCode, "old binding stays active");
        assert_eq!(thread.segments.len(), 1, "only the prepared segment exists");
        assert_eq!(thread.active_segment, None);
        assert!(thread.messages.is_empty());
        assert!(thread.handoff.is_none());
    }
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert_eq!(controller.cli_change_error(thread), None);
    let new_segment = active_segment_id(&controller, thread);
    {
        let thread = controller.thread(thread).expect("thread");
        assert_eq!(thread.agent, AgentId::Codex);
        assert_eq!(thread.segments.len(), 1);
        assert!(
            thread
                .segment(new_segment)
                .expect("new segment")
                .session_id
                .is_some()
        );
        assert!(thread.handoff.is_none());
    }
    let log = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(log.contains("session/new"), "{log}");
    assert!(
        !log.contains("prompt:"),
        "preparing must not send a prompt: {log}"
    );

    assert!(controller.send(thread, "after"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("Done: after")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(!log.contains("prompt-handoff"), "{log}");
    assert_eq!(controller.thread(thread).expect("thread").segments.len(), 1);
    controller.shutdown();
}

#[test]
fn cli_change_with_context_delivers_embedded_history() {
    let dir = temp_dir();
    let marker = dir.path().join("switch-context-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "paced", marker.clone()),
    );
    controller.set_handoff_directory(&handoff_dir);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch-context"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:first:2")
            && controller.thread_state(thread) == "idle"
    });

    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("start CLI change");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    let handoff = controller
        .thread(thread)
        .and_then(|thread| thread.handoff.clone())
        .expect("pending carry-context handoff");
    assert!(handoff.pending);
    assert_eq!(handoff.source, thread);
    assert_eq!(
        handoff.anchor,
        controller
            .thread(thread)
            .expect("thread")
            .completed_turns
            .last()
            .map(|turn| turn.id)
    );

    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:second:2")
            && controller.thread_state(thread) == "idle"
    });
    assert!(
        controller.thread(thread).expect("thread").handoff.is_none(),
        "delivery is verified at the transport boundary"
    );
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the private handoff file is removed after delivery"
    );
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("prompt-handoff:embedded"), "{log}");
    let resources = marker_json(&log, "prompt-resource:");
    assert_eq!(resources.len(), 1, "{log}");
    assert!(resources[0].contains("first"), "{}", resources[0]);
    assert!(resources[0].contains("reply:first:2"), "{}", resources[0]);
    assert!(!resources[0].contains("second"), "{}", resources[0]);

    assert!(controller.send(thread, "third"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:third:2")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.matches("prompt-handoff:embedded").count(),
        1,
        "the handoff applies only to the first target prompt"
    );
    controller.shutdown();
}

#[test]
fn cli_change_uses_prompt_fallback_without_embedded_capability() {
    let dir = temp_dir();
    let marker = dir.path().join("switch-fallback-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "no-embedded", marker.clone()),
    );
    controller.set_handoff_directory(&handoff_dir);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch-fallback"));
    assert!(controller.send(thread, "source question"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:source question:2")
            && controller.thread_state(thread) == "idle"
    });
    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("start CLI change");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert!(controller.send(thread, "target question"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:target question:2")
            && controller.thread_state(thread) == "idle"
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("prompt-handoff:fallback"), "{log}");
    assert!(!log.contains("prompt-resource:"), "{log}");
    let texts = marker_json(&log, "prompt-fallback-text:");
    assert_eq!(texts.len(), 1, "{log}");
    assert!(texts[0].contains("source question"), "{}", texts[0]);
    assert!(texts[0].contains("reply:source question:2"), "{}", texts[0]);
    assert!(!texts[0].contains("target question"), "{}", texts[0]);
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the fallback handoff file is removed after delivery"
    );
    controller.shutdown();
}

#[test]
fn cli_change_failure_keeps_old_binding_and_cleans_partial_state() {
    let dir = temp_dir();
    let marker = dir.path().join("switch-fail-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("chat", "new-fail", marker.clone()),
    );
    controller.set_handoff_directory(&handoff_dir);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch-fail"));
    assert!(controller.send(thread, "kept"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("Done: kept")
            && controller.thread_state(thread) == "idle"
    });
    let old_segment = active_segment_id(&controller, thread);

    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("start failing CLI change");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread) && controller.cli_change_error(thread).is_some()
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(thread_state.agent, AgentId::OpenCode);
    assert_eq!(thread_state.active_segment, Some(old_segment));
    assert_eq!(
        thread_state.segments.len(),
        1,
        "the prepared segment is discarded"
    );
    assert!(thread_state.handoff.is_none());
    assert!(
        thread_state.messages.iter().any(
            |message| message.kind == MessageKind::Agent && message.text.contains("Done: kept")
        )
    );
    let error = controller
        .cli_change_error(thread)
        .expect("recoverable error");
    assert!(error.contains("previous CLI stays active"), "{error}");
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "failed setup leaves no handoff file"
    );
    assert!(controller.send(thread, "still old"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("Done: still old")
    });
    assert_eq!(active_segment_id(&controller, thread), old_segment);
    controller.shutdown();
}

#[test]
fn cli_change_rejects_active_and_queued_work() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "cancel");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch-busy"));
    let child_agent = controller
        .create_connector(ConnectorTemplate::Codex, "Child".into())
        .expect("child connector");
    controller
        .create_subagent(thread, child_agent, "Child", None, None)
        .expect("child keeps the parent backlog paused");
    assert!(controller.send(thread, "cancel me"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    let error = controller
        .change_cli(thread, AgentId::Codex, false)
        .expect_err("active turns block a CLI change");
    assert!(error.contains("active turn"), "{error}");
    assert!(controller.send(thread, "queued"));
    assert!(controller.send(thread, "queued behind it"));
    assert!(controller.stop(thread));
    // The first queued user prompt is handed off after cancellation; the
    // second stays paused because this parent owns a child.
    controller.stop(thread);
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    let error = controller
        .change_cli(thread, AgentId::Codex, false)
        .expect_err("queued work blocks a CLI change");
    assert!(error.contains("queued"), "{error}");
    {
        let thread = controller.thread(thread).expect("thread");
        assert_eq!(thread.agent, AgentId::OpenCode);
        assert_eq!(thread.segments.len(), 1);
        assert_eq!(thread.queue.len(), 1);
    }
    controller.shutdown();
}

#[test]
fn fork_at_a_middle_turn_copies_only_the_prefix_and_isolates_the_parent() {
    let dir = temp_dir();
    let marker = dir.path().join("fork-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "paced", marker.clone()),
    );
    controller.set_handoff_directory(&handoff_dir);
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "fork-parent"));
    assert!(controller.send(parent, "one"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:one:2")
            && controller.thread_state(parent) == "idle"
    });
    assert!(controller.send(parent, "two"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:two:2")
            && controller.thread_state(parent) == "idle"
    });

    let anchors = controller.fork_anchors(parent);
    assert_eq!(anchors.len(), 2);
    let anchor = anchors[0].id;
    let parent_before = controller.thread(parent).expect("parent").clone();
    let child = controller
        .fork(parent, "Child", AgentId::Codex, anchor)
        .expect("fork at the first turn");
    assert_eq!(controller.selection(), Some(child));
    {
        let child_state = controller.thread(child).expect("child");
        assert_eq!(child_state.branch.parent, Some(parent));
        assert_eq!(child_state.branch.anchor, Some(anchor));
        assert_eq!(child_state.agent, AgentId::Codex);
        assert!(child_state.queue.is_empty());
        assert_eq!(child_state.completed_turns.len(), 1);
        assert_eq!(child_state.completed_turns[0].id, anchor);
        let text = child_state
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("one"), "{text}");
        assert!(text.contains("reply:one:2"), "{text}");
        assert!(
            !text.contains("two"),
            "later turns stay out of the fork: {text}"
        );
    }
    let parent_after = controller.thread(parent).expect("parent");
    assert_eq!(parent_after.messages, parent_before.messages);
    assert_eq!(parent_after.queue, parent_before.queue);
    assert!(parent_after.handoff.is_none());

    assert!(controller.send(child, "child prompt"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, child, MessageKind::Agent).contains("reply:child prompt:2")
            && controller.thread_state(child) == "idle"
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    let resources = marker_json(&log, "prompt-resource:");
    assert_eq!(resources.len(), 1, "{log}");
    assert!(resources[0].contains("reply:one:2"), "{}", resources[0]);
    assert!(!resources[0].contains("two"), "{}", resources[0]);
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the fork handoff file is removed after delivery"
    );

    assert!(controller.send(parent, "parent continues"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:parent continues:2")
    });
    assert_eq!(
        controller.thread(parent).expect("parent").messages.len(),
        parent_before.messages.len() + 2
    );
    controller.shutdown();
}

#[test]
fn fork_prompt_failure_keeps_context_pending_for_a_restart_retry() {
    let dir = temp_dir();
    let marker = dir.path().join("fork-retry-marker");
    let handoff_dir = dir.path().join("handoffs");
    let store = Store::new(dir.path().join("state.json"));
    let mut first = Controller::load(
        Some(store.clone()),
        fixture_agents("paced", "new-fail", marker.clone()),
    );
    first.set_handoff_directory(&handoff_dir);
    let parent = first.create_thread(AgentId::OpenCode, workspace(&dir, "fork-retry"));
    assert!(first.send(parent, "origin"));
    pump_until(&mut first, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:origin:2")
            && controller.thread_state(parent) == "idle"
    });
    let anchor = first.fork_anchors(parent)[0].id;
    let child = first
        .fork(parent, "Retry child", AgentId::Codex, anchor)
        .expect("fork");
    assert!(first.send(child, "must fail"));
    pump_until(&mut first, TIMEOUT, |controller| {
        controller.thread_state(child) == "failed"
    });
    {
        let child_state = first.thread(child).expect("child");
        let handoff = child_state.handoff.as_ref().expect("retained handoff");
        assert!(handoff.pending, "failed delivery stays retryable");
        assert!(handoff.attempted);
        assert!(handoff.error.is_some());
        assert!(handoff.file.is_none(), "failed attempts clean their file");
    }
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "failed attempt removes the private file"
    );
    assert!(first.save().expect("save retry state"));
    first.shutdown();
    drop(first);

    let mut retry = Controller::load(
        Some(store),
        fixture_agents("paced", "paced", marker.clone()),
    );
    retry.set_handoff_directory(&handoff_dir);
    assert!(retry.send(child, "retry now"));
    pump_until(&mut retry, TIMEOUT, |controller| {
        joined(controller, child, MessageKind::Agent).contains("reply:retry now:2")
            && controller.thread_state(child) == "idle"
    });
    assert!(retry.thread(child).expect("child").handoff.is_none());
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    let resources = marker_json(&log, "prompt-resource:");
    assert_eq!(resources.len(), 1, "{log}");
    assert!(resources[0].contains("reply:origin:2"), "{}", resources[0]);
    assert!(!resources[0].contains("must fail"), "{}", resources[0]);
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the retried handoff file is removed after delivery"
    );
    retry.shutdown();
}

#[test]
fn prepared_cli_binding_is_not_persisted_until_commit() {
    let dir = temp_dir();
    let marker = dir.path().join("prepared-save-marker");
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(
        Some(store.clone()),
        fixture_agents("chat", "slow-new", marker),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "prepared-save"));
    assert!(controller.save().expect("save initial thread"));
    assert_eq!(
        store
            .load()
            .expect("load initial")
            .threads
            .iter()
            .find(|candidate| candidate.id == thread)
            .expect("thread")
            .segments
            .len(),
        0
    );

    controller
        .change_cli(thread, AgentId::Codex, false)
        .expect("prepare CLI change");
    assert!(controller.save().expect("save during preparation"));
    let loaded = store.load().expect("load during preparation");
    let thread_state = loaded
        .threads
        .iter()
        .find(|candidate| candidate.id == thread)
        .expect("thread");
    assert_eq!(thread_state.agent, AgentId::OpenCode);
    assert_eq!(
        thread_state.segments.len(),
        0,
        "a prepared binding is not durable before commit"
    );
    assert!(thread_state.active_segment.is_none());

    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert!(controller.save().expect("save committed binding"));
    let loaded = store.load().expect("load committed");
    let thread_state = loaded
        .threads
        .iter()
        .find(|candidate| candidate.id == thread)
        .expect("thread");
    assert_eq!(thread_state.agent, AgentId::Codex);
    assert_eq!(thread_state.segments.len(), 1);
    assert!(thread_state.active_segment.is_some());
    controller.shutdown();
}

#[test]
fn fork_ancestry_and_prefix_survive_a_restart() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(
        Some(store.clone()),
        fixture_agents("paced", "paced", dir.path().join("fork-store-marker")),
    );
    let parent = controller.create_thread(AgentId::OpenCode, workspace(&dir, "fork-store"));
    assert!(controller.send(parent, "prefix"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:prefix:2")
            && controller.thread_state(parent) == "idle"
    });
    assert!(controller.send(parent, "later"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:later:2")
            && controller.thread_state(parent) == "idle"
    });
    let anchor = controller.fork_anchors(parent)[0].id;
    let child = controller
        .fork(parent, "Stored child", AgentId::Codex, anchor)
        .expect("fork");
    assert!(controller.save().expect("save fork"));
    controller.shutdown();
    drop(controller);

    let restored = Controller::load(
        Some(store),
        fixture_agents("paced", "paced", dir.path().join("fork-store-marker-2")),
    );
    let child_state = restored.thread(child).expect("restored child");
    assert_eq!(child_state.branch.parent, Some(parent));
    assert_eq!(child_state.branch.anchor, Some(anchor));
    assert_eq!(child_state.agent, AgentId::Codex);
    assert_eq!(child_state.completed_turns.len(), 1);
    let text = child_state
        .messages
        .iter()
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("reply:prefix:2"), "{text}");
    assert!(!text.contains("reply:later:2"), "{text}");
    assert!(
        child_state
            .handoff
            .as_ref()
            .is_some_and(|handoff| handoff.pending)
    );
    drop(restored);
}

#[test]
fn cli_change_with_history_without_carry_keeps_the_transcript_only() {
    let dir = temp_dir();
    let marker = dir.path().join("switch-no-carry-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "paced", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch-no-carry"));
    assert!(controller.send(thread, "kept question"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:kept question:2")
            && controller.thread_state(thread) == "idle"
    });
    let old_segment = active_segment_id(&controller, thread);
    controller
        .change_cli(thread, AgentId::Codex, false)
        .expect("start CLI change");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    {
        let thread_state = controller.thread(thread).expect("thread");
        assert_eq!(thread_state.agent, AgentId::Codex);
        assert_eq!(
            thread_state.segments.len(),
            2,
            "the old segment is retained"
        );
        assert!(thread_state.segment(old_segment).is_some());
        assert!(thread_state.handoff.is_none(), "carry context was declined");
        assert!(
            thread_state
                .messages
                .iter()
                .any(|message| message.text == "kept question")
        );
    }
    assert!(controller.send(thread, "fresh question"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:fresh question:2")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(!log.contains("prompt-handoff"), "{log}");
    assert!(log.contains("prompt:fresh question"), "{log}");
    controller.shutdown();
}

#[test]
fn ambiguous_handoff_delivery_keeps_retry_metadata_and_cleans_the_file() {
    let dir = temp_dir();
    let marker = dir.path().join("handoff-permission-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "permission-exit", marker),
    );
    controller.set_handoff_directory(&handoff_dir);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "handoff-permission"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:first:2")
            && controller.thread_state(thread) == "idle"
    });
    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("prepare Codex");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "disconnected"
    });
    {
        let thread = controller.thread(thread).expect("thread");
        let handoff = thread
            .handoff
            .as_ref()
            .expect("an ambiguous delivery stays retryable");
        assert!(handoff.pending);
        assert!(handoff.attempted);
        assert!(handoff.error.is_some());
        assert!(
            handoff.file.is_none(),
            "the attempt cleans its private file"
        );
    }
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the private file is removed after the permission failure"
    );
    assert_eq!(
        controller
            .thread(thread)
            .expect("thread")
            .completed_turns
            .last()
            .map(|turn| turn.outcome),
        Some(TurnOutcome::Interrupted)
    );
    controller.shutdown();
}

#[test]
fn edit_cli_change_defers_title_until_the_target_session_commits() {
    let dir = temp_dir();
    let marker = dir.path().join("edit-title-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("chat", "slow-new", marker),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "edit-title"));
    assert!(controller.rename(thread, "Original title"));
    controller
        .edit_thread(thread, "Deferred title", AgentId::Codex, false)
        .expect("start CLI edit");
    assert!(
        controller.cli_change_pending(thread),
        "the target session is not ready yet"
    );
    assert_eq!(
        controller.thread(thread).expect("thread").title,
        "Original title",
        "the title waits for the prepared binding"
    );
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(thread_state.title, "Deferred title");
    assert_eq!(thread_state.agent, AgentId::Codex);
    controller.shutdown();
}

#[test]
fn failed_cli_edit_keeps_the_original_title_and_binding() {
    let dir = temp_dir();
    let marker = dir.path().join("edit-fail-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("chat", "new-fail", marker),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "edit-fail"));
    assert!(controller.rename(thread, "Original title"));
    controller
        .edit_thread(thread, "Rejected title", AgentId::Codex, true)
        .expect("start failing CLI edit");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread) && controller.cli_change_error(thread).is_some()
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(thread_state.title, "Original title");
    assert_eq!(thread_state.agent, AgentId::OpenCode);
    let error = controller
        .cli_change_error(thread)
        .expect("recoverable error");
    assert!(error.contains("previous CLI stays active"), "{error}");
    controller.shutdown();
}

#[test]
fn edit_thread_rejects_active_work_without_renaming() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "paced");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "edit-active"));
    assert!(controller.rename(thread, "Original title"));
    assert!(controller.send(thread, "cancel me"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    let error = controller
        .edit_thread(thread, "Changed title", AgentId::Codex, false)
        .expect_err("active turns block a CLI edit");
    assert!(error.contains("active turn"), "{error}");
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(thread_state.title, "Original title");
    assert_eq!(thread_state.agent, AgentId::OpenCode);
    controller.shutdown();
}

#[test]
fn fork_anchors_require_completed_turns() {
    let dir = temp_dir();
    let marker = dir.path().join("fork-anchor-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("cancel", "cancel", marker),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "fork-anchors"));
    assert!(controller.send(thread, "completed turn"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 1)
    });
    let completed_anchor = controller.thread(thread).expect("thread").completed_turns[0].id;

    assert!(controller.send(thread, "cancel this turn"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    let cancelled_anchor = thread_state.completed_turns[1].id;
    assert_eq!(
        thread_state.completed_turns[1].outcome,
        TurnOutcome::Cancelled
    );
    let anchors = controller.fork_anchors(thread);
    assert_eq!(anchors.len(), 1, "only completed turns are offered");
    assert_eq!(anchors[0].id, completed_anchor);

    let error = controller
        .fork(thread, "Cancelled fork", AgentId::Codex, cancelled_anchor)
        .expect_err("a cancelled turn cannot anchor a fork");
    assert!(error.contains("not available"), "{error}");
    let child = controller
        .fork(thread, "Completed fork", AgentId::Codex, completed_anchor)
        .expect("a completed turn can anchor a fork");
    assert_eq!(
        controller.thread(child).expect("child").branch.anchor,
        Some(completed_anchor)
    );
    controller.shutdown();
}

#[test]
fn ambiguous_handoff_delivery_retries_after_restart() {
    let dir = temp_dir();
    let first_marker = dir.path().join("ambiguous-first-marker");
    let retry_marker = dir.path().join("ambiguous-retry-marker");
    let handoff_dir = dir.path().join("handoffs");
    let store = Store::new(dir.path().join("state.json"));
    let mut first = Controller::load(
        Some(store.clone()),
        fixture_agents("paced", "hang", first_marker),
    );
    first.set_handoff_directory(&handoff_dir);
    let parent = first.create_thread(AgentId::OpenCode, workspace(&dir, "ambiguous"));
    assert!(first.send(parent, "origin"));
    pump_until(&mut first, TIMEOUT, |controller| {
        joined(controller, parent, MessageKind::Agent).contains("reply:origin:2")
            && controller.thread_state(parent) == "idle"
    });
    let anchor = first.fork_anchors(parent)[0].id;
    let child = first
        .fork(parent, "Ambiguous child", AgentId::Codex, anchor)
        .expect("fork");
    assert!(first.send(child, "in flight"));
    pump_until(&mut first, TIMEOUT, |controller| {
        controller.thread_state(child) == "running"
            && controller
                .thread(child)
                .and_then(|thread| thread.handoff.as_ref())
                .is_some_and(|handoff| !handoff.pending && handoff.file.is_some())
    });
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false),
        "the bootstrap attempt materializes a private file"
    );
    assert!(first.save().expect("save in-flight state"));
    first.shutdown();
    drop(first);
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "shutdown removes the private file"
    );

    let mut retry = Controller::load(
        Some(store),
        fixture_agents("paced", "paced", retry_marker.clone()),
    );
    retry.set_handoff_directory(&handoff_dir);
    let interrupted = {
        let child_state = retry.thread(child).expect("restored child");
        let handoff = child_state.handoff.as_ref().expect("retained handoff");
        assert!(handoff.pending, "an unresolved delivery is retried");
        assert!(handoff.attempted);
        assert!(handoff.error.is_some());
        assert!(handoff.file.is_none());
        let interrupted = child_state
            .completed_turns
            .last()
            .expect("restored interrupted turn");
        assert_eq!(interrupted.outcome, TurnOutcome::Interrupted);
        interrupted.id
    };
    assert!(
        retry
            .fork_anchors(child)
            .iter()
            .all(|anchor| anchor.id != interrupted),
        "an interrupted turn is not a fork anchor"
    );
    assert!(retry.send(child, "retry now"));
    pump_until(&mut retry, TIMEOUT, |controller| {
        joined(controller, child, MessageKind::Agent).contains("reply:retry now:2")
            && controller.thread_state(child) == "idle"
    });
    assert!(retry.thread(child).expect("child").handoff.is_none());
    let log = std::fs::read_to_string(&retry_marker).expect("retry marker");
    let resources = marker_json(&log, "prompt-resource:");
    assert_eq!(resources.len(), 1, "{log}");
    assert!(resources[0].contains("reply:origin:2"), "{}", resources[0]);
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the retried handoff file is removed after delivery"
    );
    retry.shutdown();
}

#[test]
fn cancelled_bootstrap_prompt_keeps_retry_metadata() {
    let dir = temp_dir();
    let marker = dir.path().join("handoff-cancel-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "cancel", marker),
    );
    controller.set_handoff_directory(&handoff_dir);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "handoff-cancel"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:first:2")
            && controller.thread_state(thread) == "idle"
    });
    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("prepare Codex");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert!(controller.send(thread, "cancel this"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
            && controller
                .thread(thread)
                .and_then(|thread| thread.handoff.as_ref())
                .is_some_and(|handoff| !handoff.pending)
    });
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    {
        let thread = controller.thread(thread).expect("thread");
        let handoff = thread.handoff.as_ref().expect("retained handoff");
        assert!(handoff.pending);
        assert!(handoff.attempted);
        assert!(handoff.error.is_some());
        assert!(handoff.file.is_none());
        assert_eq!(
            thread.completed_turns.last().map(|turn| turn.outcome),
            Some(TurnOutcome::Cancelled)
        );
    }
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "cancellation removes the private file"
    );
    controller.shutdown();
}

#[test]
fn failed_bootstrap_prompt_keeps_retry_metadata_and_is_not_an_anchor() {
    let dir = temp_dir();
    let marker = dir.path().join("handoff-fail-marker");
    let handoff_dir = dir.path().join("handoffs");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("paced", "fail", marker),
    );
    controller.set_handoff_directory(&handoff_dir);
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "handoff-fail"));
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        joined(controller, thread, MessageKind::Agent).contains("reply:first:2")
            && controller.thread_state(thread) == "idle"
    });
    controller
        .change_cli(thread, AgentId::Codex, true)
        .expect("prepare Codex");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "failed"
    });
    let failed = {
        let thread = controller.thread(thread).expect("thread");
        let handoff = thread.handoff.as_ref().expect("retained handoff");
        assert!(handoff.pending);
        assert!(handoff.attempted);
        assert!(handoff.error.is_some());
        assert!(handoff.file.is_none());
        let failed = thread
            .completed_turns
            .last()
            .expect("failed bootstrap turn");
        assert_eq!(failed.outcome, TurnOutcome::Failed);
        failed.id
    };
    assert!(
        controller
            .fork_anchors(thread)
            .iter()
            .all(|anchor| anchor.id != failed),
        "a failed turn is not a fork anchor"
    );
    assert!(
        std::fs::read_dir(&handoff_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "the failure removes the private file"
    );
    controller.shutdown();
}

fn fixture_profile(mode: &'static str, profile: &'static str, marker: PathBuf) -> LaunchProvider {
    Arc::new(move |_agent| {
        Ok(Launch::new(FIXTURE).args([
            OsString::from("--mode"),
            OsString::from(mode),
            OsString::from("--profile"),
            OsString::from(profile),
            OsString::from("--marker-file"),
            marker.clone().into_os_string(),
        ]))
    })
}

fn wait_for_compaction_ready(controller: &mut Controller, thread: akerflux::domain::ThreadId) {
    pump_until(controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle" && controller.can_compact(thread)
    });
}

#[test]
fn advertised_compact_command_preserves_transcript_and_anchors() {
    let dir = temp_dir();
    let marker = dir.path().join("compact-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_profile("compact", "basic", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    let before = controller.thread(thread).expect("thread").messages.clone();
    assert!(!before.is_empty());

    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert_eq!(&thread_state.messages[..before.len()], before.as_slice());
    let marker_message = thread_state
        .messages
        .iter()
        .find(|message| message.kind == MessageKind::Compacted)
        .expect("compaction marker");
    assert!(marker_message.text.contains("Context compacted"));
    assert!(
        thread_state
            .completed_turns
            .iter()
            .all(|turn| turn.outcome == TurnOutcome::Completed)
    );
    assert_eq!(controller.fork_anchors(thread).len(), 2);
    let marker_text = std::fs::read_to_string(&marker).expect("marker file");
    assert!(marker_text.contains("client-compaction"), "{marker_text}");
    assert!(marker_text.contains("prompt:/compact"), "{marker_text}");
    controller.shutdown();
}

#[test]
fn compact_failure_is_reported_without_a_marker() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture("compact-fail"));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact-fail"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert!(
        thread_state
            .messages
            .iter()
            .all(|message| message.kind != MessageKind::Compacted)
    );
    assert!(joined(&controller, thread, MessageKind::Error).contains("fixture compaction failure"));
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Failed)
    );
    assert!(
        controller.save().expect("save failed compaction"),
        "the failed compaction state must save"
    );
    controller.shutdown();
    drop(controller);

    let mut restored = Controller::load(Some(store), fixture("compact-fail"));
    let thread_state = restored.thread(thread).expect("restored thread");
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Failed)
    );
    assert_eq!(thread_state.status, akerflux::domain::ThreadStatus::Idle);
    assert!(joined(&restored, thread, MessageKind::Error).contains("fixture compaction failure"));
    restored.shutdown();
}

#[test]
fn compact_update_failure_is_not_reported_as_success() {
    let dir = temp_dir();
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture("compact-report-fail"),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact-report"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert!(
        thread_state
            .messages
            .iter()
            .all(|message| message.kind != MessageKind::Compacted)
    );
    assert!(joined(&controller, thread, MessageKind::Error).contains("fixture compaction failed"));
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Failed)
    );
    controller.shutdown();
}

#[test]
fn compact_cancellation_settles_with_a_notice() {
    let dir = temp_dir();
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture("compact-cancel"));
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact-cancel"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(
        controller.save().expect("save in-flight compaction"),
        "an in-flight compaction state must save"
    );
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert!(
        thread_state
            .messages
            .iter()
            .all(|message| message.kind != MessageKind::Compacted)
    );
    assert!(joined(&controller, thread, MessageKind::Notice).contains("Compaction cancelled"));
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Cancelled)
    );
    assert!(
        controller.save().expect("save cancelled compaction"),
        "the cancelled compaction state must save"
    );
    controller.shutdown();
    drop(controller);

    let mut restored = Controller::load(Some(store), fixture("compact-cancel"));
    let thread_state = restored.thread(thread).expect("restored thread");
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Cancelled)
    );
    assert_eq!(thread_state.status, akerflux::domain::ThreadStatus::Idle);
    assert!(joined(&restored, thread, MessageKind::Notice).contains("Compaction cancelled"));
    restored.shutdown();
}

#[test]
fn compact_is_unavailable_without_an_advertised_command() {
    let dir = temp_dir();
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture("basic"),
    );
    let thread =
        controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact-unsupported"));
    assert!(controller.send(thread, "hello"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
    });
    assert!(!controller.can_compact(thread));
    let error = controller
        .compact(thread)
        .expect_err("unsupported compaction must be rejected");
    assert!(error.contains("does not advertise"), "{error}");
    assert!(
        controller
            .thread(thread)
            .is_some_and(|thread| thread.completed_turns.len() == 1)
    );
    controller.shutdown();
}

#[test]
fn cli_switch_drops_the_previous_compaction_advertisement() {
    let dir = temp_dir();
    let marker = dir.path().join("switch-compact-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_agents("compact", "basic", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "switch-compact"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);

    controller
        .change_cli(thread, AgentId::Codex, false)
        .expect("start CLI change");
    pump_until(&mut controller, TIMEOUT, |controller| {
        !controller.cli_change_pending(thread)
    });
    assert_eq!(controller.cli_change_error(thread), None);
    assert!(
        !controller.can_compact(thread),
        "the new CLI did not advertise compaction"
    );
    let error = controller
        .compact(thread)
        .expect_err("a stale advertisement must not enable compaction");
    assert!(error.contains("does not advertise"), "{error}");
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert_eq!(
        log.matches("prompt:/compact").count(),
        0,
        "no compact command may be sent after the CLI switch: {log}"
    );
    controller.shutdown();
}

#[test]
fn claude_fixture_uses_the_same_advertised_compact_command() {
    let dir = temp_dir();
    let marker = dir.path().join("claude-compact-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_profile("compact", "claude", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::ClaudeCode, workspace(&dir, "claude-compact"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller.thread(thread).is_some_and(|thread| {
                thread
                    .messages
                    .iter()
                    .any(|message| message.kind == MessageKind::Compacted)
            })
    });
    let marker_text = std::fs::read_to_string(&marker).expect("marker file");
    assert!(marker_text.contains("prompt:/compact"), "{marker_text}");
    controller.shutdown();
}

#[test]
fn compaction_advertised_during_session_load_becomes_available() {
    let dir = temp_dir();
    let list_cwd = workspace(&dir, "load-compact");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-load-compact", list_cwd.clone()),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller
        .select_import(0)
        .expect("import and open session");
    wait_for_compaction_ready(&mut controller, thread);
    assert!(
        joined(&controller, thread, MessageKind::Agent).contains("history answer"),
        "compaction becomes ready with the imported history before a local prompt"
    );

    controller
        .compact(thread)
        .expect("compact after session/load");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 1)
    });
    assert_eq!(
        controller
            .thread(thread)
            .expect("thread")
            .completed_turns
            .last()
            .map(|turn| turn.outcome),
        Some(TurnOutcome::Completed)
    );
    controller.shutdown();
}

#[test]
fn protocol_compaction_cancellation_is_not_a_failure() {
    let dir = temp_dir();
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture("compact-report-cancel"),
    );
    let thread =
        controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact-report-cancel"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert!(
        thread_state
            .messages
            .iter()
            .all(|message| message.kind != MessageKind::Compacted)
    );
    assert!(
        joined(&controller, thread, MessageKind::Error).is_empty(),
        "protocol cancellation must not be rendered as failure"
    );
    assert!(joined(&controller, thread, MessageKind::Notice).contains("Compaction cancelled"));
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Cancelled)
    );
    controller.shutdown();
}

#[test]
fn user_cancelled_compaction_error_settles_as_cancelled() {
    let dir = temp_dir();
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture("compact-cancel-error"),
    );
    let thread =
        controller.create_thread(AgentId::OpenCode, workspace(&dir, "compact-cancel-error"));
    assert!(controller.send(thread, "hello"));
    wait_for_compaction_ready(&mut controller, thread);
    controller.compact(thread).expect("advertised compact");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller
                .thread(thread)
                .is_some_and(|thread| thread.completed_turns.len() == 2)
    });
    let thread_state = controller.thread(thread).expect("thread");
    assert!(
        joined(&controller, thread, MessageKind::Error).is_empty(),
        "an error response to a user cancel must settle as cancellation"
    );
    assert!(joined(&controller, thread, MessageKind::Notice).contains("Compaction cancelled"));
    assert_eq!(
        thread_state.completed_turns.last().map(|turn| turn.outcome),
        Some(TurnOutcome::Cancelled)
    );
    controller.shutdown();
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_repo(parent: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let path = workspace(parent, name);
    git(&path, &["init", "-q"]);
    git(&path, &["config", "user.email", "fixture@example.com"]);
    git(&path, &["config", "user.name", "Fixture"]);
    std::fs::write(path.join("tracked.txt"), "base\n").expect("tracked file");
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "-m", "initial"]);
    path
}

fn diff_ready(controller: &Controller, thread: akerflux::domain::ThreadId) -> bool {
    controller
        .diff_snapshot(thread)
        .is_some_and(|snapshot| snapshot.revision > 0 && !snapshot.loading)
}

#[test]
fn workspace_diffs_are_isolated_by_selection() {
    let dir = temp_dir();
    let first = git_repo(&dir, "diff-first");
    let second = git_repo(&dir, "diff-second");
    std::fs::write(first.join("only-first.txt"), "first\n").expect("first change");
    std::fs::write(second.join("only-second.txt"), "second\n").expect("second change");

    let mut controller = Controller::load(None, fixture("basic"));
    let first_thread = controller.create_thread(AgentId::OpenCode, first.clone());
    pump_until(&mut controller, TIMEOUT, |controller| {
        diff_ready(controller, first_thread)
    });
    let second_thread = controller.create_thread(AgentId::OpenCode, second.clone());
    pump_until(&mut controller, TIMEOUT, |controller| {
        diff_ready(controller, second_thread)
    });

    controller.refresh_diff(first_thread);
    controller.select(second_thread);
    controller.refresh_diff(second_thread);
    pump_until(&mut controller, TIMEOUT, |controller| {
        diff_ready(controller, first_thread) && diff_ready(controller, second_thread)
    });
    let first_snapshot = controller
        .diff_snapshot(first_thread)
        .expect("first snapshot");
    assert!(first_snapshot.error.is_none(), "{:?}", first_snapshot.error);
    assert!(
        first_snapshot
            .files
            .iter()
            .any(|file| file.path == "only-first.txt")
    );
    assert!(
        first_snapshot
            .files
            .iter()
            .all(|file| file.path != "only-second.txt")
    );
    let second_snapshot = controller
        .diff_snapshot(second_thread)
        .expect("second snapshot");
    assert!(
        second_snapshot
            .files
            .iter()
            .any(|file| file.path == "only-second.txt")
    );
    assert!(
        second_snapshot
            .files
            .iter()
            .all(|file| file.path != "only-first.txt")
    );
    assert_eq!(controller.selection(), Some(second_thread));
    controller.shutdown();
}

#[test]
fn completed_agent_work_refreshes_the_selected_diff() {
    let dir = temp_dir();
    let repo = git_repo(&dir, "diff-refresh");
    let mut controller = Controller::load(None, fixture("paced"));
    let thread = controller.create_thread(AgentId::OpenCode, repo.clone());
    assert!(controller.send(thread, "hello"));
    std::fs::write(repo.join("during-turn.txt"), "created during the turn\n")
        .expect("change during turn");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && controller.diff_snapshot(thread).is_some_and(|snapshot| {
                snapshot
                    .files
                    .iter()
                    .any(|file| file.path == "during-turn.txt")
            })
    });
    controller.shutdown();
}

#[test]
fn completed_work_of_another_chat_refreshes_the_shared_diff() {
    let dir = temp_dir();
    let repo = git_repo(&dir, "diff-shared");
    let mut controller = Controller::load(None, fixture("paced"));
    let working = controller.create_thread(AgentId::OpenCode, repo.clone());
    let shown = controller.create_thread(AgentId::OpenCode, repo.clone());
    controller.show_diff(Some(shown));
    pump_until(&mut controller, TIMEOUT, |controller| diff_ready(controller, shown));
    // The turn can only end in a later poll, so its end is what reads this file.
    assert!(controller.send(working, "hello"));
    std::fs::write(repo.join("during-turn.txt"), "created during the turn\n")
        .expect("change during turn");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(working) == "idle"
            && controller.diff_snapshot(shown).is_some_and(|snapshot| {
                !snapshot.loading
                    && snapshot.files.iter().any(|file| file.path == "during-turn.txt")
            })
    });
    assert_eq!(controller.selection(), Some(shown));
    controller.shutdown();
}

#[test]
fn importing_a_session_starts_and_refreshes_its_workspace_diff() {
    let dir = temp_dir();
    let repo = git_repo(&dir, "import-diff");
    std::fs::write(repo.join("before-import.txt"), "before\n").expect("before import");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd("list-pages", repo.clone()),
    );
    assert!(controller.start_import(AgentId::OpenCode));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.import_state().status() == "ready"
            && !controller.import_state().sessions.is_empty()
    });
    let thread = controller.import_session(0).expect("import session");
    pump_until(&mut controller, TIMEOUT, |controller| {
        diff_ready(controller, thread)
            && controller.diff_snapshot(thread).is_some_and(|snapshot| {
                snapshot
                    .files
                    .iter()
                    .any(|file| file.path == "before-import.txt")
            })
    });

    std::fs::write(repo.join("after-reimport.txt"), "after\n").expect("after reimport");
    let revision = controller.diff_snapshot(thread).expect("snapshot").revision;
    assert_eq!(
        controller.import_session(0).expect("repeated import"),
        thread
    );
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.diff_snapshot(thread).is_some_and(|snapshot| {
            snapshot.revision > revision
                && !snapshot.loading
                && snapshot
                    .files
                    .iter()
                    .any(|file| file.path == "after-reimport.txt")
        })
    });
    controller.shutdown();
}

#[test]
fn changing_the_workspace_replaces_the_diff_snapshot() {
    let dir = temp_dir();
    let first = git_repo(&dir, "diff-old-workspace");
    let second = git_repo(&dir, "diff-new-workspace");
    std::fs::write(first.join("old-only.txt"), "old\n").expect("old change");
    std::fs::write(second.join("new-only.txt"), "new\n").expect("new change");
    let mut controller = Controller::load(None, fixture("basic"));
    let thread = controller.create_thread(AgentId::OpenCode, first);
    pump_until(&mut controller, TIMEOUT, |controller| {
        diff_ready(controller, thread)
    });
    controller
        .set_workspace(thread, second)
        .expect("change workspace before the first message");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.diff_snapshot(thread).is_some_and(|snapshot| {
            !snapshot.loading
                && snapshot
                    .files
                    .iter()
                    .any(|file| file.path == "new-only.txt")
        })
    });
    let snapshot = controller.diff_snapshot(thread).expect("snapshot");
    assert!(
        snapshot
            .files
            .iter()
            .all(|file| file.path != "old-only.txt")
    );
    controller.shutdown();
}

#[test]
fn missing_workspace_connect_offers_relocation_without_spawning() {
    let dir = temp_dir();
    let missing = dir.path().join("deleted-workspace");
    let marker = dir.path().join("missing-connect-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_marker("resume", marker.clone()),
    );
    let thread = controller.create_thread(AgentId::OpenCode, missing.clone());
    let error = controller.connect(thread).expect_err("missing workspace");
    assert_eq!(
        error,
        format!("Workspace folder not found: {}", missing.display())
    );
    let problem = controller.workspace_problem().expect("workspace problem");
    assert_eq!(problem.target, WorkspaceTarget::Thread(thread));
    assert_eq!(problem.path, missing);
    assert!(
        !marker.exists(),
        "the adapter must not be spawned for a missing workspace"
    );
    assert!(
        controller
            .thread(thread)
            .expect("thread")
            .active_segment
            .is_none()
    );

    let replacement = workspace(&dir, "replacement");
    controller
        .relocate_workspace(replacement.clone())
        .expect("relocate workspace");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .and_then(|thread| thread.current_segment())
            .is_some_and(|segment| segment.session_id.is_some())
    });
    assert!(controller.workspace_problem().is_none());
    assert_eq!(
        controller.thread(thread).expect("thread").workspace,
        replacement
    );
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/new"), "{log}");
    controller.shutdown();
}

#[test]
fn missing_workspace_reconnect_relocates_and_resumes_from_new_folder() {
    let dir = temp_dir();
    let original = workspace(&dir, "resume-original");
    let marker = dir.path().join("resume-relocate-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("resume", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, original.clone());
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
    std::fs::remove_dir_all(&original).expect("remove original workspace");
    std::fs::remove_file(&marker).expect("clear fixture marker");

    let mut controller = launch();
    let error = controller
        .reconnect(thread)
        .expect_err("missing workspace reconnect");
    assert!(error.contains("Workspace folder not found"), "{error}");
    assert_eq!(
        controller.workspace_problem().map(|problem| problem.target),
        Some(WorkspaceTarget::Thread(thread))
    );

    let replacement = workspace(&dir, "resume-replacement");
    controller
        .relocate_workspace(replacement.clone())
        .expect("relocate workspace");
    assert!(controller.send(thread, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("resume-reply:second")
    });
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains("session/resume"), "{log}");
    assert!(
        log.contains(&format!("session/resume cwd:{}", replacement.display())),
        "{log}"
    );
    assert!(!log.contains("session/new"), "{log}");
    let saved = controller.thread(thread).expect("thread");
    assert_eq!(saved.workspace, replacement);
    assert_eq!(
        saved
            .current_segment()
            .and_then(|segment| segment.session_id.as_deref()),
        Some(session.as_str())
    );
    assert!(saved.relocated_from.is_none());
    assert!(controller.save().expect("persist relocated workspace"));
    let mut restored = Controller::load(Some(store.clone()), fixture("basic"));
    assert_eq!(
        restored.thread(thread).expect("restored thread").workspace,
        replacement
    );
    restored.shutdown();
    controller.shutdown();
}

#[test]
fn import_with_missing_workspace_relocates_before_loading() {
    let dir = temp_dir();
    let missing = dir.path().join("imported-folder-gone");
    let marker = dir.path().join("import-relocate-marker");
    let mut controller = Controller::load(
        Some(Store::new(dir.path().join("state.json"))),
        fixture_with_list_cwd_marker("list-load", missing.clone(), marker.clone()),
    );
    assert!(controller.start_import_in(AgentId::OpenCode, Some(missing.clone())));
    pump_until(&mut controller, TIMEOUT, |controller| {
        let state = controller.import_state();
        state.status() == "ready" && state.sessions.len() == 2
    });

    let error = controller
        .select_import(0)
        .expect_err("imported workspace is missing");
    assert!(error.contains("Workspace folder not found"), "{error}");
    assert_eq!(
        controller.workspace_problem().map(|problem| problem.target),
        Some(WorkspaceTarget::Import {
            index: 0,
            agent_created: false
        })
    );
    assert!(
        controller.threads().is_empty(),
        "no thread is created before the folder is chosen"
    );

    let replacement = workspace(&dir, "imported-folder-new");
    controller
        .relocate_workspace(replacement.clone())
        .expect("relocate imported session");
    let load = format!("session/load cwd:{}", replacement.display());
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.threads().len() == 1
            && std::fs::read_to_string(&marker).is_ok_and(|log| log.contains(&load))
    });
    let thread = controller.threads()[0].clone();
    assert_eq!(thread.workspace, replacement);
    assert!(controller.import_state().sessions.is_empty());
    let log = std::fs::read_to_string(&marker).expect("fixture marker");
    assert!(log.contains(&load), "{log}");
    assert!(!log.contains("session/new"), "{log}");
    controller.shutdown();
}

#[test]
fn relocated_reopen_failure_explains_the_new_folder_limit() {
    let dir = temp_dir();
    let original = workspace(&dir, "no-reconnect-original");
    let marker = dir.path().join("no-reconnect-relocate-marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = || {
        Controller::load(
            Some(store.clone()),
            fixture_with_marker("no-reconnect", marker.clone()),
        )
    };
    let mut controller = launch();
    let thread = controller.create_thread(AgentId::OpenCode, original.clone());
    assert!(controller.send(thread, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "idle"
            && joined(controller, thread, MessageKind::Agent).contains("no-reconnect-reply:first")
    });
    assert!(controller.save().expect("save cached transcript"));
    controller.shutdown();
    drop(controller);
    std::fs::remove_dir_all(&original).expect("remove original workspace");
    std::fs::remove_file(&marker).expect("clear fixture marker");

    let mut controller = launch();
    assert!(
        controller.reconnect(thread).is_err(),
        "the old folder is gone"
    );
    let replacement = workspace(&dir, "no-reconnect-replacement");
    controller
        .relocate_workspace(replacement)
        .expect("relocate workspace");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "failed"
    });
    let errors = joined(&controller, thread, MessageKind::Error);
    assert!(
        errors.contains("cannot reopen the session from a new folder"),
        "{errors}"
    );
    assert!(
        errors.contains("cached transcript stays available"),
        "{errors}"
    );
    assert!(
        joined(&controller, thread, MessageKind::Agent).contains("no-reconnect-reply:first"),
        "the cached transcript must stay available"
    );
    controller.shutdown();
}

#[test]
fn stop_with_queued_message_delivers_it_after_cancel() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "cancel");
    let thread = controller.create_thread(AgentId::OpenCode, workspace(&dir, "stop-delivers"));
    assert!(controller.send(thread, "long task"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(thread) == "running"
    });
    assert!(controller.send(thread, "steer here"));
    assert!(controller.stop(thread));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller
            .thread(thread)
            .is_some_and(|thread| thread.queue.is_empty())
            && controller.thread_state(thread) == "running"
    });
    let state = controller.thread(thread).expect("thread");
    assert!(
        !state.dispatch_paused,
        "delivering the queue keeps dispatch on"
    );
    controller.shutdown();
}

#[test]
fn idle_chat_releases_its_adapter_and_reopens_the_same_session_with_its_settings() {
    let dir = temp_dir();
    let marker = dir.path().join("release.marker");
    let mut controller = Controller::load(
        None,
        fixture_with_marker("subagent-child", marker.clone()),
    );
    let chat = controller.create_thread(AgentId::Codex, workspace(&dir, "release"));
    controller.connect(chat).expect("connect");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(chat).options.len() == 5
    });
    assert!(controller.configure_from_user(
        chat,
        "model",
        ConfigSelection::Value("claude-sonnet".into()),
    ));
    assert!(controller.send(chat, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, chat).len() == 1
            && config_current(controller, chat, "model").as_deref() == Some("claude-sonnet")
    });

    controller.set_worker_idle(Duration::from_millis(1));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.agent_released(chat)
    });
    controller.set_worker_idle(Duration::from_secs(600));

    assert!(controller.send(chat, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, chat).len() == 2
    });
    assert!(!controller.agent_released(chat));
    wait_for_marker(&marker, "session/resume", TIMEOUT);
    assert_eq!(
        config_current(&controller, chat, "model").as_deref(),
        Some("claude-sonnet"),
        "the reopened session keeps the chosen model"
    );
    controller.shutdown();
}

fn small_screenshot() -> Screenshot {
    use image::ImageEncoder as _;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .expect("encode synthetic screenshot");
    Screenshot::from_png(&png)
}

#[test]
fn screenshot_reopens_a_chat_released_for_being_idle() {
    let dir = temp_dir();
    let marker = dir.path().join("release-image.marker");
    let mut controller = Controller::load(None, fixture_with_marker("cancel", marker.clone()));
    let chat = controller.create_thread(AgentId::OpenCode, workspace(&dir, "release-image"));
    assert!(controller.send(chat, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, chat).len() == 1
    });

    controller.set_worker_idle(Duration::from_millis(1));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.agent_released(chat)
    });
    controller.set_worker_idle(Duration::from_secs(600));

    assert_eq!(
        controller.send_with_screenshots(chat, "look".into(), vec![small_screenshot()]),
        Ok(true)
    );
    wait_for_marker(&marker, "session/resume", TIMEOUT);
    pump_until(&mut controller, TIMEOUT, |_| {
        std::fs::read_to_string(&marker)
            .is_ok_and(|log| log.lines().any(|line| line == "prompt-image:image/png"))
    });
    controller.shutdown();
}

#[test]
fn screenshot_reopens_a_disconnected_chat() {
    let dir = temp_dir();
    let marker = dir.path().join("exit-image.marker");
    let mut controller = Controller::load(None, fixture_with_marker("exit", marker.clone()));
    let chat = controller.create_thread(AgentId::OpenCode, workspace(&dir, "exit-image"));
    assert!(controller.send(chat, "exit"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(chat) == "disconnected"
    });

    assert_eq!(
        controller.send_with_screenshots(chat, "look".into(), vec![small_screenshot()]),
        Ok(true)
    );
    pump_until(&mut controller, TIMEOUT, |_| {
        std::fs::read_to_string(&marker)
            .is_ok_and(|log| log.lines().any(|line| line == "prompt-image:image/png"))
    });
    controller.shutdown();
}

#[test]
fn screenshot_to_an_unconnected_agent_without_images_fails_the_turn() {
    let dir = temp_dir();
    let mut controller = controller(&dir, "no-images");
    let chat = controller.create_thread(AgentId::OpenCode, workspace(&dir, "no-images"));
    assert_eq!(
        controller.send_with_screenshots(chat, "look".into(), vec![small_screenshot()]),
        Ok(true)
    );
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.thread_state(chat) == "failed"
    });
    assert!(
        joined(&controller, chat, MessageKind::Error)
            .contains("This agent does not accept images.")
    );
    controller.shutdown();
}

#[test]
fn restarted_app_reopens_a_chat_with_its_chosen_model() {
    let dir = temp_dir();
    let marker = dir.path().join("restart.marker");
    let store = Store::new(dir.path().join("state.json"));
    let launch = fixture_with_marker("subagent-child", marker.clone());
    let mut controller = Controller::load(Some(store.clone()), launch.clone());
    let chat = controller.create_thread(AgentId::Codex, workspace(&dir, "restart"));
    controller.connect(chat).expect("connect");
    pump_until(&mut controller, TIMEOUT, |controller| {
        controller.session_config(chat).options.len() == 5
    });
    assert!(controller.configure_from_user(
        chat,
        "model",
        ConfigSelection::Value("claude-sonnet".into()),
    ));
    assert!(controller.send(chat, "first"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, chat).len() == 1
    });
    assert!(controller.save().expect("save"));
    controller.shutdown();

    let mut controller = Controller::load(Some(store), launch);
    assert!(controller.send(chat, "second"));
    pump_until(&mut controller, TIMEOUT, |controller| {
        outcomes(controller, chat).len() == 2
    });
    wait_for_marker(&marker, "session/resume", TIMEOUT);
    assert_eq!(
        config_current(&controller, chat, "model").as_deref(),
        Some("claude-sonnet"),
        "the reopened session keeps the chosen model"
    );
    controller.shutdown();
}

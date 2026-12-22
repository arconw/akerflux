//! Live connection errors, scoped to a thread and the connector they came from.
//!
//! A notice is cleared by the user, by its visibility timer, or by a healthy
//! session load or prompt on the same connector. It never touches the
//! transcript history or the window-wide startup, store and action errors.

use super::*;

/// Visible time before a connection notice hides itself.
pub const CONNECTION_NOTICE_VISIBLE: Duration = Duration::from_secs(12);

/// Counts only the time during which its notice can be seen.
#[derive(Debug, Clone, Copy)]
struct VisibleTimer {
    remaining: Duration,
    running_since: Option<Instant>,
}

impl VisibleTimer {
    fn new(total: Duration) -> Self {
        Self {
            remaining: total,
            running_since: None,
        }
    }

    fn sync(&mut self, visible: bool, now: Instant) {
        match (visible, self.running_since) {
            (true, None) => self.running_since = Some(now),
            (false, Some(since)) => {
                self.remaining = self
                    .remaining
                    .saturating_sub(now.saturating_duration_since(since));
                self.running_since = None;
            }
            _ => {}
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.running_since.map(|since| since + self.remaining)
    }

    fn expired(&self, now: Instant) -> bool {
        self.remaining.is_zero() || self.deadline().is_some_and(|deadline| now >= deadline)
    }
}

#[derive(Debug, Clone)]
pub(super) struct ConnectionNotice {
    agent: AgentId,
    text: String,
    timer: VisibleTimer,
}

/// What the user can currently see: the selected thread and window focus.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct NoticeView {
    thread: Option<ThreadId>,
    focused: bool,
}

impl Controller {
    /// The live connection error of a thread, with the connector name first.
    #[must_use]
    pub fn connection_notice(&self, id: ThreadId) -> Option<&str> {
        self.connection_notices
            .get(&id)
            .map(|notice| notice.text.as_str())
    }

    /// Closes a thread's notice at once. A repeat of the error shows a new one.
    pub fn dismiss_connection_notice(&mut self, id: ThreadId) -> bool {
        self.connection_notices.remove(&id).is_some()
    }

    /// Records a connector failure for a thread, replacing any earlier notice.
    pub(super) fn report_connection_error(&mut self, id: ThreadId, agent: AgentId, raw: &str) {
        self.report_connection_error_at(id, agent, raw, Instant::now());
    }

    pub(super) fn report_connection_error_at(
        &mut self,
        id: ThreadId,
        agent: AgentId,
        raw: &str,
        now: Instant,
    ) {
        let mut timer = VisibleTimer::new(CONNECTION_NOTICE_VISIBLE);
        timer.sync(self.notice_visible(id), now);
        let text = format!("{} · {raw}", self.agents.name(agent));
        self.connection_notices
            .insert(id, ConnectionNotice { agent, text, timer });
    }

    /// Records a failed connect for the thread's own connector.
    pub fn report_connect_error(&mut self, id: ThreadId, error: &str) {
        if let Some(agent) = self.chat.thread(id).map(|thread| thread.agent) {
            self.report_connection_error(id, agent, error);
        }
    }

    /// A healthy session load or prompt clears the error for that connection.
    pub(super) fn clear_connection_notice(&mut self, id: ThreadId, agent: AgentId) {
        if self
            .connection_notices
            .get(&id)
            .is_some_and(|notice| notice.agent == agent)
        {
            self.connection_notices.remove(&id);
        }
    }

    /// Tells the controller what the user can see. Timers run only while the
    /// thread is selected and the window is focused.
    pub fn set_notice_view(&mut self, thread: Option<ThreadId>, focused: bool, now: Instant) {
        self.notice_view = NoticeView { thread, focused };
        let view = self.notice_view;
        for (id, notice) in &mut self.connection_notices {
            notice
                .timer
                .sync(view.focused && view.thread == Some(*id), now);
        }
    }

    /// Hides notices whose visible time ran out. Returns whether any did.
    pub fn expire_connection_notices(&mut self, now: Instant) -> bool {
        let before = self.connection_notices.len();
        self.connection_notices
            .retain(|_, notice| !notice.timer.expired(now));
        self.connection_notices.len() != before
    }

    fn notice_visible(&self, id: ThreadId) -> bool {
        self.notice_view.focused && self.notice_view.thread == Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{attach_worker, bound_segment};
    use super::*;

    fn at(base: Instant, seconds: u64) -> Instant {
        base + Duration::from_secs(seconds)
    }

    fn controller() -> Controller {
        Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)))
    }

    #[test]
    fn notice_names_the_connector_and_runs_only_while_visible() {
        let base = Instant::now();
        let mut controller = controller();
        let shown = controller.create_thread(AgentId::OpenCode, "/work");
        let other = controller.create_thread(AgentId::Codex, "/work");
        controller.report_connection_error_at(
            shown,
            AgentId::OpenCode,
            "session/load timed out after 30 s",
            at(base, 0),
        );
        let name = controller
            .agent_settings()
            .name(AgentId::OpenCode)
            .to_owned();
        assert_eq!(
            controller.connection_notice(shown),
            Some(format!("{name} · session/load timed out after 30 s").as_str())
        );
        assert_eq!(
            controller.connection_notice(other),
            None,
            "scoped to its thread"
        );

        controller.set_notice_view(Some(other), true, at(base, 1));
        assert!(
            !controller.expire_connection_notices(at(base, 500)),
            "not selected"
        );
        controller.set_notice_view(Some(shown), false, at(base, 500));
        assert!(
            !controller.expire_connection_notices(at(base, 900)),
            "window unfocused"
        );

        controller.set_notice_view(Some(shown), true, at(base, 1000));
        assert!(!controller.expire_connection_notices(at(base, 1011)));
        controller.set_notice_view(Some(shown), false, at(base, 1011));
        assert!(
            !controller.expire_connection_notices(at(base, 5000)),
            "paused"
        );
        controller.set_notice_view(Some(shown), true, at(base, 5000));
        assert!(!controller.expire_connection_notices(at(base, 5000)));
        assert!(
            controller.connection_notice(shown).is_some(),
            "one second left"
        );
        assert!(controller.expire_connection_notices(at(base, 5001)));
        assert_eq!(controller.connection_notice(shown), None);
    }

    #[test]
    fn notice_created_in_view_starts_its_timer_at_once() {
        let base = Instant::now();
        let mut controller = controller();
        let id = controller.create_thread(AgentId::OpenCode, "/work");
        controller.set_notice_view(Some(id), true, at(base, 0));
        controller.report_connection_error_at(id, AgentId::OpenCode, "boom", at(base, 10));
        assert!(!controller.expire_connection_notices(at(base, 21)));
        assert!(controller.expire_connection_notices(at(base, 22)));
    }

    #[test]
    fn closed_notice_returns_only_as_a_new_one() {
        let base = Instant::now();
        let mut controller = controller();
        let id = controller.create_thread(AgentId::OpenCode, "/work");
        controller.report_connection_error_at(id, AgentId::OpenCode, "boom", at(base, 0));
        assert!(controller.dismiss_connection_notice(id));
        assert_eq!(controller.connection_notice(id), None);
        assert!(!controller.dismiss_connection_notice(id));
        controller.report_connection_error_at(id, AgentId::OpenCode, "boom", at(base, 1));
        assert!(controller.connection_notice(id).is_some());
    }

    #[test]
    fn only_the_same_connector_clears_a_notice() {
        let mut controller = controller();
        let id = controller.create_thread(AgentId::OpenCode, "/work");
        let other = controller.create_thread(AgentId::OpenCode, "/work");
        controller.report_connection_error(id, AgentId::OpenCode, "boom");
        controller.report_connection_error(other, AgentId::OpenCode, "other session failed");
        controller.clear_connection_notice(id, AgentId::ClaudeCode);
        assert!(controller.connection_notice(id).is_some());
        controller.clear_connection_notice(id, AgentId::OpenCode);
        assert_eq!(controller.connection_notice(id), None);
        assert!(controller.connection_notice(other).is_some());
    }

    #[test]
    fn healthy_load_and_prompt_clear_status_but_keep_history_and_other_errors() {
        let mut controller = controller();
        let id = controller.create_thread(AgentId::OpenCode, "/work");
        let segment = bound_segment(&mut controller, id);
        let _commands = attach_worker(&mut controller, segment);
        controller.startup_error = Some("store unavailable".into());
        let history = controller.thread(id).unwrap().messages.len();

        assert!(controller.handle_closed(segment, "read error: broken pipe".into()));
        assert_eq!(controller.thread_state(id), "disconnected");
        assert!(
            controller
                .connection_notice(id)
                .is_some_and(|text| text.ends_with("disconnected: read error: broken pipe"))
        );
        let after_close = controller.thread(id).unwrap().messages.len();
        assert_eq!(after_close, history + 1, "the error line stays in history");

        let generation = controller
            .thread(id)
            .and_then(|thread| thread.segment(segment))
            .map(|segment| segment.generation)
            .unwrap();
        assert!(controller.apply(WorkerEvent {
            worker: 1,
            segment,
            generation,
            kind: WorkerEventKind::Ready {
                session: SessionId::new("session-peer"),
                config_options: Vec::new(),
                modes: None,
                models: None,
                replay: Vec::new(),
                supports_images: false,
                supports_steering: false,
                pid: 0,
                reopenable: false,
            },
        }));
        assert_eq!(controller.connection_notice(id), None);
        assert_eq!(controller.thread_state(id), "idle");
        assert_eq!(controller.thread(id).unwrap().messages.len(), after_close);
        assert_eq!(controller.startup_error(), Some("store unavailable"));

        assert!(controller.send(id, "hello"));
        let ticket = controller.thread(id).unwrap().active_ticket().unwrap();
        controller.report_connection_error(id, AgentId::OpenCode, "prompt failed: late");
        assert!(controller.finish_prompt(segment, ticket, Ok(StopReason::EndTurn)));
        assert_eq!(controller.connection_notice(id), None);
        assert_eq!(controller.startup_error(), Some("store unavailable"));
    }

    #[test]
    fn failed_prompt_and_setup_failure_report_their_connector() {
        let mut controller = controller();
        let id = controller.create_thread(AgentId::OpenCode, "/work");
        let segment = bound_segment(&mut controller, id);
        let _commands = attach_worker(&mut controller, segment);
        assert!(controller.send(id, "hello"));
        let ticket = controller.thread(id).unwrap().active_ticket().unwrap();
        assert!(controller.finish_prompt(segment, ticket, Err("adapter exploded".into())));
        assert!(
            controller
                .connection_notice(id)
                .is_some_and(|text| text.ends_with("prompt failed: adapter exploded"))
        );
        assert_eq!(controller.thread_state(id), "failed");

        let generation = controller
            .thread(id)
            .unwrap()
            .segment(segment)
            .unwrap()
            .generation;
        assert!(controller.apply(WorkerEvent {
            worker: 1,
            segment,
            generation,
            kind: WorkerEventKind::Ready {
                session: SessionId::new("session-peer"),
                config_options: Vec::new(),
                modes: None,
                models: None,
                replay: Vec::new(),
                supports_images: false,
                supports_steering: false,
                pid: 0,
                reopenable: false,
            },
        }));
        assert_eq!(controller.connection_notice(id), None);
        assert_eq!(controller.thread_state(id), "idle");
        assert!(
            controller
                .thread(id)
                .unwrap()
                .messages
                .iter()
                .any(|message| {
                    message.kind == MessageKind::Error && message.text.contains("adapter exploded")
                })
        );
    }

    #[test]
    fn recovered_session_load_survives_reopen() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).expect("scratch root");
        let dir = tempfile::tempdir_in(root).expect("scratch directory");
        let path = dir.path().join("state.json");
        let open = || {
            Controller::load(
                Some(Store::new(path.clone())),
                Arc::new(|_| Err(LaunchError::MissingCommand)),
            )
        };
        let mut controller = open();
        let id = controller.create_thread(AgentId::OpenCode, "/work");
        let segment = bound_segment(&mut controller, id);
        let _commands = attach_worker(&mut controller, segment);
        assert!(controller.send(id, "hello"));
        let ticket = controller.thread(id).unwrap().active_ticket().unwrap();
        assert!(controller.finish_prompt(segment, ticket, Err("adapter exploded".into())));
        controller.persist_now().unwrap();
        assert_eq!(controller.thread_state(id), "failed");
        let messages = controller.thread(id).unwrap().messages.clone();
        let turns = controller.thread(id).unwrap().completed_turns.clone();

        let generation = controller
            .thread(id)
            .and_then(|thread| thread.segment(segment))
            .map(|segment| segment.generation)
            .unwrap();
        controller
            .events_tx
            .send(WorkerEvent {
                worker: 1,
                segment,
                generation,
                kind: WorkerEventKind::Ready {
                    session: SessionId::new("session-peer"),
                    config_options: Vec::new(),
                    modes: None,
                    models: None,
                    replay: Vec::new(),
                    supports_images: false,
                    supports_steering: false,
                    pid: 0,
                    reopenable: false,
                },
            })
            .unwrap();
        assert!(controller.save().unwrap(), "the recovery dirties the store");
        drop(controller);

        let mut reopened = open();
        assert_eq!(reopened.startup_error(), None);
        assert_eq!(reopened.thread_state(id), "idle");
        assert_eq!(reopened.thread(id).unwrap().messages, messages);
        assert_eq!(reopened.thread(id).unwrap().completed_turns, turns);

        let _commands = attach_worker(&mut reopened, segment);
        assert!(reopened.send(id, "again"));
        let ticket = reopened.thread(id).unwrap().active_ticket().unwrap();
        assert!(reopened.finish_prompt(segment, ticket, Err("exploded again".into())));
        assert_eq!(reopened.thread_state(id), "failed");
    }

    #[test]
    fn timer_counts_only_visible_time() {
        let base = Instant::now();
        let mut timer = VisibleTimer::new(Duration::from_secs(12));
        timer.sync(false, at(base, 0));
        assert!(!timer.expired(at(base, 100)), "never started while hidden");
        timer.sync(true, at(base, 100));
        timer.sync(false, at(base, 108));
        assert!(!timer.expired(at(base, 500)), "paused");
        timer.sync(true, at(base, 500));
        assert_eq!(timer.deadline(), Some(at(base, 504)));
        assert!(!timer.expired(at(base, 503)));
        assert!(timer.expired(at(base, 504)));
    }
}

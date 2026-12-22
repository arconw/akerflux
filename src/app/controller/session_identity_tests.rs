//! Live-session identity seams. A replacement or unbinding that the controller
//! applies must end the grants it captured. A failed approval write fences the
//! affected grant until a settlement succeeds, and a restart settles it once.
//! Each test reopens the chat and approval files through the normal load and
//! attach path.

use super::*;
use crate::api::approvals::{
    ApprovalAttempt, ApprovalError, ApprovalEventKind, ApprovalGrantStatus, ApprovalStore,
    LiveSessionState,
};
use crate::domain::{CompletedTurn, Message, TurnOutcome};
use crate::store::{AgentSettings, UiSettings};
use std::fs;

const TARGET_SESSION: &str = "session-a";

fn missing_launch() -> LaunchProvider {
    Arc::new(|_: AgentId| Err(crate::agents::LaunchError::MissingCommand))
}

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    fs::create_dir_all(&root).expect("scratch root");
    tempfile::tempdir_in(root).expect("scratch directory")
}

/// Runs `action` while `dir` has `mode`, then restores its previous mode.
#[cfg(unix)]
fn with_mode<T>(dir: &Path, mode: u32, action: impl FnOnce() -> T) -> T {
    use std::os::unix::fs::PermissionsExt;

    let previous = fs::metadata(dir).unwrap().permissions().mode();
    fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
    let result = action();
    fs::set_permissions(dir, fs::Permissions::from_mode(previous)).unwrap();
    result
}

/// One chat with a bound live session, stored apart from the approvals so
/// either file can be blocked on its own.
struct LiveChat {
    chat_dir: PathBuf,
    profile_dir: PathBuf,
    target: ThreadId,
    segment: SegmentId,
}

/// Binds `session` to a new segment of `target` and completes one turn on it.
/// A bound session without a completed turn is discarded on load.
fn bind_completed_session(chat: &mut ChatState, target: ThreadId, session: &str) -> SegmentId {
    let ChatState { threads, ids, .. } = chat;
    let thread = threads
        .iter_mut()
        .find(|thread| thread.id == target)
        .expect("target");
    let segment = thread.add_segment(ids, AgentId::Codex);
    thread.bind_session(segment, session);
    let turn = ids.turn();
    let prompt = ids.message();
    thread
        .messages
        .push(Message::user(prompt, turn, "Start the session.".into()));
    thread.completed_turns.push(CompletedTurn {
        id: turn,
        segment,
        generation: 1,
        prompt,
        outcome: TurnOutcome::Completed,
    });
    segment
}

impl LiveChat {
    fn new(root: &Path) -> Self {
        let chat_dir = root.join("chat");
        let profile_dir = root.join("profile");
        let workspace = root.join("workspace");
        for dir in [&chat_dir, &profile_dir, &workspace] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        let mut chat = ChatState::new();
        let target = chat.create_thread("Target", workspace, AgentId::Codex);
        let segment = bind_completed_session(&mut chat, target, TARGET_SESSION);
        let fixture = Self {
            chat_dir,
            profile_dir,
            target,
            segment,
        };
        fixture.save_chat(&chat);
        fixture
    }

    fn save_chat(&self, chat: &ChatState) {
        Store::new(self.chat_dir.join("state.json"))
            .save(&PersistedState::from_chat(
                chat,
                AgentSettings::default(),
                UiSettings::default(),
            ))
            .expect("save chat");
    }

    fn approvals_path(&self) -> PathBuf {
        self.profile_dir.join("approvals.json")
    }

    /// Opens the chat as startup does, then attaches approvals, which settles
    /// any session change that was committed before the last shutdown.
    fn open(&self) -> (Controller, ApprovalStore) {
        let store = Store::new(self.chat_dir.join("state.json"));
        let controller = Controller::load(Some(store), missing_launch());
        let approvals = ApprovalStore::load(self.approvals_path()).expect("approvals");
        let mut controller = controller;
        controller.set_approval_store(approvals.clone());
        (controller, approvals)
    }

    fn attempt(&self, capability: &str) -> ApprovalAttempt {
        ApprovalAttempt {
            owning_thread: None,
            requester: "terminal:grant-1".into(),
            capability: capability.into(),
            target: self.target.get().to_string(),
            scope: "thread".into(),
            reason: "Use the live session.".into(),
        }
    }

    /// The owner approves a live-session request against the chat's current session.
    fn approve(&self, approvals: &ApprovalStore, controller: &Controller, capability: &str) {
        let attempt = self.attempt(capability);
        let request = approvals.request(attempt).expect("request").0;
        let LiveSessionState::Bound(identity) = controller.live_session_state(self.target) else {
            panic!("the fixture chat must hold a bound session");
        };
        approvals
            .decide_with_bindings(&request.id, "thread", true, "owner", None, Some(identity))
            .expect("approve live session");
    }

    fn current(&self, controller: &Controller) -> LiveSessionState {
        controller.live_session_state(self.target)
    }

    /// The adapter rebinds the same wire session, as a reconnect does, which
    /// is a new effective identity for the chat.
    fn replace_session(&self, controller: &mut Controller) {
        let thread = controller.chat.thread_mut(self.target).expect("target");
        assert!(thread.unbind_session(self.segment));
        thread.bind_session(self.segment, TARGET_SESSION);
    }

    fn invalidations(approvals: &ApprovalStore) -> usize {
        approvals
            .events()
            .iter()
            .filter(|event| event.event == ApprovalEventKind::Invalidated)
            .count()
    }
}

#[cfg(unix)]
#[test]
fn replacement_fences_while_its_chat_write_fails_and_the_original_session_survives_restart() {
    let directory = scratch();
    let chat = LiveChat::new(directory.path());
    let (mut controller, approvals) = chat.open();
    chat.approve(&approvals, &controller, "session.options");
    let attempt = chat.attempt("session.options");
    let requests = approvals.requests().len();

    // The adapter rebinds the same wire session. Nothing is written yet.
    chat.replace_session(&mut controller);

    // The production settlement path runs while the chat cannot be written.
    let settled = with_mode(&chat.chat_dir, 0o500, || {
        controller.settle_session_identities()
    });
    assert!(settled.is_err(), "the failed chat write is reported");
    assert!(matches!(
        approvals.ensure_settled(&attempt),
        Err(ApprovalError::Storage(_))
    ));
    assert!(!approvals.allows_with_session(&attempt, &chat.current(&controller)));
    assert_eq!(LiveChat::invalidations(&approvals), 0);
    assert_eq!(approvals.requests().len(), requests);
    drop(controller);

    // Restart from disk without a save: the durable session still holds the
    // exact grant, and nothing was invalidated.
    let (controller, approvals) = chat.open();
    assert!(approvals.allows_with_session(&attempt, &chat.current(&controller)));
    assert_eq!(LiveChat::invalidations(&approvals), 0);
}

#[cfg(unix)]
#[test]
fn committed_replacement_survives_a_failed_approval_write_and_settles_once_after_restart() {
    let directory = scratch();
    let chat = LiveChat::new(directory.path());
    let (mut controller, approvals) = chat.open();
    chat.approve(&approvals, &controller, "session.options");
    let attempt = chat.attempt("session.options");
    chat.replace_session(&mut controller);

    // The chat write commits; the approval write fails.
    let settled = with_mode(&chat.profile_dir, 0o500, || {
        controller.settle_session_identities()
    });
    assert!(settled.is_err(), "the failed approval write is reported");
    assert!(matches!(
        approvals.ensure_settled(&attempt),
        Err(ApprovalError::Storage(_))
    ));
    assert!(!approvals.allows_with_session(&attempt, &chat.current(&controller)));
    assert_eq!(LiveChat::invalidations(&approvals), 0);
    drop(controller);

    // Restart: the durable chat holds the replacement, so the grant settles once.
    let (mut controller, approvals) = chat.open();
    assert_eq!(LiveChat::invalidations(&approvals), 1);
    let request = approvals.request_for_binding(&attempt).expect("request");
    assert_eq!(request.grant_status, Some(ApprovalGrantStatus::Invalidated));
    assert!(approvals.ensure_settled(&attempt).is_ok());
    controller.settle_session_identities().expect("settled");
    assert_eq!(LiveChat::invalidations(&approvals), 1);
}

#[test]
fn abandoned_or_failed_replacement_keeps_the_original_grant() {
    let directory = scratch();
    let chat = LiveChat::new(directory.path());
    let (mut controller, approvals) = chat.open();
    chat.approve(&approvals, &controller, "sessions.reconnect");
    let attempt = chat.attempt("sessions.reconnect");

    // A prepared connector switch that never activates changes nothing.
    let prepared = {
        let ChatState { threads, ids, .. } = &mut controller.chat;
        let thread = threads
            .iter_mut()
            .find(|thread| thread.id == chat.target)
            .expect("target");
        let prepared = thread.prepare_segment(ids, AgentId::Codex);
        thread.bind_session(prepared, "session-b");
        prepared
    };
    controller.settle_session_identities().expect("settled");
    assert!(approvals.allows_with_session(&attempt, &chat.current(&controller)));
    {
        let thread = controller.chat.thread_mut(chat.target).expect("target");
        assert!(thread.discard_segment(prepared));
    }
    controller.settle_session_identities().expect("settled");
    assert!(approvals.allows_with_session(&attempt, &chat.current(&controller)));
    assert_eq!(LiveChat::invalidations(&approvals), 0);

    // Reopening the same bound session after a restart also changes nothing.
    drop(controller);
    let (controller, approvals) = chat.open();
    assert!(approvals.allows_with_session(&attempt, &chat.current(&controller)));
    assert_eq!(LiveChat::invalidations(&approvals), 0);
}

#[test]
fn startup_settles_a_grant_whose_session_the_chat_no_longer_holds() {
    let directory = scratch();
    let chat = LiveChat::new(directory.path());
    let (controller, approvals) = chat.open();
    chat.approve(&approvals, &controller, "session.configure");
    let attempt = chat.attempt("session.configure");
    drop(controller);

    // The chat is saved unbound, as an unturned session is discarded on reload.
    let (mut controller, _) = chat.open();
    {
        let thread = controller.chat.thread_mut(chat.target).expect("target");
        assert!(thread.unbind_session(chat.segment));
    }
    chat.save_chat(&controller.chat);
    drop(controller);

    let (_controller, approvals) = chat.open();
    assert_eq!(LiveChat::invalidations(&approvals), 1);
    assert_eq!(
        approvals
            .request_for_binding(&attempt)
            .unwrap()
            .grant_status,
        Some(ApprovalGrantStatus::Invalidated)
    );
}

#[cfg(unix)]
mod host_dispatch {
    //! Tests that drive the production owner and agent dispatchers in-process.
    use super::super::tests::attach_worker;
    use super::*;
    use crate::api::{ApiError, ApiServer, Caller, Profile};
    use serde_json::{Value, json};

    impl LiveChat {
        /// Opens the chat with the host's own approval store, as the host wires them.
        fn open_with(&self, server: &ApiServer) -> Controller {
            let store = Store::new(self.chat_dir.join("state.json"));
            let mut controller = Controller::load(Some(store), missing_launch());
            controller.set_approval_store(server.approvals().clone());
            controller
        }
    }

    fn host(profile_dir: &Path) -> ApiServer {
        ApiServer::start(&Profile::new(profile_dir)).expect("host starts")
    }

    fn owner() -> Caller {
        Caller::Owner {
            client: "owner".into(),
        }
    }

    /// The owner's `permissions.approve`, through the production dispatcher.
    fn approve(
        server: &mut ApiServer,
        controller: &mut Controller,
        request_id: &str,
    ) -> Result<Value, ApiError> {
        server.dispatch_for_test(
            &owner(),
            "permissions.approve",
            json!({"request_id": request_id, "scope": "thread"}),
            controller,
        )
    }

    /// The agent's `session.configure`, through the production dispatcher.
    fn configure(
        server: &mut ApiServer,
        controller: &mut Controller,
        caller: &Caller,
        target: ThreadId,
    ) -> Result<Value, ApiError> {
        server.dispatch_for_test(
            caller,
            "session.configure",
            json!({"thread": target.get(), "option": "model", "value": "fast"}),
            controller,
        )
    }

    /// The attempt that a terminal credential's live-session call makes.
    fn terminal_attempt(caller: &Caller, capability: &str, target: ThreadId) -> ApprovalAttempt {
        let Caller::Agent { grant, .. } = caller else {
            panic!("a terminal credential");
        };
        ApprovalAttempt {
            owning_thread: None,
            requester: format!("terminal:{grant}"),
            capability: capability.into(),
            target: target.get().to_string(),
            scope: "thread".into(),
            reason: "Use the live session.".into(),
        }
    }

    /// Requests and approves the exact `session.configure` grant for a terminal credential.
    fn approved_terminal_grant(
        server: &mut ApiServer,
        controller: &mut Controller,
        chat: &LiveChat,
    ) -> (Caller, ApprovalAttempt) {
        let caller = server.terminal_caller_for_test(&["session.configure"]);
        let attempt = terminal_attempt(&caller, "session.configure", chat.target);
        let request = server
            .approvals()
            .request(attempt.clone())
            .expect("request")
            .0;
        approve(server, controller, &request.id).expect("owner approves the live session");
        (caller, attempt)
    }

    /// Queues the adapter's `Ready` for the segment, as the worker's thread would.
    fn queue_ready(controller: &Controller, segment: SegmentId, session: &str) {
        controller
            .events_tx
            .send(WorkerEvent {
                worker: 1,
                segment,
                generation: 1,
                kind: WorkerEventKind::Ready {
                    session: SessionId::new(session),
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
            .expect("queue the worker event");
    }

    /// Creates the chat, profile and workspace directories of a fixture.
    fn fixture_dirs(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let chat_dir = root.join("chat");
        let profile_dir = root.join("profile");
        let workspace = root.join("workspace");
        for dir in [&chat_dir, &profile_dir, &workspace] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        (chat_dir, profile_dir, workspace)
    }

    /// Opens the chat on `store` with the host's approvals and binds one session
    /// with a completed turn in memory. Nothing is saved.
    fn unsaved_session(
        store: &Store,
        server: &ApiServer,
        workspace: &Path,
    ) -> (Controller, ThreadId, LiveSessionState) {
        let mut controller = Controller::load(Some(store.clone()), missing_launch());
        controller.set_approval_store(server.approvals().clone());
        let target = controller.create_thread(AgentId::Codex, workspace);
        bind_completed_session(&mut controller.chat, target, TARGET_SESSION);
        let state = controller.live_session_state(target);
        assert!(matches!(state, LiveSessionState::Bound(_)), "bound");
        (controller, target, state)
    }

    #[test]
    fn first_live_approval_stores_the_chat_session_before_its_grant() {
        let directory = scratch();
        let (chat_dir, profile_dir, workspace) = fixture_dirs(directory.path());
        let store = Store::new(chat_dir.join("state.json"));
        let mut server = host(&profile_dir);
        let (mut controller, target, state) = unsaved_session(&store, &server, &workspace);
        let caller = server.terminal_caller_for_test(&["session.options"]);
        let attempt = terminal_attempt(&caller, "session.options", target);
        let request = server
            .approvals()
            .request(attempt.clone())
            .expect("request")
            .0;
        let approvals_before = fs::read(profile_dir.join("approvals.json")).expect("approvals");

        let refused = with_mode(&chat_dir, 0o500, || {
            approve(&mut server, &mut controller, &request.id)
        });
        assert_eq!(
            refused.expect_err("the chat write fails").machine,
            "store_error"
        );
        assert_eq!(
            fs::read(profile_dir.join("approvals.json")).expect("approvals"),
            approvals_before,
            "a refused approval writes no grant or audit"
        );
        assert_eq!(server.approvals().pending().len(), 1);
        assert!(server.approvals().grants().is_empty());

        approve(&mut server, &mut controller, &request.id).expect("the retry approves");
        // The session is in the chat file as soon as success returns; nothing saves it.
        let durable = Controller::load(Some(store.clone()), missing_launch());
        assert_eq!(durable.live_session_state(target), state);
        drop(controller);
        drop(server);

        let mut reopened = Controller::load(Some(store), missing_launch());
        let approvals = ApprovalStore::load(profile_dir.join("approvals.json")).expect("approvals");
        reopened.set_approval_store(approvals.clone());
        assert_eq!(LiveChat::invalidations(&approvals), 0);
        assert!(approvals.allows_with_session(&attempt, &reopened.live_session_state(target)));
    }

    #[test]
    fn first_live_approval_survives_a_failed_approval_write_and_stores_one_grant_on_retry() {
        let directory = scratch();
        let (chat_dir, profile_dir, workspace) = fixture_dirs(directory.path());
        let store = Store::new(chat_dir.join("state.json"));
        let mut server = host(&profile_dir);
        let (mut controller, target, state) = unsaved_session(&store, &server, &workspace);
        let caller = server.terminal_caller_for_test(&["session.options"]);
        let attempt = terminal_attempt(&caller, "session.options", target);
        let request = server.approvals().request(attempt).expect("request").0;

        let refused = with_mode(&profile_dir, 0o500, || {
            approve(&mut server, &mut controller, &request.id)
        });
        assert_eq!(
            refused.expect_err("the approval write fails").machine,
            "store_error"
        );
        drop(controller);
        drop(server);

        // The chat commit came first, so the session is durable and the request is still pending.
        let durable = Controller::load(Some(store.clone()), missing_launch());
        assert_eq!(durable.live_session_state(target), state);
        let mut server = host(&profile_dir);
        let mut controller = Controller::load(Some(store), missing_launch());
        controller.set_approval_store(server.approvals().clone());
        assert_eq!(server.approvals().pending().len(), 1, "the same request");
        assert!(server.approvals().grants().is_empty());

        approve(&mut server, &mut controller, &request.id).expect("the retry approves");
        assert_eq!(server.approvals().grants().len(), 1, "one grant");
        let approved = server
            .approvals()
            .events()
            .iter()
            .filter(|event| event.event == ApprovalEventKind::Approved)
            .count();
        assert_eq!(approved, 1, "one approval event");
        assert_eq!(LiveChat::invalidations(server.approvals()), 0);
    }

    #[test]
    fn held_replacement_fences_every_call_when_the_chat_write_fails() {
        let directory = scratch();
        let chat = LiveChat::new(directory.path());
        let mut server = host(&chat.profile_dir);
        let mut controller = chat.open_with(&server);
        let (caller, attempt) = approved_terminal_grant(&mut server, &mut controller, &chat);
        let commands = attach_worker(&mut controller, chat.segment);
        queue_ready(&controller, chat.segment, "session-b");
        let requests = server.approvals().requests().len();

        // The production poll applies the held replacement while the chat cannot be written.
        with_mode(&chat.chat_dir, 0o500, || controller.poll());

        assert_eq!(LiveChat::invalidations(server.approvals()), 0);
        assert!(
            matches!(
                server.approvals().ensure_settled(&attempt),
                Err(ApprovalError::Storage(_))
            ),
            "the poll fenced the grant before any call"
        );
        commands.try_iter().for_each(drop);

        let error = with_mode(&chat.chat_dir, 0o500, || {
            configure(&mut server, &mut controller, &caller, chat.target)
        })
        .expect_err("the fenced call fails");
        assert_eq!(error.machine, "store_error");
        assert_eq!(commands.try_iter().count(), 0, "no adapter command is sent");
        assert_eq!(
            server.approvals().requests().len(),
            requests,
            "no fresh request"
        );
        drop(controller);
        drop(server);

        let (controller, approvals) = chat.open();
        assert_eq!(
            LiveChat::invalidations(&approvals),
            0,
            "the original grant is restored"
        );
        assert!(approvals.allows_with_session(&attempt, &chat.current(&controller)));
    }

    #[test]
    fn held_replacement_settles_once_after_a_failed_approval_write() {
        let directory = scratch();
        let chat = LiveChat::new(directory.path());
        let mut server = host(&chat.profile_dir);
        let mut controller = chat.open_with(&server);
        let (caller, attempt) = approved_terminal_grant(&mut server, &mut controller, &chat);
        let commands = attach_worker(&mut controller, chat.segment);
        queue_ready(&controller, chat.segment, "session-b");
        let requests = server.approvals().requests().len();

        // The chat write commits; the approval write fails.
        with_mode(&chat.profile_dir, 0o500, || controller.poll());

        assert_eq!(LiveChat::invalidations(server.approvals()), 0);
        assert!(
            matches!(
                server.approvals().ensure_settled(&attempt),
                Err(ApprovalError::Storage(_))
            ),
            "the poll fenced the grant before any call"
        );
        commands.try_iter().for_each(drop);

        let error = with_mode(&chat.profile_dir, 0o500, || {
            configure(&mut server, &mut controller, &caller, chat.target)
        })
        .expect_err("the fenced call fails");
        assert_eq!(error.machine, "store_error");
        assert_eq!(commands.try_iter().count(), 0, "no adapter command is sent");
        assert_eq!(
            server.approvals().requests().len(),
            requests,
            "no fresh request"
        );
        drop(controller);
        drop(server);

        let (controller, approvals) = chat.open();
        assert_eq!(
            LiveChat::invalidations(&approvals),
            1,
            "one invalidation after restart"
        );
        let request = approvals.request_for_binding(&attempt).expect("request");
        assert_eq!(request.grant_status, Some(ApprovalGrantStatus::Invalidated));
        assert!(approvals.ensure_settled(&attempt).is_ok());
        assert!(!approvals.allows_with_session(&attempt, &chat.current(&controller)));
        drop(controller);

        let (_, approvals) = chat.open();
        assert_eq!(
            LiveChat::invalidations(&approvals),
            1,
            "a repeated restart settles nothing again"
        );
    }

    #[test]
    fn committed_replacement_is_audited_by_the_poll_before_any_call() {
        let directory = scratch();
        let chat = LiveChat::new(directory.path());
        let mut server = host(&chat.profile_dir);
        let mut controller = chat.open_with(&server);
        let (caller, attempt) = approved_terminal_grant(&mut server, &mut controller, &chat);
        let _commands = attach_worker(&mut controller, chat.segment);
        queue_ready(&controller, chat.segment, "session-b");
        let requests = server.approvals().requests().len();

        controller.poll();

        assert_eq!(
            LiveChat::invalidations(server.approvals()),
            1,
            "audit exists before any call"
        );
        assert!(server.approvals().ensure_settled(&attempt).is_ok());
        let error = configure(&mut server, &mut controller, &caller, chat.target)
            .expect_err("an uncovered call needs a fresh decision");
        assert_eq!(error.machine, "permission_request_pending");
        assert_eq!(
            server.approvals().requests().len(),
            requests + 1,
            "one fresh request"
        );
    }

    #[test]
    fn reconnecting_the_same_session_keeps_the_grant_through_the_poll() {
        let directory = scratch();
        let chat = LiveChat::new(directory.path());
        let mut server = host(&chat.profile_dir);
        let mut controller = chat.open_with(&server);
        let (_, attempt) = approved_terminal_grant(&mut server, &mut controller, &chat);
        let _commands = attach_worker(&mut controller, chat.segment);
        queue_ready(&controller, chat.segment, TARGET_SESSION);

        controller.poll();

        assert_eq!(LiveChat::invalidations(server.approvals()), 0);
        assert!(server.approvals().ensure_settled(&attempt).is_ok());
        assert!(
            server
                .approvals()
                .allows_with_session(&attempt, &chat.current(&controller))
        );
    }
}

/// A chat holding a bound session that never completed a turn, with approvals
/// attached. The launch provider blocks until the gate sender is dropped, so
/// the worker setup stays deferred.
fn unturned_session(
    root: &Path,
    workspace: PathBuf,
    gate: std::sync::mpsc::Receiver<()>,
) -> (Controller, ThreadId, SegmentId, ApprovalStore) {
    let chat_dir = root.join("chat");
    fs::create_dir_all(&chat_dir).expect("chat directory");
    let gate = std::sync::Mutex::new(gate);
    let launch: LaunchProvider = Arc::new(move |_: AgentId| {
        let _ = gate.lock().unwrap().recv();
        Err(crate::agents::LaunchError::MissingCommand)
    });
    let store = Store::new(chat_dir.join("state.json"));
    let mut controller = Controller::load(Some(store), launch);
    let approvals = ApprovalStore::load(root.join("approvals.json")).expect("approvals");
    controller.set_approval_store(approvals.clone());
    let target = controller.create_thread(AgentId::Codex, workspace);
    let segment = {
        let ChatState { threads, ids, .. } = &mut controller.chat;
        let thread = threads
            .iter_mut()
            .find(|thread| thread.id == target)
            .expect("target");
        let segment = thread.add_segment(ids, AgentId::Codex);
        thread.bind_session(segment, TARGET_SESSION);
        segment
    };
    (controller, target, segment, approvals)
}

fn approve_options(
    approvals: &ApprovalStore,
    controller: &Controller,
    target: ThreadId,
) -> ApprovalAttempt {
    let attempt = ApprovalAttempt {
        owning_thread: None,
        requester: "terminal:grant-1".into(),
        capability: "session.options".into(),
        target: target.get().to_string(),
        scope: "thread".into(),
        reason: "Use the live session.".into(),
    };
    let request = approvals.request(attempt.clone()).expect("request").0;
    let LiveSessionState::Bound(identity) = controller.live_session_state(target) else {
        panic!("bound session");
    };
    approvals
        .decide_with_bindings(&request.id, "thread", true, "owner", None, Some(identity))
        .expect("approve");
    attempt
}

#[test]
fn failed_launch_for_an_unturned_session_keeps_its_identity() {
    let directory = scratch();
    let missing = directory.path().join("missing-workspace");
    let (_gate, gate_rx) = std::sync::mpsc::channel();
    let (mut controller, target, segment, approvals) =
        unturned_session(directory.path(), missing, gate_rx);
    let attempt = approve_options(&approvals, &controller, target);
    let before = controller.live_session_state(target);

    assert!(controller.connect(target).is_err(), "the launch fails");
    controller.settle_session_identities().expect("settled");

    assert_eq!(controller.live_session_state(target), before);
    assert!(
        controller
            .chat
            .thread(target)
            .unwrap()
            .segment(segment)
            .is_some()
    );
    assert!(approvals.allows_with_session(&attempt, &before));
    assert_eq!(LiveChat::invalidations(&approvals), 0);
}

#[test]
fn deferred_replacement_keeps_identity_until_ready_then_ends_it_for_a_repeated_id() {
    let directory = scratch();
    let workspace = directory.path().join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let (gate, gate_rx) = std::sync::mpsc::channel();
    let (mut controller, target, segment, approvals) =
        unturned_session(directory.path(), workspace, gate_rx);
    let attempt = approve_options(&approvals, &controller, target);
    let before = controller.live_session_state(target);

    controller.connect(target).expect("worker setup starts");
    controller.settle_session_identities().expect("settled");
    assert_eq!(
        controller.live_session_state(target),
        before,
        "still preparing"
    );
    assert!(approvals.allows_with_session(&attempt, &before));
    assert_eq!(LiveChat::invalidations(&approvals), 0);

    // The adapter reports the same session ID for the new session.
    let worker = controller.workers.get(&segment).expect("worker").worker;
    controller
        .events_tx
        .send(WorkerEvent {
            worker,
            segment,
            generation: 1,
            kind: WorkerEventKind::Ready {
                session: SessionId::new(TARGET_SESSION),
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
        .expect("queue ready");
    controller.poll();

    let after = controller.live_session_state(target);
    assert_ne!(after, before, "a new session is a new identity");
    assert!(!approvals.allows_with_session(&attempt, &after));
    assert_eq!(LiveChat::invalidations(&approvals), 1);
    drop(gate);
}

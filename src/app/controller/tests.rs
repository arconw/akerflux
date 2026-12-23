use super::prompt::attachment_blocks;
use super::*;
use crate::store::DEFAULT_MAX_SUBAGENTS;

#[test]
fn named_connectors_share_the_host_context_without_sharing_grants() {
    use crate::agents::ConnectorTemplate;

    let mut controller = Controller::load(None, Arc::new(agents::launch_for));
    let private = controller
        .create_connector(ConnectorTemplate::ClaudeCode, "Private".into())
        .unwrap();
    let teams = controller
        .create_connector(ConnectorTemplate::ClaudeCode, "Teams".into())
        .unwrap();
    controller.set_default_agent_launch_env(vec![("AKERFLUX_CALLER".into(), "agent".into())]);
    controller.set_agent_launch_env(
        AgentId::ClaudeCode,
        vec![("AKERFLUX_GRANT".into(), "original".into())],
    );
    controller.set_agent_launch_env(private, vec![("AKERFLUX_GRANT".into(), "private".into())]);

    let context = |agent| {
        controller
            .agent_launch_env(agent)
            .collect::<HashMap<_, _>>()
    };
    assert_eq!(
        context(teams),
        HashMap::from([(OsString::from("AKERFLUX_CALLER"), OsString::from("agent"))])
    );
    assert_eq!(
        context(private).get(std::ffi::OsStr::new("AKERFLUX_GRANT")),
        Some(&OsString::from("private"))
    );
}

#[test]
fn attachments_expand_in_marker_order() {
    let payload = "Full pasted text\n".repeat(300);
    let attachments = [
        Attachment {
            marker: "[image 1]".into(),
            content: AttachmentContent::Image(Screenshot::from_base64("image-data".into())),
        },
        Attachment {
            marker: "[long text 2]".into(),
            content: AttachmentContent::Text(payload.as_str().into()),
        },
    ];
    let blocks = attachment_blocks("First [long text 2] then [image 1].", &attachments);
    assert!(matches!(
        &blocks[..],
        [ContentBlock::Text(first), ContentBlock::Image(image), ContentBlock::Text(tail)]
            if first.text == format!("First {payload} then [image 1]")
                && image.data == "image-data" && tail.text == "."
    ));
}

#[test]
fn polling_leaves_large_worker_bursts_for_the_next_tick() {
    let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
    for _ in 0..MAX_WORKER_EVENTS_PER_POLL * 2 {
        controller
            .events_tx
            .send(WorkerEvent {
                worker: 1,
                segment: SegmentId::new(1),
                generation: 1,
                kind: WorkerEventKind::Notice {
                    message: String::new(),
                },
            })
            .expect("enqueue worker event");
    }

    assert!(!controller.poll());
    let remaining = controller.events_rx.try_iter().count();
    assert!((MAX_WORKER_EVENTS_PER_POLL..MAX_WORKER_EVENTS_PER_POLL * 2).contains(&remaining));
}

#[test]
fn background_save_keeps_newer_changes_dirty_until_they_are_written() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&root).expect("test scratch root");
    let dir = tempfile::tempdir_in(root).expect("autosave scratch");
    let store = Store::new(dir.path().join("state.json"));
    let mut controller = Controller::load(
        Some(store.clone()),
        Arc::new(|_| Err(LaunchError::MissingCommand)),
    );
    let thread = controller.create_thread(AgentId::OpenCode, dir.path());
    controller.autosave().expect("start background save");
    assert!(controller.rename(thread, "Newer title"));
    assert!(
        controller
            .finish_background_save()
            .expect("complete first write")
    );
    assert!(controller.dirty());
    assert_eq!(
        store.load().expect("saved snapshot").threads[0].title,
        Thread::DEFAULT_TITLE
    );
    assert!(controller.save().expect("complete final write"));
    assert!(!controller.dirty());
    assert_eq!(
        store.load().expect("final snapshot").threads[0].title,
        "Newer title"
    );
}

#[test]
fn managed_sign_in_errors_use_the_selected_absolute_command() {
    let error = acp::Error::Rpc {
        method: "session/new".into(),
        error: Box::new(RpcError::new(-32000, "authentication required")),
    };
    let managed = session_setup_error(
        AgentId::Codex,
        &error,
        &[],
        Some(Path::new(
            "/profile/managed/agents/codex/2.12.1/runtime/bin/node",
        )),
    );
    assert!(
        managed.contains(
            "/profile/managed/agents/codex/2.12.1/node_modules/@openai/codex/bin/codex.js login"
        ),
        "{managed}"
    );
    let custom = session_setup_error(AgentId::OpenCode, &error, &[], Some(Path::new("opencode")));
    assert!(custom.contains("opencode auth login"), "{custom}");
}

#[test]
fn shutdown_joins_managed_workers() {
    let launch: LaunchProvider = Arc::new(|_| Err(LaunchError::MissingCommand));
    let mut controller = Controller::load(None, launch);
    let (release_tx, release_rx) = mpsc::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let finished_for_worker = Arc::clone(&finished);
    let join = thread::spawn(move || {
        let _ = release_rx.recv();
        finished_for_worker.store(true, Ordering::SeqCst);
    });
    controller.managed_jobs.insert(
        AgentId::Codex,
        ManagedJob {
            job: 1,
            cancel: Arc::new(AtomicBool::new(false)),
            status: ManagedStatus::idle(AgentId::Codex),
            join: Some(join),
            replaces: None,
        },
    );
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        let _ = release_tx.send(());
    });
    let started = Instant::now();
    controller.shutdown();
    let elapsed = started.elapsed();
    releaser.join().expect("release thread");
    assert!(
        elapsed >= Duration::from_millis(200),
        "shutdown returned before the managed worker stopped"
    );
    assert!(finished.load(Ordering::SeqCst));
    assert!(controller.managed_jobs.is_empty());
}

#[test]
fn default_subagent_limit_is_ten() {
    let mut state = PersistedState::empty(UiSettings::default());
    state.agents = AgentSettings {
        agents: vec![AgentSetting {
            id: AgentId::OpenCode.as_str().into_owned(),
            enabled: true,
            command: "opencode".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let launch: LaunchProvider = Arc::new(|_| Err(LaunchError::MissingCommand));
    let mut controller = Controller::new(None, state, None, launch);
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    let parent = controller.create_thread(AgentId::OpenCode, workspace);
    for index in 0..DEFAULT_MAX_SUBAGENTS {
        controller
            .create_subagent(
                parent,
                AgentId::OpenCode,
                &format!("Child {index}"),
                None,
                None,
            )
            .expect("child below the limit");
    }
    let error = controller
        .create_subagent(parent, AgentId::OpenCode, "Overflow", None, None)
        .expect_err("the default limit must refuse an eleventh child");
    assert_eq!(
        error,
        "This chat already has 10 subagents (limit 10). Delete finished subagents with `subagents delete` before creating more."
    );
}

/// Scratch store whose parent directory a test can swap for a file to make the
/// next commit fail, then restore.
fn peer_scratch() -> (tempfile::TempDir, Store, std::path::PathBuf) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&root).expect("test scratch root");
    let dir = tempfile::tempdir_in(root).expect("peer scratch");
    let state_dir = dir.path().join("state");
    let store = Store::new(state_dir.join("state.json"));
    (dir, store, state_dir)
}

fn break_store(state_dir: &Path) {
    let _ = std::fs::remove_dir_all(state_dir);
    std::fs::write(state_dir, b"not a directory").expect("break store directory");
}

fn heal_store(state_dir: &Path) {
    std::fs::remove_file(state_dir).expect("remove broken store marker");
    std::fs::create_dir_all(state_dir).expect("restore store directory");
}

/// Stands in for an adapter worker: prompts and permission answers reach the
/// returned receiver in the order the controller sent them.
pub(super) fn attach_worker(
    controller: &mut Controller,
    segment: SegmentId,
) -> Receiver<WorkerCommand> {
    let (tx, rx) = mpsc::channel();
    controller.workers.insert(
        segment,
        WorkerHandle {
            worker: 1,
            tx,
            stop: Arc::new(AtomicBool::new(false)),
            state: RuntimeState::Alive,
            setting_up: false,
            supports_images: false,
            supports_steering: false,
            join: None,
            pid: 0,
            reopenable: false,
            last_active: std::time::Instant::now(),
        },
    );
    rx
}

fn adapter_commands(commands: &Receiver<WorkerCommand>) -> Vec<String> {
    commands
        .try_iter()
        .filter_map(|command| match command {
            WorkerCommand::Prompt(prompt) => Some(format!("prompt:{}", prompt.text)),
            WorkerCommand::Permission { local_id, .. } => Some(format!("permission:{local_id}")),
            _ => None,
        })
        .collect()
}

/// Opens the session a prompt would use, so compaction and adapter turns can start.
pub(super) fn bound_segment(controller: &mut Controller, thread: ThreadId) -> SegmentId {
    let ChatState { threads, ids, .. } = &mut controller.chat;
    let thread = threads
        .iter_mut()
        .find(|candidate| candidate.id == thread)
        .expect("thread");
    let segment = thread.add_segment(ids, thread.agent);
    thread.bind_session(segment, "session-peer");
    segment
}

fn peer_receipts(controller: &Controller, sender: ThreadId, peer_id: &str) -> Vec<PeerStatus> {
    controller
        .thread(sender)
        .expect("sender")
        .messages
        .iter()
        .filter_map(|message| message.peer.as_ref())
        .filter(|peer| peer.id == peer_id && peer.direction == PeerDirection::Outgoing)
        .map(|peer| peer.status)
        .collect()
}

fn recipient_has_peer_prompt(controller: &Controller, recipient: ThreadId, peer_id: &str) -> bool {
    controller
        .thread(recipient)
        .expect("recipient")
        .messages
        .iter()
        .any(|message| {
            message
                .peer
                .as_ref()
                .is_some_and(|peer| peer.id == peer_id && peer.direction == PeerDirection::Incoming)
        })
}

pub(super) fn admit_peer(
    controller: &mut Controller,
    sender: ThreadId,
    recipient: ThreadId,
    peer_id: &str,
    text: &str,
) -> Result<PeerSendResult, SendRejection> {
    controller.send_peer_checked(
        sender,
        recipient,
        text.to_owned(),
        peer_id.to_owned(),
        1,
        vec![sender, recipient],
        false,
    )
}

fn queue_texts(controller: &Controller, thread: ThreadId) -> Vec<&str> {
    let queue = &controller.thread(thread).expect("thread").queue;
    queue.iter().map(|entry| entry.text.as_str()).collect()
}

#[test]
fn replacing_drops_only_the_senders_waiting_messages() {
    let (dir, store, state_dir) = peer_scratch();
    let mut controller =
        Controller::load(Some(store), Arc::new(|_| Err(LaunchError::MissingCommand)));
    let sender = controller.create_thread(AgentId::Codex, dir.path());
    let other = controller.create_thread(AgentId::Codex, dir.path());
    let recipient = controller.create_thread(AgentId::OpenCode, dir.path());
    controller.test_mark_running(recipient);
    admit_peer(&mut controller, sender, recipient, "peer-old", "old").expect("old");
    admit_peer(&mut controller, other, recipient, "peer-other", "other").expect("other");
    assert!(controller.send_checked(recipient, "mine").expect("user send"));
    let replace = |controller: &mut Controller, id: &str, text: &str| {
        let chain = vec![sender, recipient];
        controller.send_peer_checked(sender, recipient, text.into(), id.into(), 1, chain, true)
    };

    break_store(&state_dir);
    assert!(replace(&mut controller, "peer-lost", "lost").is_err());
    assert_eq!(queue_texts(&controller, recipient), ["old", "other", "mine"]);
    assert_eq!(peer_receipts(&controller, sender, "peer-old"), [PeerStatus::Queued]);

    heal_store(&state_dir);
    let sent = replace(&mut controller, "peer-new", "new").expect("replacement");
    assert_eq!(sent.status, "queued");
    assert_eq!(sent.replaced.len(), 1);
    assert_eq!(queue_texts(&controller, recipient), ["other", "mine", "new"]);
    assert_eq!(peer_receipts(&controller, sender, "peer-old"), [PeerStatus::Dropped]);
    assert_eq!(peer_receipts(&controller, sender, "peer-new"), [PeerStatus::Queued]);
    controller.shutdown();
}

/// A child of `parent` whose adapter is replaced by the returned receiver.
fn attached_child(
    controller: &mut Controller,
    parent: ThreadId,
) -> (ThreadId, SegmentId, Receiver<WorkerCommand>) {
    let connector = controller
        .create_connector(crate::agents::ConnectorTemplate::Codex, "Fixture".into())
        .expect("connector");
    let child = controller
        .create_subagent(parent, connector, "Child", None, None)
        .expect("child");
    let segment = bound_segment(controller, child);
    let commands = attach_worker(controller, segment);
    (child, segment, commands)
}

#[test]
fn an_urgent_message_is_steered_or_refused_without_queueing() {
    let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
    let parent = controller.create_thread(AgentId::OpenCode, std::env::temp_dir());
    controller.chat.thread_mut(parent).expect("parent").dispatch_paused = true;
    let (child, segment, commands) = attached_child(&mut controller, parent);
    let send = |controller: &mut Controller, text: &str, urgent| {
        let options = ChildSendOptions {
            urgent,
            ..ChildSendOptions::default()
        };
        controller.send_subagent_from(parent, child, text.into(), None, Vec::new(), options)
    };
    send(&mut controller, "task", true).expect("an idle child starts");
    send(&mut controller, "later", false).expect("queued");
    let refused = send(&mut controller, "now", true).expect_err("steering is off");
    assert!(refused.to_string().contains("Steer running turns"), "{refused}");
    assert_eq!(queue_texts(&controller, child), ["later"]);

    let agent = controller.thread(child).expect("child").agent;
    let mut setting = controller.agents.get(agent).expect("setting").clone();
    setting.steering = true;
    controller.upsert_agent_setting(setting);
    let refused = send(&mut controller, "now", true).expect_err("not advertised");
    assert!(refused.to_string().contains("adapter does not support"), "{refused}");
    controller.workers.get_mut(&segment).expect("worker").supports_steering = true;

    let ticket = controller.thread(child).expect("child").active_ticket().expect("turn");
    let session = || SessionId::new("session-peer");
    let steered = |controller: &mut Controller, text: &str, result| {
        let sent = send(controller, text, true).expect("steered");
        assert!(sent.steering);
        assert_eq!(queue_texts(controller, child), [text, "later"], "ahead of the queue");
        let entry = sent.queue_entry.expect("entry");
        assert!(commands.try_iter().any(
            |command| matches!(command, WorkerCommand::Steer(steer) if steer.entry == entry)
        ));
        assert!(controller.finish_steer(segment, ticket, entry, session(), result));
    };
    steered(&mut controller, "now", SteerResult::Injected);
    let thread = controller.thread(child).expect("child");
    let injected = thread.messages.last().expect("message");
    assert_eq!((injected.text.as_str(), injected.turn), ("now", Some(ticket.turn)));
    assert!(matches!(injected.origin, Some(MessageOrigin::Agent { thread, .. }) if thread == parent));
    assert_eq!(queue_texts(&controller, child), ["later"]);
    assert!(controller.thread(parent).expect("parent").queue.is_empty());

    steered(&mut controller, "unclear", SteerResult::Uncertain("lost".into()));
    let update = queue_texts(&controller, parent).join("\n");
    assert!(update.contains("unclear whether your urgent message arrived"), "{update}");
    assert!(controller.thread(child).expect("child").dispatch_paused);
    controller.shutdown();
}

#[test]
fn a_replacement_resumes_a_stopped_child_without_its_old_queue() {
    let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
    let parent = controller.create_thread(AgentId::OpenCode, std::env::temp_dir());
    let (child, segment, commands) = attached_child(&mut controller, parent);
    let send = |controller: &mut Controller, text: &str, replace| {
        controller
            .send_subagent_from(
                parent,
                child,
                text.into(),
                None,
                Vec::new(),
                ChildSendOptions {
                    replace,
                    ..ChildSendOptions::default()
                },
            )
            .expect("send")
    };
    assert_eq!(send(&mut controller, "first", false).queue_entry, None);
    let outdated = send(&mut controller, "outdated", false).queue_entry.expect("queued");
    assert!(controller.stop_subagent(child, parent).expect("stop").0);
    let ticket = controller.thread(child).expect("child").active_ticket().expect("turn");
    assert!(controller.finish_prompt(segment, ticket, Ok(StopReason::Cancelled)));

    let sent = send(&mut controller, "newer", true);
    assert_eq!(sent.replaced, [outdated]);
    assert_eq!(sent.queue_entry, None, "the replacement starts at once");
    let prompts = adapter_commands(&commands);
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[1].contains("newer"), "{prompts:?}");
    assert!(queue_texts(&controller, child).is_empty());
    controller.shutdown();
}

/// Opens a compaction turn exactly as `compact` does. Its effect is not
/// dispatched, so the test decides when the adapter finishes.
fn start_compaction_for_test(controller: &mut Controller, thread: ThreadId) -> TurnTicket {
    let ChatState { threads, ids, .. } = &mut controller.chat;
    let effect = threads
        .iter_mut()
        .find(|candidate| candidate.id == thread)
        .expect("thread")
        .start_compaction(ids, "/compact")
        .expect("compaction starts");
    let ticket = effect.ticket();
    controller.compactions.insert(
        thread,
        CompactRun {
            ticket,
            confirmed: false,
            cancelled: false,
            error: None,
        },
    );
    ticket
}

/// Opens an adapter-initiated turn on the bound segment, as unsolicited output does.
pub(super) fn start_agent_turn_for_test(
    controller: &mut Controller,
    thread: ThreadId,
    segment: SegmentId,
) -> TurnTicket {
    let ChatState { threads, ids, .. } = &mut controller.chat;
    let ticket = threads
        .iter_mut()
        .find(|candidate| candidate.id == thread)
        .expect("thread")
        .start_agent_turn(ids, segment)
        .expect("agent turn starts");
    controller.agent_turns.insert(
        thread,
        AgentTurnWatch {
            ticket,
            last_update: Instant::now(),
        },
    );
    ticket
}

#[test]
fn compaction_completion_commits_the_queued_peer_before_its_prompt() {
    let (dir, store, _) = peer_scratch();
    let mut controller = Controller::load(
        Some(store.clone()),
        Arc::new(|_| Err(LaunchError::MissingCommand)),
    );
    let sender = controller.create_thread(AgentId::Codex, dir.path());
    let recipient = controller.create_thread(AgentId::OpenCode, dir.path());
    let segment = bound_segment(&mut controller, recipient);
    let commands = attach_worker(&mut controller, segment);
    let ticket = start_compaction_for_test(&mut controller, recipient);
    let queued = admit_peer(
        &mut controller,
        sender,
        recipient,
        "peer-compact",
        "after compact",
    )
    .expect("peer queues behind the compaction");
    assert_eq!(queued.status, "queued");

    assert!(controller.finish_prompt(segment, ticket, Ok(StopReason::EndTurn)));

    assert_eq!(adapter_commands(&commands), ["prompt:after compact"]);
    assert_eq!(
        peer_receipts(&controller, sender, "peer-compact"),
        [PeerStatus::Delivered]
    );
    let saved = store.load().expect("saved state");
    let saved_sender = saved
        .threads
        .iter()
        .find(|thread| thread.id == sender)
        .expect("saved sender");
    assert!(
        saved_sender
            .messages
            .iter()
            .filter_map(|message| message.peer.as_ref())
            .any(|peer| peer.id == "peer-compact" && peer.status == PeerStatus::Delivered),
        "the delivered receipt must be durable before the prompt is sent"
    );
    controller.shutdown();
}

#[test]
fn compaction_completion_holds_the_peer_when_its_commit_fails() {
    let (dir, store, state_dir) = peer_scratch();
    let mut controller =
        Controller::load(Some(store), Arc::new(|_| Err(LaunchError::MissingCommand)));
    let sender = controller.create_thread(AgentId::Codex, dir.path());
    let recipient = controller.create_thread(AgentId::OpenCode, dir.path());
    let segment = bound_segment(&mut controller, recipient);
    let commands = attach_worker(&mut controller, segment);
    let ticket = start_compaction_for_test(&mut controller, recipient);
    admit_peer(
        &mut controller,
        sender,
        recipient,
        "peer-compact",
        "after compact",
    )
    .expect("peer queues behind the compaction");

    break_store(&state_dir);
    assert!(controller.finish_prompt(segment, ticket, Ok(StopReason::EndTurn)));

    assert!(
        adapter_commands(&commands).is_empty(),
        "a failed commit must not send the peer prompt"
    );
    let thread = controller.thread(recipient).expect("recipient");
    assert_eq!(thread.status, ThreadStatus::Idle);
    assert!(
        thread.dispatch_paused,
        "the held queue waits for an explicit resume"
    );
    assert_eq!(thread.queue.len(), 1, "the peer stays queued");
    assert!(!recipient_has_peer_prompt(
        &controller,
        recipient,
        "peer-compact"
    ));
    assert_eq!(
        peer_receipts(&controller, sender, "peer-compact"),
        [PeerStatus::Queued]
    );
    assert!(
        thread
            .messages
            .iter()
            .any(|message| message.kind == MessageKind::Compacted),
        "the completed compaction stays in the transcript"
    );
    controller.shutdown();
}

#[test]
fn peer_admission_leaves_an_adapter_turn_and_permission_intact_until_retry_succeeds() {
    let (dir, store, state_dir) = peer_scratch();
    let mut controller =
        Controller::load(Some(store), Arc::new(|_| Err(LaunchError::MissingCommand)));
    let sender = controller.create_thread(AgentId::Codex, dir.path());
    let recipient = controller.create_thread(AgentId::OpenCode, dir.path());
    let segment = bound_segment(&mut controller, recipient);
    let commands = attach_worker(&mut controller, segment);
    let ticket = start_agent_turn_for_test(&mut controller, recipient, segment);
    let permission_tx = controller.workers[&segment].tx.clone();
    controller.permissions.push(PendingPermission {
        view: PermissionView {
            id: PermissionId(7),
            thread: recipient,
            title: "Write fixture file".into(),
            options: vec!["Allow once".into(), "Reject".into()],
            request_id: None,
        },
        segment,
        ticket,
        option_ids: vec!["allow-once".into(), "reject".into()],
        local_id: 7,
        request_id: None,
        tx: permission_tx,
    });
    let active_turn = |controller: &Controller| {
        controller
            .chat
            .thread(recipient)
            .and_then(Thread::active_turn)
            .map(|active| active.ticket(recipient))
    };

    break_store(&state_dir);
    let failed = admit_peer(&mut controller, sender, recipient, "peer-hold", "later");
    assert!(
        matches!(failed, Err(SendRejection::StoreFailed(_))),
        "{failed:?}"
    );
    assert_eq!(active_turn(&controller), Some(ticket));
    assert!(controller.permission_for(recipient).is_some());
    assert!(
        controller
            .chat
            .thread(recipient)
            .expect("recipient")
            .queue
            .is_empty()
    );
    assert!(peer_receipts(&controller, sender, "peer-hold").is_empty());

    heal_store(&state_dir);
    let queued = admit_peer(&mut controller, sender, recipient, "peer-hold", "later")
        .expect("retry admits the peer");
    assert_eq!(queued.status, "queued");
    assert_eq!(active_turn(&controller), Some(ticket));
    assert!(controller.permission_for(recipient).is_some());
    assert_eq!(
        controller
            .chat
            .thread(recipient)
            .expect("recipient")
            .queue
            .len(),
        1
    );
    assert_eq!(
        peer_receipts(&controller, sender, "peer-hold"),
        [PeerStatus::Queued]
    );
    assert!(
        adapter_commands(&commands).is_empty(),
        "the peer waits behind the turn"
    );

    assert!(controller.resolve_permission(PermissionId(7), Some(0)));
    assert_eq!(adapter_commands(&commands), ["permission:7"]);
    assert_eq!(active_turn(&controller), Some(ticket));

    assert!(controller.finish_prompt(segment, ticket, Ok(StopReason::EndTurn)));
    assert_eq!(adapter_commands(&commands), ["prompt:later"]);
    assert_eq!(
        peer_receipts(&controller, sender, "peer-hold"),
        [PeerStatus::Delivered]
    );
    assert!(
        controller
            .chat
            .thread(recipient)
            .expect("recipient")
            .queue
            .is_empty()
    );
    controller.shutdown();
}

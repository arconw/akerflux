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

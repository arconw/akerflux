//! Headless checks for chat transitions and the versioned local store.

use akerflux::agents::AgentId;
use akerflux::domain::{
    Branch, ChatState, ContextHandoff, FinishOutcome, FinishedTurn, HistoryEntry, MessageKind,
    SendNowOutcome, SendOutcome, StopOutcome, StoppedBy, Subagent, ThreadStatus, ToolStatus,
    ToolUpdate, TurnEffect, TurnOutcome, TurnTicket,
};
use akerflux::store::{
    AgentSetting, AgentSettings, CURRENT_VERSION, DEFAULT_MAX_SUBAGENTS, PersistedState, Store,
    StoreError, UiSettings,
};
use serde_json::Value;
use std::fs;

fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("akerflux-domain-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("temporary test directory")
}

fn started(outcome: SendOutcome) -> TurnTicket {
    match outcome {
        SendOutcome::Started(TurnEffect::Start { ticket, .. }) => ticket,
        other => panic!("expected a started turn, got {other:?}"),
    }
}

fn queued(outcome: SendOutcome) -> akerflux::domain::QueueEntryId {
    match outcome {
        SendOutcome::Queued(id) => id,
        other => panic!("expected a queued entry, got {other:?}"),
    }
}

fn applied(outcome: Option<FinishOutcome>) -> FinishedTurn {
    match outcome.expect("known thread") {
        FinishOutcome::Applied(finished) => finished,
        FinishOutcome::Stale => panic!("turn was unexpectedly stale"),
    }
}

fn start_effect(effect: Option<TurnEffect>) -> (TurnTicket, String) {
    match effect.expect("expected a follow-up turn") {
        TurnEffect::Start { ticket, text } => (ticket, text),
        other => panic!("expected a start effect, got {other:?}"),
    }
}

fn cancel_ticket(effect: TurnEffect) -> TurnTicket {
    match effect {
        TurnEffect::Cancel { ticket } => ticket,
        other => panic!("expected a cancel effect, got {other:?}"),
    }
}

fn queue_texts(chat: &ChatState, thread: akerflux::domain::ThreadId) -> Vec<String> {
    chat.thread(thread)
        .expect("known thread")
        .queue
        .iter()
        .map(|entry| entry.text.clone())
        .collect()
}

#[test]
fn queue_edits_preserve_position_and_send_now_starts_after_resolution() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Queue", directory.path(), AgentId::OpenCode);

    let first = started(chat.send(thread, "start").expect("thread"));
    let early = queued(chat.send(thread, "a").expect("thread"));
    let edited = queued(chat.send(thread, "b").expect("thread"));
    let priority = queued(chat.send(thread, "c").expect("thread"));

    assert!(chat.edit_queue(thread, edited, "b edited"));
    assert_eq!(queue_texts(&chat, thread), ["a", "b edited", "c"]);
    assert_eq!(chat.remove_queue(thread, early).expect("queued").text, "a");
    assert_eq!(queue_texts(&chat, thread), ["b edited", "c"]);

    let send_now = chat.send_now(thread, priority).expect("thread");
    let SendNowOutcome::Cancelling(effect) = send_now else {
        panic!("send now should cancel the active turn, got {send_now:?}");
    };
    assert_eq!(cancel_ticket(effect), first);
    assert_eq!(queue_texts(&chat, thread), ["c", "b edited"]);
    assert_eq!(
        chat.thread(thread).expect("thread").pending_send_now,
        Some(priority)
    );
    assert_eq!(
        chat.thread(thread).expect("thread").status,
        ThreadStatus::Cancelling
    );

    let finished = applied(chat.finish_turn(thread, first, TurnOutcome::Cancelled));
    assert_eq!(finished.turn.outcome, TurnOutcome::Cancelled);
    let (next_ticket, next_text) = start_effect(finished.next);
    assert_eq!(next_text, "c");
    assert_ne!(next_ticket.turn, first.turn);
    assert_eq!(queue_texts(&chat, thread), ["b edited"]);
    assert_eq!(
        chat.thread(thread)
            .expect("thread")
            .messages
            .last()
            .expect("prompt")
            .text,
        "c"
    );

    let finished = applied(chat.finish_turn(thread, next_ticket, TurnOutcome::Completed));
    let (_, next_text) = start_effect(finished.next);
    assert_eq!(next_text, "b edited");
    assert!(queue_texts(&chat, thread).is_empty());
}

#[test]
fn steering_waits_for_confirmed_injection_and_blocks_regular_dispatch() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Steer", directory.path(), AgentId::Codex);
    let ticket = started(chat.send(thread, "start").expect("thread"));
    let entry = queued(chat.send(thread, "follow up").expect("thread"));

    let request = chat
        .begin_steer(thread, entry, "session-1".into())
        .expect("steer begins");
    assert_eq!(request.ticket, ticket);
    assert_eq!(request.text, "follow up");

    let finished = applied(chat.finish_turn(thread, ticket, TurnOutcome::Completed));
    assert!(
        finished.next.is_none(),
        "an in-flight steer blocks regular prompt dispatch"
    );
    assert!(
        !chat
            .thread_mut(thread)
            .expect("thread")
            .clear_steer_unconsumed(entry, ticket, "wrong-session")
    );

    let message_id = {
        let ChatState { threads, ids, .. } = &mut chat;
        let thread_state = threads
            .iter_mut()
            .find(|candidate| candidate.id == thread)
            .unwrap();
        thread_state
            .confirm_steer(ids, entry, ticket, "session-1")
            .expect("confirmed injection")
    };
    let thread_state = chat.thread(thread).expect("thread");
    let injected = thread_state
        .messages
        .iter()
        .find(|message| message.id == message_id)
        .expect("message");
    assert_eq!(injected.kind, MessageKind::User);
    assert_eq!(injected.text, "follow up");
    assert_eq!(injected.turn, Some(ticket.turn));
    assert!(thread_state.queue.is_empty());

    let mut chat = ChatState::new();
    let thread = chat.create_thread("Restore", directory.path(), AgentId::Codex);
    let _ticket = started(chat.send(thread, "start").expect("thread"));
    let entry = queued(chat.send(thread, "pending steer").expect("thread"));
    chat.begin_steer(thread, entry, "session-2".into())
        .expect("steer begins");
    chat.thread_mut(thread).unwrap().restore_interrupted();
    let thread_state = chat.thread(thread).expect("thread");
    assert!(thread_state.queue[0].steer.is_none());
    assert!(thread_state.queue[0].steer_error.is_some());
    assert!(thread_state.dispatch_paused);
    assert!(chat.validate().is_ok());
}

#[test]
fn stop_pauses_automatic_dispatch_until_send_now() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let parent = chat.create_thread("Parent", directory.path(), AgentId::OpenCode);
    let thread = chat.create_thread("Stop", directory.path(), AgentId::Codex);
    chat.thread_mut(thread).expect("thread").subagent = Some(Subagent {
        parent,
        model: None,
        effort: None,
        stopped_by: None,
    });

    let first = started(chat.send(thread, "start").expect("thread"));
    let queued_entry = queued(chat.send(thread, "later").expect("thread"));

    let stop = chat.stop(thread).expect("thread");
    let StopOutcome::Cancel(effect) = stop else {
        panic!("stop should cancel the active turn, got {stop:?}");
    };
    assert_eq!(cancel_ticket(effect), first);
    assert_eq!(
        chat.stop(thread).expect("thread"),
        StopOutcome::AlreadyCancelling
    );

    let finished = applied(chat.finish_turn(thread, first, TurnOutcome::Cancelled));
    assert!(finished.next.is_none(), "stop must not dispatch the queue");
    let stopped = chat.thread(thread).expect("thread");
    assert_eq!(stopped.status, ThreadStatus::Idle);
    assert!(stopped.dispatch_paused);
    assert_eq!(queue_texts(&chat, thread), ["later"]);

    let send_now = chat.send_now(thread, queued_entry).expect("thread");
    let SendNowOutcome::Started(effect) = send_now else {
        panic!("idle send now should start immediately, got {send_now:?}");
    };
    assert_eq!(start_effect(Some(effect)).1, "later");
    let resumed = chat.thread(thread).expect("thread");
    assert!(!resumed.dispatch_paused);
    assert!(resumed.queue.is_empty());
    assert_eq!(resumed.status, ThreadStatus::Running);
}

#[test]
fn repeated_stop_preserves_pending_user_handoff_and_paused_backlog() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Parent", directory.path(), AgentId::OpenCode);

    let active = started(chat.send(thread, "active").expect("thread"));
    let first = queued(chat.send(thread, "first queued").expect("thread"));
    queued(chat.send(thread, "second queued").expect("thread"));
    let StopOutcome::Cancel(_) = chat.stop(thread).expect("thread") else {
        panic!("stop should cancel the active turn");
    };

    // The controller pauses a parent with children after Stop, while retaining
    // the first queued user prompt as the one-shot handoff on cancellation.
    chat.thread_mut(thread).expect("thread").dispatch_paused = true;
    assert_eq!(
        chat.stop(thread).expect("thread"),
        StopOutcome::AlreadyCancelling
    );
    let cancelling = chat.thread(thread).expect("thread");
    assert!(cancelling.dispatch_paused);
    assert_eq!(cancelling.pending_send_now, Some(first));
    assert_eq!(
        queue_texts(&chat, thread),
        ["first queued", "second queued"]
    );

    let settled = applied(chat.finish_turn(thread, active, TurnOutcome::Cancelled));
    let (first_ticket, first_text) = start_effect(settled.next);
    assert_eq!(first_text, "first queued");
    assert_eq!(queue_texts(&chat, thread), ["second queued"]);
    assert!(chat.thread(thread).expect("thread").dispatch_paused);

    let first_finished = applied(chat.finish_turn(thread, first_ticket, TurnOutcome::Completed));
    assert!(first_finished.next.is_none());
    assert_eq!(queue_texts(&chat, thread), ["second queued"]);

    let _resumed = started(chat.send(thread, "explicit send").expect("thread"));
    assert_eq!(
        chat.thread(thread)
            .expect("thread")
            .messages
            .last()
            .expect("resumed prompt")
            .text,
        "second queued"
    );
    assert_eq!(queue_texts(&chat, thread), ["explicit send"]);
}

#[test]
fn sending_after_a_stop_with_no_pending_work_restarts_queue_dispatch() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Stop", directory.path(), AgentId::Codex);
    let first = started(chat.send(thread, "start").expect("thread"));
    chat.stop(thread);
    let stopped = applied(chat.finish_turn(thread, first, TurnOutcome::Cancelled));
    assert!(stopped.next.is_none());

    let next = started(chat.send(thread, "restart").expect("thread"));
    queued(chat.send(thread, "queued after restart").expect("thread"));
    let finished = applied(chat.finish_turn(thread, next, TurnOutcome::Completed));
    assert_eq!(start_effect(finished.next).1, "queued after restart");
}

#[test]
fn explicit_send_drains_older_queue_after_a_paused_turn() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Stop", directory.path(), AgentId::Codex);

    let active = started(chat.send(thread, "active").expect("thread"));
    queued(chat.send(thread, "first queued").expect("thread"));
    queued(chat.send(thread, "second queued").expect("thread"));
    let StopOutcome::Cancel(_) = chat.stop(thread).expect("thread") else {
        panic!("stop should cancel the active turn");
    };
    // The controller pauses parents that own children, while preserving the
    // standalone queued-message steering selected by Stop.
    chat.thread_mut(thread).expect("thread").dispatch_paused = true;

    let first = applied(chat.finish_turn(thread, active, TurnOutcome::Cancelled));
    let (first_ticket, first_text) = start_effect(first.next);
    assert_eq!(first_text, "first queued");
    let second = applied(chat.finish_turn(thread, first_ticket, TurnOutcome::Completed));
    assert!(second.next.is_none());
    assert_eq!(queue_texts(&chat, thread), ["second queued"]);
    assert!(chat.thread(thread).expect("thread").dispatch_paused);

    let resumed = started(chat.send(thread, "explicit send").expect("thread"));
    assert_eq!(
        chat.thread(thread)
            .expect("thread")
            .messages
            .last()
            .expect("active prompt")
            .text,
        "second queued"
    );
    assert_eq!(queue_texts(&chat, thread), ["explicit send"]);
    assert!(!chat.thread(thread).expect("thread").dispatch_paused);

    let third = applied(chat.finish_turn(thread, resumed, TurnOutcome::Completed));
    let (third_ticket, third_text) = start_effect(third.next);
    assert_eq!(third_text, "explicit send");
    let final_turn = applied(chat.finish_turn(thread, third_ticket, TurnOutcome::Completed));
    assert!(final_turn.next.is_none());
    assert!(queue_texts(&chat, thread).is_empty());
    assert_eq!(
        chat.thread(thread).expect("thread").status,
        ThreadStatus::Idle
    );
}

#[test]
fn send_while_active_does_not_resume_a_paused_queue() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Stop", directory.path(), AgentId::Codex);

    let active = started(chat.send(thread, "active").expect("thread"));
    queued(chat.send(thread, "older queued").expect("thread"));
    chat.thread_mut(thread).expect("thread").dispatch_paused = true;

    queued(chat.send(thread, "send while active").expect("thread"));
    let paused = chat.thread(thread).expect("thread");
    assert!(paused.dispatch_paused);
    assert_eq!(
        queue_texts(&chat, thread),
        ["older queued", "send while active"]
    );

    let finished = applied(chat.finish_turn(thread, active, TurnOutcome::Completed));
    assert!(finished.next.is_none());
    assert!(chat.thread(thread).expect("thread").dispatch_paused);
    assert_eq!(
        queue_texts(&chat, thread),
        ["older queued", "send while active"]
    );

    let resumed = started(chat.send(thread, "resume while idle").expect("thread"));
    assert_eq!(
        chat.thread(thread)
            .expect("thread")
            .messages
            .last()
            .expect("resumed prompt")
            .text,
        "older queued"
    );
    assert!(!chat.thread(thread).expect("thread").dispatch_paused);
    assert_eq!(
        queue_texts(&chat, thread),
        ["send while active", "resume while idle"]
    );

    let next = applied(chat.finish_turn(thread, resumed, TurnOutcome::Completed));
    let (next_ticket, next_text) = start_effect(next.next);
    assert_eq!(next_text, "send while active");
    let final_queued = applied(chat.finish_turn(thread, next_ticket, TurnOutcome::Completed));
    let (last_ticket, last_text) = start_effect(final_queued.next);
    assert_eq!(last_text, "resume while idle");
    assert!(
        applied(chat.finish_turn(thread, last_ticket, TurnOutcome::Completed))
            .next
            .is_none()
    );
}

#[test]
fn send_now_starts_after_failure_but_queued_work_stays_paused() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Failure", directory.path(), AgentId::OpenCode);

    let first = started(chat.send(thread, "start").expect("thread"));
    let _waiting = queued(chat.send(thread, "waiting").expect("thread"));
    let priority = queued(chat.send(thread, "priority").expect("thread"));

    let send_now = chat.send_now(thread, priority).expect("thread");
    assert!(matches!(send_now, SendNowOutcome::Cancelling(_)));

    let finished = applied(chat.finish_turn(thread, first, TurnOutcome::Failed));
    let (failed_over, text) = start_effect(finished.next);
    assert_eq!(text, "priority");
    let failed = chat.thread(thread).expect("thread");
    assert!(
        failed.dispatch_paused,
        "a failed turn pauses automatic dispatch"
    );
    assert_eq!(queue_texts(&chat, thread), ["waiting"]);

    let finished = applied(chat.finish_turn(thread, failed_over, TurnOutcome::Completed));
    assert!(
        finished.next.is_none(),
        "automatic dispatch stays paused after a failure"
    );
    assert_eq!(queue_texts(&chat, thread), ["waiting"]);
}

#[test]
fn send_now_starts_when_the_active_connection_drops() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Disconnect", directory.path(), AgentId::OpenCode);

    let active = started(chat.send(thread, "running").expect("thread"));
    let priority = queued(chat.send(thread, "priority").expect("thread"));
    let send_now = chat.send_now(thread, priority).expect("thread");
    assert!(matches!(send_now, SendNowOutcome::Cancelling(_)));

    let finished = applied(chat.disconnect(thread, active));
    assert_eq!(finished.turn.outcome, TurnOutcome::Interrupted);
    let (next, text) = start_effect(finished.next);
    assert_eq!(text, "priority");
    let recovered = chat.thread(thread).expect("thread");
    assert_eq!(recovered.active_ticket(), Some(next));
    assert!(recovered.dispatch_paused);
}

#[test]
fn stale_turn_tickets_are_rejected() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Fence", directory.path(), AgentId::OpenCode);

    let first = started(chat.send(thread, "one").expect("thread"));
    let finished = applied(chat.finish_turn(thread, first, TurnOutcome::Completed));
    assert_eq!(finished.turn.outcome, TurnOutcome::Completed);
    assert_eq!(
        chat.finish_turn(thread, first, TurnOutcome::Completed),
        Some(FinishOutcome::Stale)
    );

    let second = started(chat.send(thread, "two").expect("thread"));
    assert_eq!(
        chat.finish_turn(thread, first, TurnOutcome::Cancelled),
        Some(FinishOutcome::Stale)
    );
    let current = chat.thread(thread).expect("thread");
    assert_eq!(current.active_ticket(), Some(second));
    assert_eq!(current.status, ThreadStatus::Running);
}

#[test]
fn generation_advance_interrupts_and_fences_the_active_turn() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread_id = chat.create_thread("Generation", directory.path(), AgentId::OpenCode);
    let active = started(chat.send(thread_id, "running").expect("thread"));
    let _waiting = queued(chat.send(thread_id, "waiting").expect("thread"));
    let priority = queued(chat.send(thread_id, "priority").expect("thread"));
    assert!(matches!(
        chat.send_now(thread_id, priority).expect("thread"),
        SendNowOutcome::Cancelling(_)
    ));

    let thread = chat.thread_mut(thread_id).expect("thread");
    let segment = thread.active_segment.expect("segment");
    let settled = thread
        .advance_segment_generation(segment)
        .expect("the active turn belongs to the advanced segment");
    assert_eq!(settled.id, active.turn);
    assert_eq!(settled.segment, active.segment);
    assert_eq!(settled.generation, active.generation);
    assert_eq!(settled.outcome, TurnOutcome::Interrupted);
    assert_eq!(thread.segment(segment).expect("segment").generation, 2);
    assert_eq!(thread.active_ticket(), None);
    assert!(!thread.is_current(active));
    assert_eq!(thread.status, ThreadStatus::Idle);
    assert!(thread.dispatch_paused, "interrupted work pauses dispatch");
    assert_eq!(thread.pending_send_now, None);
    assert_eq!(
        thread
            .queue
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["priority", "waiting"]
    );

    assert_eq!(
        chat.finish_turn(thread_id, active, TurnOutcome::Completed),
        Some(FinishOutcome::Stale),
        "the old generation's ticket must no longer match"
    );
    assert_eq!(
        chat.thread(thread_id)
            .expect("thread")
            .completed_turns
            .last()
            .expect("anchor")
            .outcome,
        TurnOutcome::Interrupted,
        "the interrupted turn stays recoverable as an anchor"
    );
}

#[test]
fn advancing_another_segment_keeps_the_active_turn() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread_id = chat.create_thread("Generation", directory.path(), AgentId::OpenCode);
    let active = started(chat.send(thread_id, "running").expect("thread"));

    let ChatState { threads, ids, .. } = &mut chat;
    let thread = threads
        .iter_mut()
        .find(|thread| thread.id == thread_id)
        .expect("thread");
    let next = thread.add_segment(ids, AgentId::Codex);
    assert_eq!(thread.advance_segment_generation(next), None);
    assert_eq!(thread.active_ticket(), Some(active));
    assert!(thread.is_current(active));
    assert_eq!(thread.status, ThreadStatus::Running);
}

#[test]
fn selection_survives_row_removal_by_stable_id() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let first = chat.create_thread("First", directory.path(), AgentId::OpenCode);
    let second = chat.create_thread("Second", directory.path(), AgentId::Codex);
    let third = chat.create_thread("Third", directory.path(), AgentId::OpenCode);

    assert_eq!(
        chat.threads
            .iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>(),
        [third, second, first]
    );
    assert!(chat.select(second));
    assert_eq!(chat.selected().map(|thread| thread.id), Some(second));

    let removed = chat.remove_thread(third).expect("row");
    assert_eq!(removed.id, third);
    assert_eq!(chat.selected().map(|thread| thread.id), Some(second));

    let removed = chat.remove_thread(second).expect("row");
    assert_eq!(removed.id, second);
    assert_eq!(
        chat.selected().map(|thread| thread.id),
        Some(first),
        "selection moves to the next row after deleting the selected one"
    );

    chat.remove_thread(first).expect("row");
    assert_eq!(chat.selection, None);
    assert!(!chat.select(third));
}

#[test]
fn store_round_trips_threads_selection_settings_and_queue() {
    let directory = temp_dir();
    let store = Store::new(directory.path().join("akerflux/state.json"));
    let mut chat = ChatState::new();
    let workspace = directory.path().join("workspace");
    let first = chat.create_thread("First", &workspace, AgentId::OpenCode);
    let second = chat.create_thread("Second", &workspace, AgentId::Codex);
    chat.thread_mut(first).expect("first thread").subagent = Some(Subagent {
        parent: second,
        model: None,
        effort: None,
        stopped_by: None,
    });
    assert!(chat.select(second));

    let active = started(chat.send(first, "hello").expect("thread"));
    let waiting = queued(chat.send(first, "later").expect("thread"));
    assert!(chat.edit_queue(first, waiting, "later, edited"));
    let stop = chat.stop(first).expect("thread");
    assert!(matches!(stop, StopOutcome::Cancel(_)));
    // A second stop while cancelling keeps the queued message.
    chat.stop(first);
    let finished = applied(chat.finish_turn(first, active, TurnOutcome::Cancelled));
    assert!(finished.next.is_none());

    {
        let thread = chat.thread_mut(first).expect("thread");
        let segment = thread.active_segment.expect("segment");
        assert!(thread.bind_session(segment, "opaque-session-id"));
        thread.branch = Branch {
            parent: Some(second),
            anchor: Some(active.turn),
        };
        thread.handoff = Some(ContextHandoff::pending(second, Some(active.turn)));
    }

    let agents = AgentSettings {
        agents: vec![AgentSetting {
            id: "opencode".into(),
            enabled: true,
            command: "/usr/bin/opencode".into(),
            args: "acp".into(),
            env: "OPENCODE_CONFIG=/tmp/project".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let ui = UiSettings {
        scale_percent: 125,
        theme: "dark".into(),
        sidebar_width: 300.0,
        ..UiSettings::default()
    };
    let saved = PersistedState::from_chat(&chat, agents.clone(), ui.clone());
    store.save(&saved).expect("save");

    let entries: Vec<String> = fs::read_dir(store.path().parent().expect("parent"))
        .expect("read directory")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into())
        .collect();
    assert_eq!(
        entries,
        ["state.json"],
        "atomic save leaves no temporary file"
    );

    let loaded = store.load().expect("load");
    assert_eq!(loaded.version, CURRENT_VERSION);
    assert_eq!(loaded.threads, chat.threads);
    assert_eq!(loaded.selection, Some(second));
    assert_eq!(loaded.agents, agents);
    assert_eq!(loaded.ui, ui);
}

#[test]
fn interrupted_restore_keeps_pending_work_without_dispatching() {
    let directory = temp_dir();
    let store = Store::new(directory.path().join("state.json"));
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Restore", directory.path(), AgentId::OpenCode);

    let active = started(chat.send(thread, "running").expect("thread"));
    let _waiting = queued(chat.send(thread, "waiting").expect("thread"));
    let priority = queued(chat.send(thread, "priority").expect("thread"));
    let send_now = chat.send_now(thread, priority).expect("thread");
    assert!(matches!(send_now, SendNowOutcome::Cancelling(_)));

    let saved = PersistedState::from_chat(&chat, AgentSettings::default(), UiSettings::default());
    store.save(&saved).expect("save");

    let mut restored = store.load().expect("load").into_chat();
    let recovered = restored.thread(thread).expect("thread");
    assert_eq!(recovered.status, ThreadStatus::Idle);
    assert_eq!(recovered.active_ticket(), None);
    assert!(recovered.dispatch_paused, "startup must not send");
    assert_eq!(recovered.pending_send_now, None);
    assert_eq!(
        recovered
            .queue
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["priority", "waiting"]
    );
    assert_eq!(
        recovered.completed_turns.last().expect("anchor").outcome,
        TurnOutcome::Interrupted
    );

    assert_eq!(
        restored.finish_turn(thread, active, TurnOutcome::Completed),
        Some(FinishOutcome::Stale),
        "the interrupted ticket must not match the restored thread"
    );
    let recovered = restored.thread(thread).expect("thread");
    assert_eq!(recovered.queue.len(), 2);
    assert_eq!(recovered.completed_turns.len(), 1);
}

#[test]
fn legacy_subagent_lock_is_ignored_and_parent_attribution_loads_as_agent() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let parent = chat.create_thread("Parent", directory.path(), AgentId::OpenCode);
    let child = chat.create_thread("Child", directory.path(), AgentId::Codex);
    chat.thread_mut(child).expect("child").subagent = Some(Subagent {
        parent,
        model: None,
        effort: None,
        stopped_by: None,
    });
    let mut legacy = serde_json::to_value(PersistedState::from_chat(
        &chat,
        AgentSettings::default(),
        UiSettings::default(),
    ))
    .expect("serialize state");
    let saved_child = legacy["threads"]
        .as_array_mut()
        .expect("threads")
        .iter_mut()
        .find(|thread| thread["id"] == child.get())
        .expect("child row");
    saved_child["subagent"]["stopped"] = serde_json::json!(true);
    saved_child["subagent"]["stopped_by"] = serde_json::json!("parent");

    let restored = serde_json::from_value::<PersistedState>(legacy)
        .expect("restore state with legacy lock")
        .into_chat();
    let subagent = restored
        .thread(child)
        .and_then(|thread| thread.subagent.as_ref())
        .expect("restored child");
    assert_eq!(subagent.stopped_by, Some(StoppedBy::Agent));
    let saved = serde_json::to_value(subagent).expect("serialize subagent");
    assert_eq!(saved["stopped_by"], "agent");
    assert!(saved.get("stopped").is_none());
}

#[test]
fn missing_store_is_empty_and_migrates_the_prototype_scale() {
    let directory = temp_dir();
    let config = directory.path().join("akerflux");
    fs::create_dir_all(&config).expect("config directory");
    fs::write(config.join("ui-scale"), "125\n").expect("legacy scale");
    let path = config.join("state.json");
    let store = Store::new(&path);

    let state = store.load().expect("missing store");
    assert_eq!(state.version, CURRENT_VERSION);
    assert!(state.threads.is_empty());
    assert_eq!(state.selection, None);
    assert_eq!(state.ui.scale_percent, 125);
    assert!(!path.exists(), "loading must not create a store");

    fs::write(config.join("ui-scale"), "77\n").expect("invalid legacy scale");
    assert_eq!(store.load().expect("missing store").ui.scale_percent, 100);

    fs::write(config.join("ui-scale"), "150\n").expect("legacy scale");
    assert_eq!(store.load().expect("missing store").ui.scale_percent, 150);
}

#[test]
fn unreadable_and_invalid_stores_are_recoverable_errors() {
    let directory = temp_dir();
    let path = directory.path().join("state.json");
    let store = Store::new(&path);

    fs::write(&path, b"{not json").expect("write garbage");
    let before = fs::read(&path).expect("read garbage");
    assert!(matches!(store.load(), Err(StoreError::Unreadable { .. })));
    let (empty, error) = store.load_recovering();
    assert!(error.is_some());
    assert!(empty.threads.is_empty());
    assert_eq!(
        fs::read(&path).expect("read garbage"),
        before,
        "failed load must not rewrite the file"
    );

    fs::write(&path, br#"{"version":99,"threads":[],"selection":null}"#).expect("write future");
    assert!(matches!(
        store.load(),
        Err(StoreError::UnsupportedVersion {
            version: 99,
            supported: CURRENT_VERSION,
            ..
        })
    ));

    fs::write(&path, br#"{"version":1,"threads":"wrong"}"#).expect("write invalid schema");
    assert!(matches!(store.load(), Err(StoreError::Invalid { .. })));

    let mut chat = ChatState::new();
    chat.create_thread("One", directory.path(), AgentId::OpenCode);
    chat.create_thread("Two", directory.path(), AgentId::Codex);
    let valid = PersistedState::from_chat(&chat, AgentSettings::default(), UiSettings::default());
    store.save(&valid).expect("save valid state");

    let mut invalid = valid.clone();
    invalid.ui.scale_percent = 77;
    assert!(matches!(
        store.save(&invalid),
        Err(StoreError::Invalid { .. })
    ));
    assert_eq!(
        store.load().expect("previous store survives"),
        valid,
        "a failed save must not replace the last valid store"
    );

    let mut value: Value =
        serde_json::from_slice(&fs::read(&path).expect("read valid")).expect("parse valid");
    value["selection"] = 999.into();
    fs::write(&path, serde_json::to_vec(&value).expect("encode invalid")).expect("write invalid");
    let error = store.load().expect_err("invalid selection must fail");
    assert!(
        matches!(&error, StoreError::Invalid { message, .. } if message.contains("selection")),
        "{error}"
    );
}

#[test]
fn zero_active_turn_id_is_rejected_before_restore() {
    let directory = temp_dir();
    let path = directory.path().join("state.json");
    let store = Store::new(&path);
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Zero", directory.path(), AgentId::OpenCode);
    let _active = started(chat.send(thread, "running").expect("thread"));

    let saved = PersistedState::from_chat(&chat, AgentSettings::default(), UiSettings::default());
    store.save(&saved).expect("save");

    let mut value: Value =
        serde_json::from_slice(&fs::read(&path).expect("read valid")).expect("parse valid");
    value["threads"][0]["active_turn"]["id"] = 0.into();
    fs::write(&path, serde_json::to_vec(&value).expect("encode invalid")).expect("write invalid");

    let error = store.load().expect_err("zero active turn id must fail");
    assert!(
        matches!(&error, StoreError::Invalid { message, .. } if message.contains("active turn")),
        "{error}"
    );
}

#[test]
fn ui_settings_restore_panels_theme_fonts_and_expansion() {
    let directory = temp_dir();
    let store = Store::new(directory.path().join("state.json"));
    let ui = UiSettings {
        default_agent: Some(AgentId::Codex),
        scale_percent: 125,
        theme: "ember".into(),
        sidebar_width: 311.0,
        collapsed_thread_groups: ["folder:/project".to_owned()].into(),
        thread_list: akerflux::store::ThreadListSettings {
            group_by: akerflux::store::ThreadGroupBy::Folder,
            sort_by: akerflux::store::ThreadSortBy::ChatName,
            ascending: true,
        },
        right_visible: false,
        right_tab: 0,
        right_tab_version: UiSettings::CURRENT_RIGHT_TAB_VERSION,
        right_width: 377.0,
        git_manager_enabled: true,
        chat_font_size: 12.0,
        input_font_size: 15.0,
        agent_font_size: 16.0,
        user_font_size: 17.0,
        text_spacing_percent: 135,
        thinking_expanded: true,
        tool_expanded: true,
        thinking_lines: 5,
        tool_lines: 7,
    };
    assert_eq!(ui.theme_index(), 2);
    assert_eq!(UiSettings::theme_name(2), "ember");
    assert_eq!(UiSettings::theme_name(99), "midnight");
    let state = PersistedState::empty(ui.clone());
    store.save(&state).expect("save UI settings");
    assert_eq!(store.load().expect("load UI settings").ui, ui);

    let mut legacy = serde_json::to_value(&ui).expect("serialize UI settings");
    let legacy_object = legacy.as_object_mut().unwrap();
    legacy_object.remove("git_manager_enabled");
    legacy_object.remove("text_spacing_percent");
    legacy_object.remove("right_tab_version");
    legacy_object.insert("right_tab".into(), serde_json::json!(2));
    let loaded: UiSettings = serde_json::from_value(legacy).expect("load older UI settings");
    assert!(!loaded.git_manager_enabled);
    assert_eq!(loaded.text_spacing_percent, 120);
    assert_eq!(loaded.right_tab, 3, "the old terminal tab stays terminal");
    assert_eq!(
        loaded.right_tab_version,
        UiSettings::CURRENT_RIGHT_TAB_VERSION
    );

    let mut old_git_tab = serde_json::to_value(UiSettings::default()).unwrap();
    old_git_tab.as_object_mut().unwrap().remove("right_tab_version");
    old_git_tab["right_tab"] = 1.into();
    old_git_tab["git_manager_enabled"] = true.into();
    let loaded: UiSettings = serde_json::from_value(old_git_tab).unwrap();
    assert_eq!(loaded.right_tab, 1, "the old second tab maps to Git");
    assert!(loaded.git_manager_enabled, "the old switch still loads");
    assert!(!loaded.validate().is_err());

    let mut new_file_diff = serde_json::to_value(UiSettings::default()).unwrap();
    new_file_diff["right_tab"] = 2.into();
    let loaded: UiSettings = serde_json::from_value(new_file_diff).unwrap();
    assert_eq!(loaded.right_tab, 2, "the new File Diff tab stays at index 2");
    let mut invalid_tab = UiSettings::default();
    invalid_tab.right_tab = 3;
    assert!(invalid_tab.validate().is_ok(), "terminal index is valid");
    invalid_tab.right_tab = 4;
    assert!(invalid_tab.validate().is_err());

    let mut invalid = ui;
    invalid.chat_font_size = 0.0;
    assert!(invalid.validate().is_err());
}

#[test]
fn interleaved_replay_chunks_merge_into_one_message() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread_id = chat.create_thread("Replay", directory.path(), AgentId::OpenCode);
    let first = started(chat.send(thread_id, "seed").expect("thread"));
    {
        let ChatState { threads, ids, .. } = &mut chat;
        let thread = threads
            .iter_mut()
            .find(|thread| thread.id == thread_id)
            .expect("thread");
        assert!(
            thread
                .append_stream(ids, first, MessageKind::Agent, Some("answer"), "Hello ")
                .is_some()
        );
        assert!(
            thread
                .apply_tool(
                    ids,
                    first,
                    "tool-a",
                    ToolUpdate {
                        title: Some("Read".into()),
                        status: Some(ToolStatus::Completed),
                        ..ToolUpdate::default()
                    }
                )
                .is_some()
        );
        assert!(
            thread
                .append_stream(ids, first, MessageKind::Agent, Some("answer"), "world")
                .is_some()
        );
    }
    assert_eq!(
        applied(chat.finish_turn(thread_id, first, TurnOutcome::Completed))
            .turn
            .outcome,
        TurnOutcome::Completed
    );
    let _second = started(chat.send(thread_id, "second").expect("thread"));
    let ChatState { threads, ids, .. } = &mut chat;
    let thread = threads
        .iter_mut()
        .find(|thread| thread.id == thread_id)
        .expect("thread");
    let before = thread.messages.len();

    let inserted = thread.insert_history(
        ids,
        vec![
            HistoryEntry::text(MessageKind::User, None, "seed"),
            HistoryEntry::text(MessageKind::Agent, Some("answer".into()), "Hello "),
            HistoryEntry::tool(
                "tool-a",
                ToolUpdate {
                    title: Some("Read".into()),
                    status: Some(ToolStatus::Completed),
                    ..ToolUpdate::default()
                },
            ),
            HistoryEntry::text(MessageKind::Agent, Some("answer".into()), "world"),
        ],
    );

    assert!(
        !inserted,
        "replay that matches the local transcript adds nothing"
    );
    assert_eq!(thread.messages.len(), before);
    assert_eq!(
        thread
            .messages
            .iter()
            .filter(|message| message.kind == MessageKind::Agent)
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["Hello world"],
        "interleaved chunks sharing an adapter message ID merge into one message"
    );
}

#[test]
fn reconnect_advances_generation_and_fences_the_previous_ticket() {
    let directory = temp_dir();
    let mut chat = ChatState::new();
    let thread = chat.create_thread("Reconnect", directory.path(), AgentId::OpenCode);
    let first = started(chat.send(thread, "first").expect("thread"));
    let segment = chat
        .thread(thread)
        .and_then(|thread| thread.active_turn())
        .map(|active| active.segment)
        .expect("active segment");

    let resumed = chat
        .thread_mut(thread)
        .expect("thread")
        .reconnect_active_turn(segment)
        .expect("active reconnect ticket");
    assert!(resumed.generation > first.generation);
    assert_eq!(
        chat.thread(thread).expect("thread").active_ticket(),
        Some(resumed)
    );
    assert_eq!(
        chat.thread(thread).expect("thread").status,
        ThreadStatus::Running
    );
    assert_eq!(
        chat.finish_turn(thread, first, TurnOutcome::Completed),
        Some(FinishOutcome::Stale)
    );

    let finished = applied(chat.finish_turn(thread, resumed, TurnOutcome::Completed));
    assert_eq!(finished.turn.outcome, TurnOutcome::Completed);
    assert_eq!(finished.turn.generation, resumed.generation);
}

#[test]
fn subagent_limit_persists_and_defaults_to_ten() {
    let directory = temp_dir();
    let store = Store::new(directory.path().join("state.json"));
    let mut state = PersistedState::empty(UiSettings::default());
    assert_eq!(state.policy.max_subagents, DEFAULT_MAX_SUBAGENTS);

    state.policy.max_subagents = 3;
    store.save(&state).expect("save subagent limit");
    assert_eq!(
        store
            .load()
            .expect("load subagent limit")
            .policy
            .max_subagents,
        3
    );

    let mut older: Value =
        serde_json::from_slice(&fs::read(store.path()).expect("read saved state"))
            .expect("parse saved state");
    older.as_object_mut().unwrap().remove("policy");
    fs::write(
        store.path(),
        serde_json::to_vec(&older).expect("encode older state"),
    )
    .expect("write older state");
    assert_eq!(
        store.load().expect("load older state").policy.max_subagents,
        DEFAULT_MAX_SUBAGENTS
    );

    state.policy.max_subagents = 0;
    assert!(matches!(
        store.save(&state),
        Err(StoreError::Invalid { .. })
    ));
}

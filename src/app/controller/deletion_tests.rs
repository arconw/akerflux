//! Crash-boundary evidence for recoverable deletion. Each cut stops the
//! production deletion path after a commit boundary. The test then reopens the
//! chat and approval files through the normal load and attach path.

use super::tests::{admit_peer, bound_segment, start_agent_turn_for_test};
use super::threads::{DeleteCut, DeleteOutcome};
use super::*;
use crate::agents::LaunchError;
use crate::api::approvals::{
    ApprovalAttempt, ApprovalAuditEvent, ApprovalEventKind, ApprovalGrant, ApprovalGrantStatus,
    ApprovalStore,
};
use crate::domain::{PeerDirection, PeerStatus};
use crate::store::{AgentSettings, UiSettings};
use serde_json::{Value, json};
use std::fs;

const DELETED_ACTOR: &str = "system:target_deleted";
const PEER_ID: &str = "peer-crash-cut";

fn grant_attempt(owner: ThreadId, capability: &str, target: ThreadId) -> ApprovalAttempt {
    ApprovalAttempt {
        owning_thread: Some(owner),
        requester: "opencode".into(),
        capability: capability.into(),
        target: target.get().to_string(),
        scope: "thread".into(),
        reason: format!("Delete recovery grant for {capability}."),
    }
}

fn seed_grant(approvals: &ApprovalStore, owner: ThreadId, capability: &str, target: ThreadId) {
    let (request, _) = approvals
        .request(grant_attempt(owner, capability, target))
        .expect("request grant");
    let (_, grant) = approvals
        .decide(&request.id, "thread", true, "owner")
        .expect("approve grant");
    assert!(grant.is_some(), "approved grant for {capability}");
}

/// Sender receipts for the admitted peer, as the controller holds them.
fn receipts(controller: &Controller, sender: ThreadId) -> Vec<(PeerStatus, Option<String>)> {
    controller
        .thread(sender)
        .expect("sender")
        .messages
        .iter()
        .filter_map(|message| message.peer.as_ref())
        .filter(|peer| peer.id == PEER_ID && peer.direction == PeerDirection::Outgoing)
        .map(|peer| (peer.status, peer.reason.clone()))
        .collect()
}

fn missing_launch() -> LaunchProvider {
    Arc::new(|_: AgentId| Err(LaunchError::MissingCommand))
}

/// A chat with an affected target and an unaffected sender. The chat store and
/// the approval store live in separate directories, so each can be blocked.
struct DeleteRecovery {
    chat_dir: PathBuf,
    profile_dir: PathBuf,
    store: Store,
    sender: ThreadId,
    target: ThreadId,
}

impl DeleteRecovery {
    /// The standard fixture: two grants on the target and one on the sender.
    fn new(root: &Path) -> Self {
        let case = Self::bare(root);
        let approvals = ApprovalStore::load(case.approvals_path()).expect("approvals");
        seed_grant(&approvals, case.sender, "threads.read", case.target);
        seed_grant(&approvals, case.sender, "threads.send", case.target);
        seed_grant(&approvals, case.sender, "threads.read", case.sender);
        case
    }

    /// The same chats with no approval records yet.
    fn bare(root: &Path) -> Self {
        let chat_dir = root.join("chat");
        let profile_dir = root.join("profile");
        let workspace = root.join("workspace");
        for dir in [&chat_dir, &profile_dir, &workspace] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        let mut chat = ChatState::new();
        let sender = chat.create_thread("Sender", workspace.clone(), AgentId::OpenCode);
        let target = chat.create_thread("Target", workspace, AgentId::Codex);
        let store = Store::new(chat_dir.join("state.json"));
        store
            .save(&PersistedState::from_chat(
                &chat,
                AgentSettings::default(),
                UiSettings::default(),
            ))
            .expect("seed chat");
        Self {
            chat_dir,
            profile_dir,
            store,
            sender,
            target,
        }
    }

    /// The raw grant row for `chat` and `capability`, as the file holds it.
    fn raw_grant(&self, chat: ThreadId, capability: &str) -> Value {
        let target = chat.get().to_string();
        self.raw_approvals()["grants"]
            .as_array()
            .expect("grants")
            .iter()
            .find(|grant| grant["target"] == target.as_str() && grant["capability"] == capability)
            .cloned()
            .expect("grant row")
    }

    fn raw_row(&self, collection: &str, id: &str) -> Value {
        self.raw_approvals()[collection]
            .as_array()
            .expect("collection")
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .expect("row")
    }

    /// Appends two damaged grant rows that point at the target chat. Each is a
    /// copy of `template` with only the pairing broken: one names
    /// `other_request`, which belongs to another chat, and one names no request.
    fn append_damaged_grants(&self, template: &Value, other_request: &str) -> (Value, Value) {
        let mut mismatched = template.clone();
        mismatched["id"] = json!("approval-grant-mismatched");
        mismatched["target"] = json!(self.target.get().to_string());
        mismatched["request_id"] = json!(other_request);
        let mut orphan = mismatched.clone();
        orphan["id"] = json!("approval-grant-orphan");
        orphan["request_id"] = json!("approval-request-missing");
        let mut file = self.raw_approvals();
        let grants = file["grants"].as_array_mut().expect("grants");
        grants.push(mismatched.clone());
        grants.push(orphan.clone());
        fs::write(
            self.approvals_path(),
            serde_json::to_vec_pretty(&file).expect("encode approvals"),
        )
        .expect("write damaged rows");
        (mismatched, orphan)
    }

    fn approvals_path(&self) -> PathBuf {
        self.profile_dir.join("approvals.json")
    }

    /// Opens the chat as startup does: load the chat, then attach approvals,
    /// which settles any interrupted deletion before the controller is used.
    fn open(&self) -> (Controller, ApprovalStore) {
        let mut controller = Controller::load(Some(self.store.clone()), missing_launch());
        let approvals = ApprovalStore::load(self.approvals_path()).expect("reload approvals");
        controller.set_approval_store(approvals.clone());
        (controller, approvals)
    }

    fn raw_state(&self) -> Value {
        read_json(self.store.path())
    }

    fn raw_approvals(&self) -> Value {
        read_json(&self.approvals_path())
    }

    fn raw_target_is_persisted(&self) -> bool {
        self.raw_state()["threads"]
            .as_array()
            .is_some_and(|threads| {
                threads
                    .iter()
                    .any(|thread| thread["id"].as_u64() == Some(self.target.get()))
            })
    }

    fn raw_pending_count(&self) -> usize {
        self.raw_approvals()["pending_deletions"]
            .as_array()
            .map_or(0, Vec::len)
    }

    /// Leaves the target mid-turn and admits one peer send behind it, so the
    /// deletion has a queue entry and a queued sender receipt to settle.
    fn queue_peer_behind_target(&self, controller: &mut Controller) {
        let segment = bound_segment(controller, self.target);
        start_agent_turn_for_test(controller, self.target, segment);
        let admitted = admit_peer(
            controller,
            self.sender,
            self.target,
            PEER_ID,
            "queued during delete",
        )
        .expect("peer queues behind the target turn");
        assert_eq!(admitted.status, "queued");
    }

    /// The sender's receipt as the chat file holds it: status and reason.
    fn raw_receipt(&self) -> Option<(String, Option<String>)> {
        let raw = self.raw_state();
        let thread = raw["threads"]
            .as_array()?
            .iter()
            .find(|thread| thread["id"].as_u64() == Some(self.sender.get()))?;
        let peer = thread["messages"]
            .as_array()?
            .iter()
            .filter_map(|message| message.get("peer"))
            .find(|peer| peer["id"] == PEER_ID && peer["direction"] == "outgoing")?;
        Some((
            peer["status"].as_str()?.to_owned(),
            peer["reason"].as_str().map(str::to_owned),
        ))
    }

    fn raw_queue_entries(&self) -> usize {
        self.raw_state()["threads"].as_array().map_or(0, |threads| {
            threads
                .iter()
                .map(|thread| thread["queue"].as_array().map_or(0, Vec::len))
                .sum()
        })
    }

    fn target_grants(&self, approvals: &ApprovalStore) -> Vec<ApprovalGrant> {
        approvals
            .grants()
            .into_iter()
            .filter(|grant| grant.target == self.target.get().to_string())
            .collect()
    }

    fn target_deleted_events(approvals: &ApprovalStore) -> Vec<ApprovalAuditEvent> {
        approvals
            .events()
            .into_iter()
            .filter(|event| {
                event.event == ApprovalEventKind::Invalidated && event.actor == DELETED_ACTOR
            })
            .collect()
    }

    /// Target grants are still active, with no target-deleted event, and usable.
    fn assert_target_grants_live(&self, approvals: &ApprovalStore, context: &str) {
        let grants = self.target_grants(approvals);
        assert_eq!(grants.len(), 2, "two target grants {context}");
        for grant in &grants {
            assert_eq!(
                grant.status,
                ApprovalGrantStatus::Active,
                "target grant {} stays active {context}",
                grant.id
            );
            assert!(grant.ended_at.is_none(), "no end time {context}");
        }
        assert!(
            approvals.allows(&grant_attempt(self.sender, "threads.read", self.target)),
            "target grant stays usable {context}"
        );
        assert!(
            Self::target_deleted_events(approvals).is_empty(),
            "no target-deleted event {context}"
        );
    }

    /// Target grants are invalidated, one event each, and the unaffected grant is untouched.
    fn assert_target_grants_settled(&self, approvals: &ApprovalStore, context: &str) {
        let grants = self.target_grants(approvals);
        assert_eq!(grants.len(), 2, "two target grants {context}");
        for grant in &grants {
            assert_eq!(
                grant.status,
                ApprovalGrantStatus::Invalidated,
                "target grant {} invalidated {context}",
                grant.id
            );
            let events = Self::target_deleted_events(approvals)
                .into_iter()
                .filter(|event| event.grant_id.as_deref() == Some(grant.id.as_str()))
                .count();
            assert_eq!(events, 1, "one event for grant {} {context}", grant.id);
        }
        assert!(
            !approvals.allows(&grant_attempt(self.sender, "threads.read", self.target)),
            "invalidated target grant does not authorize {context}"
        );
        let unaffected: Vec<_> = approvals
            .grants()
            .into_iter()
            .filter(|grant| grant.target == self.sender.get().to_string())
            .collect();
        assert_eq!(unaffected.len(), 1, "unaffected grant {context}");
        assert_eq!(unaffected[0].status, ApprovalGrantStatus::Active);
        assert!(
            approvals.allows(&grant_attempt(self.sender, "threads.read", self.sender)),
            "unaffected grant stays usable {context}"
        );
        assert_eq!(
            Self::target_deleted_events(approvals).len(),
            grants.len(),
            "one target-deleted event per affected grant {context}"
        );
    }
}

fn read_json(path: &Path) -> Value {
    let bytes = fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("durable JSON")
}

/// Makes a directory read-only for the guard's lifetime, so a write fails.
#[cfg(unix)]
struct WriteBlock {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl WriteBlock {
    fn new(path: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).expect("metadata").permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(0o500)).expect("block writes");
        Self {
            path: path.to_path_buf(),
            mode,
        }
    }
}

#[cfg(unix)]
impl Drop for WriteBlock {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
    }
}

#[test]
fn cut_after_prepare_reopens_with_target_and_grants_live() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, _) = case.open();

    let outcome = controller
        .delete_recoverable(case.target, DeleteCut::AfterPrepare)
        .unwrap();

    assert_eq!(outcome, DeleteOutcome::Interrupted);
    assert!(case.raw_target_is_persisted(), "chat is not committed");
    assert_eq!(case.raw_pending_count(), 1, "the preparation is durable");
    drop(controller);

    let (reopened, approvals) = case.open();
    assert!(
        reopened.chat.thread(case.target).is_some(),
        "reopen keeps the target live"
    );
    case.assert_target_grants_live(&approvals, "after a cut before the chat commit");
    assert_eq!(case.raw_pending_count(), 0, "the stale record is discarded");
}

#[test]
fn cut_after_chat_commit_settles_once_on_every_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, _) = case.open();

    let outcome = controller
        .delete_recoverable(case.target, DeleteCut::AfterChatCommit)
        .unwrap();

    assert_eq!(outcome, DeleteOutcome::Interrupted);
    assert!(!case.raw_target_is_persisted(), "chat commit is durable");
    assert_eq!(case.raw_pending_count(), 1, "finalization is still pending");
    assert_eq!(
        case.raw_approvals()["grants"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|grant| grant["status"] == "active")
            .count(),
        3,
        "no grant is invalidated before settlement"
    );
    drop(controller);

    let (first, approvals) = case.open();
    assert!(first.chat.thread(case.target).is_none());
    case.assert_target_grants_settled(&approvals, "after the first reopen");
    assert_eq!(case.raw_pending_count(), 0);
    drop(first);
    drop(approvals);

    let (second, approvals) = case.open();
    assert!(second.chat.thread(case.target).is_none());
    case.assert_target_grants_settled(&approvals, "after a repeated reopen");
}

#[test]
fn successful_delete_commits_before_autosave_and_stays_settled() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, approvals) = case.open();

    assert!(controller.delete_checked(case.target).unwrap());

    // No save or shutdown: the committed files are all that a reopen sees.
    assert!(!case.raw_target_is_persisted(), "chat removal is durable");
    assert_eq!(case.raw_pending_count(), 0);
    case.assert_target_grants_settled(&approvals, "before autosave");
    drop(controller);

    let (reopened, approvals) = case.open();
    assert!(reopened.chat.thread(case.target).is_none());
    case.assert_target_grants_settled(&approvals, "after reopen");
}

#[test]
fn chat_commit_failure_keeps_grants_live_and_retry_settles_once() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, approvals) = case.open();

    {
        let _block = WriteBlock::new(&case.chat_dir);
        let error = controller
            .delete_checked(case.target)
            .expect_err("the chat commit fails");
        assert!(!error.is_empty());
    }

    assert!(
        controller.chat.thread(case.target).is_some(),
        "failed commit restores the chat"
    );
    assert_eq!(
        case.raw_pending_count(),
        0,
        "the failed record is cancelled"
    );
    case.assert_target_grants_live(&approvals, "after a failed chat commit");

    assert!(controller.delete_checked(case.target).unwrap());
    case.assert_target_grants_settled(&approvals, "after the retry");
}

#[test]
fn unsettled_deletion_blocks_grants_until_settlement_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, _) = case.open();
    assert_eq!(
        controller
            .delete_recoverable(case.target, DeleteCut::AfterChatCommit)
            .unwrap(),
        DeleteOutcome::Interrupted
    );
    drop(controller);

    {
        let _block = WriteBlock::new(&case.profile_dir);
        let (mut controller, approvals) = case.open();
        assert!(
            !approvals.allows(&grant_attempt(case.sender, "threads.read", case.target)),
            "a grant whose settlement failed stops authorizing"
        );
        assert_eq!(
            case.raw_approvals()["grants"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|grant| grant["status"] == "active")
                .count(),
            3,
            "the failed settlement leaves the durable grants unchanged"
        );
        let error = controller
            .delete_checked(case.target)
            .expect_err("settlement is still unavailable");
        assert!(!error.is_empty());
        assert!(
            DeleteRecovery::target_deleted_events(&approvals).is_empty(),
            "no target-deleted event while settlement fails"
        );
    }

    let (mut controller, approvals) = case.open();
    assert!(!controller.delete_checked(case.target).unwrap());
    case.assert_target_grants_settled(&approvals, "after settlement recovers");
}

#[test]
fn cut_after_prepare_keeps_the_queued_peer_and_its_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, _) = case.open();
    case.queue_peer_behind_target(&mut controller);

    let outcome = controller
        .delete_recoverable(case.target, DeleteCut::AfterPrepare)
        .unwrap();

    assert_eq!(outcome, DeleteOutcome::Interrupted);
    assert!(case.raw_target_is_persisted(), "chat is not committed");
    assert_eq!(case.raw_pending_count(), 1, "the preparation is durable");
    assert_eq!(case.raw_queue_entries(), 1, "the admitted entry is durable");
    assert_eq!(case.raw_receipt(), Some(("queued".into(), None)));
    drop(controller);

    let (reopened, approvals) = case.open();
    assert!(
        reopened.chat.thread(case.target).is_some(),
        "reopen keeps the target live"
    );
    assert_eq!(
        reopened
            .chat
            .thread(case.target)
            .expect("target")
            .queue
            .len(),
        1,
        "reopen keeps the queued peer"
    );
    assert_eq!(
        receipts(&reopened, case.sender),
        [(PeerStatus::Queued, None)],
        "reopen keeps the original queued receipt"
    );
    case.assert_target_grants_live(&approvals, "after a cut before the chat commit");
    assert_eq!(case.raw_pending_count(), 0, "the stale record is discarded");
}

#[test]
fn cut_after_chat_commit_drops_the_queued_peer_once_and_starts_no_work() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, _) = case.open();
    case.queue_peer_behind_target(&mut controller);

    let outcome = controller
        .delete_recoverable(case.target, DeleteCut::AfterChatCommit)
        .unwrap();

    assert_eq!(outcome, DeleteOutcome::Interrupted);
    assert!(!case.raw_target_is_persisted(), "chat commit is durable");
    assert_eq!(case.raw_pending_count(), 1, "finalization is still pending");
    assert_eq!(case.raw_queue_entries(), 0, "the removed queue is durable");
    assert_eq!(
        case.raw_receipt(),
        Some(("dropped".into(), Some("deleted".into()))),
        "the dropped receipt is committed with the chat"
    );
    drop(controller);

    let (first, approvals) = case.open();
    assert!(first.chat.thread(case.target).is_none());
    assert_eq!(
        receipts(&first, case.sender),
        [(PeerStatus::Dropped, Some("deleted".into()))]
    );
    assert!(
        first
            .chat
            .threads
            .iter()
            .all(|thread| thread.queue.is_empty()),
        "no admitted peer survives the reopen"
    );
    case.assert_target_grants_settled(&approvals, "after the first reopen");
    assert_eq!(case.raw_pending_count(), 0);
    drop(first);
    drop(approvals);

    let (second, approvals) = case.open();
    assert_eq!(
        receipts(&second, case.sender),
        [(PeerStatus::Dropped, Some("deleted".into()))],
        "a repeated reopen keeps the drop"
    );
    case.assert_target_grants_settled(&approvals, "after a repeated reopen");
}

#[test]
fn successful_delete_with_queued_peer_commits_the_drop_before_autosave() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let (mut controller, approvals) = case.open();
    case.queue_peer_behind_target(&mut controller);

    assert!(controller.delete_checked(case.target).unwrap());

    // No save or shutdown: the committed files are all that a reopen sees.
    assert!(!case.raw_target_is_persisted(), "chat removal is durable");
    assert_eq!(case.raw_pending_count(), 0);
    assert_eq!(
        case.raw_receipt(),
        Some(("dropped".into(), Some("deleted".into()))),
        "the drop is committed before success"
    );
    case.assert_target_grants_settled(&approvals, "before autosave");
    drop(controller);

    let (reopened, approvals) = case.open();
    assert!(reopened.chat.thread(case.target).is_none());
    assert_eq!(
        receipts(&reopened, case.sender),
        [(PeerStatus::Dropped, Some("deleted".into()))]
    );
    case.assert_target_grants_settled(&approvals, "after reopen");
}

#[test]
fn damaged_target_rows_do_not_block_or_change_the_recoverable_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::new(dir.path());
    let template = case.raw_grant(case.sender, "threads.read");
    let survivor_request = template["request_id"].as_str().unwrap().to_owned();
    let (mismatched, orphan) = case.append_damaged_grants(&template, &survivor_request);
    let survivor_grant = case.raw_grant(case.sender, "threads.read");
    let survivor_request_row = case.raw_row("requests", &survivor_request);
    let (mut controller, _) = case.open();

    let outcome = controller
        .delete_recoverable(case.target, DeleteCut::AfterChatCommit)
        .unwrap();

    assert_eq!(outcome, DeleteOutcome::Interrupted);
    assert_eq!(case.raw_pending_count(), 1, "the journal is durable");
    drop(controller);

    let (reopened, approvals) = case.open();
    assert!(reopened.chat.thread(case.target).is_none());
    assert_eq!(case.raw_pending_count(), 0, "the journal clears");
    let valid: Vec<_> = approvals
        .grants()
        .into_iter()
        .filter(|grant| {
            grant.target == case.target.get().to_string()
                && grant.id != mismatched["id"].as_str().unwrap()
                && grant.id != orphan["id"].as_str().unwrap()
        })
        .collect();
    assert_eq!(valid.len(), 2, "the two verified target grants");
    for grant in &valid {
        assert_eq!(grant.status, ApprovalGrantStatus::Invalidated);
        let events = DeleteRecovery::target_deleted_events(&approvals)
            .into_iter()
            .filter(|event| event.grant_id.as_deref() == Some(grant.id.as_str()))
            .count();
        assert_eq!(events, 1, "one event for grant {}", grant.id);
        assert_eq!(
            approvals
                .request_record(&grant.request_id)
                .unwrap()
                .grant_status,
            Some(ApprovalGrantStatus::Invalidated),
            "the request reports the invalidated grant"
        );
    }
    assert_eq!(
        DeleteRecovery::target_deleted_events(&approvals).len(),
        2,
        "damaged rows emit no invalidation"
    );
    assert_eq!(
        case.raw_row("grants", mismatched["id"].as_str().unwrap()),
        mismatched,
        "the mismatched row is unchanged"
    );
    assert_eq!(
        case.raw_row("grants", orphan["id"].as_str().unwrap()),
        orphan,
        "the orphan row is unchanged"
    );
    assert_eq!(
        case.raw_row("grants", survivor_grant["id"].as_str().unwrap()),
        survivor_grant,
        "the surviving grant is unchanged"
    );
    assert_eq!(
        case.raw_row("requests", &survivor_request),
        survivor_request_row,
        "the surviving request is unchanged"
    );
    assert!(approvals.allows(&grant_attempt(case.sender, "threads.read", case.sender)));
    assert!(!approvals.allows(&grant_attempt(case.sender, "threads.read", case.target)));
    drop(approvals);

    let (_, approvals) = case.open();
    assert_eq!(
        DeleteRecovery::target_deleted_events(&approvals).len(),
        2,
        "a repeated reopen settles nothing again"
    );
}

#[test]
fn deletion_with_only_damaged_target_rows_needs_no_journal_and_changes_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let case = DeleteRecovery::bare(dir.path());
    let approvals = ApprovalStore::load(case.approvals_path()).expect("approvals");
    seed_grant(&approvals, case.sender, "threads.read", case.sender);
    drop(approvals);
    let template = case.raw_grant(case.sender, "threads.read");
    let survivor_request = template["request_id"].as_str().unwrap().to_owned();
    let (mismatched, orphan) = case.append_damaged_grants(&template, &survivor_request);
    let (mut controller, approvals) = case.open();

    assert!(controller.delete_checked(case.target).unwrap());

    assert_eq!(case.raw_pending_count(), 0, "no journal is written");
    assert!(DeleteRecovery::target_deleted_events(&approvals).is_empty());
    assert_eq!(
        case.raw_row("grants", mismatched["id"].as_str().unwrap()),
        mismatched
    );
    assert_eq!(
        case.raw_row("grants", orphan["id"].as_str().unwrap()),
        orphan
    );
    assert!(approvals.allows(&grant_attempt(case.sender, "threads.read", case.sender)));
    drop(controller);

    let (_, approvals) = case.open();
    assert!(DeleteRecovery::target_deleted_events(&approvals).is_empty());
    assert_eq!(
        case.raw_row("grants", orphan["id"].as_str().unwrap()),
        orphan,
        "a reopen leaves the orphan row unchanged"
    );
}

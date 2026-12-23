//! Shared desktop approval surface: pending requests bound to chats, Settings
//! requests including unbound credentials, exact grants, audit history and the
//! effective policy state. Owner actions go through the validated ApiServer
//! dispatcher; this module just shapes snapshots for Slint.

use super::{AppWindow, ApprovalAuditRow, ApprovalGrantRow, ApprovalRequestRow, Shared, ViewState};
use crate::api::approvals::{
    ApprovalAuditEvent, ApprovalEventKind, ApprovalGrant, ApprovalGrantStatus, ApprovalRequest,
    NATIVE_PERMISSION_CAPABILITY,
};
use crate::api::catalog::BindingShape;
use crate::app::Controller;
use crate::domain::ThreadId;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::SystemTime;

#[cfg(unix)]
use crate::api::{ApiError, ApiServer};
#[cfg(unix)]
use slint::Weak as SlintWeak;
#[cfg(unix)]
use std::cell::RefCell;

#[derive(Clone, PartialEq, Eq)]
struct StoreKey {
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, Default)]
struct ApprovalSnapshot {
    pending: Vec<ApprovalRequest>,
    grants: Vec<ApprovalGrant>,
    audit: Vec<ApprovalAuditEvent>,
}

struct BuiltRows {
    pending: Vec<ApprovalRequestRow>,
    chat_rows: HashMap<ThreadId, Vec<ApprovalRequestRow>>,
    grants: Vec<ApprovalGrantRow>,
    audit: Vec<ApprovalAuditRow>,
    bound: HashSet<ThreadId>,
    unbound_count: i32,
}

#[derive(Default)]
pub(super) struct ApprovalUi {
    file_key: Option<StoreKey>,
    loaded: bool,
    snapshot: ApprovalSnapshot,
    request_threads: HashMap<String, ThreadId>,
    bound_threads: HashSet<ThreadId>,
    pending_rows: Vec<ApprovalRequestRow>,
    chat_rows: HashMap<ThreadId, Vec<ApprovalRequestRow>>,
    active_rows: Vec<ApprovalRequestRow>,
    grant_rows: Vec<ApprovalGrantRow>,
    audit_rows: Vec<ApprovalAuditRow>,
    unbound_count: i32,
    chat_error: String,
    chat_error_thread: Option<ThreadId>,
    settings_error: String,
}

impl ApprovalUi {
    fn rows_for_chat(&self, thread: Option<ThreadId>) -> &[ApprovalRequestRow] {
        thread
            .and_then(|id| self.chat_rows.get(&id))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub(super) fn bound_threads(&self) -> &HashSet<ThreadId> {
        &self.bound_threads
    }


    pub(super) fn invalidate(&mut self) {
        self.file_key = None;
    }

    fn clear_chat_error_if_switched(&mut self, selected: Option<ThreadId>) {
        if self
            .chat_error_thread
            .is_some_and(|thread| Some(thread) != selected)
        {
            self.chat_error.clear();
            self.chat_error_thread = None;
        }
    }
}

fn store_key(path: &Path) -> StoreKey {
    match std::fs::metadata(path) {
        Ok(metadata) => StoreKey {
            exists: true,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        },
        Err(_) => StoreKey {
            exists: false,
            len: 0,
            modified: None,
        },
    }
}

pub(super) fn safe_label(value: &str, limit: usize) -> String {
    sanitize_text(value, limit, true)
}

fn safe_raw(value: &str, limit: usize) -> String {
    sanitize_text(value, limit, false)
}

fn sanitize_text(value: &str, limit: usize, collapse: bool) -> String {
    let mut output = String::new();
    let mut pending_space = false;
    let mut count = 0usize;
    for character in value.chars() {
        let blocked = character.is_control()
            || matches!(
                character,
                '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            );
        if blocked || (collapse && character.is_whitespace()) {
            if !collapse {
                pending_space = !output.is_empty();
            } else {
                pending_space = !output.is_empty();
            }
            continue;
        }
        if pending_space {
            if count >= limit {
                break;
            }
            output.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= limit {
            output.push('…');
            return output;
        }
        output.push(character);
        count += 1;
    }
    output.trim().to_owned()
}

fn canonical_thread_target(target: &str) -> Option<String> {
    let id = target.parse::<u64>().ok()?;
    (id > 0 && id.to_string() == target).then(|| format!("Thread #{id}"))
}

fn target_text(capability: &str, target: &str) -> String {
    let raw = safe_raw(target, 240);
    match crate::api::catalog::binding_shapes(capability)
        .first()
        .copied()
    {
        Some(BindingShape::Thread) | Some(BindingShape::MoveThread) => {
            canonical_thread_target(target).unwrap_or(raw)
        }
        Some(BindingShape::Profile) if target == "profile" => "Profile".into(),
        Some(BindingShape::Skill) => format!("Skill {raw}"),
        Some(BindingShape::CreateInWorkspace) => {
            if target == "profile" {
                "Profile".into()
            } else {
                canonical_thread_target(target).unwrap_or(raw)
            }
        }
        Some(BindingShape::Team) => match crate::api::approvals::team_members(target) {
            Some(members) => {
                let ids = members.iter().map(|id| format!("#{}", id.get()));
                format!("Chats {}", ids.collect::<Vec<_>>().join(", "))
            }
            None => raw,
        },
        Some(BindingShape::Agent) => format!("Agent {raw}"),
        Some(BindingShape::Session) => format!("Session {raw}"),
        _ => raw,
    }
}

fn scope_text(scope: &str) -> String {
    if let Some(path) = scope.strip_prefix("workspace:") {
        format!("workspace:{}", safe_raw(path, 300))
    } else {
        safe_label(scope, 120)
    }
}

fn time_text(timestamp: u64) -> String {
    let Ok(timestamp) = i64::try_from(timestamp) else {
        return timestamp.to_string();
    };
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0).map_or_else(
        || timestamp.to_string(),
        |date| {
            date.with_timezone(&chrono::Local)
                .format("%b %-d %H:%M")
                .to_string()
        },
    )
}

fn requester_title(
    thread: Option<ThreadId>,
    controller: &Controller,
    request_threads: &HashMap<String, ThreadId>,
    request_id: Option<&str>,
) -> String {
    thread
        .or_else(|| request_id.and_then(|id| request_threads.get(id).copied()))
        .and_then(|thread| controller.thread(thread))
        .map(|thread| safe_label(&thread.title, 140))
        .unwrap_or_default()
}

fn category(capability: &str) -> SharedString {
    crate::api::catalog::operation(capability)
        .map_or("Other", |operation| crate::api::catalog::group_label(operation.group))
        .into()
}

fn request_row(
    request: &ApprovalRequest,
    controller: &Controller,
    request_threads: &HashMap<String, ThreadId>,
) -> ApprovalRequestRow {
    let requester = safe_label(&request.requester, 140);
    let title = requester_title(request.owning_thread, controller, request_threads, None);
    let bound = request.owning_thread.is_some();
    let requester_detail = if bound {
        if title.is_empty() {
            format!("{requester} · chat unavailable")
        } else {
            format!("{requester} · {title}")
        }
    } else {
        format!("{requester} · unbound credential")
    };
    ApprovalRequestRow {
        id: request.id.clone().into(),
        category: category(&request.capability),
        requester: requester.into(),
        requester_title: title.into(),
        requester_detail: requester_detail.into(),
        capability: safe_label(&request.capability, 120).into(),
        target: target_text(&request.capability, &request.target).into(),
        scope: request.scope.clone().into(),
        scope_label: scope_text(&request.scope).into(),
        reason: safe_label(&request.reason, 800).into(),
        time: time_text(request.created_at).into(),
        bound,
    }
}

fn grant_row(
    grant: &ApprovalGrant,
    controller: &Controller,
    request_threads: &HashMap<String, ThreadId>,
) -> ApprovalGrantRow {
    let requester = safe_label(&grant.requester, 140);
    let title = requester_title(None, controller, request_threads, Some(&grant.request_id));
    let requester_detail = if title.is_empty() {
        requester.clone()
    } else {
        format!("{requester} · {title}")
    };
    let (status, status_label, active) = match grant.status {
        ApprovalGrantStatus::Active => ("active", "Active", true),
        ApprovalGrantStatus::Revoked => ("revoked", "Revoked", false),
        ApprovalGrantStatus::Invalidated => ("invalidated", "Invalidated", false),
    };
    let ended = grant
        .ended_at
        .map(|ended| format!(" · ended {}", time_text(ended)))
        .unwrap_or_default();
    ApprovalGrantRow {
        id: grant.id.clone().into(),
        category: category(&grant.capability),
        request_id: grant.request_id.clone().into(),
        requester: requester.into(),
        requester_title: title.into(),
        requester_detail: requester_detail.clone().into(),
        capability: safe_label(&grant.capability, 120).into(),
        target: target_text(&grant.capability, &grant.target).into(),
        scope: scope_text(&grant.scope).into(),
        status: status.into(),
        status_label: status_label.into(),
        detail: format!(
            "{requester_detail} · {}{ended}", scope_text(&grant.scope)
        )
        .into(),
        time: time_text(grant.ended_at.unwrap_or(grant.issued_at)).into(),
        active,
    }
}

fn audit_row(
    index: usize,
    event: &ApprovalAuditEvent,
    controller: &Controller,
    request_threads: &HashMap<String, ThreadId>,
) -> ApprovalAuditRow {
    let requester = safe_label(&event.requester, 140);
    let title = request_threads.get(&event.request_id).map_or_else(String::new, |thread| {
        controller.thread(*thread).map_or_else(
            || format!("Deleted chat #{}", thread.get()),
            |chat| safe_label(&chat.title, 140),
        )
    });
    let requester_detail = if title.is_empty() {
        requester
    } else {
        format!("{requester} · {title}")
    };
    let (event_key, label) = match event.event {
        ApprovalEventKind::Requested => ("requested", "Requested"),
        ApprovalEventKind::Approved => ("approved", "Approved"),
        ApprovalEventKind::Denied => ("denied", "Denied"),
        ApprovalEventKind::Revoked => ("revoked", "Revoked"),
        ApprovalEventKind::Invalidated => ("invalidated", "Invalidated"),
    };
    let detail = format!("{requester_detail} · {}", scope_text(&event.scope));
    ApprovalAuditRow {
        key: format!("{}-{}-{index}", event.request_id, event.timestamp).into(),
        category: category(&event.capability),
        event: event_key.into(),
        label: label.into(),
        actor: safe_label(&event.actor, 140).into(),
        capability: safe_label(&event.capability, 120).into(),
        target: target_text(&event.capability, &event.target).into(),
        detail: detail.into(),
        time: time_text(event.timestamp).into(),
    }
}

fn build_rows(
    controller: &Controller,
    snapshot: &ApprovalSnapshot,
    request_threads: &HashMap<String, ThreadId>,
) -> BuiltRows {
    let active_requests = snapshot
        .pending
        .iter()
        .filter(|request| {
            request.capability != NATIVE_PERMISSION_CAPABILITY
                || controller.has_live_adapter_permission(&request.id)
        })
        .collect::<Vec<_>>();
    let mut pending = Vec::with_capacity(active_requests.len());
    let mut chat_rows = HashMap::<_, Vec<_>>::new();
    for request in &active_requests {
        let row = request_row(request, controller, request_threads);
        if request.capability != NATIVE_PERMISSION_CAPABILITY
            && let Some(thread) = request.owning_thread
        {
            chat_rows.entry(thread).or_default().push(row.clone());
        }
        pending.push(row);
    }
    pending.sort_by(|left, right| left.category.as_str().cmp(right.category.as_str()));
    let mut grants: Vec<_> = snapshot
        .grants
        .iter()
        .map(|grant| grant_row(grant, controller, request_threads))
        .collect();
    grants.sort_by(|left, right| (!left.active, left.category.as_str()).cmp(&(!right.active, right.category.as_str())));
    let mut timelines = std::collections::BTreeMap::<&str, Vec<_>>::new();
    for event in &snapshot.audit { timelines.entry(&event.request_id).or_default().push(event); }
    let mut audit = timelines.into_values().enumerate().filter_map(|(index, events)| {
        let last = events.last()?;
        let mut row = audit_row(index, last, controller, request_threads);
        let history = events.into_iter().map(|event| {
            let step = audit_row(index, event, controller, request_threads);
            format!("{} {}", step.label, step.time)
        }).collect::<Vec<_>>().join(" · ");
        row.detail = format!("{} · {history}", row.detail).into();
        Some(row)
    }).collect::<Vec<_>>();
    audit.sort_by(|left, right| left.category.as_str().cmp(right.category.as_str()));
    let bound = active_requests
        .iter()
        .filter_map(|request| request.owning_thread)
        .collect();
    let unbound_count = i32::try_from(
        active_requests
            .iter()
            .filter(|request| request.owning_thread.is_none())
            .count(),
    )
    .unwrap_or(i32::MAX);
    BuiltRows {
        pending,
        chat_rows,
        grants,
        audit,
        bound,
        unbound_count,
    }
}

pub(super) fn sync_chat(ui: &AppWindow, controller: &Controller, state: &mut ApprovalUi) {
    let selected = controller.selection();
    state.clear_chat_error_if_switched(selected);
    let rows = state.rows_for_chat(selected);
    if state.active_rows != rows {
        let rows = rows.to_vec();
        state.active_rows = rows.clone();
        ui.set_active_approvals(ModelRc::new(VecModel::from(rows)));
    }
    if ui.get_approval_error().as_str() != state.chat_error {
        ui.set_approval_error(state.chat_error.clone().into());
    }
}

pub(super) fn resolve_adapter_choice(
    ui: &AppWindow,
    controller: &mut Controller,
    view: &mut ViewState,
    choice: Option<usize>,
) {
    let Some(permission) = view.permission else {
        return;
    };
    match controller.resolve_permission_for(permission, choice, "desktop") {
        Ok(()) => {
            view.approvals.chat_error.clear();
            view.approvals.chat_error_thread = None;
        }
        Err(error) => {
            view.approvals.chat_error = format!("Could not complete the approval action: {error}");
            view.approvals.chat_error_thread = controller.selection();
        }
    }
    ui.set_approval_error(view.approvals.chat_error.clone().into());
    super::refresh(ui, controller, view);
}

fn apply_thread_flags(view: &mut ViewState, bound: &HashSet<ThreadId>) {
    let ids: HashSet<String> = bound.iter().map(ToString::to_string).collect();
    let count = view.threads.row_count();
    for index in 0..count {
        let Some(mut row) = view.threads.row_data(index) else {
            continue;
        };
        let needed = ids.contains(row.id.as_str());
        if row.needs_approval != needed {
            row.needs_approval = needed;
            view.threads.set_row_data(index, row);
        }
    }
}

#[cfg(unix)]
fn load_snapshot(
    server: &mut ApiServer,
    controller: &mut Controller,
) -> Result<ApprovalSnapshot, ApiError> {
    let mut snapshot = ApprovalSnapshot {
        pending: server.desktop_permissions_pending(controller)?,
        grants: server.desktop_approval_grants(controller)?,
        audit: server.desktop_approval_audit(controller)?,
    };
    use crate::api::catalog::is_retired_operation;
    snapshot.pending.retain(|entry| !is_retired_operation(&entry.capability));
    snapshot.grants.retain(|entry| !is_retired_operation(&entry.capability));
    snapshot.audit.retain(|entry| !is_retired_operation(&entry.capability));
    Ok(snapshot)
}

#[cfg(unix)]
fn display_error(error: ApiError) -> String {
    match error.machine {
        "conflict" => {
            "Approval conflict: this request was already settled. The list has been refreshed."
                .to_owned()
        }
        "not_found" => {
            "Approval conflict: this request or grant no longer exists. The list has been refreshed."
                .to_owned()
        }
        _ => format!("Could not complete the approval action: {}", error.message),
    }
}

#[cfg(unix)]
pub(super) fn bind(
    ui: &AppWindow,
    controller: Shared<Controller>,
    view: Shared<ViewState>,
    api: std::rc::Weak<RefCell<Option<ApiServer>>>,
) {
    let weak = ui.as_weak();
    {
        let (weak, controller, view, api) =
            (weak.clone(), controller.clone(), view.clone(), api.clone());
        ui.on_approval_approve(move |id, scope| {
            if !chat_has_request(&controller, &view, id.as_str()) {
                return;
            }
            run_action(
                weak.clone(),
                &controller,
                &view,
                &api,
                false,
                |server, control| {
                    server.desktop_approval_decide(id.as_str(), scope.as_str(), true, control)
                },
            );
        });
    }
    {
        let (weak, controller, view, api) =
            (weak.clone(), controller.clone(), view.clone(), api.clone());
        ui.on_approval_deny(move |id, scope| {
            if !chat_has_request(&controller, &view, id.as_str()) {
                return;
            }
            run_action(
                weak.clone(),
                &controller,
                &view,
                &api,
                false,
                |server, control| {
                    server.desktop_approval_decide(id.as_str(), scope.as_str(), false, control)
                },
            );
        });
    }
    {
        let (weak, controller, view, api) =
            (weak.clone(), controller.clone(), view.clone(), api.clone());
        ui.on_approval_settings_approve(move |id, scope| {
            run_action(
                weak.clone(),
                &controller,
                &view,
                &api,
                true,
                |server, control| {
                    server.desktop_approval_decide(id.as_str(), scope.as_str(), true, control)
                },
            );
        });
    }
    {
        let (weak, controller, view, api) =
            (weak.clone(), controller.clone(), view.clone(), api.clone());
        ui.on_approval_settings_deny(move |id, scope| {
            run_action(
                weak.clone(),
                &controller,
                &view,
                &api,
                true,
                |server, control| {
                    server.desktop_approval_decide(id.as_str(), scope.as_str(), false, control)
                },
            );
        });
    }
    {
        let (weak, controller, view, api) =
            (weak.clone(), controller.clone(), view.clone(), api.clone());
        ui.on_approval_revoke(move |id| {
            run_action(
                weak.clone(),
                &controller,
                &view,
                &api,
                true,
                |server, control| server.desktop_approval_revoke(id.as_str(), control),
            );
        });
    }
    {
        let (weak, controller, view) = (weak.clone(), controller.clone(), view.clone());
        ui.on_approval_dismiss_error(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let _controller = controller.borrow();
            let mut view = view.borrow_mut();
            view.approvals.chat_error.clear();
            view.approvals.chat_error_thread = None;
            ui.set_approval_error("".into());
        });
    }
    {
        let (weak, controller, view) = (weak.clone(), controller.clone(), view.clone());
        ui.on_approval_dismiss_settings_error(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let _controller = controller.borrow();
            let mut view = view.borrow_mut();
            view.approvals.settings_error.clear();
            ui.set_approval_settings_error("".into());
        });
    }
}

#[cfg(unix)]
fn chat_has_request(controller: &Shared<Controller>, view: &Shared<ViewState>, id: &str) -> bool {
    view.borrow()
        .approvals
        .rows_for_chat(controller.borrow().selection())
        .iter()
        .any(|row| row.id.as_str() == id)
}

#[cfg(not(unix))]
pub(super) fn bind(
    _ui: &AppWindow,
    _controller: Shared<Controller>,
    _view: Shared<ViewState>,
    _api: std::rc::Weak<std::cell::RefCell<Option<crate::api::ApiServer>>>,
) {
}

#[cfg(unix)]
fn run_action(
    weak: SlintWeak<AppWindow>,
    controller: &Shared<Controller>,
    view: &Shared<ViewState>,
    api: &std::rc::Weak<RefCell<Option<ApiServer>>>,
    settings: bool,
    action: impl FnOnce(&mut ApiServer, &mut Controller) -> Result<(), ApiError>,
) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let Some(api_rc) = api.upgrade() else {
        return;
    };
    let result = {
        let mut api_guard = api_rc.borrow_mut();
        match api_guard.as_mut() {
            Some(server) => {
                let mut controller_guard = controller.borrow_mut();
                action(server, &mut controller_guard).map_err(display_error)
            }
            None => Err(
                "Could not complete the approval action: the local host is not running.".to_owned(),
            ),
        }
    };
    let mut api_guard = api_rc.borrow_mut();
    let mut controller_guard = controller.borrow_mut();
    let mut view_guard = view.borrow_mut();
    match result {
        Ok(()) => {
            if settings {
                view_guard.approvals.settings_error.clear();
            } else {
                view_guard.approvals.chat_error.clear();
                view_guard.approvals.chat_error_thread = None;
            }
        }
        Err(message) => {
            if settings {
                view_guard.approvals.settings_error = message;
            } else {
                view_guard.approvals.chat_error = message;
                view_guard.approvals.chat_error_thread = controller_guard.selection();
            }
        }
    }
    view_guard.approvals.invalidate();
    sync_with_guard(
        &ui,
        api_guard.as_mut(),
        &mut controller_guard,
        &mut view_guard,
    );
}

#[cfg(unix)]
fn sync_with_guard(
    ui: &AppWindow,
    api: Option<&mut ApiServer>,
    controller: &mut Controller,
    view: &mut ViewState,
) {
    let Some(server) = api else {
        sync_chat(ui, controller, &mut view.approvals);
        return;
    };
    let path = server.approvals().path();
    let key = store_key(&path);
    if !view.approvals.loaded || view.approvals.file_key.as_ref() != Some(&key) {
        match load_snapshot(server, controller) {
            Ok(snapshot) => {
                view.approvals.snapshot = snapshot;
                view.approvals.request_threads = server.approvals().requests().into_iter()
                    .filter_map(|request| request.owning_thread.map(|thread| (request.id, thread)))
                    .collect();
                view.approvals.loaded = true;
                view.approvals.file_key = Some(store_key(&path));
            }
            Err(error) => {
                view.approvals.settings_error =
                    format!("Could not load approvals: {}", error.message);
            }
        }
    }
    let seen: Vec<(String, ThreadId)> = view
        .approvals
        .snapshot
        .pending
        .iter()
        .filter_map(|request| {
            request
                .owning_thread
                .map(|thread| (request.id.clone(), thread))
        })
        .collect();
    for (request_id, thread) in seen {
        view.approvals.request_threads.insert(request_id, thread);
    }
    let built = build_rows(
        controller,
        &view.approvals.snapshot,
        &view.approvals.request_threads,
    );
    if view.approvals.pending_rows != built.pending {
        view.approvals.pending_rows = built.pending.clone();
        ui.set_approval_pending(ModelRc::new(VecModel::from(built.pending)));
    }
    view.approvals.chat_rows = built.chat_rows;
    if view.approvals.grant_rows != built.grants {
        view.approvals.grant_rows = built.grants.clone();
        ui.set_approval_grants(ModelRc::new(VecModel::from(built.grants)));
    }
    if view.approvals.audit_rows != built.audit {
        view.approvals.audit_rows = built.audit.clone();
        ui.set_approval_audit(ModelRc::new(VecModel::from(built.audit)));
    }
    if view.approvals.unbound_count != built.unbound_count {
        view.approvals.unbound_count = built.unbound_count;
        ui.set_approval_unbound_count(built.unbound_count);
    }
    let threads_changed = view.approvals.bound_threads != built.bound;
    view.approvals.bound_threads = built.bound;
    if threads_changed {
        apply_thread_flags(view, &view.approvals.bound_threads.clone());
    }
    sync_chat(ui, controller, &mut view.approvals);
    if ui.get_approval_settings_error().as_str() != view.approvals.settings_error {
        ui.set_approval_settings_error(view.approvals.settings_error.clone().into());
    }
}

#[cfg(unix)]
pub(super) fn sync(
    ui: &AppWindow,
    api: Option<&mut ApiServer>,
    controller: &mut Controller,
    view: &mut ViewState,
) {
    sync_with_guard(ui, api, controller, view);
}

#[cfg(not(unix))]
pub(super) fn sync(
    _ui: &AppWindow,
    _api: Option<&mut crate::api::ApiServer>,
    _controller: &mut Controller,
    _view: &mut ViewState,
) {
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::agents::AgentId;
    use crate::api::approvals::{
        ApprovalAttempt, ApprovalGrantStatus, ApprovalStatus, ApprovalStore,
    };
    use crate::api::{ApiServer, Profile};
    use crate::store::Store;
    use crate::ui::AppBridge;
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;
    use slint::{LogicalSize, Model};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;

    fn ensure_testing_backend() {
        let _ = i_slint_core::platform::set_platform(Box::new(
            i_slint_backend_testing::TestingBackend::new(
                i_slint_backend_testing::TestingBackendOptions {
                    mock_time: true,
                    threading: false,
                    renderer_name: Some("software".into()),
                },
            ),
        ));
    }

    fn scratch(prefix: &str) -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).expect("scratch root");
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(root)
            .expect("scratch profile")
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        ui: AppWindow,
        bridge: AppBridge,
        approvals: ApprovalStore,
        thread: ThreadId,
    }

    fn fixture(prefix: &str) -> Fixture {
        ensure_testing_backend();
        let dir = scratch(prefix);
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let profile = Profile::new(dir.path().join("profile"));
        let server = ApiServer::start(&profile).expect("start local host");
        let approvals = server.approvals().clone();
        let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::load(
            Some(Store::new(profile.store_path())),
            Arc::new(|_| Err(crate::agents::LaunchError::Disabled)),
        )));
        let thread = {
            let mut controller = controller.borrow_mut();
            server.apply_launch_environment(&mut controller);
            let thread = controller.create_thread(AgentId::OpenCode, workspace.clone());
            assert!(controller.rename(thread, "Orchestrator Akerflux"));
            thread
        };
        let ui = AppWindow::new().expect("headless Slint window");
        let configs = Rc::new(VecModel::default());
        let bridge = AppBridge::attach_with_api(&ui, controller, configs, Some(server));
        ui.window().set_size(LogicalSize::new(1280.0, 900.0));
        ui.show().expect("show window");
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        bridge.pump(&ui);
        Fixture {
            _dir: dir,
            ui,
            bridge,
            approvals,
            thread,
        }
    }

    fn request(
        approvals: &ApprovalStore,
        owning_thread: Option<ThreadId>,
        requester: &str,
        capability: &str,
        target: &str,
        reason: &str,
    ) -> ApprovalRequest {
        let attempt = ApprovalAttempt {
            owning_thread,
            requester: requester.into(),
            capability: capability.into(),
            target: target.into(),
            scope: "thread".into(),
            reason: reason.into(),
        };
        approvals.request(attempt).expect("seed request").0
    }

    fn click(ui: &AppWindow, id: &str) {
        ElementHandle::find_by_element_id(ui, id)
            .next()
            .unwrap_or_else(|| panic!("missing control {id}"))
            .mock_single_click(PointerEventButton::Left);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    }

    fn thread_row(ui: &AppWindow, id: ThreadId) -> crate::ui::Thread {
        let id = id.to_string();
        ui.get_threads()
            .iter()
            .find(|row| row.id == id)
            .expect("thread row")
    }

    #[test]
    fn bound_request_is_decided_in_chat_and_settles_grant_and_denial() {
        let fixture = fixture("ui-approval-bound-");
        let Fixture {
            _dir,
            ui,
            bridge,
            approvals,
            thread,
            ..
        } = fixture;
        let target = thread.get().to_string();
        let first = request(
            &approvals,
            Some(thread),
            "opencode",
            "threads.read",
            &target,
            "Check whether the review is finished before reporting.",
        );
        bridge.pump(&ui);

        let active = ui.get_active_approvals();
        assert_eq!(active.row_count(), 1);
        let row = active.row_data(0).expect("active approval");
        assert_eq!(row.id.as_str(), first.id);
        assert_eq!(row.requester.as_str(), "opencode");
        assert_eq!(row.requester_title.as_str(), "Orchestrator Akerflux");
        assert_eq!(row.capability.as_str(), "threads.read");
        assert_eq!(row.target.as_str(), format!("Thread #{}", thread.get()));
        assert_eq!(row.scope.as_str(), "thread");
        assert_eq!(
            row.reason.as_str(),
            "Check whether the review is finished before reporting."
        );
        assert!(row.bound);
        assert!(thread_row(&ui, thread).needs_approval);
        assert_eq!(ui.get_approval_pending().row_count(), 1);
        assert_eq!(ui.get_approval_unbound_count(), 0);
        assert_eq!(
            ElementHandle::find_by_element_id(&ui, "ApprovalPrompt::approve-button").count(),
            1
        );
        assert_eq!(
            ElementHandle::find_by_element_id(&ui, "ApprovalPrompt::deny-button").count(),
            1
        );

        click(&ui, "ApprovalPrompt::approve-button");
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 0);
        assert_eq!(ui.get_approval_pending().row_count(), 0);
        assert!(!thread_row(&ui, thread).needs_approval);
        let grants = approvals.grants();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].status, ApprovalGrantStatus::Active);
        assert_eq!(grants[0].capability, "threads.read");
        assert_eq!(grants[0].target, target);
        assert_eq!(grants[0].scope, "thread");
        assert_eq!(ui.get_approval_grants().row_count(), 1);
        let grant_row = ui.get_approval_grants().row_data(0).expect("grant row");
        assert!(grant_row.active);
        assert_eq!(grant_row.requester_title.as_str(), "Orchestrator Akerflux");
        let events = approvals.events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event, ApprovalEventKind::Requested);
        assert_eq!(events[1].event, ApprovalEventKind::Approved);
        assert_eq!(events[1].actor, "user:desktop");

        let second = request(
            &approvals,
            Some(thread),
            "opencode",
            "threads.rename",
            &target,
            "Rename the chat after review.",
        );
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 1);
        click(&ui, "ApprovalPrompt::deny-button");
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 0);
        assert_eq!(
            approvals
                .request_record(&second.id)
                .expect("denied request")
                .status,
            ApprovalStatus::Denied
        );
        let events = approvals.events();
        let denied = events
            .iter()
            .find(|event| event.request_id == second.id && event.event == ApprovalEventKind::Denied)
            .expect("denied audit");
        assert_eq!(denied.actor, "user:desktop");
    }

    #[test]
    fn unbound_request_is_decided_in_settings_and_revoked_immediately() {
        let fixture = fixture("ui-approval-unbound-");
        let Fixture {
            _dir,
            ui,
            bridge,
            approvals,
            thread,
            ..
        } = fixture;
        let target = thread.get().to_string();
        let pending = request(
            &approvals,
            None,
            "terminal:grant-unbound",
            "threads.read",
            &target,
            "Read the review thread from a terminal agent.",
        );
        bridge.pump(&ui);

        assert_eq!(ui.get_active_approvals().row_count(), 0);
        assert!(!thread_row(&ui, thread).needs_approval);
        assert_eq!(ui.get_approval_pending().row_count(), 1);
        assert_eq!(ui.get_approval_unbound_count(), 1);
        let row = ui.get_approval_pending().row_data(0).expect("pending row");
        assert!(!row.bound);
        assert_eq!(row.requester.as_str(), "terminal:grant-unbound");
        assert_eq!(row.requester_title.as_str(), "");
        assert!(
            ElementHandle::find_by_element_id(&ui, "Sidebar::settings-approval-badge")
                .next()
                .is_some(),
            "unbound request shows the Settings badge"
        );

        click(&ui, "Sidebar::settings-ta");
        assert_eq!(
            ElementHandle::find_by_element_id(&ui, "ApprovalSettings::pending-approve").count(),
            1
        );
        click(&ui, "ApprovalSettings::pending-approve");
        bridge.pump(&ui);
        assert_eq!(ui.get_approval_pending().row_count(), 0);
        assert_eq!(ui.get_approval_unbound_count(), 0);
        assert!(
            ElementHandle::find_by_element_id(&ui, "Sidebar::settings-approval-badge")
                .next()
                .is_none()
        );
        let grants = approvals.grants();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].status, ApprovalGrantStatus::Active);
        assert_eq!(grants[0].capability, "threads.read");
        assert_eq!(grants[0].target, target);
        assert_eq!(grants[0].scope, "thread");
        assert_eq!(grants[0].requester, "terminal:grant-unbound");
        let allowed = ApprovalAttempt {
            owning_thread: None,
            requester: "terminal:grant-unbound".into(),
            capability: "threads.read".into(),
            target: target.clone(),
            scope: "thread".into(),
            reason: String::new(),
        };
        assert!(approvals.allows(&allowed));

        click(&ui, "ApprovalSettings::revoke-button");
        bridge.pump(&ui);
        let grants = approvals.grants();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].status, ApprovalGrantStatus::Revoked);
        assert!(grants[0].ended_at.is_some());
        assert!(!approvals.allows(&allowed));
        assert_eq!(ui.get_approval_grants().row_count(), 1);
        assert!(
            !ui.get_approval_grants()
                .row_data(0)
                .expect("grant row")
                .active
        );
        let events = approvals.events();
        assert_eq!(events.len(), 3);
        assert_eq!(events[2].event, ApprovalEventKind::Revoked);
        assert_eq!(events[2].actor, "user:desktop");
        assert_eq!(events[2].grant_id.as_deref(), Some(grants[0].id.as_str()));
        assert!(pending.id.starts_with("approval-"));
    }

    #[test]
    fn stale_decision_shows_conflict_and_refreshes_external_settlement() {
        let fixture = fixture("ui-approval-stale-");
        let Fixture {
            _dir,
            ui,
            bridge,
            approvals,
            thread,
            ..
        } = fixture;
        let target = thread.get().to_string();
        let pending = request(
            &approvals,
            Some(thread),
            "opencode",
            "threads.read",
            &target,
            "Read the review thread.",
        );
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 1);

        // Another owner settles the request outside the open desktop window.
        approvals
            .decide(&pending.id, "thread", true, "external-owner")
            .expect("external decision");
        // Submit the stale button's arguments before the next UI timer refresh.
        ui.invoke_approval_approve(pending.id.clone().into(), "thread".into());
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 0);
        assert_eq!(ui.get_approval_pending().row_count(), 0);
        let error = ui.get_approval_error();
        assert!(
            error.contains("conflict") || error.contains("already settled"),
            "{error}"
        );
        assert!(
            ElementHandle::find_by_element_type_name(&ui, "ApprovalError")
                .next()
                .is_some(),
            "the stale decision error stays visible"
        );
        assert_eq!(approvals.events().len(), 2);
        assert_eq!(approvals.grants()[0].status, ApprovalGrantStatus::Active);
    }

    #[test]
    fn external_request_and_settlement_refresh_without_controller_changes() {
        let fixture = fixture("ui-approval-external-");
        let Fixture {
            _dir,
            ui,
            bridge,
            approvals,
            thread,
            ..
        } = fixture;
        let target = thread.get().to_string();
        let pending = request(
            &approvals,
            Some(thread),
            "opencode",
            "threads.rename",
            &target,
            "External request.",
        );
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 1);
        assert!(thread_row(&ui, thread).needs_approval);

        approvals
            .decide(&pending.id, "thread", false, "external-owner")
            .expect("external denial");
        bridge.pump(&ui);
        assert_eq!(ui.get_active_approvals().row_count(), 0);
        assert_eq!(ui.get_approval_pending().row_count(), 0);
        assert!(!thread_row(&ui, thread).needs_approval);
        assert_eq!(ui.get_approval_audit().row_count(), 1);
        assert_eq!(
            ui.get_approval_audit()
                .row_data(0)
                .expect("denied audit row")
                .event
                .as_str(),
            "denied"
        );
    }
}

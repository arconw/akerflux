mod mock;
mod ui_scale;

use akerflux::agents::{self, AgentId};
use akerflux::app::{Controller, PermissionId};
use akerflux::domain::{Message, MessageKind, ThreadId, ToolStatus};
use akerflux::store::{AgentSetting, Store};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

slint::include_modules!();

struct ViewState {
    ids: Vec<ThreadId>,
    current: Option<ThreadId>,
    permission: Option<PermissionId>,
    // Last permission model contents, so a poll that changes nothing visible
    // does not replace the option delegates under the pointer.
    shown_permission: Option<PermissionId>,
    permission_title: String,
    permission_options: Vec<String>,
    shown_thread: Option<ThreadId>,
    options: HashMap<ThreadId, [i32; 4]>,
    threads: Rc<VecModel<Thread>>,
    items: Rc<VecModel<ChatItem>>,
    queue: Rc<VecModel<Queued>>,
}

impl ViewState {
    fn new() -> Self {
        Self {
            ids: Vec::new(),
            current: None,
            permission: None,
            shown_permission: None,
            permission_title: String::new(),
            permission_options: Vec::new(),
            shown_thread: None,
            options: HashMap::new(),
            threads: Rc::new(VecModel::default()),
            items: Rc::new(VecModel::default()),
            queue: Rc::new(VecModel::default()),
        }
    }
}

struct AgentCheckOutcome {
    row: usize,
    revision: u64,
    result: Result<agents::AgentCheck, agents::CheckError>,
}

type Shared<T> = Rc<RefCell<T>>;

fn thread_row(thread: &akerflux::domain::Thread, state: &str) -> Thread {
    Thread {
        id: thread.id.to_string().into(),
        title: thread.title.clone().into(),
        agent: thread.agent.display_name().into(),
        time: "".into(),
        running: matches!(state, "running" | "cancelling"),
        state: state.into(),
    }
}

fn chat_item(message: &Message) -> ChatItem {
    let (kind, title, status) = match message.kind {
        MessageKind::User => (ItemKind::User, "", ""),
        MessageKind::Agent => (ItemKind::Agent, "", ""),
        MessageKind::Thinking => (ItemKind::Thinking, "Thinking", ""),
        MessageKind::Plan => (ItemKind::Plan, "Plan", ""),
        MessageKind::Tool => {
            let (title, status) = message.tool.as_ref().map_or(("Tool call", ""), |tool| {
                (
                    tool.title.as_str(),
                    match tool.status {
                        ToolStatus::Running => "running",
                        ToolStatus::Completed => "ok",
                        ToolStatus::Failed => "failed",
                    },
                )
            });
            (ItemKind::Tool, title, status)
        }
        MessageKind::Error => (ItemKind::Error, "Error", ""),
        MessageKind::Notice => (ItemKind::Notice, "", ""),
    };
    ChatItem {
        kind,
        text: message.text.clone().into(),
        title: title.into(),
        status: status.into(),
        meta: "".into(),
    }
}

fn apply_options(ui: &AppWindow, thread: &akerflux::domain::Thread, view: &ViewState) {
    let opts = mock::options(thread.agent.display_name());
    let indexes = view
        .options
        .get(&thread.id)
        .copied()
        .unwrap_or([0, 0, 1, 0]);
    ui.set_modes(mock::strings(opts.modes));
    ui.set_fast_options(mock::strings(opts.fast));
    ui.set_reasoning_levels(mock::strings(opts.reasoning));
    ui.set_models(mock::strings(opts.models));
    ui.set_mode_index(indexes[0].clamp(0, opts.modes.len() as i32 - 1));
    ui.set_fast_index(indexes[1].clamp(0, opts.fast.len() as i32 - 1));
    ui.set_reasoning_index(indexes[2].clamp(0, opts.reasoning.len() as i32 - 1));
    ui.set_model_index(indexes[3].clamp(0, opts.models.len() as i32 - 1));
    ui.set_context_usage("".into());
}

fn queue_matches(model: &VecModel<Queued>, rows: &[Queued]) -> bool {
    model.row_count() == rows.len()
        && rows
            .iter()
            .enumerate()
            .all(|(index, row)| model.row_data(index).is_some_and(|current| &current == row))
}

/// Updates only changed sidebar rows, so an unrelated poll cannot reset the
/// inline rename state. A row-count change still needs a full reset.
fn sync_rows<T>(model: &VecModel<T>, rows: Vec<T>)
where
    T: Clone + PartialEq + 'static,
{
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}

/// Appends or replaces transcript rows without replacing unchanged delegates.
/// Expanded thinking and tool rows therefore survive streamed deltas. The
/// transcript is append-only, so a shorter model is truncated from the end.
fn sync_items(model: &VecModel<ChatItem>, rows: Vec<ChatItem>) {
    while model.row_count() > rows.len() {
        let last = model.row_count() - 1;
        model.remove(last);
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() == Some(&row) {
            continue;
        }
        if index < model.row_count() {
            model.set_row_data(index, row);
        } else {
            model.push(row);
        }
    }
}

/// Saves only when a command changed the controller. The dirty check must drop
/// its immutable borrow before `save` takes the mutable one.
fn save_if_dirty(controller: &Shared<Controller>) -> Result<bool, akerflux::store::StoreError> {
    let dirty = controller.borrow().dirty();
    if dirty {
        controller.borrow_mut().save()
    } else {
        Ok(false)
    }
}

fn refresh(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let rows: Vec<Thread> = controller
        .threads()
        .iter()
        .map(|thread| thread_row(thread, controller.thread_state(thread.id)))
        .collect();
    view.ids = controller
        .threads()
        .iter()
        .map(|thread| thread.id)
        .collect();
    sync_rows(&view.threads, rows);
    let selected = controller.selection();
    if view.current != selected {
        ui.set_editing_queue("".into());
    }
    view.current = selected;

    let Some(id) = view.current else {
        view.shown_thread = None;
        if view.items.row_count() > 0 {
            view.items.set_vec(Vec::new());
        }
        if view.queue.row_count() > 0 {
            view.queue.set_vec(Vec::new());
        }
        view.permission = None;
        ui.set_current_thread(-1);
        ui.set_permission_open(false);
        if view.shown_permission.take().is_some() || !view.permission_options.is_empty() {
            view.permission_options.clear();
            ui.set_permission_options(ModelRc::new(VecModel::<SharedString>::default()));
        }
        if !view.permission_title.is_empty() {
            view.permission_title.clear();
            ui.set_permission_title("".into());
        }
        return;
    };
    if let Some(index) = view.ids.iter().position(|candidate| *candidate == id) {
        ui.set_current_thread(index as i32);
    }
    let Some(thread) = controller.thread(id) else {
        return;
    };
    let switched = view.shown_thread != Some(id);
    let items = thread.messages.iter().map(chat_item).collect::<Vec<_>>();
    if switched {
        view.items.set_vec(items);
    } else {
        sync_items(&view.items, items);
    }
    let queue = thread
        .queue
        .iter()
        .map(|entry| Queued {
            id: entry.id.to_string().into(),
            text: entry.text.clone().into(),
        })
        .collect::<Vec<_>>();
    if switched || !queue_matches(&view.queue, &queue) {
        view.queue.set_vec(queue);
    }
    if switched || !view.options.contains_key(&id) {
        view.options.entry(id).or_insert([0, 0, 1, 0]);
        apply_options(ui, thread, view);
        view.shown_thread = Some(id);
    }
    let permission = controller.permission_for(id);
    view.permission = permission.as_ref().map(|permission| permission.id);
    let title = permission
        .as_ref()
        .map_or_else(String::new, |permission| permission.title.clone());
    if view.permission_title != title {
        view.permission_title = title;
        ui.set_permission_title(view.permission_title.clone().into());
    }
    let options = permission
        .as_ref()
        .map(|permission| permission.options.clone())
        .unwrap_or_default();
    if view.shown_permission != view.permission || view.permission_options != options {
        view.shown_permission = view.permission;
        view.permission_options = options;
        ui.set_permission_options(ModelRc::new(VecModel::from(
            view.permission_options
                .iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        )));
    }
    ui.set_permission_open(permission.is_some());
}

fn agent_from_config(config: &AgentConfig) -> Option<AgentId> {
    match config.id.as_str() {
        "opencode" => Some(AgentId::OpenCode),
        "codex" => Some(AgentId::Codex),
        "claude-code" => Some(AgentId::ClaudeCode),
        _ => None,
    }
}

fn new_thread_agent(controller: &Controller, cfgs: &VecModel<AgentConfig>) -> AgentId {
    if let Some(thread) = controller.selection().and_then(|id| controller.thread(id)) {
        return thread.agent;
    }
    cfgs.iter()
        .find(|config| config.enabled)
        .and_then(|config| agent_from_config(&config))
        .unwrap_or(AgentId::OpenCode)
}

fn new_thread_workspace(controller: &Controller) -> std::path::PathBuf {
    controller
        .selection()
        .and_then(|id| controller.thread(id))
        .map(|thread| thread.workspace.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("/"))
}

/// `path:a-b` for the lines touched by byte range `from..to` of the file body
/// (the whole file when the range is empty). New line numbers win over old ones.
fn diff_reference(files: &[DiffFile], file: i32, from: i32, to: i32) -> String {
    let Some(f) = files.get(file as usize) else {
        return String::new();
    };
    let lines: Vec<DiffLine> = f.lines.iter().collect();
    let row_at = |offset: i32| {
        let end = (offset.max(0) as usize).min(f.body.len());
        f.body.as_bytes()[..end]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
    };
    let rows = if from == to {
        0..lines.len()
    } else {
        row_at(from)..row_at(to) + 1
    };
    let numbers: Vec<u32> = lines[rows.start.min(lines.len())..rows.end.min(lines.len())]
        .iter()
        .filter_map(|l| {
            if l.new_no.is_empty() {
                &l.old_no
            } else {
                &l.new_no
            }
            .parse()
            .ok()
        })
        .collect();
    match (numbers.iter().min(), numbers.iter().max()) {
        (Some(a), Some(b)) if a == b => format!("{}:{a}", f.path),
        (Some(a), Some(b)) => format!("{}:{a}-{b}", f.path),
        _ => f.path.to_string(),
    }
}

/// Sidebar footer and import menu list the enabled, named agents.
fn sync_enabled_agents(ui: &AppWindow, cfgs: &VecModel<AgentConfig>) {
    let names: Vec<SharedString> = cfgs
        .iter()
        .filter(|a| a.enabled && !a.name.is_empty())
        .map(|a| a.name)
        .collect();
    ui.set_agents(ModelRc::new(VecModel::from(names)));
}

/// Builds the Slint agent rows from the stable provider specs and any saved
/// per-agent launch fields, so tests and chat launches use the same values.
fn agent_defaults(controller: &Controller) -> Vec<AgentConfig> {
    agents::SPECS
        .iter()
        .map(|spec| {
            let mut config = AgentConfig {
                id: spec.id.as_str().into(),
                name: spec.id.display_name().into(),
                cli: spec.cli.into(),
                command: spec.command.into(),
                args: spec.args.into(),
                ..Default::default()
            };
            let saved = controller
                .agent_settings()
                .agents
                .iter()
                .find(|setting| setting.id == spec.id.as_str());
            if let Some(setting) = saved {
                config.command = setting.command.clone().into();
                config.args = setting.args.clone().into();
                config.env = setting.env.clone().into();
                config.enabled = setting.enabled;
            }
            detect_agent(&mut config);
            if saved.is_none() {
                config.enabled = !config.cli_path.is_empty();
            }
            config
        })
        .collect()
}

/// Resolves the CLI and ACP command paths and derives the status.
fn detect_agent(config: &mut AgentConfig) {
    config.cli_path = agents::resolve(&config.cli)
        .map(|path| path.display().to_string())
        .unwrap_or_default()
        .into();
    config.command_path = agents::resolve(&config.command)
        .map(|path| path.display().to_string())
        .unwrap_or_default()
        .into();
    config.status = if !config.command_path.is_empty() {
        "ready"
    } else if !config.cli_path.is_empty() {
        "no-adapter"
    } else {
        "missing"
    }
    .into();
}

fn current_thread(ui: &AppWindow, view: &ViewState) -> Option<ThreadId> {
    view.ids
        .get(ui.get_current_thread().max(0) as usize)
        .copied()
}

fn queue_entry(
    controller: &Controller,
    thread: ThreadId,
    row: i32,
) -> Option<akerflux::domain::QueueEntryId> {
    controller
        .thread(thread)?
        .queue
        .get(row.max(0) as usize)
        .map(|entry| entry.id)
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui_scale::init(&ui);

    let logic = ui.global::<Logic>();
    logic.on_head_lines(|text, n| {
        text.lines()
            .take(n.max(0) as usize)
            .collect::<Vec<_>>()
            .join("\n")
            .into()
    });
    logic.on_line_count(|text| text.lines().count() as i32);
    logic.on_initial(|text| {
        text.chars()
            .next()
            .map(|c| c.to_uppercase().collect::<String>())
            .unwrap_or_default()
            .into()
    });
    logic.on_matches(|text, query| {
        let q = query.trim().to_lowercase();
        q.is_empty() || text.to_lowercase().contains(&q)
    });

    let controller: Shared<Controller> =
        Rc::new(RefCell::new(Controller::production(Store::open_default())));
    let agent_configs = Rc::new(VecModel::from(agent_defaults(&controller.borrow())));
    ui.set_agent_configs(ModelRc::from(agent_configs.clone()));
    sync_enabled_agents(&ui, &agent_configs);

    let agent_checks = Rc::new(RefCell::new(HashMap::<usize, u64>::new()));
    let agent_check_result: Arc<Mutex<Vec<AgentCheckOutcome>>> = Arc::new(Mutex::new(Vec::new()));
    let check_timer = Timer::default();
    {
        let cfgs = agent_configs.clone();
        let checks = agent_checks.clone();
        let results = agent_check_result.clone();
        check_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                let outcomes = results
                    .lock()
                    .map(|mut pending| std::mem::take(&mut *pending))
                    .unwrap_or_default();
                for outcome in outcomes {
                    if checks.borrow().get(&outcome.row).copied() != Some(outcome.revision) {
                        continue;
                    }
                    let Some(mut config) = cfgs.row_data(outcome.row) else {
                        continue;
                    };
                    match outcome.result {
                        Ok(check) => {
                            config.status = "connected".into();
                            let agent = check
                                .agent_info
                                .as_ref()
                                .map(|info| info.name.as_str())
                                .unwrap_or("unknown");
                            println!(
                                "[acp] {}: protocol v{}, adapter {agent}, loadSession={}, {} auth method(s)",
                                config.name,
                                check.protocol_version,
                                check.capabilities.load_session,
                                check.auth_methods.len()
                            );
                        }
                        Err(error) => {
                            config.status = "failed".into();
                            println!("[acp] {}: {error}", config.name);
                        }
                    }
                    cfgs.set_row_data(outcome.row, config);
                }
            },
        );
    }

    ui.set_branch(mock::branch().into());
    let diff_files = mock::diff();
    ui.set_diff_files(ModelRc::new(VecModel::from(diff_files.clone())));
    ui.on_diff_reference(move |file, from, to| diff_reference(&diff_files, file, from, to).into());

    let view: Shared<ViewState> = Rc::new(RefCell::new(ViewState::new()));
    {
        ui.set_threads(ModelRc::from(view.borrow().threads.clone()));
        ui.set_items(ModelRc::from(view.borrow().items.clone()));
        ui.set_queue(ModelRc::from(view.borrow().queue.clone()));
        let controller = controller.borrow();
        let mut view = view.borrow_mut();
        refresh(&ui, &controller, &mut view);
        if let Some(error) = controller.startup_error() {
            eprintln!("[store] {error}");
            ui.set_startup_notice(error.into());
        }
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_select_thread(move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let id = {
                let view = view.borrow();
                view.ids.get(row.max(0) as usize).copied()
            };
            let Some(id) = id else { return };
            controller.borrow_mut().select(id);
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_rename_thread(move |row, title| {
            let Some(ui) = weak.upgrade() else { return };
            let id = {
                let view = view.borrow();
                view.ids.get(row.max(0) as usize).copied()
            };
            if let Some(id) = id {
                controller.borrow_mut().rename(id, title.to_string());
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_delete_thread(move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let id = {
                let view = view.borrow();
                view.ids.get(row.max(0) as usize).copied()
            };
            if let Some(id) = id {
                controller.borrow_mut().delete(id);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view, cfgs) = (
            ui.as_weak(),
            controller.clone(),
            view.clone(),
            agent_configs.clone(),
        );
        ui.on_new_thread(move || {
            let Some(ui) = weak.upgrade() else { return };
            let agent = {
                let controller = controller.borrow();
                new_thread_agent(&controller, &cfgs)
            };
            let workspace = {
                let controller = controller.borrow();
                new_thread_workspace(&controller)
            };
            controller.borrow_mut().create_thread(agent, workspace);
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }

    // Import, fork and compaction are completed by later tasks.
    ui.on_import_from(|_| {});
    ui.on_fork(|| {});
    ui.on_compact(|| {});

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_send(move |text| -> bool {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            let Some(id) = current_thread(&ui, &view.borrow()) else {
                return false;
            };
            if !controller.borrow_mut().send(id, text.to_string()) {
                return false;
            }
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            true
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_stop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let id = current_thread(&ui, &view.borrow());
            if let Some(id) = id {
                controller.borrow_mut().stop(id);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_queue_send_now(move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let id = current_thread(&ui, &view.borrow());
            let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
            if let (Some(id), Some(entry)) = (id, entry) {
                controller.borrow_mut().send_now(id, entry);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_queue_cancel(move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let id = current_thread(&ui, &view.borrow());
            let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
            if let (Some(id), Some(entry)) = (id, entry) {
                controller.borrow_mut().remove_queue(id, entry);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_queue_edit(move |row, text| {
            let Some(ui) = weak.upgrade() else { return };
            let id = current_thread(&ui, &view.borrow());
            let entry = id.and_then(|id| queue_entry(&controller.borrow(), id, row));
            if let (Some(id), Some(entry)) = (id, entry) {
                controller
                    .borrow_mut()
                    .edit_queue(id, entry, text.to_string());
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_permission_choice(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let permission = view.borrow().permission;
            if let Some(permission) = permission {
                controller
                    .borrow_mut()
                    .resolve_permission(permission, Some(index.max(0) as usize));
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_permission_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            let permission = view.borrow().permission;
            if let Some(permission) = permission {
                controller.borrow_mut().resolve_permission(permission, None);
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    {
        let (ui_ptr, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_option_changed(move |kind, index| {
            let Some(ui) = ui_ptr.upgrade() else { return };
            let id = current_thread(&ui, &view.borrow());
            let Some(id) = id else { return };
            let agent = controller
                .borrow()
                .thread(id)
                .map(|thread| thread.agent.display_name())
                .unwrap_or("agent");
            {
                let mut view = view.borrow_mut();
                let indexes = view.options.entry(id).or_insert([0, 0, 1, 0]);
                match kind.as_str() {
                    "mode" => indexes[0] = index,
                    "fast" => indexes[1] = index,
                    "reasoning" => indexes[2] = index,
                    _ => indexes[3] = index,
                }
            }
            println!("[acp] {agent}: set {kind} = {index}");
        });
    }

    ui.on_refresh_diff(|| println!("[git] refresh diff"));

    {
        let (weak, cfgs, controller) = (ui.as_weak(), agent_configs.clone(), controller.clone());
        let checks = agent_checks.clone();
        ui.on_agent_edited(move |i, field, value| {
            let i = i as usize;
            let Some(mut a) = cfgs.row_data(i) else {
                return;
            };
            match field.as_str() {
                "enabled" => a.enabled = value == "1",
                "command" => a.command = value,
                "args" => a.args = value,
                "env" => a.env = value,
                _ => return,
            }
            *checks.borrow_mut().entry(i).or_insert(0) += 1;
            detect_agent(&mut a);
            controller.borrow_mut().upsert_agent_setting(AgentSetting {
                id: a.id.to_string(),
                enabled: a.enabled,
                command: a.command.to_string(),
                args: a.args.to_string(),
                env: a.env.to_string(),
            });
            cfgs.set_row_data(i, a);
            if let Some(ui) = weak.upgrade() {
                sync_enabled_agents(&ui, &cfgs);
            }
        });
    }

    {
        let cfgs = agent_configs.clone();
        let checks = agent_checks.clone();
        let results = agent_check_result.clone();
        ui.on_agent_test(move |i| {
            let i = i as usize;
            let Some(mut config) = cfgs.row_data(i) else {
                return;
            };
            let revision = {
                let mut checks = checks.borrow_mut();
                let revision = checks.entry(i).or_insert(0);
                *revision += 1;
                *revision
            };
            config.status = "checking".into();
            cfgs.set_row_data(i, config.clone());
            let command = config.command.to_string();
            let args = config.args.to_string();
            let env = config.env.to_string();
            let slot = results.clone();
            std::thread::spawn(move || {
                let result = agents::check_fields(&command, &args, &env, Duration::from_secs(8));
                if let Ok(mut pending) = slot.lock() {
                    pending.push(AgentCheckOutcome {
                        row: i,
                        revision,
                        result,
                    });
                }
            });
        });
    }

    {
        let cfgs = agent_configs.clone();
        ui.on_agents_rescan(move || {
            for i in 0..cfgs.row_count() {
                if let Some(mut a) = cfgs.row_data(i) {
                    detect_agent(&mut a);
                    cfgs.set_row_data(i, a);
                }
            }
        });
    }

    let poll_timer = Timer::default();
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            let changed = controller.borrow_mut().poll();
            if !changed {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            }
        });
    }

    let save_timer = Timer::default();
    {
        let controller = controller.clone();
        save_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            if let Err(error) = save_if_dirty(&controller) {
                eprintln!("[store] {error}");
            }
        });
    }

    let result = ui.run();
    if let Err(error) = controller.borrow_mut().save() {
        eprintln!("[store] {error}");
    }
    controller.borrow_mut().shutdown();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_snapshots_compare_stable_ids_and_text() {
        let queue = Queued {
            id: "queue-1".into(),
            text: "one".into(),
        };
        let other = Queued {
            id: "queue-2".into(),
            text: "two".into(),
        };
        let model = VecModel::default();
        assert!(queue_matches(&model, &[]));
        model.set_vec(vec![queue.clone(), other.clone()]);
        assert!(queue_matches(&model, &[queue.clone(), other.clone()]));
        assert!(!queue_matches(&model, &[other.clone(), queue.clone()]));
        assert!(!queue_matches(
            &model,
            &[
                queue,
                Queued {
                    id: "queue-2".into(),
                    text: "edited".into(),
                },
            ]
        ));
    }

    #[test]
    fn thread_snapshots_update_changed_rows_only() {
        let thread = Thread {
            id: "thread-1".into(),
            title: "One".into(),
            agent: "OpenCode".into(),
            time: "".into(),
            running: false,
            state: "idle".into(),
        };
        let model = VecModel::default();
        sync_rows(&model, vec![thread.clone()]);
        sync_rows(&model, vec![thread.clone()]);
        assert_eq!(model.row_data(0), Some(thread.clone()));
        let mut running = thread;
        running.running = true;
        running.state = "running".into();
        sync_rows(&model, vec![running.clone()]);
        assert_eq!(model.row_count(), 1);
        assert_eq!(model.row_data(0), Some(running));
    }

    #[test]
    fn transcript_snapshots_append_and_update_in_place() {
        let first = ChatItem {
            kind: ItemKind::Agent,
            text: "first".into(),
            title: "".into(),
            status: "".into(),
            meta: "".into(),
        };
        let second = ChatItem {
            kind: ItemKind::Tool,
            text: "running".into(),
            title: "read".into(),
            status: "running".into(),
            meta: "".into(),
        };
        let model = VecModel::default();
        sync_items(&model, vec![first.clone()]);
        let mut streamed = first;
        streamed.text = "first delta".into();
        sync_items(&model, vec![streamed.clone(), second.clone()]);
        assert_eq!(model.row_count(), 2);
        assert_eq!(model.row_data(0), Some(streamed));
        assert_eq!(model.row_data(1), Some(second.clone()));
        let mut finished = second;
        finished.status = "ok".into();
        sync_items(
            &model,
            vec![model.row_data(0).expect("first"), finished.clone()],
        );
        assert_eq!(model.row_count(), 2);
        assert_eq!(model.row_data(1), Some(finished));
    }

    #[test]
    fn autosave_persists_a_dirty_controller() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/03-live-chat");
        std::fs::create_dir_all(&root).expect("test root");
        let dir = tempfile::Builder::new()
            .prefix("autosave-")
            .tempdir_in(root)
            .expect("temporary directory");
        let store = Store::new(dir.path().join("state.json"));
        let controller: Shared<Controller> = Rc::new(RefCell::new(Controller::load(
            Some(store.clone()),
            Arc::new(agents::launch_for),
        )));
        assert!(!save_if_dirty(&controller).expect("a clean controller is not saved"));
        controller
            .borrow_mut()
            .create_thread(AgentId::OpenCode, dir.path());
        assert!(controller.borrow().dirty());
        assert!(save_if_dirty(&controller).expect("dirty controller saves"));
        assert!(!controller.borrow().dirty());
        let (state, error) = store.load_recovering();
        assert!(error.is_none(), "saved state must load cleanly: {error:?}");
        assert_eq!(state.threads.len(), 1);
    }
}

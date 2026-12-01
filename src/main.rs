mod mock;
mod ui_scale;

use akerflux::agents;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

slint::include_modules!();

struct ThreadData {
    id: u64,
    items: Rc<VecModel<ChatItem>>,
    queue: Rc<VecModel<Queued>>,
    // Bumped on every run/stop so stale timers can be ignored.
    generation: u64,
    mode: i32,
    fast: i32,
    reasoning: i32,
    model: i32,
}

struct State {
    threads: Rc<VecModel<Thread>>,
    // Parallel to `threads`.
    data: Vec<ThreadData>,
    next_id: u64,
}

type Shared = Rc<RefCell<State>>;

struct AgentCheckOutcome {
    row: usize,
    revision: u64,
    result: Result<agents::AgentCheck, agents::CheckError>,
}

impl State {
    fn add(&mut self, row: usize, thread: Thread, items: Vec<ChatItem>) {
        self.threads.insert(row, thread);
        self.data.insert(
            row,
            ThreadData {
                id: self.next_id,
                items: Rc::new(VecModel::from(items)),
                queue: Rc::new(VecModel::default()),
                generation: 0,
                mode: 0,
                fast: 0,
                reasoning: 1,
                model: 0,
            },
        );
        self.next_id += 1;
    }

    fn row_of(&self, id: u64) -> Option<usize> {
        self.data.iter().position(|d| d.id == id)
    }

    fn set_running(&self, row: usize, running: bool) {
        if let Some(mut t) = self.threads.row_data(row) {
            t.running = running;
            if running {
                t.time = "now".into();
            }
            self.threads.set_row_data(row, t);
        }
    }

    fn is_running(&self, row: usize) -> bool {
        self.threads.row_data(row).is_some_and(|t| t.running)
    }
}

fn thread(title: &str, agent: &str, time: &str) -> Thread {
    Thread { title: title.into(), agent: agent.into(), time: time.into(), running: false }
}

/// Points the chat pane at thread `row`: items, queue and agent options.
fn show_thread(ui: &AppWindow, state: &State, row: usize) {
    let (Some(t), Some(d)) = (state.threads.row_data(row), state.data.get(row)) else { return };
    let opts = mock::options(&t.agent);
    ui.set_current_thread(row as i32);
    ui.set_items(ModelRc::from(d.items.clone()));
    ui.set_queue(ModelRc::from(d.queue.clone()));
    ui.set_modes(mock::strings(opts.modes));
    ui.set_fast_options(mock::strings(opts.fast));
    ui.set_reasoning_levels(mock::strings(opts.reasoning));
    ui.set_models(mock::strings(opts.models));
    ui.set_mode_index(d.mode.min(opts.modes.len() as i32 - 1));
    ui.set_fast_index(d.fast.min(opts.fast.len() as i32 - 1));
    ui.set_reasoning_index(d.reasoning.min(opts.reasoning.len() as i32 - 1));
    ui.set_model_index(d.model.min(opts.models.len() as i32 - 1));
    ui.set_context_usage(format!("{}% context", 8 + d.items.row_count() * 6).into());
}

/// Starts a fake agent turn for `text` on thread `row`.
fn begin_run(ui: &Weak<AppWindow>, shared: &Shared, row: usize, text: SharedString) {
    let (id, generation) = {
        let mut st = shared.borrow_mut();
        let d = &mut st.data[row];
        d.generation += 1;
        d.items.push(mock::item(ItemKind::User, &text));
        let ids = (d.id, d.generation);
        st.set_running(row, true);
        ids
    };

    let steps = mock::reply(&text);
    let last = steps.len() - 1;
    for (i, (delay, item)) in steps.into_iter().enumerate() {
        let (ui, shared) = (ui.clone(), shared.clone());
        Timer::single_shot(Duration::from_millis(delay), move || {
            let next = {
                let st = shared.borrow();
                let Some(row) = st.row_of(id) else { return };
                let d = &st.data[row];
                if d.generation != generation || !st.is_running(row) {
                    return;
                }
                // A finished tool call replaces its own "running" placeholder.
                let n = d.items.row_count();
                let replace = n > 0
                    && d.items.row_data(n - 1).is_some_and(|prev| {
                        prev.kind == ItemKind::Tool && prev.status == "running" && prev.title == item.title
                    });
                if replace {
                    d.items.set_row_data(n - 1, item);
                } else {
                    d.items.push(item);
                }
                if i != last {
                    return;
                }
                st.set_running(row, false);
                (d.queue.row_count() > 0).then(|| (row, d.queue.remove(0).text))
            };
            if let Some((row, text)) = next {
                begin_run(&ui, &shared, row, text);
            }
        });
    }
}

fn stop_run(shared: &Shared, row: usize, note: &str) {
    let mut st = shared.borrow_mut();
    if !st.is_running(row) {
        return;
    }
    st.data[row].generation += 1;
    st.data[row].items.push(mock::item(ItemKind::Compacted, note));
    st.set_running(row, false);
}

/// `path:a-b` for the lines touched by byte range `from..to` of the file body
/// (the whole file when the range is empty). New line numbers win over old ones.
fn diff_reference(files: &[DiffFile], file: i32, from: i32, to: i32) -> String {
    let Some(f) = files.get(file as usize) else { return String::new() };
    let lines: Vec<DiffLine> = f.lines.iter().collect();
    let row_at = |offset: i32| {
        let end = (offset.max(0) as usize).min(f.body.len());
        f.body.as_bytes()[..end].iter().filter(|b| **b == b'\n').count()
    };
    let rows = if from == to { 0..lines.len() } else { row_at(from)..row_at(to) + 1 };
    let numbers: Vec<u32> = lines[rows.start.min(lines.len())..rows.end.min(lines.len())]
        .iter()
        .filter_map(|l| if l.new_no.is_empty() { &l.old_no } else { &l.new_no }.parse().ok())
        .collect();
    match (numbers.iter().min(), numbers.iter().max()) {
        (Some(a), Some(b)) if a == b => format!("{}:{a}", f.path),
        (Some(a), Some(b)) => format!("{}:{a}-{b}", f.path),
        _ => f.path.to_string(),
    }
}

/// Sidebar footer and import menu list the enabled, named agents.
fn sync_enabled_agents(ui: &AppWindow, cfgs: &VecModel<AgentConfig>) {
    let names: Vec<SharedString> = cfgs.iter().filter(|a| a.enabled && !a.name.is_empty()).map(|a| a.name).collect();
    ui.set_agents(ModelRc::new(VecModel::from(names)));
}

/// Builds the Slint agent rows from the stable provider specs.
fn agent_defaults() -> Vec<AgentConfig> {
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
            detect_agent(&mut config);
            config.enabled = !config.cli_path.is_empty();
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

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui_scale::init(&ui);

    let logic = ui.global::<Logic>();
    logic.on_head_lines(|text, n| text.lines().take(n.max(0) as usize).collect::<Vec<_>>().join("\n").into());
    logic.on_line_count(|text| text.lines().count() as i32);
    logic.on_initial(|text| text.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default().into());
    logic.on_matches(|text, query| {
        let q = query.trim().to_lowercase();
        q.is_empty() || text.to_lowercase().contains(&q)
    });

    let shared: Shared = Rc::new(RefCell::new(State {
        threads: Rc::new(VecModel::default()),
        data: Vec::new(),
        next_id: 0,
    }));
    {
        let mut st = shared.borrow_mut();
        for (title, agent, time, items) in mock::threads() {
            let row = st.data.len();
            st.add(row, thread(title, agent, time), items);
        }
        ui.set_threads(ModelRc::from(st.threads.clone()));
        show_thread(&ui, &st, 0);
    }
    let agent_configs = Rc::new(VecModel::from(agent_defaults()));
    ui.set_agent_configs(ModelRc::from(agent_configs.clone()));
    sync_enabled_agents(&ui, &agent_configs);

    let agent_checks = Rc::new(RefCell::new(HashMap::<usize, u64>::new()));
    let agent_check_result: Arc<Mutex<Vec<AgentCheckOutcome>>> = Arc::new(Mutex::new(Vec::new()));
    let check_timer = Timer::default();
    {
        let cfgs = agent_configs.clone();
        let checks = agent_checks.clone();
        let results = agent_check_result.clone();
        check_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let outcomes = results
                .lock()
                .map(|mut pending| std::mem::take(&mut *pending))
                .unwrap_or_default();
            for outcome in outcomes {
                if checks.borrow().get(&outcome.row).copied() != Some(outcome.revision) {
                    continue;
                }
                let Some(mut config) = cfgs.row_data(outcome.row) else { continue };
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
        });
    }
    ui.set_branch(mock::branch().into());
    let diff_files = mock::diff();
    ui.set_diff_files(ModelRc::new(VecModel::from(diff_files.clone())));
    ui.on_diff_reference(move |file, from, to| diff_reference(&diff_files, file, from, to).into());

    let weak = ui.as_weak();
    let s = shared.clone();
    ui.on_select_thread(move |row| {
        let ui = weak.unwrap();
        show_thread(&ui, &s.borrow(), row as usize);
    });

    let s = shared.clone();
    ui.on_rename_thread(move |row, title| {
        let st = s.borrow();
        if let Some(mut t) = st.threads.row_data(row as usize) {
            t.title = title;
            st.threads.set_row_data(row as usize, t);
        }
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_delete_thread(move |row| {
        let ui = weak.unwrap();
        let mut st = s.borrow_mut();
        if st.data.len() <= 1 {
            return;
        }
        let row = row as usize;
        st.threads.remove(row);
        st.data.remove(row);
        let current = ui.get_current_thread() as usize;
        let current = if current > row { current - 1 } else { current };
        show_thread(&ui, &st, current.min(st.data.len() - 1));
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_new_thread(move || {
        let ui = weak.unwrap();
        let mut st = s.borrow_mut();
        let agent = st.threads.row_data(ui.get_current_thread() as usize).map(|t| t.agent).unwrap_or_default();
        st.add(0, thread("New thread", &agent, "now"), vec![]);
        show_thread(&ui, &st, 0);
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_import_from(move |i| {
        let ui = weak.unwrap();
        let mut st = s.borrow_mut();
        let Some(agent) = ui.get_agents().row_data(i as usize) else { return };
        let agent = agent.as_str();
        let items = vec![
            mock::item(ItemKind::User, "Refactor the config loader to support per-project overrides."),
            mock::item(ItemKind::Agent, "Done. Project config in `.akerflux/config.toml` now overrides the global one key by key."),
        ];
        st.add(0, thread(&format!("Imported {agent} session"), agent, "imported"), items);
        show_thread(&ui, &st, 0);
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_send(move |text| {
        let ui = weak.unwrap();
        let row = ui.get_current_thread() as usize;
        let running = s.borrow().is_running(row);
        if running {
            s.borrow().data[row].queue.push(Queued { text });
        } else {
            begin_run(&weak, &s, row, text);
        }
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_stop(move || {
        let row = weak.unwrap().get_current_thread() as usize;
        stop_run(&s, row, "Stopped by user");
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_queue_send_now(move |i| {
        let row = weak.unwrap().get_current_thread() as usize;
        let text = s.borrow().data[row].queue.remove(i as usize).text;
        stop_run(&s, row, "Interrupted to send a queued message");
        begin_run(&weak, &s, row, text);
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_queue_cancel(move |i| {
        let row = weak.unwrap().get_current_thread() as usize;
        s.borrow().data[row].queue.remove(i as usize);
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_fork(move || {
        let ui = weak.unwrap();
        let mut st = s.borrow_mut();
        let row = ui.get_current_thread() as usize;
        let Some(t) = st.threads.row_data(row) else { return };
        let items: Vec<ChatItem> = st.data[row].items.iter().collect();
        st.add(row + 1, thread(&format!("{} (fork)", t.title), &t.agent, "now"), items);
        show_thread(&ui, &st, row + 1);
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_compact(move || {
        let ui = weak.unwrap();
        let st = s.borrow();
        let row = ui.get_current_thread() as usize;
        let items = &st.data[row].items;
        let n = items.row_count();
        if n == 0 {
            return;
        }
        items.set_vec(vec![
            mock::item(ItemKind::Compacted, &format!("Context compacted · {n} items summarized")),
            mock::item(ItemKind::Agent, "Summary: we discussed the task, inspected the code and applied the changes shown in the diff. Ready for the next step."),
        ]);
        show_thread(&ui, &st, row);
    });

    let (weak, s) = (ui.as_weak(), shared.clone());
    ui.on_option_changed(move |kind, i| {
        let ui = weak.unwrap();
        let mut st = s.borrow_mut();
        let row = ui.get_current_thread() as usize;
        let agent = st.threads.row_data(row).map(|t| t.agent).unwrap_or_default();
        let d = &mut st.data[row];
        match kind.as_str() {
            "mode" => d.mode = i,
            "fast" => d.fast = i,
            "reasoning" => d.reasoning = i,
            _ => d.model = i,
        }
        // Stand-in for the ACP call that changes the option on the agent.
        println!("[acp] {agent}: set {kind} = {i}");
    });

    ui.on_refresh_diff(|| println!("[git] refresh diff"));

    let (weak, cfgs) = (ui.as_weak(), agent_configs.clone());
    let checks = agent_checks.clone();
    ui.on_agent_edited(move |i, field, value| {
        let i = i as usize;
        let Some(mut a) = cfgs.row_data(i) else { return };
        match field.as_str() {
            "enabled" => a.enabled = value == "1",
            "command" => a.command = value,
            "args" => a.args = value,
            "env" => a.env = value,
            _ => return,
        }
        *checks.borrow_mut().entry(i).or_insert(0) += 1;
        detect_agent(&mut a);
        cfgs.set_row_data(i, a);
        sync_enabled_agents(&weak.unwrap(), &cfgs);
    });

    let cfgs = agent_configs.clone();
    let checks = agent_checks.clone();
    let results = agent_check_result.clone();
    ui.on_agent_test(move |i| {
        let i = i as usize;
        let Some(mut config) = cfgs.row_data(i) else { return };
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
                pending.push(AgentCheckOutcome { row: i, revision, result });
            }
        });
    });

    let cfgs = agent_configs.clone();
    ui.on_agents_rescan(move || {
        for i in 0..cfgs.row_count() {
            if let Some(mut a) = cfgs.row_data(i) {
                detect_agent(&mut a);
                cfgs.set_row_data(i, a);
            }
        }
    });

    ui.run()
}

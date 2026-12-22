use super::{AdapterUpdateRow, AdapterUpdatesModel, AppWindow, Shared, sync_rows};
use crate::agents::AgentId;
use crate::app::{AdapterUpdate, CheckState, Controller, UpdatePhase, UpdateState};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

fn row(update: &AdapterUpdate) -> AdapterUpdateRow {
    let (version, meta) = match &update.state {
        UpdateState::Available => (
            format!("{} → {}", update.installed, update.latest),
            if update.major { "Major update" } else { "" }.to_owned(),
        ),
        UpdateState::Waiting => (update.latest.clone(), "Waiting".to_owned()),
        UpdateState::Running(state) => {
            let label = match state.as_str() {
                "verifying" => "Verifying…",
                "installing" => "Installing…",
                "checking" => "Checking…",
                _ => "Downloading…",
            };
            (update.latest.clone(), label.to_owned())
        }
        UpdateState::Installed => (update.latest.clone(), "Installed".to_owned()),
        UpdateState::Failed(reason) => {
            (format!("{} · {reason}", update.installed), String::new())
        }
    };
    AdapterUpdateRow {
        name: update.agent.display_name().into(),
        version: version.into(),
        meta: meta.into(),
    }
}

fn check_text(check: CheckState) -> String {
    match check {
        CheckState::Never => String::new(),
        CheckState::Checking => "Checking for updates…".to_owned(),
        CheckState::Failed => "Could not check for updates".to_owned(),
        CheckState::Checked(age) => match age.as_secs() / 60 {
            0 => "Updates checked just now".to_owned(),
            minutes => format!("Updates checked {minutes} min ago"),
        },
    }
}

/// The version offered on an agent card, empty when it is current.
pub(super) fn update_version(controller: &Controller, agent: AgentId) -> String {
    controller
        .available_update(agent)
        .map_or_else(String::new, |update| update.latest)
}

pub(super) fn refresh(ui: &AppWindow, controller: &Controller) {
    let view = controller.adapter_update_view();
    let model = ui.global::<AdapterUpdatesModel>();
    model.set_open(view.open);
    model.set_phase(
        match view.phase {
            UpdatePhase::Available => "available",
            UpdatePhase::Downloading => "downloading",
            UpdatePhase::Failed => "failed",
        }
        .into(),
    );
    model.set_check_status(check_text(view.check).into());
    let rows = view.rows.iter().map(row).collect::<Vec<_>>();
    let current = model.get_rows();
    if let Some(current) = current.as_any().downcast_ref::<VecModel<AdapterUpdateRow>>() {
        sync_rows(current, rows);
    } else {
        model.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

/// `changed` redraws the window after an action.
pub(super) fn bind(
    ui: &AppWindow,
    controller: &Shared<Controller>,
    changed: impl Fn() + Clone + 'static,
) {
    let model = ui.global::<AdapterUpdatesModel>();
    let run = {
        let controller = controller.clone();
        move |action: &dyn Fn(&mut Controller)| {
            // Slint can raise `agents-opened` while the window is refreshing.
            let Ok(mut guard) = controller.try_borrow_mut() else {
                return;
            };
            action(&mut guard);
            drop(guard);
            changed();
        }
    };
    let download = run.clone();
    model.on_download(move || download(&Controller::download_adapter_updates));
    let update = run.clone();
    model.on_update(move |id| {
        if let Some(agent) = AgentId::parse(&id) {
            update(&|controller| controller.download_adapter_update(agent));
        }
    });
    let later = run.clone();
    model.on_later(move || later(&Controller::dismiss_adapter_updates));
    let cancel = run.clone();
    model.on_cancel(move || cancel(&Controller::cancel_adapter_updates));
    model.on_agents_opened(move || run(&Controller::refresh_adapter_updates));
}

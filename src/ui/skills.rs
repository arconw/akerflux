//! Settings → Skills editing and normal delete confirmation.

use super::*;

pub(super) struct SkillsUi {
    rows: Rc<VecModel<SkillRow>>,
    notice: String,
    error: String,
    confirm: Option<String>,
}

impl SkillsUi {
    pub(super) fn new() -> Self {
        Self {
            rows: Rc::new(VecModel::default()),
            notice: String::new(),
            error: String::new(),
            confirm: None,
        }
    }

    pub(super) fn model(&self) -> Rc<VecModel<SkillRow>> {
        self.rows.clone()
    }
}

pub(super) fn refresh_skills(ui: &AppWindow, controller: &Controller, view: &mut ViewState) {
    let rows = controller
        .skills()
        .skills
        .iter()
        .map(|skill| SkillRow {
            name: skill.name.clone().into(),
            description: skill.description.clone().into(),
            body: skill.body.clone().into(),
            enabled: skill.enabled,
        })
        .collect::<Vec<_>>();
    sync_rows(&view.skill_ui.rows, rows);
    ui.set_skill_notice(view.skill_ui.notice.clone().into());
    ui.set_skill_error(view.skill_ui.error.clone().into());
    let (title, detail) = match &view.skill_ui.confirm {
        Some(name) => (
            format!("Delete {name}?"),
            "The skill is removed from this profile. Agents will no longer list or expand it.".to_owned(),
        ),
        None => (String::new(), String::new()),
    };
    ui.set_skill_confirm_open(view.skill_ui.confirm.is_some());
    ui.set_skill_confirm_title(title.into());
    ui.set_skill_confirm_detail(detail.into());
}

pub(super) fn bind(ui: &AppWindow, controller: &Shared<Controller>, view: &Shared<ViewState>) {
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_skill_add(move |name, description, body| {
            let Some(ui) = weak.upgrade() else { return };
            let result = controller.borrow_mut().skill_add(
                name.as_str(),
                description.as_str(),
                body.as_str(),
                true,
            );
            let mut state = view.borrow_mut();
            match result {
                Ok(skill) => {
                    state.skill_ui.notice = format!("Added skill {}.", skill.name);
                    state.skill_ui.error.clear();
                }
                Err(error) => {
                    state.skill_ui.error = error.to_string();
                    state.skill_ui.notice.clear();
                }
            }
            refresh(&ui, &controller.borrow(), &mut state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_skill_edit(move |original, name, description, body| {
            let Some(ui) = weak.upgrade() else { return };
            let result = controller.borrow_mut().skill_edit(
                original.as_str(),
                Some(name.as_str()),
                Some(description.as_str()),
                Some(body.as_str()),
            );
            let mut state = view.borrow_mut();
            match result {
                Ok(skill) => {
                    state.skill_ui.notice = format!("Saved skill {}.", skill.name);
                    state.skill_ui.error.clear();
                }
                Err(error) => {
                    state.skill_ui.error = error.to_string();
                    state.skill_ui.notice.clear();
                }
            }
            refresh(&ui, &controller.borrow(), &mut state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_skill_toggle(move |name, enabled| {
            let Some(ui) = weak.upgrade() else { return };
            let result = controller
                .borrow_mut()
                .skill_set_enabled(name.as_str(), enabled);
            let mut state = view.borrow_mut();
            match result {
                Ok(skill) => {
                    state.skill_ui.notice = format!(
                        "{} skill {}.",
                        if skill.enabled { "Enabled" } else { "Disabled" },
                        skill.name
                    );
                    state.skill_ui.error.clear();
                }
                Err(error) => {
                    state.skill_ui.error = error.to_string();
                    state.skill_ui.notice.clear();
                }
            }
            refresh(&ui, &controller.borrow(), &mut state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_skill_request_delete(move |name| {
            let Some(ui) = weak.upgrade() else { return };
            let mut state = view.borrow_mut();
            state.skill_ui.confirm = Some(name.to_string());
            state.skill_ui.error.clear();
            refresh(&ui, &controller.borrow(), &mut state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_skill_confirm(move || {
            let Some(ui) = weak.upgrade() else { return };
            let name = view.borrow_mut().skill_ui.confirm.take();
            let result = name.map(|name| controller.borrow_mut().skill_remove(name.as_str()));
            let mut state = view.borrow_mut();
            match result {
                Some(Ok(skill)) => {
                    state.skill_ui.notice = format!("Deleted skill {}.", skill.name);
                    state.skill_ui.error.clear();
                }
                Some(Err(error)) => {
                    state.skill_ui.error = error.to_string();
                    state.skill_ui.notice.clear();
                }
                None => {}
            }
            refresh(&ui, &controller.borrow(), &mut state);
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_skill_cancel_confirm(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut state = view.borrow_mut();
            state.skill_ui.confirm = None;
            refresh(&ui, &controller.borrow(), &mut state);
        });
    }
}

//! Whole-message select mode for the chat transcript.
//!
//! Checked ids live here, keyed by message id, so Slint rows can be recreated
//! by the virtualized list without losing the choice. Copying reads every row
//! from the backing model rather than only the rows currently laid out.

use super::transcript::{SegmentOptions, first_line, tool_display_details};
use super::{AppWindow, ChatItem, ItemKind, Settings, TranscriptSelection};
use i_slint_core::platform::Clipboard;
use slint::{ComponentHandle, Model};
use std::{cell::RefCell, collections::HashSet, rc::Rc};

#[derive(Default)]
pub(super) struct MessageSelect {
    checked: HashSet<String>,
}

impl MessageSelect {
    pub(super) fn clear(&mut self) {
        self.checked.clear();
    }

    fn toggle(&mut self, id: &str) {
        if !self.checked.remove(id) {
            self.checked.insert(id.to_owned());
        }
    }

    fn is_checked(&self, id: &str) -> bool {
        self.checked.contains(id)
    }

    fn count(&self) -> i32 {
        self.checked.len() as i32
    }
}

pub(super) fn attach(ui: &AppWindow, state: &Rc<RefCell<MessageSelect>>) {
    let callbacks = ui.global::<TranscriptSelection>();
    callbacks.on_begin({
        let ui = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            state.borrow_mut().clear();
            let callbacks = ui.global::<TranscriptSelection>();
            callbacks.set_active(true);
            callbacks.set_checked_count(0);
            bump(&callbacks);
        }
    });
    callbacks.on_cancel({
        let ui = ui.as_weak();
        let state = state.clone();
        move || {
            if let Some(ui) = ui.upgrade() {
                finish(&ui, &state);
            }
        }
    });
    callbacks.on_toggle({
        let ui = ui.as_weak();
        let state = state.clone();
        move |id| {
            let Some(ui) = ui.upgrade() else { return };
            let count = {
                let mut state = state.borrow_mut();
                state.toggle(id.as_str());
                state.count()
            };
            let callbacks = ui.global::<TranscriptSelection>();
            callbacks.set_checked_count(count);
            bump(&callbacks);
        }
    });
    callbacks.on_is_selected({
        let state = state.clone();
        move |id, _revision| state.borrow().is_checked(id.as_str())
    });
    callbacks.on_copy_chat({
        let ui = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let text = copy_messages(&ui.get_items(), None, &segment_options(&ui));
            set_clipboard(&ui, &text);
            finish(&ui, &state);
        }
    });
    callbacks.on_copy_selected({
        let ui = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let checked = state.borrow().checked.clone();
            let text = copy_messages(&ui.get_items(), Some(&checked), &segment_options(&ui));
            set_clipboard(&ui, &text);
            finish(&ui, &state);
        }
    });
    callbacks.on_quote({
        let ui = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let checked = state.borrow().checked.clone();
            let quote = quote_messages(&ui.get_items(), &checked, &segment_options(&ui));
            if !quote.is_empty() {
                ui.invoke_append_quote(quote.into());
            }
            finish(&ui, &state);
        }
    });
}

/// Clears select mode, for example when another thread is selected.
pub(super) fn reset(ui: &AppWindow, state: &Rc<RefCell<MessageSelect>>) {
    finish(ui, state);
}

fn finish(ui: &AppWindow, state: &Rc<RefCell<MessageSelect>>) {
    state.borrow_mut().clear();
    let callbacks = ui.global::<TranscriptSelection>();
    callbacks.set_active(false);
    callbacks.set_checked_count(0);
    bump(&callbacks);
}

fn bump(callbacks: &TranscriptSelection) {
    callbacks.set_revision(callbacks.get_revision().wrapping_add(1));
}

fn segment_options(ui: &AppWindow) -> SegmentOptions {
    let settings = ui.global::<Settings>();
    SegmentOptions {
        thinking_expanded: settings.get_thinking_expanded(),
        thinking_lines: settings.get_thinking_lines().max(0) as usize,
        tool_expanded: settings.get_tool_expanded(),
        tool_lines: settings.get_tool_lines().max(0) as usize,
    }
}

fn set_clipboard(ui: &AppWindow, text: &str) {
    super::set_text_clipboard(ui, text, Clipboard::DefaultClipboard);
}

fn copy_messages<M: Model<Data = ChatItem>>(
    model: &M,
    checked: Option<&HashSet<String>>,
    options: &SegmentOptions,
) -> String {
    let mut messages = Vec::new();
    for row in 0..model.row_count() {
        let Some(item) = model.row_data(row) else {
            continue;
        };
        if checked.is_some_and(|checked| !checked.contains(item.id.as_str())) {
            continue;
        }
        if let Some(text) = message_markdown(&item, options)
            && !text.trim().is_empty()
        {
            messages.push(text);
        }
    }
    messages.join("\n\n")
}

fn quote_messages<M: Model<Data = ChatItem>>(
    model: &M,
    checked: &HashSet<String>,
    options: &SegmentOptions,
) -> String {
    let text = copy_messages(model, Some(checked), options);
    if text.is_empty() {
        return String::new();
    }
    let mut quote = text
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    quote.push_str("\n\n");
    quote
}

fn message_markdown(item: &ChatItem, options: &SegmentOptions) -> Option<String> {
    match item.kind {
        // Keep the original Markdown so formatting survives the copy.
        ItemKind::User => Some(role("User", &item.text)),
        ItemKind::Peer => Some(role(
            if item.title == "Peer message" {
                "Peer"
            } else {
                "Agent"
            },
            &item.text,
        )),
        ItemKind::Agent => Some(role("Agent", &item.text)),
        ItemKind::Tool => {
            let title = first_line(&item.title);
            let details = tool_display_details(item);
            if details.is_empty() {
                Some(format!("**Tool:** {title}"))
            } else {
                let fence = code_fence(&details);
                Some(format!("**Tool:** {title}\n\n{fence}\n{details}\n{fence}"))
            }
        }
        ItemKind::Thinking => {
            let expanded = if item.thinking_overridden {
                item.thinking_expanded
            } else {
                options.thinking_expanded
            };
            expanded.then(|| role("Thinking", &item.text))
        }
        ItemKind::Plan => Some(role("Plan", &item.text)),
        ItemKind::Error => Some(role("Error", &item.text)),
        ItemKind::Notice | ItemKind::Compacted => Some(item.text.to_string()),
    }
}

fn role(name: &str, body: &str) -> String {
    if body.is_empty() {
        format!("**{name}:**")
    } else {
        format!("**{name}:**\n{body}")
    }
}

fn code_fence(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        if character == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

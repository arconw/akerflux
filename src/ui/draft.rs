use super::{
    AppWindow, DraftAttachment, DraftSelection, Shared, ViewState, current_thread, refresh,
    screenshots, sync_rows,
};
use crate::app::Controller;
use crate::domain::{Attachment, AttachmentContent, Screenshot, ThreadId};
use i_slint_core::{platform::Clipboard, window::WindowInner};
use slint::{ComponentHandle, Image, SharedString};
use std::path::PathBuf;

const MAX_ATTACHMENTS: usize = 8;
const MAX_IMAGES: usize = 4;
const LONG_PASTE_BYTES: usize = 4096;
const LONG_PASTE_LINES: usize = 24;

pub(super) struct NewAttachment {
    content: AttachmentContent,
    preview: Option<Image>,
}

impl NewAttachment {
    fn image(draft: screenshots::DraftScreenshot) -> Self {
        Self {
            content: AttachmentContent::Image(draft.image),
            preview: Some(draft.preview),
        }
    }

    fn text(text: String) -> Self {
        Self {
            content: AttachmentContent::Text(text.into()),
            preview: None,
        }
    }
}

pub(super) fn files(paths: Vec<PathBuf>) -> Result<Vec<NewAttachment>, &'static str> {
    paths
        .into_iter()
        .map(|path| {
            if !path.is_file() || url::Url::from_file_path(&path).is_err() {
                return Err("Select existing local files.");
            }
            if path.to_str().is_none() {
                return Err("The file path is not valid UTF-8.");
            }
            Ok(NewAttachment {
                content: AttachmentContent::File(path),
                preview: None,
            })
        })
        .collect()
}

pub(super) fn paste(ui: &AppWindow) -> Result<Vec<NewAttachment>, &'static str> {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        if let Ok(paths) = clipboard.get().file_list()
            && !paths.is_empty()
        {
            return files(paths);
        }
        if let Some(image) = screenshots::read_clipboard(&mut clipboard)? {
            return Ok(vec![NewAttachment::image(image)]);
        }
    }
    let text = WindowInner::from_pub(ui.window())
        .context()
        .platform()
        .clipboard_text(Clipboard::DefaultClipboard);
    if let Some(text) = text
        && (text.len() >= LONG_PASTE_BYTES
            || text.lines().take(LONG_PASTE_LINES).count() == LONG_PASTE_LINES)
    {
        return Ok(vec![NewAttachment::text(text)]);
    }
    Ok(Vec::new())
}

#[derive(Default)]
pub(super) struct Draft {
    pub text: SharedString,
    attachments: Vec<(Attachment, DraftAttachment)>,
    next_id: u64,
}

impl Draft {
    pub fn rows(&self, text: &str) -> Vec<DraftAttachment> {
        let mut rows = self
            .attachments
            .iter()
            .filter_map(|(item, row)| text.find(&item.marker).map(|pos| (pos, row)))
            .collect::<Vec<_>>();
        rows.sort_by_key(|(pos, _)| *pos);
        rows.into_iter().map(|(_, row)| row.clone()).collect()
    }

    pub fn payload(&self) -> Vec<Attachment> {
        self.attachments
            .iter()
            .map(|(item, _)| item.clone())
            .collect()
    }

    pub fn insert(
        &mut self,
        text: &str,
        anchor: i32,
        cursor: i32,
        items: Vec<NewAttachment>,
        supports_images: Option<bool>,
    ) -> Result<(SharedString, i32), &'static str> {
        let anchor = byte_offset(text, anchor);
        let cursor = byte_offset(text, cursor);
        let (start, end) = (anchor.min(cursor), anchor.max(cursor));
        let existing = self
            .attachments
            .iter()
            .filter(|(item, _)| item.is_in(&text[..start]) || item.is_in(&text[end..]));
        if existing.clone().count() + items.len() > MAX_ATTACHMENTS {
            return Err("A draft can have up to eight attachments.");
        }
        let contents = existing
            .map(|(item, _)| &item.content)
            .chain(items.iter().map(|item| &item.content));
        let mut image_count = 0;
        let mut image_bytes = 0;
        let mut text_bytes = 0;
        for content in contents {
            match content {
                AttachmentContent::Image(image) => {
                    image_count += 1;
                    image_bytes += image.base64().len();
                }
                AttachmentContent::Text(text) => text_bytes += text.len(),
                AttachmentContent::File(_) => {}
            }
        }
        if image_count > 0 && supports_images == Some(false) {
            return Err("This agent does not accept images.");
        }
        if image_count > MAX_IMAGES || image_bytes > Screenshot::MAX_TOTAL_ENCODED_LEN {
            return Err("A draft can have up to four screenshots within the image size limit.");
        }
        if text_bytes > Attachment::MAX_TEXT_BYTES {
            return Err(
                "Pasted text attachments can total up to 256 KiB. Save larger text to a file and attach it.",
            );
        }

        let mut edited = String::from(&text[..start]);
        if edited
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
        {
            edited.push(' ');
        }
        self.attachments
            .retain(|(item, _)| item.is_in(&text[..start]) || item.is_in(&text[end..]));
        for item in items {
            let (kind, detail) = match &item.content {
                AttachmentContent::Image(_) => ("image", String::new()),
                AttachmentContent::File(path) => ("file", short_filename(path)),
                AttachmentContent::Text(_) => ("long text", String::new()),
            };
            let marker = loop {
                self.next_id += 1;
                let marker = if detail.is_empty() {
                    format!("[{kind} {}]", self.next_id)
                } else {
                    format!("[{kind} {}: {detail}]", self.next_id)
                };
                if !text.contains(&marker) {
                    break marker;
                }
            };
            let row = DraftAttachment {
                marker: marker.as_str().into(),
                preview: item.preview.clone().unwrap_or_default(),
                is_image: item.preview.is_some(),
            };
            edited.push_str(&marker);
            edited.push(' ');
            self.attachments.push((
                Attachment {
                    marker,
                    content: item.content,
                },
                row,
            ));
        }
        if text[end..].starts_with(char::is_whitespace) {
            edited.pop();
        }
        let cursor = edited.len() as i32;
        edited.push_str(&text[end..]);
        Ok((edited.into(), cursor))
    }

    pub fn remove(
        &mut self,
        text: &str,
        marker: &str,
        mut selection: DraftSelection,
    ) -> (SharedString, DraftSelection) {
        let Some(index) = self
            .attachments
            .iter()
            .position(|(item, _)| item.marker == marker)
        else {
            return (text.into(), selection);
        };
        self.attachments.remove(index);
        let mut edited = String::from(text);
        // Walk from right to left so the earlier offsets stay valid.
        for (start, _) in text.rmatch_indices(marker) {
            let mut end = start + marker.len();
            if text[end..].starts_with(' ')
                && (start == 0 || text[..start].ends_with(char::is_whitespace))
            {
                end += 1;
            }
            edited.replace_range(start..end, "");
            let len = (end - start) as i32;
            let start = start as i32;
            selection.anchor -= (selection.anchor - start).clamp(0, len);
            selection.cursor -= (selection.cursor - start).clamp(0, len);
        }
        (edited.into(), selection)
    }
}

fn byte_offset(text: &str, offset: i32) -> usize {
    text.floor_char_boundary(offset.max(0) as usize)
}

fn short_filename(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let mut chars = name.chars().map(|c| {
        if c.is_control() || matches!(c, '[' | ']') {
            '_'
        } else {
            c
        }
    });
    let mut label: String = chars.by_ref().take(64).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

pub(super) fn refresh_attachments(ui: &AppWindow, view: &ViewState, id: Option<ThreadId>) {
    let rows = id
        .and_then(|id| view.drafts.get(&id))
        .map(|draft| draft.rows(ui.get_draft_text().as_str()))
        .unwrap_or_default();
    sync_rows(&view.draft_attachments, rows);
}

fn insert_attachments(
    ui: &AppWindow,
    view: &mut ViewState,
    id: ThreadId,
    anchor: i32,
    cursor: i32,
    items: Result<Vec<NewAttachment>, &'static str>,
    supports_images: Option<bool>,
) -> i32 {
    let edited = items.and_then(|items| {
        if items.is_empty() {
            return Ok(None);
        }
        view.drafts
            .entry(id)
            .or_default()
            .insert(
                ui.get_draft_text().as_str(),
                anchor,
                cursor,
                items,
                supports_images,
            )
            .map(Some)
    });
    match edited {
        Ok(Some((text, cursor))) => {
            ui.set_draft_text(text);
            ui.set_startup_notice("".into());
            refresh_attachments(ui, view, Some(id));
            cursor
        }
        Ok(None) => -1,
        Err(error) => {
            ui.set_startup_notice(error.into());
            -2
        }
    }
}

pub(super) fn bind(ui: &AppWindow, controller: &Shared<Controller>, view: &Shared<ViewState>) {
    ui.on_has_dropped_files(|data| data.has_file_paths());
    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_drop_files(move |data, selection| {
            let Some(ui) = weak.upgrade() else { return -1 };
            let mut view = view.borrow_mut();
            let Some(id) = view.current else { return -1 };
            let Ok(paths) = data.file_paths() else {
                return -1;
            };
            insert_attachments(
                &ui,
                &mut view,
                id,
                selection.anchor,
                selection.cursor,
                files(paths.map(std::path::Path::to_path_buf).collect()),
                None,
            )
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_paste_attachment(move |anchor, cursor| {
            let Some(ui) = weak.upgrade() else { return -1 };
            let Some(id) = view.borrow().current else {
                return -1;
            };
            let supports_images = controller.borrow().supports_screenshots(id);
            let items = paste(&ui);
            insert_attachments(
                &ui,
                &mut view.borrow_mut(),
                id,
                anchor,
                cursor,
                items,
                supports_images,
            )
        });
    }

    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_attach_files(move |anchor, cursor| {
            let Some(ui) = weak.upgrade() else { return -1 };
            let Some(id) = view.borrow().current else {
                return -1;
            };
            let mut dialog = rfd::FileDialog::new()
                .set_parent(&ui.window().window_handle())
                .set_title("Attach files");
            let workspace = ui.get_workspace();
            if std::path::Path::new(workspace.as_str()).is_dir() {
                dialog = dialog.set_directory(workspace.as_str());
            }
            let Some(paths) = dialog.pick_files() else {
                return -1;
            };
            if view.borrow().current != Some(id) {
                return -1;
            }
            insert_attachments(
                &ui,
                &mut view.borrow_mut(),
                id,
                anchor,
                cursor,
                files(paths),
                None,
            )
        });
    }

    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_draft_edited(move || {
            let Some(ui) = weak.upgrade() else { return };
            let view = view.borrow();
            refresh_attachments(&ui, &view, view.current);
        });
    }

    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_remove_draft_attachment(move |marker, selection| {
            let Some(ui) = weak.upgrade() else {
                return selection;
            };
            let mut view = view.borrow_mut();
            let Some(id) = view.current else {
                return selection;
            };
            let Some(draft) = view.drafts.get_mut(&id) else {
                return selection;
            };
            let (text, selection) =
                draft.remove(ui.get_draft_text().as_str(), marker.as_str(), selection);
            ui.set_draft_text(text);
            refresh_attachments(&ui, &view, Some(id));
            selection
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_send(move |text| -> bool {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            let Some(id) = current_thread(&ui, &view.borrow()) else {
                return false;
            };
            let attachments = view
                .borrow()
                .drafts
                .get(&id)
                .map(Draft::payload)
                .unwrap_or_default();
            let result =
                controller
                    .borrow_mut()
                    .send_with_attachments(id, text.to_string(), attachments);
            match result {
                Ok(true) => {
                    ui.set_startup_notice("".into());
                    let mut view = view.borrow_mut();
                    view.drafts.remove(&id);
                    refresh_attachments(&ui, &view, Some(id));
                }
                Ok(false) => return false,
                Err(error) => {
                    ui.set_startup_notice(error.to_string().into());
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                    return false;
                }
            }
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
            true
        });
    }
}

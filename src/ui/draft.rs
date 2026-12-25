use super::{
    AppWindow, DraftAttachment, DraftSelection, Shared, ViewState, current_thread, refresh,
    screenshots, sync_rows,
};
use crate::app::Controller;
use crate::domain::{Attachment, AttachmentContent, Screenshot, ThreadId};
use i_slint_core::{platform::Clipboard, window::WindowInner};
use slint::{ComponentHandle, Image, SharedString};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ATTACHMENTS: usize = 50;
const LONG_PASTE_BYTES: usize = 4096;
const LONG_PASTE_LINES: usize = 24;
const PASTED_TEXT_LABEL_CHARS: usize = 24;
pub(crate) const MAX_PASTE_BYTES: usize = 100 * 1024 * 1024;
const PASTED_TEXT_DIR: &str = "pasted-text";
static PASTED_TEXT_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    fn file(path: PathBuf) -> Self {
        Self {
            content: AttachmentContent::File(path),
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
            Ok(NewAttachment::file(path))
        })
        .collect()
}

pub(super) fn paste(
    ui: &AppWindow,
    paste_dir: Option<&Path>,
) -> Result<Vec<NewAttachment>, &'static str> {
    use slint::winit_030::WinitWindowAccessor;

    // Without a real window, as in tests, the system clipboard is not ours.
    if ui.window().has_winit_window()
        && let Ok(mut clipboard) = arboard::Clipboard::new()
    {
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
        return Ok(vec![pasted_text_attachment(text, paste_dir)?]);
    }
    Ok(Vec::new())
}

fn check_paste_size(bytes: usize) -> Result<(), &'static str> {
    if bytes > MAX_PASTE_BYTES {
        Err("Pasted text can be up to 100 MiB. Split or trim the text before pasting.")
    } else {
        Ok(())
    }
}

fn pasted_text_attachment(
    text: String,
    paste_dir: Option<&Path>,
) -> Result<NewAttachment, &'static str> {
    check_paste_size(text.len())?;
    if text.len() <= Attachment::MAX_INLINE_TEXT_BYTES {
        return Ok(NewAttachment::text(text));
    }
    let paste_dir = paste_dir
        .ok_or("Could not locate the Akerflux profile directory to save the pasted text.")?;
    let path = write_pasted_text(paste_dir, &text)
        .map_err(|_| "Could not save the pasted text to the Akerflux profile.")?;
    Ok(NewAttachment::file(path))
}

fn write_pasted_text(profile_dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    let directory = profile_dir.join(PASTED_TEXT_DIR);
    fs::create_dir_all(&directory)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    loop {
        let counter = PASTED_TEXT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!("paste-{stamp}-{counter}.txt"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        if let Err(error) = file.write_all(text.as_bytes()) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        return Ok(path);
    }
}

pub(super) fn cleanup_pasted_files(paste_dir: Option<&Path>, paths: &[PathBuf]) {
    let Some(paste_dir) = paste_dir else {
        return;
    };
    let directory = paste_dir.join(PASTED_TEXT_DIR);
    for path in paths {
        let is_ours = path.parent() == Some(directory.as_path())
            && path.extension().is_some_and(|extension| extension == "txt")
            && path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("paste-"));
        if is_ours {
            let _ = fs::remove_file(path);
        }
    }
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

    pub fn file_paths(&self) -> Vec<PathBuf> {
        self.attachments
            .iter()
            .filter_map(|(item, _)| match &item.content {
                AttachmentContent::File(path) => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn insert(
        &mut self,
        text: &str,
        anchor: i32,
        cursor: i32,
        items: Vec<NewAttachment>,
        supports_images: Option<bool>,
    ) -> Result<(SharedString, i32, Vec<PathBuf>), &'static str> {
        let (anchor, cursor) = self.normalize_selection(text, anchor, cursor, cursor);
        let (start, end) = (anchor.min(cursor) as usize, anchor.max(cursor) as usize);
        let keeps = |item: &Attachment| item.is_in(&text[..start]) || item.is_in(&text[end..]);
        let existing = self.attachments.iter().filter(|(item, _)| keeps(item));
        if existing.clone().count() + items.len() > MAX_ATTACHMENTS {
            return Err("A draft can have up to 50 attachments.");
        }
        let contents = existing
            .map(|(item, _)| &item.content)
            .chain(items.iter().map(|item| &item.content));
        let mut has_images = false;
        let mut image_bytes = 0;
        for content in contents {
            if let AttachmentContent::Image(image) = content {
                has_images = true;
                image_bytes += image.base64().len();
            }
        }
        if has_images && supports_images == Some(false) {
            return Err("This agent does not accept images.");
        }
        if image_bytes > Screenshot::MAX_TOTAL_ENCODED_LEN {
            return Err("These screenshots are too large to send together.");
        }

        let mut edited = String::from(&text[..start]);
        if edited
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
        {
            edited.push(' ');
        }
        let mut removed_files = Vec::new();
        self.attachments.retain(|(item, _)| {
            let keep = keeps(item);
            if !keep && let AttachmentContent::File(path) = &item.content {
                removed_files.push(path.clone());
            }
            keep
        });
        for item in items {
            let marker = match &item.content {
                AttachmentContent::Image(_) => loop {
                    self.next_id += 1;
                    let marker = format!("[image {}]", self.next_id);
                    if !self.marker_used(&marker, text) {
                        break marker;
                    }
                },
                AttachmentContent::File(path) => {
                    let detail = short_filename(path);
                    loop {
                        self.next_id += 1;
                        let marker = format!("[file {}: {detail}]", self.next_id);
                        if !self.marker_used(&marker, text) {
                            break marker;
                        }
                    }
                }
                AttachmentContent::Text(pasted) => {
                    let label = text_marker_label(pasted);
                    self.unique_marker(&label, text)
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
        Ok((edited.into(), cursor, removed_files))
    }

    pub fn remove(
        &mut self,
        text: &str,
        marker: &str,
        mut selection: DraftSelection,
    ) -> (SharedString, DraftSelection, Vec<PathBuf>) {
        let Some(index) = self
            .attachments
            .iter()
            .position(|(item, _)| item.marker == marker)
        else {
            return (text.into(), selection, Vec::new());
        };
        let (removed, _) = self.attachments.remove(index);
        let removed_files = match &removed.content {
            AttachmentContent::File(path) => vec![path.clone()],
            _ => Vec::new(),
        };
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
        (edited.into(), selection, removed_files)
    }

    pub fn normalize_selection(
        &self,
        text: &str,
        anchor: i32,
        cursor: i32,
        previous_cursor: i32,
    ) -> (i32, i32) {
        let anchor = byte_offset(text, anchor) as i32;
        let cursor = byte_offset(text, cursor) as i32;
        let previous = byte_offset(text, previous_cursor) as i32;
        let spans = self.marker_spans(text);
        if anchor == cursor {
            let mut offset = cursor;
            for (start, end, _) in &spans {
                if (*start as i32) < offset && offset < (*end as i32) {
                    offset = if previous < offset {
                        *end as i32
                    } else if previous > offset {
                        *start as i32
                    } else if offset - *start as i32 <= *end as i32 - offset {
                        *start as i32
                    } else {
                        *end as i32
                    };
                    break;
                }
            }
            return (offset, offset);
        }
        let forward = anchor <= cursor;
        let (mut low, mut high) = if forward {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        for (start, end, _) in spans {
            if start < low as usize && (low as usize) < end {
                low = start as i32;
            }
            if start < high as usize && (high as usize) < end {
                high = end as i32;
            }
        }
        if forward { (low, high) } else { (high, low) }
    }

    pub fn marker_at(&self, text: &str, offset: i32) -> Option<String> {
        let offset = byte_offset(text, offset);
        self.marker_spans(text)
            .into_iter()
            .find(|(start, end, _)| *start < offset && offset < *end)
            .map(|(_, _, marker)| marker)
    }

    pub fn delete_adjacent_marker(
        &mut self,
        text: &str,
        selection: DraftSelection,
        backspace: bool,
    ) -> Option<(SharedString, DraftSelection, Vec<PathBuf>)> {
        if selection.anchor != selection.cursor {
            return None;
        }
        let offset = byte_offset(text, selection.cursor);
        let marker = self
            .marker_spans(text)
            .into_iter()
            .find(|(start, end, _)| {
                if backspace {
                    *end == offset
                } else {
                    *start == offset
                }
            })
            .map(|(_, _, marker)| marker)?;
        Some(self.remove(text, &marker, selection))
    }

    pub fn prune(&mut self, text: &str) -> Vec<PathBuf> {
        let mut removed_files = Vec::new();
        self.attachments.retain(|(item, _)| {
            let keep = item.is_in(text);
            if !keep && let AttachmentContent::File(path) = &item.content {
                removed_files.push(path.clone());
            }
            keep
        });
        removed_files
    }

    fn marker_spans(&self, text: &str) -> Vec<(usize, usize, String)> {
        let mut spans = Vec::new();
        for (item, _) in &self.attachments {
            if item.marker.is_empty() {
                continue;
            }
            for (start, _) in text.match_indices(&item.marker) {
                spans.push((start, start + item.marker.len(), item.marker.clone()));
            }
        }
        spans.sort_by_key(|(start, _, _)| *start);
        spans
    }

    fn marker_used(&self, marker: &str, text: &str) -> bool {
        text.contains(marker)
            || self
                .attachments
                .iter()
                .any(|(item, _)| item.marker == marker)
    }

    fn unique_marker(&self, label: &str, text: &str) -> String {
        let marker = format!("[{label}]");
        if !self.marker_used(&marker, text) {
            return marker;
        }
        for suffix in 2.. {
            let marker = format!("[{label} {suffix}]");
            if !self.marker_used(&marker, text) {
                return marker;
            }
        }
        unreachable!("suffix search is unbounded")
    }
}

fn byte_offset(text: &str, offset: i32) -> usize {
    text.floor_char_boundary(offset.max(0) as usize)
}

fn text_marker_label(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let mut label: String = chars.by_ref().take(PASTED_TEXT_LABEL_CHARS).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    if label.is_empty() {
        return "pasted text".to_owned();
    }
    label
        .chars()
        .map(|character| match character {
            '[' => '(',
            ']' => ')',
            character if character.is_control() => ' ',
            character => character,
        })
        .collect()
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

pub(super) fn discard(view: &mut ViewState, id: ThreadId) {
    if let Some(draft) = view.drafts.remove(&id) {
        cleanup_pasted_files(view.paste_dir.as_deref(), &draft.file_paths());
    }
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
        Ok(Some((text, cursor, removed))) => {
            cleanup_pasted_files(view.paste_dir.as_deref(), &removed);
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
            let (id, paste_dir) = {
                let view = view.borrow();
                (view.current, view.paste_dir.clone())
            };
            let Some(id) = id else {
                return -1;
            };
            let supports_images = controller.borrow().supports_screenshots(id);
            let items = paste(&ui, paste_dir.as_deref());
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
            let mut view = view.borrow_mut();
            let Some(id) = view.current else {
                return;
            };
            let paste_dir = view.paste_dir.clone();
            let text = ui.get_draft_text();
            if let Some(draft) = view.drafts.get_mut(&id) {
                let removed = draft.prune(text.as_str());
                cleanup_pasted_files(paste_dir.as_deref(), &removed);
            }
            refresh_attachments(&ui, &view, Some(id));
        });
    }

    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_normalize_draft_caret({
            let (weak, view) = (weak.clone(), view.clone());
            let previous = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
            let previous_text = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
            move |anchor, cursor, from_key| {
                let Some(ui) = weak.upgrade() else {
                    return DraftSelection { anchor, cursor };
                };
                let view = view.borrow();
                let Some(id) = view.current else {
                    return DraftSelection { anchor, cursor };
                };
                let Some(draft) = view.drafts.get(&id) else {
                    return DraftSelection { anchor, cursor };
                };
                let text = ui.get_draft_text();
                let last = previous.get();
                let same_text = previous_text.borrow().as_str() == text.as_str();
                *previous_text.borrow_mut() = text.to_string();
                let clicked_marker = (!from_key && same_text)
                    .then(|| draft.marker_at(text.as_str(), cursor))
                    .flatten();
                let (anchor, cursor) =
                    draft.normalize_selection(text.as_str(), anchor, cursor, last.1);
                previous.set((anchor, cursor));
                if let Some(marker) = clicked_marker {
                    ui.invoke_marker_preview("".into(), marker.as_str().into());
                }
                DraftSelection { anchor, cursor }
            }
        });
    }

    {
        let (weak, view) = (ui.as_weak(), view.clone());
        ui.on_delete_draft_marker(move |backspace, selection| {
            let Some(ui) = weak.upgrade() else {
                return DraftSelection {
                    anchor: -1,
                    cursor: -1,
                };
            };
            let mut view = view.borrow_mut();
            let Some(id) = view.current else {
                return DraftSelection {
                    anchor: -1,
                    cursor: -1,
                };
            };
            let paste_dir = view.paste_dir.clone();
            let Some(draft) = view.drafts.get_mut(&id) else {
                return DraftSelection {
                    anchor: -1,
                    cursor: -1,
                };
            };
            let Some((text, selection, removed)) =
                draft.delete_adjacent_marker(ui.get_draft_text().as_str(), selection, backspace)
            else {
                return DraftSelection {
                    anchor: -1,
                    cursor: -1,
                };
            };
            cleanup_pasted_files(paste_dir.as_deref(), &removed);
            ui.set_draft_text(text);
            refresh_attachments(&ui, &view, Some(id));
            selection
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
            let paste_dir = view.paste_dir.clone();
            let Some(draft) = view.drafts.get_mut(&id) else {
                return selection;
            };
            let (text, selection, removed) =
                draft.remove(ui.get_draft_text().as_str(), marker.as_str(), selection);
            cleanup_pasted_files(paste_dir.as_deref(), &removed);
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
            let is_child = controller
                .borrow()
                .thread(id)
                .is_some_and(|thread| thread.subagent.is_some());
            if is_child {
                let has_attachments = view
                    .borrow()
                    .drafts
                    .get(&id)
                    .is_some_and(|draft| !draft.payload().is_empty());
                if text.trim().is_empty() && !has_attachments {
                    return false;
                }
                view.borrow_mut().child_confirm = Some(super::PendingChildSend {
                    thread: id,
                    text: text.to_string(),
                });
                ui.set_startup_notice("".into());
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                return false;
            }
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

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_child_confirm_send(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let pending = view.borrow_mut().child_confirm.take();
            let Some(pending) = pending else {
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                return;
            };
            let id = pending.thread;
            if controller.borrow().selection() != Some(id) {
                refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                return;
            }
            let attachments = view
                .borrow()
                .drafts
                .get(&id)
                .map(Draft::payload)
                .unwrap_or_default();
            let result = controller
                .borrow_mut()
                .send_child_from_user_with_attachments(id, pending.text, attachments);
            match result {
                Ok(true) => {
                    ui.set_startup_notice("".into());
                    ui.set_draft_text("".into());
                    let mut view = view.borrow_mut();
                    discard(&mut view, id);
                    refresh_attachments(&ui, &view, Some(id));
                    refresh(&ui, &controller.borrow(), &mut view);
                }
                Ok(false) => {
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
                Err(error) => {
                    ui.set_startup_notice(error.to_string().into());
                    refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
                }
            }
        });
    }

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_child_confirm_cancel(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            view.borrow_mut().child_confirm = None;
            refresh(&ui, &controller.borrow(), &mut view.borrow_mut());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::AppBridge;

    fn scratch() -> tempfile::TempDir {
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-tests/attachments");
        fs::create_dir_all(&root).expect("test root");
        tempfile::Builder::new()
            .prefix("draft-")
            .tempdir_in(root)
            .expect("temporary profile")
    }

    fn draft_with_texts(texts: &[&str]) -> (Draft, String, Vec<String>) {
        let mut draft = Draft::default();
        let mut text = String::new();
        for value in texts {
            let (edited, _, _) = draft
                .insert(
                    &text,
                    text.len() as i32,
                    text.len() as i32,
                    vec![NewAttachment::text((*value).to_owned())],
                    None,
                )
                .expect("insert text attachment");
            text = edited.to_string();
        }
        let markers = draft
            .payload()
            .into_iter()
            .map(|item| item.marker)
            .collect();
        (draft, text, markers)
    }

    #[test]
    fn large_pasted_text_is_written_to_the_profile() {
        let dir = scratch();
        let text = "long line\n".repeat(Attachment::MAX_INLINE_TEXT_BYTES / 8);
        let item = pasted_text_attachment(text.clone(), Some(dir.path())).expect("large paste");
        match item.content {
            AttachmentContent::File(path) => {
                assert_eq!(
                    path.parent(),
                    Some(dir.path().join(PASTED_TEXT_DIR).as_path())
                );
                assert_eq!(
                    path.extension().and_then(|value| value.to_str()),
                    Some("txt")
                );
                assert_eq!(fs::read_to_string(&path).expect("pasted file"), text);
            }
            _ => panic!("large pasted text must be a file attachment"),
        }
        let item = pasted_text_attachment("small".into(), Some(dir.path())).expect("small paste");
        assert!(matches!(item.content, AttachmentContent::Text(_)));
    }

    #[test]
    fn pasted_text_ceiling_is_enforced_with_a_clear_error() {
        assert!(check_paste_size(MAX_PASTE_BYTES).is_ok());
        assert_eq!(
            check_paste_size(MAX_PASTE_BYTES + 1),
            Err("Pasted text can be up to 100 MiB. Split or trim the text before pasting.")
        );
    }

    #[test]
    fn text_marker_labels_use_the_first_line_and_disambiguate() {
        assert_eq!(
            text_marker_label("  \n  Lorem   ipsum\ndolor sit"),
            "Lorem ipsum"
        );
        assert_eq!(
            text_marker_label("Lorem ipsum dolor sit amet"),
            "Lorem ipsum dolor sit am…"
        );
        let (_, text, markers) =
            draft_with_texts(&["Lorem ipsum dolor sit amet", "Lorem ipsum dolor sit amet"]);
        assert_eq!(markers[0], "[Lorem ipsum dolor sit am…]");
        assert_eq!(markers[1], "[Lorem ipsum dolor sit am… 2]");
        assert!(text.contains(&markers[0]));
        assert!(text.contains(&markers[1]));
    }

    #[test]
    fn pasted_text_marker_differs_from_the_same_words_in_the_draft() {
        let typed = "see [Long context] ";
        let end = typed.len() as i32;
        let pasted = "Long context\nbody";
        let mut draft = Draft::default();
        let (text, _, _) = draft
            .insert(
                typed,
                end,
                end,
                vec![NewAttachment::text(pasted.to_owned())],
                None,
            )
            .expect("insert text attachment");
        assert_eq!(text, "see [Long context] [Long context 2] ");
    }

    #[test]
    fn caret_and_selection_normalization_skip_whole_markers() {
        let (draft, text, markers) = draft_with_texts(&["alpha", "beta"]);
        let start = text.find(markers[0].as_str()).expect("first marker") as i32;
        let end = start + markers[0].len() as i32;

        assert_eq!(
            draft.normalize_selection(&text, start + 1, start + 1, start - 1),
            (end, end),
            "moving right out of a marker lands after it"
        );
        assert_eq!(
            draft.normalize_selection(&text, end - 1, end - 1, end + 1),
            (start, start),
            "moving left out of a marker lands before it"
        );
        assert_eq!(
            draft.normalize_selection(&text, start + 1, end - 1, end - 1),
            (start, end),
            "partial selections expand to the whole marker"
        );
        assert_eq!(
            draft.normalize_selection(&text, end - 1, start + 1, start + 1),
            (end, start),
            "reverse selections keep their direction"
        );
    }

    #[test]
    fn clicking_a_draft_marker_opens_its_preview() {
        let _ = i_slint_core::platform::set_platform(Box::new(
            i_slint_backend_testing::TestingBackend::new(
                i_slint_backend_testing::TestingBackendOptions {
                    mock_time: true,
                    threading: false,
                    renderer_name: Some("software".into()),
                },
            ),
        ));
        let launch: crate::app::LaunchProvider =
            std::sync::Arc::new(|_| Err(crate::agents::LaunchError::Disabled));
        let mut controller = Controller::load(None, launch);
        let thread = controller.create_thread(crate::agents::AgentId::OpenCode, ".");
        controller.select(thread);
        let ui = AppWindow::new().expect("window");
        let bridge = AppBridge::attach(
            &ui,
            std::rc::Rc::new(std::cell::RefCell::new(controller)),
            std::rc::Rc::new(slint::VecModel::default()),
        );
        let (text, _, _) = bridge
            .view
            .borrow_mut()
            .drafts
            .entry(thread)
            .or_default()
            .insert(
                "",
                0,
                0,
                vec![NewAttachment::text("hello body".into())],
                None,
            )
            .expect("insert attachment");
        ui.set_draft_text(text.clone());
        refresh_attachments(&ui, &bridge.view.borrow(), Some(thread));
        let start = text.find('[').expect("marker") as i32;
        ui.invoke_normalize_draft_caret(0, 0, false);
        ui.invoke_normalize_draft_caret(start + 1, start + 1, false);
        assert!(ui.get_attachment_preview_open());
        assert_eq!(ui.get_attachment_preview_kind(), "text");
        assert_eq!(ui.get_attachment_preview_text(), "hello body");
    }

    #[test]
    fn backspace_next_to_a_marker_removes_it_and_its_file() {
        let dir = scratch();
        let path = write_pasted_text(dir.path(), "pasted body").expect("write pasted text");
        let mut draft = Draft::default();
        let (text, _, _) = draft
            .insert("", 0, 0, vec![NewAttachment::file(path.clone())], None)
            .expect("insert file attachment");
        let marker = draft.payload()[0].marker.clone();
        let cursor = text.find(marker.as_str()).expect("marker") as i32 + marker.len() as i32;
        let (edited, selection, removed) = draft
            .delete_adjacent_marker(
                &text,
                DraftSelection {
                    anchor: cursor,
                    cursor,
                },
                true,
            )
            .expect("marker deletion");
        assert_eq!(edited, "");
        assert_eq!(selection.cursor, 0);
        assert!(removed.contains(&path));
        cleanup_pasted_files(Some(dir.path()), &removed);
        assert!(!path.exists());
    }
}

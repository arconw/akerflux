use super::{
    AppWindow, DiffBrowserRow, DiffFile, GitPanelModel, Shared, ViewState, workspace_file,
};
use crate::domain::ThreadId;
use crate::git_panel::{ImagePreview, Repository, is_preview_image};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

type Job<T> = Receiver<Result<T, String>>;

enum SourcePreview {
    Text(crate::git_diff::DiffFile),
    Image(ImagePreview),
}

#[derive(Clone, PartialEq, Eq)]
struct Context {
    thread: ThreadId,
    workspace: PathBuf,
    commit: Option<String>,
}

#[derive(Default)]
pub(super) struct DiffBrowser {
    context: Option<Context>,
    revision: u64,
    reveal_token: Option<i32>,
    tree: bool,
    all: bool,
    hidden: bool,
    changed_images: HashSet<String>,
    dirs_default_open: bool,
    dirs: HashSet<String>,
    sources_default_open: bool,
    sources: HashSet<String>,
    catalog: BTreeMap<String, bool>,
    catalog_job: Option<Job<BTreeMap<String, bool>>>,
    catalog_requested: bool,
    catalog_error: String,
    source_queue: VecDeque<String>,
    visible_sources: Rc<RefCell<HashSet<String>>>,
    source_jobs: HashMap<String, Job<SourcePreview>>,
    previews: HashMap<String, (DiffFile, SharedString)>,
    preview_order: VecDeque<String>,
    rows: Rc<VecModel<DiffBrowserRow>>,
    dirty: bool,
}

impl DiffBrowser {
    fn reset_context(&mut self, context: Option<Context>, revision: u64) {
        self.context = context;
        self.revision = revision;
        self.reveal_token = None;
        self.dirs_default_open = false;
        self.dirs.clear();
        self.sources_default_open = false;
        self.sources.clear();
        self.catalog.clear();
        self.catalog_error.clear();
        self.invalidate_loads();
        self.dirty = true;
    }

    fn invalidate_loads(&mut self) {
        self.catalog_job = None;
        self.catalog_requested = false;
        self.source_queue.clear();
        self.visible_sources.borrow_mut().clear();
        self.source_jobs.clear();
        self.previews.clear();
        self.preview_order.clear();
    }

    pub(super) fn sync(
        &mut self,
        ui: &AppWindow,
        workspace: Option<&(ThreadId, PathBuf)>,
        revision: u64,
    ) {
        let git = ui.global::<GitPanelModel>();
        let context = workspace.map(|(thread, workspace)| Context {
            thread: *thread,
            workspace: workspace.clone(),
            commit: git
                .get_diff_history()
                .then(|| git.get_diff_history_commit().to_string()),
        });
        if self.context != context {
            self.reset_context(context, revision);
        } else if self.revision != revision && !git.get_diff_history() {
            self.revision = revision;
            self.invalidate_loads();
            self.dirty = true;
        }
        let token = git.get_diff_reveal_token();
        if self.reveal_token != Some(token) {
            self.reveal_token = Some(token);
            let path = git.get_diff_reveal_path();
            if !path.is_empty() {
                for ancestor in ancestors(path.as_str()) {
                    set_open(&mut self.dirs, self.dirs_default_open, ancestor, true);
                }
                set_open(&mut self.sources, self.sources_default_open, &path, true);
            }
            self.dirty = true;
        }
        if self.all {
            self.load_catalog();
        }
        let images = if git.get_diff_source() && !self.tree && !self.all {
            HashSet::new()
        } else {
            base_files(ui, &git).iter().filter(|file| is_preview_image(&file.path))
                .map(|file| file.path.to_string()).collect::<HashSet<_>>()
        };
        if self.changed_images != images {
            self.changed_images = images;
            self.dirty = true;
        }
        git.set_diff_image_browsing(!self.changed_images.is_empty());
        if self.tree || self.all || !self.changed_images.is_empty() {
            let visible = std::mem::take(&mut *self.visible_sources.borrow_mut());
            for path in visible {
                self.request_source(&path);
            }
            self.load_sources();
        }
        if self.dirty {
            self.dirty = false;
            self.publish(ui, &git);
        }
    }

    fn load_catalog(&mut self) {
        let Some(context) = self.context.clone() else {
            return;
        };
        if !self.catalog_requested {
            self.catalog_requested = true;
            self.catalog_error.clear();
            match spawn_job("diff-file-list", move || {
                Repository::open(&context.workspace)?.file_catalog(context.commit.as_deref())
            }) {
                Ok(job) => self.catalog_job = Some(job),
                Err(error) => self.catalog_error = error,
            }
            self.dirty = true;
        }
        if let Some(result) = self.catalog_job.as_ref().and_then(poll) {
            self.catalog_job = None;
            match result {
                Ok(files) => self.catalog = files,
                Err(error) => self.catalog_error = error,
            }
            self.dirty = true;
        }
    }

    fn load_sources(&mut self) {
        self.source_jobs.retain(|path, job| {
            let Some(result) = poll(job) else { return true };
            let (file, notice) = match result {
                Ok(SourcePreview::Text(file)) => {
                    let notice = if file.truncated {
                        "Source preview truncated"
                    } else if file.lines.is_empty() {
                        "Empty file"
                    } else {
                        ""
                    };
                    (workspace_file(&file), notice.into())
                }
                Ok(SourcePreview::Image(preview)) => {
                    let mut file = DiffFile { path: path.into(), ..Default::default() };
                    add_images(&mut file, preview);
                    (file, "".into())
                }
                Err(error) => (
                    DiffFile {
                        path: path.into(),
                        ..Default::default()
                    },
                    error.into(),
                ),
            };
            self.previews.insert(path.clone(), (file, notice));
            self.preview_order.push_back(path.clone());
            self.dirty = true;
            false
        });
        // Bound cached previews when browsing a whole repository.
        while self.previews.len() > 96 {
            let Some(path) = self.preview_order.pop_front() else {
                break;
            };
            self.previews.remove(&path);
            self.dirty = true;
        }
        let Some(context) = self.context.clone() else {
            return;
        };
        while self.source_jobs.len() < 4 {
            let Some(path) = self.source_queue.pop_front() else {
                break;
            };
            let source = path.clone();
            let changed = self.changed_images.contains(&path);
            let context = context.clone();
            match spawn_job("diff-file-source", move || {
                let repository = Repository::open(&context.workspace)?;
                if is_preview_image(&source) {
                    repository.image_preview(&source, context.commit.as_deref(), changed).map(SourcePreview::Image)
                } else {
                    repository.file_source(&source, context.commit.as_deref()).map(SourcePreview::Text)
                }
            }) {
                Ok(job) => {
                    self.source_jobs.insert(path, job);
                }
                Err(error) => {
                    let file = DiffFile {
                        path: path.as_str().into(),
                        ..Default::default()
                    };
                    self.previews.insert(path.clone(), (file, error.into()));
                    self.preview_order.push_back(path);
                    self.dirty = true;
                }
            }
        }
    }

    fn publish(&self, ui: &AppWindow, git: &GitPanelModel<'_>) {
        if !self.tree && !self.all && self.changed_images.is_empty() {
            if self.rows.row_count() != 0 {
                self.rows.set_vec(Vec::new());
            }
            return;
        }
        git.set_diff_browser_status(
            if self.all && !self.catalog_error.is_empty() {
                self.catalog_error.as_str()
            } else if self.all && self.catalog_job.is_some() && self.catalog.is_empty() {
                "Loading files…"
            } else {
                ""
            }
            .into(),
        );

        let mut files: BTreeMap<String, (bool, Option<DiffFile>)> = if self.all {
            self.catalog
                .iter()
                .filter(|(path, changed)| **changed || self.hidden || !path.split('/').any(|part| part.starts_with('.')))
                .map(|(path, changed)| (path.clone(), (*changed, None)))
                .collect()
        } else {
            BTreeMap::new()
        };
        files.extend(
            base_files(ui, git)
                .iter()
                .map(|file| (file.path.to_string(), (true, Some(file)))),
        );
        let linked_source = if !git.get_diff_history() {
            git.get_diff_source_files().row_data(0)
        } else {
            None
        };
        if let Some(file) = &linked_source {
            files.entry(file.path.to_string()).or_insert((false, None));
        }
        git.set_diff_browser_count(files.len() as i32);

        let mut changed_dirs = HashSet::new();
        if self.tree && self.all {
            for (path, _) in files.iter().filter(|(_, (changed, _))| *changed) {
                changed_dirs.extend(ancestors(path));
            }
        }

        let mut seen_dirs = HashSet::new();
        let mut rows = Vec::new();
        let mut ordered: Vec<_> = files.iter().collect();
        if self.tree {
            ordered.sort_by_cached_key(|(path, _)| {
                let mut parts = path.split('/').peekable();
                let mut key = Vec::new();
                while let Some(part) = parts.next() {
                    key.push((parts.peek().is_none(), part.to_lowercase(), part.to_owned()));
                }
                key
            });
        }
        'files: for (path, (changed, diff)) in ordered {
            let mut level = 0;
            if self.tree {
                for ancestor in ancestors(path) {
                    let expanded = is_open(&self.dirs, self.dirs_default_open, ancestor);
                    if seen_dirs.insert(ancestor) {
                        rows.push(DiffBrowserRow {
                            path: ancestor.into(),
                            name: basename(ancestor).into(),
                            level,
                            directory: true,
                            expanded,
                            changed: changed_dirs.contains(ancestor),
                            ..Default::default()
                        });
                    }
                    if !expanded {
                        continue 'files;
                    }
                    level += 1;
                }
            }
            let linked = linked_source
                .as_ref()
                .filter(|file| file.path == path.as_str())
                .cloned();
            let source = linked.is_some() || diff.is_none();
            let (file, notice) = if let Some(mut file) = linked.or_else(|| diff.clone()) {
                if is_preview_image(path) && !file.has_image_after && !file.has_image_before {
                    let notice = if let Some((preview, notice)) = self.previews.get(path) {
                        file.image_before = preview.image_before.clone();
                        file.image_after = preview.image_after.clone();
                        file.has_image_before = preview.has_image_before;
                        file.has_image_after = preview.has_image_after;
                        notice.clone()
                    } else { "Loading file…".into() };
                    (file, notice)
                } else {
                    (file, SharedString::default())
                }
            } else {
                let (mut file, notice) = self.previews.get(path).cloned().unwrap_or_else(|| {
                    (
                        DiffFile {
                            path: path.as_str().into(),
                            ..Default::default()
                        },
                        "Loading file…".into(),
                    )
                });
                file.collapsed = !is_open(&self.sources, self.sources_default_open, path);
                (file, notice)
            };
            rows.push(DiffBrowserRow {
                path: path.as_str().into(),
                name: if self.tree { basename(path) } else { path }.into(),
                level,
                directory: false,
                expanded: !file.collapsed,
                changed: *changed,
                source,
                notice,
                file,
            });
        }
        // Keep delegates and the current scroll anchor for unchanged rows.
        let count = rows.len();
        for (index, row) in rows.into_iter().enumerate() {
            match self.rows.row_data(index) {
                Some(previous) if previous != row => self.rows.set_row_data(index, row),
                Some(_) => (),
                None => self.rows.push(row),
            }
        }
        while self.rows.row_count() > count {
            self.rows.remove(self.rows.row_count() - 1);
        }
    }

    fn action(&mut self, ui: &AppWindow, action: &str, path: &str) {
        let git = ui.global::<GitPanelModel>();
        match action {
            "tree" => {
                self.tree = !self.tree;
                self.reveal_token = None;
                git.set_diff_tree(self.tree);
            }
            "all" => {
                self.all = !self.all;
                git.set_diff_all_files(self.all);
            }
            "hidden" => {
                self.hidden = !self.hidden;
                git.set_diff_hidden_files(self.hidden);
            }
            "expand-all" | "collapse-all" => {
                let open = action == "expand-all";
                if self.tree {
                    self.dirs_default_open = open;
                    self.dirs.clear();
                }
                if self.all {
                    self.sources_default_open = open;
                    self.sources.clear();
                    if open {
                        // Give the first screen a head start while layout is rebuilt.
                        let first = self
                            .catalog
                            .iter()
                            .filter(|(_, changed)| !**changed)
                            .take(16)
                            .map(|(path, _)| path.clone())
                            .collect::<Vec<_>>();
                        for path in first {
                            self.request_source(&path);
                        }
                    }
                }
                for files in [base_files(ui, &git), git.get_diff_source_files()] {
                    for (index, mut file) in files.iter().enumerate() {
                        if file.collapsed == open {
                            file.collapsed = !open;
                            files.set_row_data(index, file);
                        }
                    }
                }
            }
            "folder" => {
                let open = !is_open(&self.dirs, self.dirs_default_open, path);
                set_open(&mut self.dirs, self.dirs_default_open, path, open);
            }
            "file" => {
                let models = [git.get_diff_source_files(), base_files(ui, &git)];
                if let Some((files, index, mut file)) = models.iter().find_map(|files| {
                    files
                        .iter()
                        .enumerate()
                        .find(|(_, file)| file.path == path)
                        .map(|(index, file)| (files, index, file))
                }) {
                    file.collapsed = !file.collapsed;
                    files.set_row_data(index, file);
                } else {
                    let open = !is_open(&self.sources, self.sources_default_open, path);
                    set_open(&mut self.sources, self.sources_default_open, path, open);
                    if open {
                        self.request_source(path);
                    }
                }
            }
            "refresh" => self.invalidate_loads(),
            _ => return,
        }
        self.dirty = true;
    }

    fn request_source(&mut self, path: &str) {
        if (self.changed_images.contains(path) || self.all && self.catalog.contains_key(path))
            && !self.previews.contains_key(path)
            && !self.source_jobs.contains_key(path)
            && !self.source_queue.iter().any(|queued| queued == path)
        {
            self.source_queue.push_back(path.into());
        }
    }
}

pub(super) fn add_images(file: &mut DiffFile, preview: ImagePreview) {
    let convert = |image: image::RgbaImage| {
        let mut pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(image.width(), image.height());
        pixels.make_mut_bytes().copy_from_slice(image.as_raw());
        slint::Image::from_rgba8(pixels)
    };
    if let Some(image) = preview.before {
        file.image_before = convert(image);
        file.has_image_before = true;
    }
    if let Some(image) = preview.after {
        file.image_after = convert(image);
        file.has_image_after = true;
    }
}
fn base_files(ui: &AppWindow, git: &GitPanelModel<'_>) -> ModelRc<DiffFile> {
    if git.get_diff_history() {
        git.get_diff_history_files()
    } else {
        ui.get_diff_files()
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(index, _)| &path[..index])
}

fn is_open(exceptions: &HashSet<String>, default: bool, path: &str) -> bool {
    default ^ exceptions.contains(path)
}

fn set_open(exceptions: &mut HashSet<String>, default: bool, path: &str, open: bool) {
    if default == open {
        exceptions.remove(path);
    } else {
        exceptions.insert(path.into());
    }
}

fn spawn_job<T: Send + 'static>(
    name: &str,
    run: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Job<T>, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(run());
        })
        .map_err(|error| error.to_string())?;
    Ok(rx)
}

fn poll<T>(job: &Job<T>) -> Option<Result<T, String>> {
    match job.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Disconnected) => Some(Err("The file preview worker stopped.".into())),
        Err(TryRecvError::Empty) => None,
    }
}

pub(super) fn bind(ui: &AppWindow, view: &Shared<ViewState>) {
    let model = ui.global::<GitPanelModel>();
    let (rows, visible_sources) = {
        let view = view.borrow();
        (
            view.diff_browser.rows.clone(),
            view.diff_browser.visible_sources.clone(),
        )
    };
    model.set_diff_browser_rows(ModelRc::from(rows));
    let weak = ui.as_weak();
    let state = view.clone();
    model.on_diff_browser_action(move |action, path| {
        if action == "source" {
            visible_sources.borrow_mut().insert(path.to_string());
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        let Ok(mut view) = state.try_borrow_mut() else {
            return;
        };
        if super::diff_actions::handles(&action) {
            super::diff_actions::action(&ui, &mut view, &action, &path);
            return;
        }
        view.diff_browser.action(&ui, &action, &path);
        view.sync_diff_browser(&ui);
    });
    let view = view.clone();
    ui.on_diff_browser_reference(move |index, from, to| {
        let view = view.borrow();
        view.diff_browser
            .rows
            .row_data(index as usize)
            .map_or_else(SharedString::default, |row| {
                view.git
                    .annotate_reference(&super::diff_reference_base(&row.file, from, to))
                    .into()
            })
    });
}

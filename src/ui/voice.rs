//! Desktop voice input: microphone capture, provider settings and background
//! transcription. All capture and model work runs off the Slint thread; this
//! module only moves small status messages.

use super::{AppWindow, Shared, ViewState, sync_rows};
use crate::app::Controller;
use crate::voice::{
    self, DefaultTranscriber, VoiceProvider, VoiceProviderKind, VoiceRoots, VoiceSettings, audio,
    catalog, key, run_pipeline,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Idle,
    Recording,
    Transcribing,
    Error,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording => "recording",
            Self::Transcribing => "transcribing",
            Self::Error => "error",
        }
    }
}

struct TranscribeJob {
    job: u64,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

struct DownloadJob {
    job: u64,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DownloadStatus {
    state: String,
    progress: i32,
    detail: String,
}

enum VoiceEvent {
    Download {
        provider: String,
        job: u64,
        state: String,
        progress: i32,
        detail: String,
    },
    DownloadFinished {
        provider: String,
        job: u64,
        result: Result<(), String>,
    },
    Transcribed {
        job: u64,
        result: Result<String, String>,
    },
}

#[derive(Clone, Debug)]
struct TestVoice {
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    transcript: String,
}

pub struct VoiceUi {
    state: State,
    seconds: i32,
    last_seconds: i32,
    error: String,
    notice: String,
    settings_error: String,
    available: bool,
    recording: Option<audio::Recording>,
    transcribing: Option<TranscribeJob>,
    transcript: Option<String>,
    next_job: u64,
    events_tx: Sender<VoiceEvent>,
    events_rx: Receiver<VoiceEvent>,
    downloads: HashMap<String, DownloadJob>,
    download_status: HashMap<String, DownloadStatus>,
    providers: Rc<VecModel<crate::ui::VoiceProviderRow>>,
    models: Rc<VecModel<crate::ui::VoiceModelRow>>,
    test: Option<TestVoice>,
    test_started: Option<Instant>,
}

impl Default for VoiceUi {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceUi {
    #[must_use]
    pub fn new() -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        Self {
            state: State::Idle,
            seconds: 0,
            last_seconds: -1,
            error: String::new(),
            notice: String::new(),
            settings_error: String::new(),
            available: false,
            recording: None,
            transcribing: None,
            transcript: None,
            next_job: 1,
            events_tx,
            events_rx,
            downloads: HashMap::new(),
            download_status: HashMap::new(),
            providers: Rc::new(VecModel::default()),
            models: Rc::new(VecModel::default()),
            test: None,
            test_started: None,
        }
    }

    #[must_use]
    pub fn providers_model(&self) -> Rc<VecModel<crate::ui::VoiceProviderRow>> {
        self.providers.clone()
    }

    #[must_use]
    pub fn models_model(&self) -> Rc<VecModel<crate::ui::VoiceModelRow>> {
        self.models.clone()
    }

    #[must_use]
    pub fn animating(&self) -> bool {
        matches!(self.state, State::Recording | State::Transcribing)
    }

    /// Test hook: replaces the microphone and the model with deterministic
    /// values. Never used by production code.
    #[doc(hidden)]
    pub fn set_test_voice(
        &mut self,
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u16,
        transcript: String,
    ) {
        self.test = Some(TestVoice {
            samples,
            sample_rate,
            channels,
            transcript,
        });
    }

    /// Starts recording or stops the current recording and starts
    /// transcription. A second click while transcribing does nothing.
    pub fn toggle(&mut self, settings: &VoiceSettings, roots: VoiceRoots<'_>) {
        match self.state {
            State::Recording => self.stop_and_transcribe(settings, roots),
            State::Transcribing => {}
            State::Idle | State::Error => self.start(settings, roots),
        }
    }

    fn start(&mut self, settings: &VoiceSettings, roots: VoiceRoots<'_>) {
        self.error.clear();
        self.settings_error.clear();
        let Some(provider) = settings.default_provider() else {
            self.error = "Choose a default provider in Settings → Voice input.".into();
            self.state = State::Error;
            return;
        };
        if !voice::provider_ready(provider, roots) {
            self.error = voice::provider_detail(provider, roots);
            self.state = State::Error;
            return;
        }
        // A key file problem must not cost the user a finished recording. The
        // key itself is read again for the request.
        if let VoiceProviderKind::Api {
            key_file: Some(key_file),
            ..
        } = &provider.kind
            && let Err(error) = key::load(&provider.id, Some(key_file), false)
        {
            self.error = error;
            self.state = State::Error;
            return;
        }
        if self.test.is_some() {
            self.test_started = Some(Instant::now());
            self.recording = None;
        } else {
            match audio::Recording::start() {
                Ok(recording) => self.recording = Some(recording),
                Err(error) => {
                    self.error = error;
                    self.state = State::Error;
                    return;
                }
            }
        }
        self.seconds = 0;
        self.last_seconds = -1;
        self.state = State::Recording;
    }

    fn stop_and_transcribe(&mut self, settings: &VoiceSettings, roots: VoiceRoots<'_>) {
        let captured = if let Some(recording) = self.recording.take() {
            if let Some(error) = recording.take_error() {
                self.error = error;
                self.state = State::Error;
                return;
            }
            recording.stop()
        } else if let Some(test) = &self.test {
            audio::CapturedAudio {
                samples: test.samples.clone(),
                sample_rate: test.sample_rate,
                channels: test.channels,
            }
        } else {
            self.error = "No audio was captured.".into();
            self.state = State::Error;
            return;
        };
        self.test_started = None;
        if captured.samples.is_empty() {
            self.error = "No audio was captured.".into();
            self.state = State::Error;
            return;
        }
        let Some(provider) = settings.default_provider().cloned() else {
            self.error = "The default voice provider was removed.".into();
            self.state = State::Error;
            return;
        };
        let language = settings.language.clone();
        let owned_roots = roots.owned();
        let test_transcript = self.test.as_ref().map(|test| test.transcript.clone());
        let job = self.next_job;
        self.next_job = self.next_job.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let tx = self.events_tx.clone();
        let spawned = thread::Builder::new()
            .name("akerflux-voice-transcribe".into())
            .spawn(move || {
                let result = if let Some(text) = test_transcript {
                    Ok(text)
                } else {
                    run_pipeline(
                        captured,
                        &provider,
                        owned_roots.borrowed(),
                        language.as_deref(),
                        &DefaultTranscriber,
                    )
                };
                let _ = tx.send(VoiceEvent::Transcribed { job, result });
            });
        match spawned {
            Ok(join) => {
                self.transcribing = Some(TranscribeJob {
                    job,
                    cancel,
                    join: Some(join),
                });
                self.state = State::Transcribing;
            }
            Err(error) => {
                self.error = format!("Could not start the transcription thread: {error}");
                self.state = State::Error;
            }
        }
    }

    /// Esc cancels without inserting text.
    pub fn cancel(&mut self) {
        if let Some(job) = self.transcribing.take() {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(join) = job.join {
                // The backend may still be finishing; do not block the UI
                // thread on a running model just to discard its result.
                drop(join);
            }
        }
        self.recording = None;
        self.test_started = None;
        self.transcript = None;
        self.error.clear();
        self.state = State::Idle;
        self.seconds = 0;
    }

    pub fn take_transcript(&mut self) -> Option<String> {
        self.transcript.take()
    }

    /// Polls worker events and advances the elapsed indicator. Returns whether
    /// the visible voice state changed.
    pub fn tick(&mut self, settings: &VoiceSettings, roots: VoiceRoots<'_>) -> bool {
        let mut changed = false;
        while let Ok(event) = self.events_rx.try_recv() {
            changed |= self.apply(event);
        }
        if self.state == State::Recording {
            let seconds = if let Some(recording) = &self.recording {
                if let Some(error) = recording.take_error() {
                    self.error = error;
                    self.recording = None;
                    self.state = State::Error;
                    changed = true;
                    return changed;
                }
                recording.elapsed_seconds() as i32
            } else if let Some(started) = self.test_started {
                started.elapsed().as_secs() as i32
            } else {
                0
            };
            self.seconds = seconds.min(audio::MAX_RECORDING_SECONDS as i32);
            if self.seconds != self.last_seconds {
                self.last_seconds = self.seconds;
                changed = true;
            }
            let full = self
                .recording
                .as_ref()
                .is_some_and(audio::Recording::is_full)
                || self.seconds >= audio::MAX_RECORDING_SECONDS as i32;
            if full {
                self.stop_and_transcribe(settings, roots);
                changed = true;
            }
        }
        changed
    }

    fn apply(&mut self, event: VoiceEvent) -> bool {
        match event {
            VoiceEvent::Download {
                provider,
                job,
                state,
                progress,
                detail,
            } => {
                if self
                    .downloads
                    .get(&provider)
                    .is_some_and(|download| download.job == job)
                {
                    self.download_status.insert(
                        provider,
                        DownloadStatus {
                            state,
                            progress,
                            detail,
                        },
                    );
                    return true;
                }
                false
            }
            VoiceEvent::DownloadFinished {
                provider,
                job,
                result,
            } => {
                let Some(download) = self.downloads.remove(&provider) else {
                    return false;
                };
                if download.job != job {
                    self.downloads.insert(provider, download);
                    return false;
                }
                if let Some(join) = download.join {
                    let _ = join.join();
                }
                let cancelled = download.cancel.load(Ordering::SeqCst);
                let status = self.download_status.entry(provider.clone()).or_default();
                match result {
                    Ok(()) => {
                        status.state = "installed".into();
                        status.progress = 100;
                        status.detail = "Model downloaded and verified.".into();
                        self.notice = "Voice model downloaded and verified.".into();
                    }
                    Err(_error) if cancelled => {
                        status.state = "cancelled".into();
                        status.progress = 0;
                        status.detail = "Download cancelled.".into();
                    }
                    Err(error) => {
                        status.state = "failed".into();
                        status.progress = 0;
                        status.detail = error;
                        self.settings_error = "The voice model download failed.".into();
                    }
                }
                true
            }
            VoiceEvent::Transcribed { job, result } => {
                let Some(transcribe) = self.transcribing.take() else {
                    return false;
                };
                if transcribe.job != job {
                    self.transcribing = Some(transcribe);
                    return false;
                }
                if let Some(join) = transcribe.join {
                    let _ = join.join();
                }
                if transcribe.cancel.load(Ordering::SeqCst) {
                    return false;
                }
                match result {
                    Ok(text) => {
                        self.error.clear();
                        self.transcript = Some(text);
                        self.state = State::Idle;
                        self.seconds = 0;
                    }
                    Err(error) => {
                        self.error = error;
                        self.state = State::Error;
                        self.seconds = 0;
                    }
                }
                true
            }
        }
    }

    pub fn start_download(
        &mut self,
        settings: &VoiceSettings,
        roots: VoiceRoots<'_>,
        provider_id: &str,
    ) {
        self.settings_error.clear();
        self.notice.clear();
        let Some(provider) = settings.provider(provider_id) else {
            return;
        };
        let VoiceProviderKind::ManagedModel { model } = &provider.kind else {
            return;
        };
        let Some(model) = catalog::model(model) else {
            self.settings_error = "The selected voice model is not in the catalog.".into();
            return;
        };
        if self
            .downloads
            .get(provider_id)
            .is_some_and(|download| !download.cancel.load(Ordering::SeqCst))
        {
            return;
        }
        let Some(root) = roots.voice.map(PathBuf::from) else {
            self.settings_error = "Voice input needs an Akerflux profile.".into();
            return;
        };
        if !catalog::supports_build(model) {
            self.settings_error =
                "Parakeet requires a build with the voice-parakeet feature.".into();
            return;
        }
        let job = self.next_job;
        self.next_job = self.next_job.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_for_worker = Arc::clone(&cancel);
        let tx = self.events_tx.clone();
        let provider_key = provider_id.to_owned();
        let expected_size = model.size;
        self.download_status.insert(
            provider_key.clone(),
            DownloadStatus {
                state: "downloading".into(),
                progress: 0,
                detail: "Starting download...".into(),
            },
        );
        let spawned = thread::Builder::new()
            .name("akerflux-voice-download".into())
            .spawn(move || {
                let progress_tx = tx.clone();
                let mut last_progress = -1;
                let result =
                    catalog::fetch_model(&root, model, &cancel_for_worker, |written, total| {
                        let total = total.unwrap_or(expected_size).max(1);
                        let progress = (written.saturating_mul(100) / total).min(100) as i32;
                        if progress == last_progress {
                            return;
                        }
                        last_progress = progress;
                        let _ = progress_tx.send(VoiceEvent::Download {
                            provider: provider_key.clone(),
                            job,
                            state: "downloading".into(),
                            progress,
                            detail: format!(
                                "{} / {}",
                                catalog::display_size(written),
                                catalog::display_size(total)
                            ),
                        });
                    });
                let _ = tx.send(VoiceEvent::DownloadFinished {
                    provider: provider_key,
                    job,
                    result,
                });
            });
        match spawned {
            Ok(join) => {
                self.downloads.insert(
                    provider_id.to_owned(),
                    DownloadJob {
                        job,
                        cancel,
                        join: Some(join),
                    },
                );
            }
            Err(error) => {
                self.settings_error = format!("Could not start the voice model download: {error}");
                self.download_status.remove(provider_id);
            }
        }
    }

    pub fn cancel_download(&mut self, provider_id: &str) {
        if let Some(download) = self.downloads.get(provider_id) {
            download.cancel.store(true, Ordering::SeqCst);
            if let Some(status) = self.download_status.get_mut(provider_id) {
                status.detail = "Cancelling the download...".into();
            }
        }
    }

    pub fn delete_model(
        &mut self,
        settings: &VoiceSettings,
        roots: VoiceRoots<'_>,
        provider_id: &str,
    ) {
        let Some(provider) = settings.provider(provider_id) else {
            return;
        };
        let VoiceProviderKind::ManagedModel { model } = &provider.kind else {
            return;
        };
        let Some(model) = catalog::model(model) else {
            return;
        };
        if let Some(download) = self.downloads.remove(provider_id) {
            download.cancel.store(true, Ordering::SeqCst);
        }
        let Some(root) = roots.voice else {
            return;
        };
        match std::fs::remove_dir_all(catalog::installed_dir(root, model)) {
            Ok(()) => {
                self.notice = format!("Deleted the {} voice model.", model.name);
                self.download_status.remove(provider_id);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.download_status.remove(provider_id);
            }
            Err(error) => {
                self.settings_error = format!("Could not delete the voice model: {error}");
            }
        }
    }

    /// Mirrors settings and runtime state into the window. Model rows are only
    /// replaced when their contents change so text fields keep focus.
    pub fn sync(&mut self, ui: &AppWindow, settings: &VoiceSettings, roots: VoiceRoots<'_>) {
        self.available = voice::default_ready(settings, roots);
        if ui.get_voice_available() != self.available {
            ui.set_voice_available(self.available);
        }
        if ui.get_voice_state() != self.state.name() {
            ui.set_voice_state(self.state.name().into());
        }
        if ui.get_voice_seconds() != self.seconds {
            ui.set_voice_seconds(self.seconds);
        }
        if ui.get_voice_error() != self.error {
            ui.set_voice_error(self.error.as_str().into());
        }
        if ui.get_voice_notice() != self.notice {
            ui.set_voice_notice(self.notice.as_str().into());
        }
        if ui.get_voice_settings_error() != self.settings_error {
            ui.set_voice_settings_error(self.settings_error.as_str().into());
        }
        let language_index = settings.language_index();
        if ui.get_voice_language_index() != language_index {
            ui.set_voice_language_index(language_index);
        }

        let model_rows = catalog::MODELS
            .iter()
            .map(|model| crate::ui::VoiceModelRow {
                key: model.key.into(),
                name: model.name.into(),
                size: catalog::display_size(model.size).into(),
                languages: model.languages.into(),
                installed: roots
                    .voice
                    .is_some_and(|root| catalog::is_installed(root, model)),
            })
            .collect::<Vec<_>>();
        sync_rows(&self.models, model_rows);

        let model_names = catalog::MODELS
            .iter()
            .map(|model| slint::SharedString::from(catalog::dropdown_label(model)))
            .collect::<Vec<_>>();
        if !ui
            .get_voice_model_names()
            .iter()
            .eq(model_names.iter().cloned())
        {
            ui.set_voice_model_names(ModelRc::new(VecModel::from(model_names)));
        }
        let rows = settings
            .providers
            .iter()
            .map(|provider| {
                let installed = match &provider.kind {
                    VoiceProviderKind::ManagedModel { model } => {
                        catalog::model(model).is_some_and(|model| {
                            roots
                                .voice
                                .is_some_and(|root| catalog::is_installed(root, model))
                        })
                    }
                    _ => false,
                };
                let status = self.download_status.get(&provider.id);
                let download_state = match status {
                    Some(status) if status.state == "downloading" => "downloading",
                    Some(status) if status.state == "failed" => "failed",
                    Some(status) if status.state == "cancelled" => "cancelled",
                    _ if installed => "installed",
                    _ => "idle",
                };
                let detail = if status.is_some_and(|status| status.state == "downloading") {
                    status.map_or_else(String::new, |status| status.detail.clone())
                } else {
                    voice::provider_detail(provider, roots)
                };
                let (base_url, api_model, key_hint) = match &provider.kind {
                    VoiceProviderKind::Api {
                        base_url,
                        model,
                        key_file,
                        keyring,
                    } => (
                        base_url.clone(),
                        model.clone(),
                        if *keyring {
                            "Key: stored in the Secret Service.".to_owned()
                        } else if let Some(reference) = key_file
                            .as_deref()
                            .filter(|value| key::file_reference(value).is_some())
                        {
                            format!("Key: read from {reference} when you dictate.")
                        } else if let Some(path) = key_file {
                            format!("Key: private file {path} (0600, outside the app state).")
                        } else {
                            "No API key saved. Local servers may not need one.".to_owned()
                        },
                    ),
                    _ => (String::new(), String::new(), String::new()),
                };
                let (path, model_key) = match &provider.kind {
                    VoiceProviderKind::OwnModel { path } => (path.clone(), String::new()),
                    VoiceProviderKind::ManagedModel { model } => (String::new(), model.clone()),
                    VoiceProviderKind::Api { .. } => (String::new(), String::new()),
                };
                crate::ui::VoiceProviderRow {
                    id: provider.id.as_str().into(),
                    name: provider.name.as_str().into(),
                    kind: provider.kind.kind_key().into(),
                    kind_label: provider.kind.label().into(),
                    is_default: settings.default.as_deref() == Some(provider.id.as_str()),
                    ready: voice::provider_ready(provider, roots),
                    detail: detail.into(),
                    model_index: catalog::model_index(&model_key),
                    installed,
                    download_state: download_state.into(),
                    download_progress: status
                        .map_or(if installed { 100 } else { 0 }, |status| status.progress),
                    download_detail: status
                        .map_or_else(String::new, |status| status.detail.clone())
                        .into(),
                    path: path.into(),
                    base_url: base_url.into(),
                    api_model: api_model.into(),
                    key_hint: key_hint.into(),
                }
            })
            .collect::<Vec<_>>();
        sync_rows(&self.providers, rows);
    }
}

/// Wires the Settings callbacks and the composer microphone.
pub(super) fn bind(ui: &AppWindow, controller: Shared<Controller>, view: &Shared<ViewState>) {
    ui.set_voice_providers(ModelRc::from(view.borrow().voice.providers_model()));
    ui.set_voice_models(ModelRc::from(view.borrow().voice.models_model()));
    ui.set_voice_language_names(ModelRc::new(VecModel::from(
        std::iter::once("Auto-detect".to_owned())
            .chain(
                catalog::LANGUAGES
                    .iter()
                    .map(|(_, name)| (*name).to_owned()),
            )
            .map(Into::into)
            .collect::<Vec<slint::SharedString>>(),
    )));

    let current = {
        let controller = controller.borrow();
        (
            controller.voice_settings().clone(),
            controller.voice_roots().owned(),
        )
    };
    view.borrow_mut()
        .voice
        .sync(ui, &current.0, current.1.borrowed());

    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        let toggle = move || {
            let Some(ui) = weak.upgrade() else { return };
            let (settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let mut state = view.borrow_mut();
            state.voice.toggle(&settings, roots.borrowed());
            state.voice.sync(&ui, &settings, roots.borrowed());
        };
        ui.on_voice_toggle(toggle.clone());
        ui.on_voice_shortcut(toggle);
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            let (settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let mut state = view.borrow_mut();
            state.voice.cancel();
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }

    bind_settings(ui, controller, view);
}

fn bind_settings(ui: &AppWindow, controller: Shared<Controller>, view: &Shared<ViewState>) {
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_add(move |kind, name| {
            let Some(ui) = weak.upgrade() else { return };
            let (mut settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let id = settings.next_id();
            let name = name.trim();
            let provider_kind = match kind.as_str() {
                "own" => VoiceProviderKind::OwnModel {
                    path: String::new(),
                },
                "api" => VoiceProviderKind::Api {
                    base_url: String::new(),
                    model: String::new(),
                    key_file: None,
                    keyring: false,
                },
                _ => VoiceProviderKind::ManagedModel {
                    model: "base-q5_1".into(),
                },
            };
            let default_name = match &provider_kind {
                VoiceProviderKind::ManagedModel { .. } => "Local Base",
                VoiceProviderKind::OwnModel { .. } => "Own model",
                VoiceProviderKind::Api { .. } => "OpenAI-compatible",
            };
            settings.providers.push(VoiceProvider {
                id: id.clone(),
                name: if name.is_empty() {
                    default_name.into()
                } else {
                    name.into()
                },
                kind: provider_kind,
            });
            if settings.default.is_none() {
                settings.default = Some(id);
            }
            settings.normalize();
            controller.borrow_mut().set_voice_settings(settings.clone());
            let mut state = view.borrow_mut();
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_remove(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let (mut settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let id = id.to_string();
            if let Some(index) = settings.providers.iter().position(|p| p.id == id) {
                settings.providers.remove(index);
                settings.normalize();
                key::delete(&id, roots.keys.as_deref());
                controller.borrow_mut().set_voice_settings(settings.clone());
                let mut state = view.borrow_mut();
                state.voice.sync(&ui, &settings, roots.borrowed());
            }
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_default(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let (mut settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let id = id.to_string();
            if settings.provider(&id).is_some() {
                settings.default = Some(id);
                controller.borrow_mut().set_voice_settings(settings.clone());
                let mut state = view.borrow_mut();
                state.voice.sync(&ui, &settings, roots.borrowed());
            }
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_edit(move |id, field, value| {
            let Some(ui) = weak.upgrade() else { return };
            let (mut settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let id = id.to_string();
            let Some(provider) = settings.providers.iter_mut().find(|p| p.id == id) else {
                return;
            };
            match field.as_str() {
                "name" => provider.name = value.to_string(),
                "model-index" => {
                    let index = value.parse::<usize>().ok();
                    if let VoiceProviderKind::ManagedModel { model } = &mut provider.kind
                        && let Some(entry) = index.and_then(|index| catalog::MODELS.get(index))
                    {
                        *model = entry.key.to_owned();
                    }
                }
                "path" => {
                    if let VoiceProviderKind::OwnModel { path } = &mut provider.kind {
                        *path = value.to_string();
                    }
                }
                "base-url" => {
                    if let VoiceProviderKind::Api { base_url, .. } = &mut provider.kind {
                        *base_url = value.to_string();
                    }
                }
                "api-model" => {
                    if let VoiceProviderKind::Api { model, .. } = &mut provider.kind {
                        *model = value.to_string();
                    }
                }
                _ => return,
            }
            controller.borrow_mut().set_voice_settings(settings.clone());
            let mut state = view.borrow_mut();
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_language_changed(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let (mut settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            settings.language = VoiceSettings::language_at(index);
            controller.borrow_mut().set_voice_settings(settings.clone());
            let mut state = view.borrow_mut();
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_download(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let (settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let mut state = view.borrow_mut();
            state
                .voice
                .start_download(&settings, roots.borrowed(), id.as_str());
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_cancel_download(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let (settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let mut state = view.borrow_mut();
            state.voice.cancel_download(id.as_str());
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_delete_model(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let (settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let mut state = view.borrow_mut();
            state
                .voice
                .delete_model(&settings, roots.borrowed(), id.as_str());
            state.voice.sync(&ui, &settings, roots.borrowed());
        });
    }
    {
        let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
        ui.on_voice_save_key(move |id, secret| {
            let Some(ui) = weak.upgrade() else { return };
            let (mut settings, roots) = {
                let controller = controller.borrow();
                (
                    controller.voice_settings().clone(),
                    controller.voice_roots().owned(),
                )
            };
            let id = id.to_string();
            let Some(provider) = settings.providers.iter_mut().find(|p| p.id == id) else {
                return;
            };
            let VoiceProviderKind::Api {
                key_file, keyring, ..
            } = &mut provider.kind
            else {
                return;
            };
            {
                let mut state = view.borrow_mut();
                state.voice.notice.clear();
                state.voice.settings_error.clear();
            }
            match key::save(&id, secret.as_str(), roots.keys.as_deref()) {
                Ok(saved) => {
                    let is_reference = key::file_reference(secret.as_str()).is_some();
                    let replaces_stored_key = is_reference
                        && (*keyring
                            || key_file
                                .as_deref()
                                .is_some_and(|value| key::file_reference(value).is_none()));
                    *keyring = saved.keyring;
                    *key_file = saved.key_file_string();
                    if let Err(error) = settings.validate() {
                        let mut state = view.borrow_mut();
                        state.voice.settings_error = error;
                        state.voice.sync(&ui, &settings, roots.borrowed());
                        return;
                    }
                    controller.borrow_mut().set_voice_settings(settings.clone());
                    if replaces_stored_key {
                        key::delete(&id, roots.keys.as_deref());
                    }
                    let mut state = view.borrow_mut();
                    state.voice.notice = if is_reference {
                        "API key file reference saved. The file is read when you dictate.".into()
                    } else if saved.keyring {
                        "API key stored in the Secret Service.".into()
                    } else {
                        "API key stored in a private 0600 key file.".into()
                    };
                    state.voice.sync(&ui, &settings, roots.borrowed());
                }
                Err(error) => {
                    let mut state = view.borrow_mut();
                    state.voice.settings_error = error;
                    state.voice.sync(&ui, &settings, roots.borrowed());
                }
            }
        });
    }
}

/// Advances voice work on the UI poll tick and inserts a finished transcript at
/// the current caret.
pub(super) fn tick(ui: &AppWindow, controller: &Controller, view: &Shared<ViewState>) -> bool {
    let settings = controller.voice_settings().clone();
    let roots = controller.voice_roots().owned();
    let (changed, text) = {
        let mut state = view.borrow_mut();
        let changed = state.voice.tick(&settings, roots.borrowed());
        (changed, state.voice.take_transcript())
    };
    let had_text = text.is_some();
    if let Some(text) = text {
        ui.invoke_insert_voice_text(text.into());
    }
    if changed {
        view.borrow_mut()
            .voice
            .sync(ui, &settings, roots.borrowed());
    }
    changed || had_text
}

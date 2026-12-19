//! Voice input: persisted providers, pinned models, microphone capture and
//! transcription through a local model or an OpenAI-compatible API.

pub mod api;
pub mod audio;
pub mod catalog;
pub mod key;
pub mod local;
#[cfg(feature = "voice-parakeet")]
mod parakeet;
pub mod settings;
pub mod wav;

use std::path::{Path, PathBuf};

pub use settings::{VoiceProvider, VoiceProviderKind, VoiceSettings};

/// App-owned directories used by voice input. Both are absent when the
/// controller runs without a store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoiceRoots<'a> {
    pub voice: Option<&'a Path>,
    pub keys: Option<&'a Path>,
}

impl VoiceRoots<'_> {
    #[must_use]
    pub fn owned(self) -> OwnedVoiceRoots {
        OwnedVoiceRoots {
            voice: self.voice.map(Path::to_path_buf),
            keys: self.keys.map(Path::to_path_buf),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnedVoiceRoots {
    pub voice: Option<PathBuf>,
    pub keys: Option<PathBuf>,
}

impl OwnedVoiceRoots {
    #[must_use]
    pub fn borrowed(&self) -> VoiceRoots<'_> {
        VoiceRoots {
            voice: self.voice.as_deref(),
            keys: self.keys.as_deref(),
        }
    }
}

#[must_use]
pub fn provider_ready(provider: &VoiceProvider, roots: VoiceRoots<'_>) -> bool {
    match &provider.kind {
        VoiceProviderKind::ManagedModel { model } => catalog::model(model).is_some_and(|model| {
            catalog::supports_build(model)
                && roots
                    .voice
                    .is_some_and(|root| catalog::is_installed(root, model))
        }),
        VoiceProviderKind::OwnModel { path } => {
            !path.trim().is_empty() && Path::new(path).is_absolute() && Path::new(path).is_file()
        }
        VoiceProviderKind::Api {
            base_url, model, ..
        } => !model.trim().is_empty() && api::endpoint(base_url).is_ok(),
    }
}

#[must_use]
pub fn provider_detail(provider: &VoiceProvider, roots: VoiceRoots<'_>) -> String {
    match &provider.kind {
        VoiceProviderKind::ManagedModel { model } => match catalog::model(model) {
            Some(model) => {
                if !catalog::supports_build(model) {
                    return "Parakeet requires a build with the voice-parakeet feature.".into();
                }
                let Some(root) = roots.voice else {
                    return "Voice input needs an Akerflux profile.".into();
                };
                if catalog::is_installed(root, model) {
                    let language = if model.format == catalog::ModelFormat::Parakeet {
                        " Parakeet detects the language automatically."
                    } else {
                        ""
                    };
                    format!(
                        "{} {} is installed under the Akerflux profile.{language}",
                        model.name,
                        catalog::display_size(model.size)
                    )
                } else {
                    format!(
                        "{} is not downloaded ({}). Download it to use local transcription.",
                        model.name,
                        catalog::display_size(model.size)
                    )
                }
            }
            None => "Choose a model.".into(),
        },
        VoiceProviderKind::OwnModel { path } => {
            if path.trim().is_empty() {
                "Choose a local GGML model file.".into()
            } else if !Path::new(path).is_absolute() {
                "Use an absolute path to the GGML model file.".into()
            } else if Path::new(path).is_file() {
                "Model file found. It is loaded when dictation starts.".into()
            } else {
                "The model file does not exist.".into()
            }
        }
        VoiceProviderKind::Api {
            base_url, model, ..
        } => {
            if model.trim().is_empty() {
                "Enter the model name used by the API.".into()
            } else if api::endpoint(base_url).is_err() {
                "Enter a valid HTTP(S) base URL.".into()
            } else {
                "API transcription is ready. The key is optional for local servers.".into()
            }
        }
    }
}

/// Resolves the transcript through the provider currently marked as default.
/// The microphone is only shown when this returns `true`.
#[must_use]
pub fn default_ready(settings: &VoiceSettings, roots: VoiceRoots<'_>) -> bool {
    settings
        .default_provider()
        .is_some_and(|provider| provider_ready(provider, roots))
}

pub trait Transcriber: Send + Sync {
    fn transcribe(
        &self,
        provider: &VoiceProvider,
        roots: VoiceRoots<'_>,
        language: Option<&str>,
        samples_16k: &[f32],
    ) -> Result<String, String>;
}

/// Production resolver for managed, own and API providers.
pub struct DefaultTranscriber;

impl Transcriber for DefaultTranscriber {
    fn transcribe(
        &self,
        provider: &VoiceProvider,
        roots: VoiceRoots<'_>,
        language: Option<&str>,
        samples_16k: &[f32],
    ) -> Result<String, String> {
        match &provider.kind {
            VoiceProviderKind::ManagedModel { model } => {
                let model = catalog::model(model)
                    .ok_or_else(|| "The selected voice model is not in the catalog.".to_owned())?;
                if !catalog::supports_build(model) {
                    return Err("Parakeet requires a build with the voice-parakeet feature.".into());
                }
                let root = roots
                    .voice
                    .ok_or_else(|| "Voice input needs an Akerflux profile.".to_owned())?;
                let path = catalog::installed_path(root, model);
                if !catalog::is_installed(root, model) {
                    return Err(format!(
                        "{} is not downloaded. Download it in Settings → Voice input.",
                        model.name
                    ));
                }
                match model.format {
                    catalog::ModelFormat::Whisper => {
                        local::transcribe(&path, samples_16k, language)
                    }
                    #[cfg(feature = "voice-parakeet")]
                    catalog::ModelFormat::Parakeet => parakeet::transcribe(&path, samples_16k),
                    #[cfg(not(feature = "voice-parakeet"))]
                    catalog::ModelFormat::Parakeet => unreachable!("checked engine availability"),
                }
            }
            VoiceProviderKind::OwnModel { path } => {
                let path = Path::new(path);
                if !path.is_absolute() {
                    return Err("Use an absolute path to the GGML model file.".into());
                }
                if !path.is_file() {
                    return Err("The selected GGML model file does not exist.".into());
                }
                local::transcribe(path, samples_16k, language)
            }
            VoiceProviderKind::Api {
                base_url,
                model,
                key_file,
                keyring,
            } => {
                let key = key::load(provider.id.as_str(), key_file.as_deref(), *keyring)?;
                api::transcribe(
                    &api::ApiConfig {
                        base_url: base_url.clone(),
                        model: model.clone(),
                        key,
                        language: language.map(str::to_owned),
                    },
                    samples_16k,
                )
            }
        }
    }
}

/// Converts a captured buffer to 16 kHz mono and hands it to a transcriber.
/// Tests substitute a fake audio source and a fake transcriber.
pub fn run_pipeline(
    captured: audio::CapturedAudio,
    provider: &VoiceProvider,
    roots: VoiceRoots<'_>,
    language: Option<&str>,
    transcriber: &dyn Transcriber,
) -> Result<String, String> {
    let samples = audio::prepare_capture(captured)?;
    transcriber.transcribe(provider, roots, language, &samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeAudioSource {
        samples: Vec<f32>,
    }

    impl FakeAudioSource {
        fn capture(&self) -> audio::CapturedAudio {
            audio::CapturedAudio {
                samples: self.samples.clone(),
                sample_rate: 48_000,
                channels: 2,
            }
        }
    }

    #[derive(Default)]
    struct FakeTranscriber {
        seen: Mutex<Vec<usize>>,
        language: Mutex<Option<String>>,
    }

    impl Transcriber for FakeTranscriber {
        fn transcribe(
            &self,
            _provider: &VoiceProvider,
            _roots: VoiceRoots<'_>,
            language: Option<&str>,
            samples_16k: &[f32],
        ) -> Result<String, String> {
            self.seen.lock().unwrap().push(samples_16k.len());
            *self.language.lock().unwrap() = language.map(str::to_owned);
            Ok("dictated hello".into())
        }
    }

    fn provider() -> VoiceProvider {
        VoiceProvider {
            id: "voice-1".into(),
            name: "Own".into(),
            kind: VoiceProviderKind::OwnModel {
                path: "/profile/model.bin".into(),
            },
        }
    }

    #[test]
    fn fake_audio_source_runs_the_transcription_pipeline() {
        let mut samples = Vec::new();
        for index in 0..48_000 {
            let value = (index as f32 * 0.02).sin() * 0.2;
            samples.push(value);
            samples.push(value);
        }
        let source = FakeAudioSource { samples };
        let transcriber = FakeTranscriber::default();
        let text = run_pipeline(
            source.capture(),
            &provider(),
            VoiceRoots::default(),
            Some("ru"),
            &transcriber,
        )
        .expect("fake pipeline");
        assert_eq!(text, "dictated hello");
        assert_eq!(transcriber.seen.lock().unwrap().as_slice(), [16_000]);
        assert_eq!(transcriber.language.lock().unwrap().as_deref(), Some("ru"));
    }
}

//! Local whisper.cpp inference through `whisper-rs`.
//!
//! The model is loaded per request on the transcription worker thread. Whisper
//! contexts are large, so keeping no idle cache avoids pinning hundreds of
//! megabytes after a single dictation.

use std::path::Path;

/// Transcribes 16 kHz mono samples with a local GGML model.
#[cfg(feature = "voice-local")]
pub fn transcribe(
    model_path: &Path,
    samples: &[f32],
    language: Option<&str>,
) -> Result<String, String> {
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

    if samples.is_empty() {
        return Err("No audio was captured.".into());
    }
    let context = WhisperContext::new_with_params(model_path, WhisperContextParameters::default())
        .map_err(|error| {
            format!(
                "Could not load the voice model {}: {error}",
                model_path.display()
            )
        })?;
    let mut state = context
        .create_state()
        .map_err(|error| format!("Could not prepare the voice model: {error}"))?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_translate(false);
    params.set_language(language);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_suppress_blank(true);
    params.set_no_context(true);
    let threads = std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .clamp(1, 8);
    params.set_n_threads(threads as i32);
    state
        .full(params, samples)
        .map_err(|error| format!("Voice transcription failed: {error}"))?;
    let mut text = String::new();
    for index in 0..state.full_n_segments() {
        let Some(segment) = state.get_segment(index) else {
            continue;
        };
        let segment = segment
            .to_str_lossy()
            .map_err(|error| format!("Could not decode a transcript segment: {error}"))?;
        text.push_str(&segment);
    }
    let text = text.trim().to_owned();
    if text.is_empty() {
        return Err("No speech was recognized.".into());
    }
    Ok(text)
}

#[cfg(not(feature = "voice-local"))]
pub fn transcribe(
    _model_path: &Path,
    _samples: &[f32],
    _language: Option<&str>,
) -> Result<String, String> {
    Err(
        "This build was compiled without local speech-to-text support. Use an API provider or rebuild with the voice-local feature."
            .into(),
    )
}

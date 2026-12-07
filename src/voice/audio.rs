//! Microphone capture and conversion to the 16 kHz mono stream whisper expects.
//!
//! The platform stream is created and polled on its own thread because `cpal`
//! streams are not `Send` on all backends. The UI only reads a shared sample
//! buffer and the stop flag.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
#[cfg(feature = "voice-capture")]
use std::time::Duration;
use std::time::Instant;

#[cfg(feature = "voice-capture")]
use cpal::SampleFormat;
#[cfg(feature = "voice-capture")]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub const TARGET_RATE: u32 = 16_000;
pub const MAX_RECORDING_SECONDS: u32 = 5 * 60;
#[cfg(feature = "voice-capture")]
const CAPTURE_POLL: Duration = Duration::from_millis(20);

/// Interleaved audio as delivered by an audio source. A real capture is always
/// mono; channel counts above one exist for fake sources in tests.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl CapturedAudio {
    #[must_use]
    pub fn duration_seconds(&self) -> f32 {
        if self.sample_rate == 0 || self.channels == 0 {
            return 0.0;
        }
        self.samples.len() as f32 / (self.sample_rate as f32 * self.channels as f32)
    }
}

/// A running microphone stream. Dropping without [`Recording::stop`] cancels
/// the capture and discards the samples.
pub struct Recording {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
    sample_rate: Arc<AtomicU32>,
    started: Instant,
    join: Option<JoinHandle<()>>,
}

impl Recording {
    /// Starts a capture thread immediately. Device and permission failures are
    /// reported through [`Recording::take_error`] so the UI thread never blocks.
    pub fn start() -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        let error = Arc::new(Mutex::new(None));
        let sample_rate = Arc::new(AtomicU32::new(0));
        let thread = {
            let stop = Arc::clone(&stop);
            let samples = Arc::clone(&samples);
            let error = Arc::clone(&error);
            let sample_rate = Arc::clone(&sample_rate);
            thread::Builder::new()
                .name("akerflux-voice-capture".into())
                .spawn(move || capture(stop, samples, error, sample_rate))
                .map_err(|error| format!("could not start the microphone thread: {error}"))?
        };
        Ok(Self {
            stop,
            samples,
            error,
            sample_rate,
            started: Instant::now(),
            join: Some(thread),
        })
    }

    #[must_use]
    pub fn elapsed_seconds(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    #[must_use]
    pub fn sample_count(&self) -> usize {
        self.samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn is_full(&self) -> bool {
        self.elapsed_seconds() >= MAX_RECORDING_SECONDS as f32
    }

    pub fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Stops the stream, waits for the backend thread and returns the captured
    /// mono samples at the device rate.
    #[must_use]
    pub fn stop(mut self) -> CapturedAudio {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let samples =
            std::mem::take(&mut *self.samples.lock().unwrap_or_else(PoisonError::into_inner));
        CapturedAudio {
            samples,
            sample_rate: self.sample_rate.load(Ordering::SeqCst),
            channels: 1,
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Builds without ALSA development files have no microphone backend; API and
/// local transcription settings still work, recording reports this error.
#[cfg(not(feature = "voice-capture"))]
fn capture(
    _stop: Arc<AtomicBool>,
    _samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
    _sample_rate: Arc<AtomicU32>,
) {
    set_error(
        &error,
        "This build has no microphone support. Install the ALSA development files and reinstall Akerflux.",
    );
}

#[cfg(feature = "voice-capture")]
fn capture(
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
    sample_rate: Arc<AtomicU32>,
) {
    let host = cpal::default_host();
    let Some(device) = host.default_input_device() else {
        set_error(&error, "No microphone was found.");
        return;
    };
    let supported = match device.default_input_config() {
        Ok(config) => config,
        Err(problem) => {
            set_error(&error, &format!("The microphone is unavailable: {problem}"));
            return;
        }
    };
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    sample_rate.store(rate, Ordering::SeqCst);
    let config = supported.config();
    let frame_limit = rate as usize * MAX_RECORDING_SECONDS as usize;
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_input::<f32>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        SampleFormat::I16 => build_input::<i16>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        SampleFormat::U16 => build_input::<u16>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        SampleFormat::I32 => build_input::<i32>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        SampleFormat::U32 => build_input::<u32>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        SampleFormat::I8 => build_input::<i8>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        SampleFormat::U8 => build_input::<u8>(
            &device,
            &config,
            samples.clone(),
            error.clone(),
            channels,
            frame_limit,
        ),
        other => {
            set_error(
                &error,
                &format!("The microphone sample format {other} is not supported."),
            );
            return;
        }
    };
    let stream = match stream {
        Ok(stream) => stream,
        Err(problem) => {
            set_error(&error, &format!("Could not open the microphone: {problem}"));
            return;
        }
    };
    if let Err(problem) = stream.play() {
        set_error(
            &error,
            &format!("Could not start the microphone: {problem}"),
        );
        return;
    }
    let started = Instant::now();
    while !stop.load(Ordering::SeqCst)
        && started.elapsed() < Duration::from_secs(MAX_RECORDING_SECONDS as u64)
        && sample_count(&samples) < frame_limit
    {
        thread::sleep(CAPTURE_POLL);
    }
}

#[cfg(feature = "voice-capture")]
fn build_input<T: cpal::SizedSample + cpal::Sample<Float = f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
    channels: usize,
    frame_limit: usize,
) -> Result<cpal::Stream, cpal::Error> {
    device.build_input_stream(
        *config,
        move |data: &[T], _| append_mono(data, channels, frame_limit, &samples),
        move |problem| set_error(&error, &format!("Microphone error: {problem}")),
        None,
    )
}

#[cfg(feature = "voice-capture")]
fn append_mono<T: cpal::Sample<Float = f32>>(
    data: &[T],
    channels: usize,
    frame_limit: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
) {
    let channels = channels.max(1);
    let mut buffer = samples.lock().unwrap_or_else(PoisonError::into_inner);
    for frame in data.chunks(channels) {
        if buffer.len() >= frame_limit {
            break;
        }
        let sum = frame
            .iter()
            .map(|sample| sample.to_float_sample() as f64)
            .sum::<f64>();
        buffer.push((sum / channels as f64) as f32);
    }
}

fn set_error(error: &Arc<Mutex<Option<String>>>, message: &str) {
    *error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message.to_owned());
}

#[cfg(feature = "voice-capture")]
fn sample_count(samples: &Arc<Mutex<Vec<f32>>>) -> usize {
    samples.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Downmixes and resamples a captured buffer to 16 kHz mono.
pub fn prepare_capture(captured: CapturedAudio) -> Result<Vec<f32>, String> {
    if captured.sample_rate == 0 {
        return Err("The microphone did not report a sample rate.".into());
    }
    if captured.channels == 0 {
        return Err("The microphone did not report a channel count.".into());
    }
    if captured.samples.is_empty() {
        return Err("No audio was captured.".into());
    }
    let mono = if captured.channels == 1 {
        captured.samples
    } else {
        let channels = usize::from(captured.channels);
        captured
            .samples
            .chunks(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    if mono.is_empty() {
        return Err("No audio was captured.".into());
    }
    Ok(resample_linear(&mono, captured.sample_rate, TARGET_RATE))
}

/// Linear resampling is sufficient for speech recognition and keeps the
/// dependency footprint small. Returns the input unchanged at 16 kHz.
#[must_use]
pub fn resample_linear(input: &[f32], from_hz: u32, to_hz: u32) -> Vec<f32> {
    if input.is_empty() || from_hz == 0 || to_hz == 0 || from_hz == to_hz {
        return input.to_vec();
    }
    let ratio = f64::from(from_hz) / f64::from(to_hz);
    let length = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut output = Vec::with_capacity(length);
    for index in 0..length {
        let position = index as f64 * ratio;
        let base = position.floor() as usize;
        let fraction = position - base as f64;
        let first = input.get(base).copied().unwrap_or(0.0);
        let second = input.get(base + 1).copied().unwrap_or(first);
        output.push(first + (second - first) * fraction as f32);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_48khz_capture_becomes_16khz_mono() {
        let frames = 48_000;
        let mut samples = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let value = (index as f32 * 0.05).sin() * 0.5;
            samples.push(value);
            samples.push(value * 0.5);
        }
        let captured = CapturedAudio {
            samples,
            sample_rate: 48_000,
            channels: 2,
        };
        assert!((captured.duration_seconds() - 1.0).abs() < 0.01);
        let prepared = prepare_capture(captured).unwrap();
        assert_eq!(prepared.len(), 16_000);
        assert!(prepared.iter().all(|sample| sample.is_finite()));
        assert!(prepared.iter().any(|sample| sample.abs() > 0.1));
    }

    #[test]
    fn empty_capture_is_rejected() {
        let error = prepare_capture(CapturedAudio {
            samples: Vec::new(),
            sample_rate: 16_000,
            channels: 1,
        })
        .expect_err("empty capture");
        assert!(error.contains("No audio"));
    }
}

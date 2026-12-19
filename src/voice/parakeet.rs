use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use bzip2::read::BzDecoder;
use sherpa_onnx::{
    OfflineModelConfig, OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig,
};

use super::catalog::{PARAKEET, PARAKEET_FILES};
use crate::managed::download::{self, Digest, Source};

pub(super) fn install(
    root: &Path,
    destination: &Path,
    source: &Source,
    digest: &Digest,
    cancel: &AtomicBool,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let staging = tempfile::tempdir_in(root).map_err(|error| error.to_string())?;
    let archive_path = staging.path().join(PARAKEET.file);
    download::fetch(
        source,
        &archive_path,
        digest,
        PARAKEET.size,
        cancel,
        progress,
    )?;

    let file = File::open(archive_path).map_err(|error| error.to_string())?;
    let mut archive = tar::Archive::new(BzDecoder::new(file));
    unpack(&mut archive, staging.path(), cancel)
        .map_err(|error| format!("Could not unpack Parakeet TDT v3: {error}"))?;

    if cancel.load(Ordering::SeqCst) {
        return Err("Download cancelled.".into());
    }
    // Archive paths never become installation paths. Publishing only the four
    // verified files lets a retry repair a partially installed model.
    fs::create_dir_all(destination).map_err(|error| error.to_string())?;
    for (name, _) in PARAKEET_FILES {
        fs::rename(staging.path().join(name), destination.join(name))
            .map_err(|error| format!("Could not install {name}: {error}"))?;
    }
    Ok(())
}

fn unpack(
    archive: &mut tar::Archive<impl io::Read>,
    destination: &Path,
    cancel: &AtomicBool,
) -> io::Result<()> {
    for entry in archive.entries()? {
        if cancel.load(Ordering::SeqCst) {
            return Err(io::Error::other("Download cancelled."));
        }
        let mut entry = entry?;
        let path = entry.path()?;
        let Some((name, size)) = PARAKEET_FILES
            .iter()
            .find(|(name, _)| path.file_name().is_some_and(|file| file == *name))
        else {
            continue;
        };
        if !entry.header().entry_type().is_file() || entry.size() != *size {
            return Err(io::Error::other(format!(
                "Unexpected archive entry for {name}."
            )));
        }
        let mut output = File::create_new(destination.join(name))?;
        io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
    }
    for (name, _) in PARAKEET_FILES {
        if !destination.join(name).is_file() {
            return Err(io::Error::other(format!("Missing {name} in the archive.")));
        }
    }
    Ok(())
}

pub(super) fn transcribe(path: &Path, samples: &[f32]) -> Result<String, String> {
    if samples.is_empty() {
        return Ok(String::new());
    }
    let model_file = |name| -> Result<Option<String>, String> {
        path.join(name)
            .to_str()
            .map(|name| Some(name.to_owned()))
            .ok_or_else(|| "The Parakeet model path must be valid UTF-8.".into())
    };
    let config = OfflineRecognizerConfig {
        model_config: OfflineModelConfig {
            transducer: OfflineTransducerModelConfig {
                encoder: model_file(PARAKEET_FILES[0].0)?,
                decoder: model_file(PARAKEET_FILES[1].0)?,
                joiner: model_file(PARAKEET_FILES[2].0)?,
            },
            tokens: model_file(PARAKEET_FILES[3].0)?,
            model_type: Some("nemo_transducer".into()),
            provider: Some("cpu".into()),
            num_threads: std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as i32,
            ..Default::default()
        },
        ..Default::default()
    };
    let recognizer = OfflineRecognizer::create(&config)
        .ok_or_else(|| "Could not load the Parakeet model.".to_owned())?;
    let stream = recognizer.create_stream();
    stream.accept_waveform(16_000, samples);
    recognizer.decode(&stream);
    stream
        .get_result()
        .map(|result| result.text.trim().to_owned())
        .ok_or_else(|| "Parakeet did not return a transcription.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::{
        DefaultTranscriber, Transcriber, VoiceProvider, VoiceProviderKind, VoiceRoots,
    };

    #[test]
    #[ignore = "requires the Parakeet archive and English/Russian benchmark WAVs"]
    fn installs_verified_model_and_transcribes_through_managed_provider() {
        let fixtures = std::env::var_os("AKERFLUX_PARAKEET_SMOKE").expect("fixture directory");
        let fixtures = Path::new(&fixtures);
        let scratch = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp"))
            .expect("temporary voice profile");
        let root = scratch.path();
        let installed = super::super::catalog::installed_path(root, &PARAKEET);
        let digest = Digest::parse(&format!("sha256:{}", PARAKEET.sha256)).unwrap();
        install(
            root,
            &installed,
            &Source::Local(fixtures.join("parakeet.tar.bz2")),
            &digest,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .expect("install the release archive");

        let provider = VoiceProvider {
            id: "local-test".into(),
            name: PARAKEET.name.into(),
            kind: VoiceProviderKind::ManagedModel {
                model: PARAKEET.key.into(),
            },
        };
        let roots = VoiceRoots {
            voice: Some(root),
            keys: None,
        };
        for (file, expected) in [("en.wav", "country"), ("ru.wav", "похвал")] {
            let path = fixtures.join(file);
            let wave = sherpa_onnx::Wave::read(path.to_str().unwrap()).expect("read test waveform");
            assert_eq!(wave.sample_rate(), 16_000);
            let text = DefaultTranscriber
                .transcribe(&provider, roots, None, wave.samples())
                .expect("recognize speech");
            assert!(text.contains(expected), "{file}: {text}");
        }
    }
}

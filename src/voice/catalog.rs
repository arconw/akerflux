//! Pinned speech recognition models and the language choices for voice input.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::managed::download::{self, Digest, Source};

pub const MODEL_REPOSITORY: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";
const PARAKEET_REPOSITORY: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models";
pub const MAX_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModelFormat {
    Whisper,
    Parakeet,
}

pub struct Model {
    pub key: &'static str,
    pub name: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub languages: &'static str,
    pub format: ModelFormat,
}

pub const PARAKEET: Model = Model {
    key: "parakeet-tdt-v3-int8",
    name: "Parakeet TDT v3",
    file: "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2",
    size: 488_251_891,
    sha256: "a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1",
    languages: "25 European languages",
    format: ModelFormat::Parakeet,
};

pub const PARAKEET_FILES: [(&str, u64); 4] = [
    ("encoder.int8.onnx", 653_312_901),
    ("decoder.int8.onnx", 11_845_274),
    ("joiner.int8.onnx", 6_355_277),
    ("tokens.txt", 93_939),
];

pub const MODELS: &[Model] = &[
    Model {
        key: "tiny-q5_1",
        name: "Tiny",
        file: "ggml-tiny-q5_1.bin",
        size: 32_152_673,
        sha256: "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7",
        languages: "Multilingual, 99 languages",
        format: ModelFormat::Whisper,
    },
    Model {
        key: "base-q5_1",
        name: "Base",
        file: "ggml-base-q5_1.bin",
        size: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        languages: "Multilingual, 99 languages",
        format: ModelFormat::Whisper,
    },
    Model {
        key: "small-q5_1",
        name: "Small",
        file: "ggml-small-q5_1.bin",
        size: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        languages: "Multilingual, 99 languages",
        format: ModelFormat::Whisper,
    },
    Model {
        key: "large-v3-turbo-q5_0",
        name: "Large v3 Turbo",
        file: "ggml-large-v3-turbo-q5_0.bin",
        size: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        languages: "Multilingual, 99 languages",
        format: ModelFormat::Whisper,
    },
    #[cfg(feature = "voice-parakeet")]
    PARAKEET,
];

/// Auto-detection first, then fixed languages. Russian and English are the
/// checked targets; whisper.cpp supports the rest without per-model packs.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("ru", "Russian"),
    ("de", "German"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("uk", "Ukrainian"),
    ("pl", "Polish"),
    ("nl", "Dutch"),
    ("tr", "Turkish"),
    ("cs", "Czech"),
];

#[must_use]
pub fn model(key: &str) -> Option<&'static Model> {
    if key == PARAKEET.key {
        Some(&PARAKEET)
    } else {
        MODELS.iter().find(|model| model.key == key)
    }
}

#[must_use]
pub fn model_index(key: &str) -> i32 {
    MODELS
        .iter()
        .position(|model| model.key == key)
        .map_or_else(
            || if key == PARAKEET.key { -1 } else { 0 },
            |index| index as i32,
        )
}

#[must_use]
pub fn url(model: &Model) -> String {
    let repository = match model.format {
        ModelFormat::Whisper => MODEL_REPOSITORY,
        ModelFormat::Parakeet => PARAKEET_REPOSITORY,
    };
    format!("{repository}/{}", model.file)
}

#[must_use]
pub fn installed_dir(root: &Path, model: &Model) -> PathBuf {
    root.join(model.key)
}

#[must_use]
pub fn installed_path(root: &Path, model: &Model) -> PathBuf {
    let path = installed_dir(root, model);
    match model.format {
        ModelFormat::Whisper => path.join("model.bin"),
        ModelFormat::Parakeet => path,
    }
}

#[must_use]
pub fn is_installed(root: &Path, model: &Model) -> bool {
    let path = installed_path(root, model);
    match model.format {
        ModelFormat::Whisper => path.is_file(),
        ModelFormat::Parakeet => PARAKEET_FILES.iter().all(|(name, bytes)| {
            path.join(name)
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *bytes)
        }),
    }
}

#[must_use]
pub fn supports_build(model: &Model) -> bool {
    model.format != ModelFormat::Parakeet || cfg!(feature = "voice-parakeet")
}

pub fn fetch_model(
    root: &Path,
    model: &Model,
    cancel: &AtomicBool,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<(), String> {
    if !supports_build(model) {
        return Err("Parakeet requires a build with the voice-parakeet feature.".into());
    }
    let source = Source::Remote(url(model));
    let digest = Digest::parse(&format!("sha256:{}", model.sha256))?;
    let destination = installed_path(root, model);
    match model.format {
        ModelFormat::Whisper => {
            download::fetch(
                &source,
                &destination,
                &digest,
                MAX_MODEL_BYTES,
                cancel,
                progress,
            )?;
        }
        ModelFormat::Parakeet => {
            #[cfg(feature = "voice-parakeet")]
            super::parakeet::install(root, &destination, &source, &digest, cancel, progress)?;
        }
    }
    Ok(())
}

#[must_use]
pub fn display_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[must_use]
pub fn dropdown_label(model: &Model) -> String {
    format!(
        "{} · {} · {}",
        model.name,
        display_size(model.size),
        model.languages
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_offers_quantized_models_for_the_enabled_engines() {
        let keys = MODELS
            .iter()
            .take(4)
            .map(|model| model.key)
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            [
                "tiny-q5_1",
                "base-q5_1",
                "small-q5_1",
                "large-v3-turbo-q5_0"
            ]
        );
        for model in MODELS {
            assert_eq!(model.sha256.len(), 64);
            assert!(model.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(model.size > 1_000_000);
            assert!(url(model).ends_with(model.file));
            assert!(dropdown_label(model).contains(&display_size(model.size)));
        }
        assert_eq!(model_index("small-q5_1"), 2);
        assert_eq!(model_index("missing"), 0);
        assert_eq!(
            supports_build(model(PARAKEET.key).unwrap()),
            cfg!(feature = "voice-parakeet")
        );
        assert_eq!(
            model_index(PARAKEET.key),
            if cfg!(feature = "voice-parakeet") {
                4
            } else {
                -1
            }
        );
        assert_eq!(
            installed_path(Path::new("/profile/managed/voice"), &MODELS[0]),
            Path::new("/profile/managed/voice/tiny-q5_1/model.bin")
        );
    }
}

//! Pinned whisper.cpp GGML models and the language choices offered by voice
//! input. Digests come from the official `ggerganov/whisper.cpp` Hugging Face
//! repository and are verified after every download.

use std::path::{Path, PathBuf};

pub const MODEL_REPOSITORY: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";
pub const MAX_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub struct Model {
    pub key: &'static str,
    pub name: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub languages: &'static str,
}

pub const MODELS: &[Model] = &[
    Model {
        key: "tiny-q5_1",
        name: "Tiny",
        file: "ggml-tiny-q5_1.bin",
        size: 32_152_673,
        sha256: "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7",
        languages: "Multilingual, 99 languages",
    },
    Model {
        key: "base-q5_1",
        name: "Base",
        file: "ggml-base-q5_1.bin",
        size: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        languages: "Multilingual, 99 languages",
    },
    Model {
        key: "small-q5_1",
        name: "Small",
        file: "ggml-small-q5_1.bin",
        size: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        languages: "Multilingual, 99 languages",
    },
    Model {
        key: "large-v3-turbo-q5_0",
        name: "Large v3 Turbo",
        file: "ggml-large-v3-turbo-q5_0.bin",
        size: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        languages: "Multilingual, 99 languages",
    },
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
    MODELS.iter().find(|model| model.key == key)
}

#[must_use]
pub fn model_index(key: &str) -> i32 {
    MODELS
        .iter()
        .position(|model| model.key == key)
        .map_or(0, |index| index as i32)
}

#[must_use]
pub fn url(model: &Model) -> String {
    format!("{MODEL_REPOSITORY}/{}", model.file)
}

#[must_use]
pub fn installed_dir(root: &Path, model: &Model) -> PathBuf {
    root.join(model.key)
}

#[must_use]
pub fn installed_path(root: &Path, model: &Model) -> PathBuf {
    installed_dir(root, model).join("model.bin")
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
    fn catalog_offers_the_four_multilingual_quantized_models() {
        let keys = MODELS.iter().map(|model| model.key).collect::<Vec<_>>();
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
            installed_path(Path::new("/profile/managed/voice"), &MODELS[0]),
            Path::new("/profile/managed/voice/tiny-q5_1/model.bin")
        );
    }
}

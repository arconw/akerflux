//! Persisted voice input providers. Secrets never live in these types: API
//! providers reference the Secret Service or a private key file.

use super::catalog;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const VOICE_KEY_SERVICE: &str = "akerflux-voice";

/// One speech-to-text source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VoiceProviderKind {
    /// A model from the pinned catalog, installed under the app profile.
    ManagedModel { model: String },
    /// An operator-supplied GGML file.
    OwnModel { path: String },
    /// OpenAI-compatible `POST /v1/audio/transcriptions`.
    Api {
        base_url: String,
        model: String,
        /// Fallback key file, used when the Secret Service is unavailable, or
        /// a `{file:PATH}` reference to the user's own key file, as typed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_file: Option<String>,
        /// True when the key is stored in the platform Secret Service.
        #[serde(default)]
        keyring: bool,
    },
}

impl VoiceProviderKind {
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::ManagedModel { .. } => "Download a model",
            Self::OwnModel { .. } => "Own model",
            Self::Api { .. } => "OpenAI-compatible API",
        }
    }

    #[must_use]
    pub fn kind_key(&self) -> &'static str {
        match self {
            Self::ManagedModel { .. } => "download",
            Self::OwnModel { .. } => "own",
            Self::Api { .. } => "api",
        }
    }
}

/// One configured provider. `id` is stable across edits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceProvider {
    pub id: String,
    pub name: String,
    pub kind: VoiceProviderKind,
}

/// All voice input settings. `default` names the single provider used by the
/// composer microphone. `language` is `None` for auto-detection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    pub providers: Vec<VoiceProvider>,
    pub default: Option<String>,
    pub language: Option<String>,
}

impl VoiceSettings {
    /// Makes the provider list and the default marker consistent. Empty
    /// provider drafts are allowed; readiness is checked when recording starts.
    pub fn normalize(&mut self) {
        self.providers
            .retain(|provider| !provider.id.trim().is_empty());
        if self
            .default
            .as_ref()
            .is_none_or(|id| !self.providers.iter().any(|provider| &provider.id == id))
        {
            self.default = self.providers.first().map(|provider| provider.id.clone());
        }
        if let Some(language) = &self.language
            && !language.is_empty()
            && !catalog::LANGUAGES.iter().any(|(code, _)| code == language)
        {
            self.language = None;
        }
    }

    #[must_use]
    pub fn provider(&self, id: &str) -> Option<&VoiceProvider> {
        self.providers.iter().find(|provider| provider.id == id)
    }

    #[must_use]
    pub fn default_provider(&self) -> Option<&VoiceProvider> {
        let id = self.default.as_deref()?;
        self.provider(id)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut ids = HashSet::new();
        for provider in &self.providers {
            if provider.id.trim().is_empty() {
                return Err("voice provider id must not be empty".into());
            }
            if !ids.insert(provider.id.as_str()) {
                return Err(format!("duplicate voice provider id {}", provider.id));
            }
            if let VoiceProviderKind::ManagedModel { model } = &provider.kind
                && !model.is_empty()
                && catalog::model(model).is_none()
            {
                return Err(format!("unknown voice model {model}"));
            }
        }
        if let Some(default) = &self.default
            && !self
                .providers
                .iter()
                .any(|provider| &provider.id == default)
        {
            return Err(format!("voice default provider {default} does not exist"));
        }
        if !self.providers.is_empty() && self.default.is_none() {
            return Err("a voice default provider is required when providers exist".into());
        }
        if let Some(language) = &self.language
            && !language.is_empty()
            && !catalog::LANGUAGES.iter().any(|(code, _)| code == language)
        {
            return Err(format!("unsupported voice language {language}"));
        }
        Ok(())
    }

    /// Allocates the next stable provider ID.
    #[must_use]
    pub fn next_id(&self) -> String {
        let mut index = 1;
        loop {
            let id = format!("voice-{index}");
            if !self.providers.iter().any(|provider| provider.id == id) {
                return id;
            }
            index += 1;
        }
    }

    /// Maps a language code to the settings dropdown index.
    #[must_use]
    pub fn language_index(&self) -> i32 {
        let code = self.language.as_deref().unwrap_or_default();
        if code.is_empty() {
            return 0;
        }
        catalog::LANGUAGES
            .iter()
            .position(|(candidate, _)| *candidate == code)
            .map_or(0, |index| index as i32 + 1)
    }

    #[must_use]
    pub fn language_at(index: i32) -> Option<String> {
        let index = index.max(0) as usize;
        if index == 0 {
            return None;
        }
        catalog::LANGUAGES
            .get(index - 1)
            .map(|(code, _)| (*code).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api_provider() -> VoiceProvider {
        VoiceProvider {
            id: "voice-1".into(),
            name: "OpenAI".into(),
            kind: VoiceProviderKind::Api {
                base_url: "https://api.example.test".into(),
                model: "whisper-1".into(),
                key_file: None,
                keyring: true,
            },
        }
    }

    #[test]
    fn default_provider_is_exactly_one_of_the_configured_providers() {
        let mut settings = VoiceSettings::default();
        settings.providers.push(api_provider());
        settings.default = Some("voice-1".into());
        assert_eq!(
            settings
                .default_provider()
                .map(|provider| provider.id.as_str()),
            Some("voice-1")
        );

        let mut missing = settings.clone();
        missing.providers.clear();
        missing.normalize();
        assert_eq!(missing.default, None);

        settings.default = Some("gone".into());
        assert!(settings.validate().is_err());
        settings.normalize();
        assert_eq!(settings.default.as_deref(), Some("voice-1"));
    }

    #[test]
    fn language_selection_round_trips_by_code() {
        let mut settings = VoiceSettings::default();
        assert_eq!(settings.language_index(), 0);
        settings.language = Some("ru".into());
        assert_eq!(
            VoiceSettings::language_at(settings.language_index()).as_deref(),
            Some("ru")
        );
        settings.language = Some("unknown".into());
        settings.normalize();
        assert_eq!(settings.language, None);
    }

    #[test]
    fn provider_drafts_are_valid_while_being_configured() {
        let mut settings = VoiceSettings::default();
        settings.providers.push(VoiceProvider {
            id: "voice-1".into(),
            name: "Own".into(),
            kind: VoiceProviderKind::OwnModel {
                path: String::new(),
            },
        });
        settings.providers.push(VoiceProvider {
            id: "voice-2".into(),
            name: "API".into(),
            kind: VoiceProviderKind::Api {
                base_url: String::new(),
                model: String::new(),
                key_file: None,
                keyring: false,
            },
        });
        settings.normalize();
        settings.validate().expect("drafts are allowed");
    }
}

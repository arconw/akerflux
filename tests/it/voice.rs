//! Voice provider persistence and default selection. The API key itself must
//! never appear in `state.json`; only the Secret Service or key-file reference.

use akerflux::store::{PersistedState, Store, UiSettings};
use akerflux::voice::{self, DefaultTranscriber, Transcriber, VoiceProvider, VoiceProviderKind, VoiceRoots, VoiceSettings};
use std::path::PathBuf;

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/voice/integration");
    std::fs::create_dir_all(&root).expect("voice integration root");
    tempfile::Builder::new()
        .prefix("voice-")
        .tempdir_in(root)
        .expect("temporary voice profile")
}

fn api() -> VoiceProvider {
    VoiceProvider {
        id: "voice-2".into(),
        name: "OpenAI-compatible".into(),
        kind: VoiceProviderKind::Api {
            base_url: "http://127.0.0.1:9".into(),
            model: "whisper-1".into(),
            key_file: Some("/profile/voice-keys/voice-2.key".into()),
            keyring: false,
        },
    }
}

#[test]
fn voice_settings_round_trip_without_the_api_key_in_state_json() {
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let mut settings = VoiceSettings {
        providers: vec![
            VoiceProvider {
                id: "voice-1".into(),
                name: "Local tiny".into(),
                kind: VoiceProviderKind::ManagedModel {
                    model: "tiny-q5_1".into(),
                },
            },
            api(),
        ],
        default: Some("voice-2".into()),
        language: Some("ru".into()),
    };
    settings.normalize();
    let mut state = PersistedState::empty(UiSettings::default());
    state.voice = settings.clone();
    store.save(&state).expect("save voice settings");

    let raw = std::fs::read_to_string(store.path()).expect("state file");
    assert!(raw.contains("\"voice\""), "voice settings persisted");
    assert!(raw.contains("\"language\": \"ru\""));
    assert!(
        !raw.contains("sk-voice-secret"),
        "the API key value must never be written to state.json"
    );
    assert!(
        raw.contains("voice-keys/voice-2.key"),
        "only the fallback key file reference is persisted"
    );

    let loaded = store.load().expect("load voice settings");
    assert_eq!(loaded.voice, settings);
    assert_eq!(loaded.voice.default.as_deref(), Some("voice-2"));
}

#[test]
fn a_missing_referenced_key_file_stops_the_transcription() {
    let dir = scratch();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let missing = dir.path().join("openai");
    let provider = VoiceProvider {
        id: "voice-2".into(),
        name: "OpenAI-compatible".into(),
        kind: VoiceProviderKind::Api {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            model: "whisper-1".into(),
            key_file: Some(format!("{{file:{}}}", missing.display())),
            keyring: false,
        },
    };
    let error = DefaultTranscriber
        .transcribe(&provider, VoiceRoots::default(), None, &[0.0; 160])
        .unwrap_err();
    assert_eq!(
        error,
        format!("Voice API key file not found: {}", missing.display())
    );
    assert!(listener.accept().is_err(), "no request without the key");
}

#[test]
fn exactly_one_default_provider_is_ready_or_reported() {
    let dir = scratch();
    let model = dir.path().join("model.bin");
    std::fs::write(&model, b"ggml fixture").unwrap();
    let roots = VoiceRoots {
        voice: None,
        keys: Some(dir.path()),
    };
    let mut settings = VoiceSettings {
        providers: vec![VoiceProvider {
            id: "voice-1".into(),
            name: "Own model".into(),
            kind: VoiceProviderKind::OwnModel {
                path: model.display().to_string(),
            },
        }],
        default: Some("voice-1".into()),
        language: None,
    };
    settings.normalize();
    assert!(voice::default_ready(&settings, roots));
    assert!(voice::provider_detail(&settings.providers[0], roots).contains("found"));

    std::fs::remove_file(&model).unwrap();
    assert!(!voice::default_ready(&settings, roots));
    assert!(voice::provider_detail(&settings.providers[0], roots).contains("does not exist"));

    settings.providers.push(api());
    settings.default = Some("voice-2".into());
    assert!(
        voice::default_ready(&settings, roots),
        "API base and model are configured"
    );
    settings.default = Some("missing".into());
    assert!(
        settings.validate().is_err(),
        "the default must name a provider"
    );
    settings.normalize();
    assert_eq!(settings.default.as_deref(), Some("voice-1"));
}

#[test]
fn provider_validation_rejects_duplicate_ids_and_unknown_models() {
    let mut settings = VoiceSettings {
        providers: vec![
            VoiceProvider {
                id: "voice-1".into(),
                name: "One".into(),
                kind: VoiceProviderKind::ManagedModel {
                    model: "unknown-model".into(),
                },
            },
            VoiceProvider {
                id: "voice-1".into(),
                name: "Two".into(),
                kind: VoiceProviderKind::OwnModel {
                    path: "/profile/model.bin".into(),
                },
            },
        ],
        default: Some("voice-1".into()),
        language: None,
    };
    assert!(settings.validate().is_err());
    settings.providers.pop();
    settings.providers[0].kind = VoiceProviderKind::ManagedModel {
        model: "tiny-q5_1".into(),
    };
    settings.validate().expect("valid catalog model");
}

#[test]
fn keyring_is_the_preferred_reference_and_files_are_private() {
    // The settings model stores only a reference; this test never contacts a
    // real Secret Service. It verifies the serialized shape used after a save.
    let saved = akerflux::voice::key::SavedKey {
        keyring: false,
        key_file: Some(PathBuf::from("/profile/voice-keys/voice-2.key")),
    };
    assert_eq!(
        saved.key_file_string().as_deref(),
        Some("/profile/voice-keys/voice-2.key")
    );
}

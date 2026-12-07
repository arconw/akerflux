# 16 Voice input

**Status** done. Engines: local whisper.cpp via `whisper-rs` (default-on `voice-local` cargo feature), own GGML file, and OpenAI-compatible API. Parakeet TDT v3 / `sherpa-onnx` is deferred as future work.

## Goal

Dictate prompts into the composer. Transcription runs on a local model or through a speech-to-text API.

## Providers

- **Settings page "Voice input".** The user can add several providers and marks exactly one as the default.
- **Provider kinds:**
  - **Download a model.** Akerflux offers current lightweight multilingual models and installs them under `~/.config/akerflux/managed/voice/<model>/`, the same way managed agents are installed. Show size, languages and a download progress bar; allow deleting a model.
    - Candidates (verify at implementation time): whisper.cpp multilingual GGML models `tiny`/`base`/`small`/`large-v3-turbo` (quantized) via `whisper-rs`, and NVIDIA Parakeet TDT v3 (multilingual) via `sherpa-onnx`. Russian and English must work.
  - **Own model.** A path to a local model file that a supported engine can load.
  - **API.** Base URL, model name and API key. Target the OpenAI-compatible `POST /v1/audio/transcriptions` first, which covers OpenAI, Groq and local servers.
    - Never store the key in plain `state.json`. Use the Secret Service (`keyring`) or a key-file reference like the Team connector token. Never log it.
- Optional language setting: auto-detect, or a fixed language.

## UI

- The mic button appears only when a default provider is configured.
- **Placement.** Put it in the composer button row (`ui/chat.slint`, the layout with `stop-action` and `send-action`) to the left of the stop button, or to the left of send when the agent is idle. It must never overlap stop or send.
- **Layout.** The buttons stay layout siblings of the input area, so composer text, the placeholder and the composer scrollbar never run under them. Add a test for narrow widths.
- **States.**
  - Idle: mic icon.
  - Recording: red pulsing indicator and elapsed time; clicking again stops.
  - Transcribing: spinner.
  - Error: tooltip and a toast.
- The transcribed text is inserted at the caret. It is never sent automatically.

## Shortcut

- A global in-window shortcut toggles recording for the active chat. The proposed default is `Ctrl+Shift+Space`; check for conflicts in `src/ui/shortcuts.rs` and the composer key handling.
- `Esc` cancels recording without inserting text.

## Implementation notes

- **Audio capture** with `cpal`, resampled to 16 kHz mono. Record and transcribe off the UI thread.
- **Mic access** must fail gracefully when there is no input device or permission (PipeWire/PulseAudio).
- **Local inference** runs in a worker thread and must not block the UI. Cap the recording length, for example 5 minutes.
- **Docs:** short notes in `docs/product.md` and `docs/architecture.md`.

## Tests

- Provider settings round-trip, with the key kept out of `state.json`.
- Default provider selection.
- Button visibility and layout next to stop/send.
- Shortcut toggling.
- API client against a local fixture server.
- A fake audio source for the transcription pipeline.

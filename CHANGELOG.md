# Changelog

All notable changes to `voxlink` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.1] - 2026-12-23

### Added
- **Built-in Offline Parakeet STT (`parakeet-rs 0.5.0`)**: Default-enabled `parakeet` Cargo feature embedding statically linked ONNX Runtime (`ort 2.0.0-rc.15`, zero external `libonnxruntime.so`) for CPU-only, zero-API-key transcription with NVIDIA Parakeet TDT 0.6B v3 INT8 (`parakeet-tdt-0.6b-v3-int8`, 25 European languages).
- **TurboBias Git-Context Hotword Boosting**: Extracts technical identifiers from `SttRequest.prompt` and `Config.custom_glossary` (`MAX_HOTWORDS = 80`) and applies `ParakeetTDT::set_hotwords` without changing the `SttRequest` contract.
- **Streaming SHA-256 Model Downloader & CLI (`voxlink model status|download|delete`)**: Downloads the 3-file INT8 snapshot (`encoder-model.int8.onnx`, `decoder_joint-model.int8.onnx`, `vocab.txt`, `660,024,212` bytes / `~629.5 MiB`) using atomic `.part` files, streaming SHA-256 verification, mid-download cancellation, skip-valid resume, and targeted deletion.
- **Daemon Lazy Engine Lifecycle & Model IPC**: Adds `ModelDownload`, `ModelCancelDownload`, `ModelDelete`, and `DaemonEvent::ModelProgress` plus `#[serde(default)] pub model: ModelStatus` on `DaemonStatus`, serializes single-flight downloads, loads `ParakeetTDT` lazily on first use, and unloads immediately on provider switch (`ReloadConfig`) or model deletion.
- **GUI Parakeet Provider Card & 6-Locale i18n**: Adds the `Parakeet Offline` selector and Offline Model card (status badge, size, live download progress bar + Cancel, Download / Delete actions, 25-language / non-blocking `ZH` hint, Git-hotwords note) translated across `EN`, `ES`, `DE`, `RU`, `FR`, and `ZH`.
- **Dual-Feature CI & Release Gate**: Updates `.github/workflows/ci.yml` and `scripts/release-check.sh` to check `--no-default-features` slim cloud-only builds, run `parakeet_model_tests` under both feature modes, and reject dynamic `libonnxruntime.so` linkage on release binaries.

### Fixed
- **Lazy ONNX Runtime Environment Initialization**: Passes a lazily initialized process-wide `parakeet_rs::ort::init().build()` environment via `ExecutionConfig::with_environment` so `ParakeetTDT::from_pretrained` succeeds on real CPU inference and survives unload/reload cycles cleanly.

## [0.1.0] - 2026-12-23

### Added
- **PipeWire Virtual Microphone Bridge (`voxlink mic`)**: Turns any Android phone over ADB Wi-Fi or USB (no Android app installed, screen off) into a native Linux PipeWire `Audio/Source/Virtual` node (`voxlink_mic`) via an owned `scrcpy` audio-only process verified natively with `pw-link`/`pw-dump`, with automatic hardware mic fallback and WirePlumber speaker-echo prevention (`node.autoconnect = false` plus stray playback link cleanup).
- **Global `evdev` / `uinput` Hotkey Engine**: Built-in low-level daemon hotkey listener supporting Hold (Push-to-Talk with configurable `hold_threshold_ms` and short-tap/rollover pass-through), Toggle, and Disabled (compositor keybind-only) modes with hot-plug keyboard rescanning.
- **6-Language GUI i18n & Dictation Presets**: Native localization across `EN`, `ES`, `DE`, `RU`, `FR`, and `ZH` with instant Settings switching, lazy Simplified Chinese (`Noto Sans CJK SC`) font loading, and one-click dictation language presets (`EN`, `ES`, `DE`, `RU`, `FR`, `ZH`, `Auto`).
- **Android Wireless Debugging Pairing**: mDNS discovery (`_adb-tls-connect._tcp`, `_adb-tls-pairing._tcp`), 6-digit pairing (`voxlink mic pair`), and QR code pairing payload generation (`voxlink mic qr` and GUI Pairing tab).
- **16 kHz Audio Capture & Compression**: Bounded `pw-record` capture (`max_record_secs`, default `300`), live RMS/dB waveform telemetry, clean `SIGINT` WAV flush, and automatic `ffmpeg` 32 kbps Opus compression for recordings above 500 KB.
- **Git-Aware Coding Context Engine (`voxlink context`)**: Focused-window PID -> shell/`tmux` pane CWD resolution and fast Git repo/branch/changed-file/manifest identifier extraction packed into a `<= 700`-character Whisper vocabulary prompt.
- **Multi-Backend Speech-to-Text**: Configurable `groq`, `openai`, and `local` (`whisper-server` `/inference` or OpenAI-compatible) endpoints with strict JSON parsing, `no_speech_prob >= 0.85` silence drop, and RU/EN hallucination filtering.
- **Cross-Compositor Wayland Paste Injector**: Focused-window detection for Niri, Hyprland, and Sway with `wl-copy` + `wtype` (or `ydotool` fallback), routing `Ctrl+Shift+V` to terminals and `Ctrl+V` to GUI windows.
- **Persistent Local Daemon & Unix-Socket IPC (`voxlink daemon`, `toggle`, `cancel`, `status`)**: Serialized state machine (`Idle`, `Connecting`, `Recording`, `Transcribing`) with monotonic session IDs, cancellation tokens, and live event streaming over `$XDG_RUNTIME_DIR/voxlink/daemon.sock`.
- **SQLite Dictation History (`voxlink history`)**: Local `rusqlite` history database with search, delete, clear, and configurable retention cap.
- **Native `egui` GUI & Floating HUD (`voxlink gui`, `voxlink gui --hud`)**: Vulkan/Wayland + X11 `eframe`/`egui` interface in shadcn-inspired Zinc Dark and Light themes with Dashboard, live waveform meter, Android QR Pairing, History, and Settings views, plus headless offscreen screenshot export (`--screenshot <dir>`).
- **Release & Ops Packaging**: GitHub Actions CI workflow (`.github/workflows/ci.yml`), optional user `systemd` unit (`systemd/voxlink.service`), MIT license, and compositor keybind guides.

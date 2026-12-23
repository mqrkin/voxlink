<p align="center">
  <img src="assets/voxlink.svg" alt="VoxLink Logo" width="84" height="84" />
</p>

<h1 align="center">VoxLink</h1>

<p align="center">
  Turn any Android phone into a wireless Linux PipeWire microphone (zero Android app, screen off) + offline Parakeet / cloud Whisper git-aware voice dictation — single Rust binary + lightweight <code>egui</code> GUI.
</p>

<p align="center">
  <img src="docs/assets/dashboard-dark.png" alt="VoxLink Dashboard (Dark)" width="49%" />
  <img src="docs/assets/settings-dark.png" alt="VoxLink Settings (Dark)" width="49%" />
</p>

> **Platform scope:** VoxLink targets Linux desktops running **PipeWire** and **Wayland** (with X11 fallback for the GUI). macOS and Windows native audio drivers are out of scope for v0.1.

## Why VoxLink

- **Zero Android app to install**: Uses standard Android Wireless Debugging (ADB over Wi-Fi or USB) and `scrcpy` audio-only capture — works with the phone screen off and exposes a real PipeWire `Audio/Source/Virtual` microphone (`voxlink_mic`) usable in Discord, OBS, Chrome, REAPER, or voice dictation.
- **Git-aware dictation for coding agents**: Resolves the focused terminal window's PID (walking shells and `tmux` panes) to extract the current Git repo, branch, modified filenames, and `Cargo.toml` / `package.json` identifiers into a bounded (`<= 700` char) Whisper vocabulary prompt so technical terms are transcribed accurately.
- **Global `evdev`/`uinput` Push-to-Talk & Toggle hotkey engine**: Built-in low-level keyboard listener supporting **Hold** (with configurable `hold_threshold_ms` and short-tap/rollover pass-through so normal typing like `` ` `` or layout symbols still works), **Toggle**, or **Disabled** (compositor keybind-only) modes.
- **Fast hotkey loop (`<15 ms` IPC)**: A persistent local Unix-socket daemon (`$XDG_RUNTIME_DIR/voxlink/daemon.sock`) serializes `toggle`, `record-start`, `record-stop`, and `cancel` events with monotonic session IDs and cancellation tokens — no duplicate recorders, no stale paste into the wrong window.
- **Multi-backend & native offline STT**: Works offline out of the box with built-in **Parakeet Offline** (`parakeet-tdt-0.6b-v3-int8`, `~630 MiB` one-time download, 25 European languages, CPU-only, zero API key, TurboBias Git hotwords), or with **Groq** (`whisper-large-v3-turbo`), **OpenAI** (`gpt-4o-mini-transcribe`), or a self-hosted local **`whisper-server`** endpoint. Filters `no_speech_prob >= 0.85` silence and common RU/EN Whisper hallucinations.
- **Cross-compositor Wayland paste**: Detects the focused window on **Niri**, **Hyprland**, and **Sway**, copies via `wl-copy`, and pastes layout-independently with `Ctrl+Shift+V` in terminals or `Ctrl+V` in GUI apps (`wtype`, with optional `ydotool` fallback).
- **Lightweight native `egui` GUI + floating HUD**: Optional Vulkan/Wayland (`eframe`/`wgpu`) interface in shadcn-inspired Zinc Dark and Light themes with 6-language UI i18n (`EN`, `ES`, `DE`, `RU`, `FR`, `ZH` with lazy CJK font loading), dictation language presets (`EN`, `ES`, `DE`, `RU`, `FR`, `ZH`, `Auto`), live RMS waveform, Android QR + 6-digit pairing, searchable SQLite dictation history, and Settings.

## Architecture

```text
+-------------------+       ADB Wi-Fi/USB + scrcpy (audio-only, screen off)
|   Android Phone   | -------------------------------------------------------+
| (no app required) |                                                        v
+-------------------+                                       +--------------------------------+
                                                            | PipeWire Audio/Source/Virtual  |
+-------------------+   hotkey (voxlink toggle / cancel)    |          voxlink_mic           |
| Wayland Compositor| ---------------------------------+    +----------------+---------------+
| Niri/Hypr/Sway/DE |                                  |                     |
+---------+---------+                                  v                     v pw-record (16kHz)
          ^                                  +-----------------------------------------------+
          | wl-copy + wtype                  |            voxlink daemon (Unix IPC)          |
          | Ctrl+Shift+V / Ctrl+V            |  State: Idle | Connecting | Rec | Transcribe  |
          +--------------------------------- |  Git Context -> Parakeet / HTTP STT -> SQLite |
                                             +-----------------------+-----------------------+
                                                                     ^
                                                                     | live RMS + state events
                                                                     v
                                             +-----------------------------------------------+
                                             |   voxlink gui / voxlink gui --hud (egui)      |
                                             |   Dashboard | Pairing QR | History | Settings |
                                             +-----------------------------------------------+
```

## Runtime Dependencies

VoxLink builds into a single Rust binary and orchestrates standard Linux desktop tools:

- **Required for virtual mic**: `adb`, `scrcpy` (audio support), PipeWire (`pactl`, `pw-link`, `pw-dump`, `pw-record`)
- **Required for Wayland paste**: `wl-copy` (`wl-clipboard`) and `wtype` (or `ydotool`)
- **Optional**: `ffmpeg` (auto-compresses recordings `> 500 KB` to 32 kbps Opus before upload), `git` (for coding-context vocabulary extraction)
- **Build-time (Linux)**: Rust toolchain (`edition = 2024`), `pkg-config`, `libssl-dev` (`openssl-devel`), `fontconfig`, `libfontconfig1-dev`, `libwayland-dev`, `libxkbcommon-dev`

## Quick Start

### Prebuilt Releases (GitHub Releases)

Download native packages and verify `SHA256SUMS.txt` from `https://github.com/mqrkin/voxlink/releases`:

**Debian / Ubuntu / Mint (`.deb`):**

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
sudo apt install ./voxlink_*_amd64.deb
```

**Fedora / RHEL / openSUSE (`.rpm`):**

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
sudo dnf install ./voxlink-*.x86_64.rpm
```

**Arch Linux / CachyOS / Manjaro (`.pkg.tar.zst` or `packaging/aur/PKGBUILD`):**

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
sudo pacman -U ./voxlink-*-x86_64.pkg.tar.zst
```

**Any Linux distro (`.tar.gz` — full with offline Parakeet or slim `cloud-only`):**

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
tar -xzf voxlink-v0.1.1-x86_64-linux-gnu.tar.gz
install -Dm755 voxlink-v0.1.1-x86_64-linux-gnu/voxlink ~/.local/bin/voxlink
```

### Build from source

```bash
git clone https://github.com/mqrkin/voxlink.git
cd voxlink
cargo build --release
install -Dm755 target/release/voxlink ~/.local/bin/voxlink
```

Or install directly with Cargo:

```bash
cargo install --path .
```

For a slim cloud-only binary without `parakeet-rs` / ONNX Runtime:

```bash
cargo build --release --no-default-features
```

### Configure STT provider

Set an API key via environment variable or `~/.config/voxlink/config.toml` (auto-created with `0600` permissions):

```bash
export GROQ_API_KEY="your-key-here"
```

Example `~/.config/voxlink/config.toml`:

```toml
provider = "groq" # "groq" | "openai" | "local" | "parakeet"
api_key = ""      # optional if GROQ_API_KEY / OPENAI_API_KEY / VOXLINK_API_KEY is set
model = "whisper-large-v3-turbo"
# parakeet_model_dir = "/path/to/parakeet-tdt-0.6b-v3-int8" # optional override
language = "en"    # "en" | "es" | "de" | "ru" | "fr" | "zh" | "auto" (or any ISO-639-1 code)
ui_language = "en" # "en" | "es" | "de" | "ru" | "fr" | "zh"
custom_glossary = ["PipeWire", "Wayland", "voxlink"]
paste_mode = "auto" # "auto" | "terminal" | "gui" | "clipboard_only"
theme = "dark"      # "dark" | "light" | "system"
max_record_secs = 300
virtual_mic_name = "voxlink_mic"
history_max_entries = 500
hotkey_mode = "hold"         # "hold" | "toggle" | "disabled"
hotkey_key = "grave"         # "grave", "rightalt", "f8", "f9", "f10", "pause", "scrolllock", "insert", "capslock", or "KEY_*"
hold_threshold_ms = 220      # clamped to 80..=1000 ms
hotkey_tap_passthrough = true
```

In **Settings**, you can switch the GUI interface language live across 6 locales (`EN`, `ES`, `DE`, `RU`, `FR`, `ZH`; Simplified Chinese loads a system CJK font lazily on demand) and pick a dictation language preset (`EN`, `ES`, `DE`, `RU`, `FR`, `ZH`, or `Auto` for automatic detection).

### Start the daemon & GUI

```bash
# Run daemon in foreground (or install systemd/voxlink.service below)
voxlink daemon

# In another terminal, check status or open GUI
voxlink status
voxlink gui
voxlink gui --hud
```

### Optional `systemd --user` service

A template unit is provided at [`systemd/voxlink.service`](systemd/voxlink.service):

```bash
install -Dm644 systemd/voxlink.service ~/.config/systemd/user/voxlink.service
systemctl --user daemon-reload
systemctl --user enable --now voxlink.service
```

## Android Wireless Debugging Pairing

No Android app is needed. Enable **Developer options -> Wireless debugging** on Android 11+:

1. **QR Code pairing (recommended)**:
   - Open `voxlink gui` -> **Android Pairing** tab (or run `voxlink mic qr`).
   - On Android, tap **Wireless debugging -> Pair device with QR code** and scan the QR code.
2. **6-digit pairing code**:
   - On Android, tap **Wireless debugging -> Pair device with pairing code**.
   - Run:
     ```bash
     voxlink mic pair 192.168.1.42:37123 482910
     ```
3. **Start the virtual microphone**:
   ```bash
   voxlink mic start
   voxlink mic status
   ```
   USB debugging works out of the box too (`scrcpy` uses low-latency `raw` audio over USB and `opus` over Wi-Fi). If no phone is attached, VoxLink falls back cleanly to your default hardware PipeWire microphone for voice dictation.

## Global Hotkey (`evdev` / `uinput`)

By default, `voxlink daemon` runs a built-in global keyboard listener using Linux `evdev` and a virtual `/dev/uinput` keyboard so Push-to-Talk works identically across every Wayland compositor and X11 session:

- **Hold (Push-to-Talk, default)**: Hold `hotkey_key` (default `grave`, i.e. `` ` `` / `~` or your layout's grave key) for at least `hold_threshold_ms` (`220` ms, clamped to `80..=1000` ms) to record, and release to stop and transcribe. When `hotkey_tap_passthrough = true`, quick taps shorter than the threshold (or fast rollover chords with another key) are re-emitted cleanly so normal typing is unaffected.
- **Toggle**: Pressing `hotkey_key` toggles recording on and off without waiting for a hold threshold.
- **Disabled (Off)**: Set `hotkey_mode = "disabled"` (or run with `VOXLINK_NO_HOTKEY=1`) to skip `/dev/input` / `/dev/uinput` completely and rely solely on compositor keybinds calling `voxlink toggle` / `voxlink cancel`.

### Permissions for global `evdev` / `uinput` hotkeys

To allow `voxlink daemon` to read keyboard events and pass through short taps via `/dev/uinput`:

```bash
sudo usermod -aG input "$USER"
# Grant write access to /dev/uinput for the input group (udev rule), then re-login:
echo 'KERNEL=="uinput", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"' | sudo tee /etc/udev/rules.d/99-voxlink-uinput.rules
sudo udevadm control --reload-rules && sudo udevadm trigger /dev/uinput
```

If permissions are unavailable, the daemon stays up cleanly, surfaces the reason in `voxlink status` / Settings, and you can use compositor keybinds below with `hotkey_mode = "disabled"`.

## Compositor Keybinds

If you use `hotkey_mode = "disabled"` or want extra shortcuts alongside the global hotkey, bind `voxlink toggle` to start/stop dictation and `voxlink cancel` to abort recording or in-flight transcription.

### Niri (`~/.config/niri/config.kdl`)

```kdl
binds {
    Mod+V { spawn "voxlink" "toggle"; }
    Mod+Shift+V { spawn "voxlink" "cancel"; }
}
```

### Hyprland (`~/.config/hypr/hyprland.conf`)

```ini
bind = SUPER, V, exec, voxlink toggle
bind = SUPER SHIFT, V, exec, voxlink cancel
```

### Sway (`~/.config/sway/config`)

```text
bindsym $mod+v exec voxlink toggle
bindsym $mod+Shift+v exec voxlink cancel
```

### GNOME

Settings -> Keyboard -> Keyboard Shortcuts -> Custom Shortcuts:
- Name: `VoxLink Toggle`, Command: `voxlink toggle`, Shortcut: `Super+V`
- Name: `VoxLink Cancel`, Command: `voxlink cancel`, Shortcut: `Super+Shift+V`

### KDE Plasma

System Settings -> Shortcuts -> Add New -> Command or Script:
- `voxlink toggle` -> `Meta+V`
- `voxlink cancel` -> `Meta+Shift+V`

## STT Providers

| Provider | Config value | Default endpoint | Default model | API key env var |
| --- | --- | --- | --- | --- |
| Parakeet Offline | `parakeet` | Built-in CPU ONNX (offline) | `parakeet-tdt-0.6b-v3-int8` (`~630 MiB` download) | none (zero API key) |
| Groq | `groq` | `https://api.groq.com/openai/v1/audio/transcriptions` | `whisper-large-v3-turbo` | `GROQ_API_KEY` |
| OpenAI | `openai` | `https://api.openai.com/v1/audio/transcriptions` | `gpt-4o-mini-transcribe` | `OPENAI_API_KEY` |
| Local `whisper-server` | `local` | `http://127.0.0.1:8178/inference` | `whisper-1` | none (optional `VOXLINK_API_KEY`) |

`Parakeet Offline` covers 25 European languages (including `en`, `es`, `de`, `ru`, and `fr`; Chinese `zh` is not supported by Parakeet v3, so use `groq`, `openai`, or `local` for `zh`), boosts Git-context hotwords via TurboBias, downloads with SHA-256 verification (`voxlink model download` or Settings), and unloads automatically when switching to another provider.

`VOXLINK_API_KEY` overrides provider-specific environment variables and `config.toml`. Override `endpoint_url` in `config.toml` to target any OpenAI-compatible or `whisper.cpp` server.

## CLI Reference

```text
voxlink daemon                             Run persistent Unix-socket daemon
voxlink toggle                             Start/stop voice dictation recording
voxlink cancel                             Cancel active recording or transcription
voxlink status                             Show daemon, virtual mic, and ADB status
voxlink mic start|ensure [serial]          Start or ensure PipeWire virtual mic bridge
voxlink mic stop                           Stop managed virtual mic bridge
voxlink mic status                         Show PipeWire virtual mic, ADB, and fallback mic
voxlink mic pair <ip:port> <code>          Pair Android Wireless Debugging endpoint
voxlink mic qr                             Generate Android Wireless Debugging QR payload
voxlink gui [--hud] [--theme dark|light]   Launch native egui dashboard or floating HUD
voxlink gui --screenshot <dir>             Render headless offscreen PNGs (Dark/Light/HUD)
voxlink history list [-q query] [-l limit] Search or list SQLite dictation history
voxlink history delete <id> | clear        Delete one or all history entries
voxlink context                            Inspect Git context extracted for focused window
voxlink model status|download|delete       Inspect, download (SHA-256 verified), or remove Parakeet INT8 model
voxlink test-audio <path>                  Transcribe a local audio file for diagnostics
```

## Privacy & Security

- **Zero telemetry**: VoxLink makes zero background analytics or update requests. Audio is sent only to the STT endpoint you explicitly configure (or stays 100% offline with `provider = "parakeet"` or `provider = "local"`).
- **Strict secret permissions**: `~/.config/voxlink/` is created with mode `0700` and `config.toml` is written atomically with mode `0600`.
- **Zero argv or log leakage**: API keys are passed strictly via HTTP `Authorization: Bearer` headers, never on command lines (`/proc/<pid>/cmdline`), never stored in SQLite history, and redacted in `Debug` output and error messages.
- **Process isolation**: VoxLink manages only its own child `scrcpy` PID and its own PipeWire virtual mic (`voxlink_mic`); it never kills unrelated `scrcpy` sessions.

## Measured Footprint (Linux `x86_64`, Release Build, v0.1.1)

- Release binary (`strip = "symbols"`, `lto = "thin"`, default `parakeet` feature): **55.0 MiB** (`57,708,808` bytes; single binary including `eframe`/`wgpu`, statically linked ONNX Runtime, bundled SQLite, and `rustls`; zero `libGLX.so` and zero external `libonnxruntime.so`)
- Offline Parakeet CPU inference (`voxlink test-audio` on `1.43 s` 16 kHz English speech `Front_Center.wav`): **101 ms** (release build; **151 ms** debug build; model loads lazily on first Parakeet use and unloads when switching providers)
- Idle daemon resident memory (`VmRSS`, v0.1.0 baseline without Parakeet loaded): **11.4 MB** (`11,420 kB`)
- Local Unix-socket IPC round-trip (`status`, v0.1.0 baseline): **0.04 ms** raw socket median (**2.33 ms** full CLI invocation median over 7 runs)
- Automated test suite: **115 passed, 0 failed** with default features (unit, PipeWire virtual mic/audio, config/SQLite history, Git context, mock STT HTTP, Parakeet downloader/engine, compositor paste/daemon IPC, offscreen `wgpu` 6-locale GUI, and clean-room fresh-user CLI E2E), plus **10 passed, 0 failed** `--no-default-features` checks (`parakeet_model_tests` + `cli_e2e_tests`)

## License

MIT — see [LICENSE](LICENSE).

use voxlink::config::PasteMode;
use voxlink::inject::{
    CompositorKind, PasteShortcut, classify_paste_shortcut, inject_text, parse_hyprland_focused,
    parse_niri_focused, parse_sway_focused,
};

#[test]
fn parse_niri_focused_extracts_app_id_title_and_pid() {
    let raw = r#"{
        "id": 42,
        "title": "voxlink — zsh",
        "app_id": "foot-grid",
        "pid": 330523,
        "workspace_id": 2,
        "is_focused": true
    }"#;

    let win = parse_niri_focused(raw).expect("valid niri focused-window json");
    assert_eq!(win.app_id, "foot-grid");
    assert_eq!(win.title, "voxlink — zsh");
    assert_eq!(win.pid, Some(330523));
    assert_eq!(win.compositor, CompositorKind::Niri);

    assert!(parse_niri_focused("null").is_none());
    assert!(parse_niri_focused("{broken").is_none());
}

#[test]
fn parse_hyprland_focused_extracts_class_and_pid() {
    let raw = r#"{
        "address": "0x55a1",
        "class": "kitty",
        "title": "nvim src/main.rs",
        "pid": 88421
    }"#;

    let win = parse_hyprland_focused(raw).expect("valid hyprctl activewindow json");
    assert_eq!(win.app_id, "kitty");
    assert_eq!(win.title, "nvim src/main.rs");
    assert_eq!(win.pid, Some(88421));
    assert_eq!(win.compositor, CompositorKind::Hyprland);

    assert!(parse_hyprland_focused("{}").is_none());
    assert!(parse_hyprland_focused("not-json").is_none());
}

#[test]
fn parse_sway_focused_finds_nested_focused_node() {
    let raw = r#"{
        "id": 1,
        "name": "root",
        "focused": false,
        "nodes": [
            {
                "id": 2,
                "name": "DP-1",
                "focused": false,
                "nodes": [
                    {
                        "id": 3,
                        "name": "workspace 1",
                        "focused": false,
                        "nodes": [
                            {
                                "id": 10,
                                "name": "Firefox",
                                "app_id": "firefox",
                                "pid": 1111,
                                "focused": false,
                                "nodes": []
                            }
                        ],
                        "floating_nodes": [
                            {
                                "id": 11,
                                "name": "foot-popup — claude",
                                "app_id": "foot-popup",
                                "pid": 2222,
                                "focused": true,
                                "nodes": []
                            }
                        ]
                    }
                ]
            }
        ]
    }"#;

    let win = parse_sway_focused(raw).expect("valid sway tree json");
    assert_eq!(win.app_id, "foot-popup");
    assert_eq!(win.title, "foot-popup — claude");
    assert_eq!(win.pid, Some(2222));
    assert_eq!(win.compositor, CompositorKind::Sway);

    assert!(parse_sway_focused(r#"{"id":1,"focused":false,"nodes":[]}"#).is_none());
    assert!(parse_sway_focused("{bad json").is_none());
}

#[test]
fn classify_paste_shortcut_routes_terminals_gui_and_clipboard_only() {
    for term in [
        "foot",
        "foot-grid",
        "foot-popup",
        "kitty",
        "Alacritty",
        "com.mitchellh.ghostty",
        "org.wezfurlong.wezterm",
    ] {
        assert_eq!(
            classify_paste_shortcut(term, PasteMode::Auto),
            PasteShortcut::CtrlShiftV,
            "expected CtrlShiftV for terminal {term}"
        );
    }

    for gui in ["zen", "firefox", "code", ""] {
        assert_eq!(
            classify_paste_shortcut(gui, PasteMode::Auto),
            PasteShortcut::CtrlV,
            "expected CtrlV for GUI app '{gui}'"
        );
    }

    assert_eq!(
        classify_paste_shortcut("foot", PasteMode::ClipboardOnly),
        PasteShortcut::ClipboardOnly
    );
    assert_eq!(
        classify_paste_shortcut("firefox", PasteMode::ClipboardOnly),
        PasteShortcut::ClipboardOnly
    );
    assert_eq!(
        classify_paste_shortcut("firefox", PasteMode::Terminal),
        PasteShortcut::CtrlShiftV
    );
    assert_eq!(
        classify_paste_shortcut("foot", PasteMode::Gui),
        PasteShortcut::CtrlV
    );
}

#[test]
fn inject_text_empty_string_is_safe_noop() {
    inject_text("", PasteShortcut::CtrlShiftV).expect("empty text must be no-op");
    inject_text("", PasteShortcut::CtrlV).expect("empty text must be no-op");
    inject_text("", PasteShortcut::ClipboardOnly).expect("empty text must be no-op");
}

#[test]
fn inject_text_with_tools_verifies_clipboard_wtype_ydotool_fallback_and_errors() {
    use voxlink::inject::inject_text_with_tools;

    struct StubDir(PathBuf);
    impl Drop for StubDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let id = DAEMON_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("voxlink-inject-stubs-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create stub dir");
    let _guard = StubDir(dir.clone());

    let shell_quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    let write_stub = |name: &str, body: String| -> String {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod stub");
        path.display().to_string()
    };

    let clip_log = dir.join("clip.txt");
    let wtype_log = dir.join("wtype.args");
    let ydotool_log = dir.join("ydotool.args");

    let wl_copy_bin = write_stub("wl-copy", format!("cat > {}", shell_quote(&clip_log)));
    let wtype_bin = write_stub(
        "wtype",
        format!("printf '%s\\n' \"$@\" > {}", shell_quote(&wtype_log)),
    );
    let ydotool_bin = write_stub(
        "ydotool",
        format!("printf '%s\\n' \"$@\" > {}", shell_quote(&ydotool_log)),
    );

    let read_args = |path: &Path| -> Vec<String> {
        fs::read_to_string(path)
            .expect("read args log")
            .lines()
            .map(str::to_string)
            .collect()
    };

    let payload = "Привет 世界 café \"quoted\"";

    // 1. wl-copy missing -> VoxError::Inject mentioning "wl-copy"
    let err = inject_text_with_tools(
        payload,
        PasteShortcut::CtrlV,
        "voxlink-no-wl-copy",
        &wtype_bin,
        &ydotool_bin,
    )
    .expect_err("missing wl-copy must error");
    match err {
        VoxError::Inject(msg) => assert!(
            msg.contains("wl-copy"),
            "expected wl-copy error, got: {msg}"
        ),
        other => panic!("expected VoxError::Inject, got {other:?}"),
    }
    assert!(!wtype_log.exists());
    assert!(!ydotool_log.exists());

    // 2. ClipboardOnly writes exact UTF-8 and never invokes wtype or ydotool
    inject_text_with_tools(
        payload,
        PasteShortcut::ClipboardOnly,
        &wl_copy_bin,
        &wtype_bin,
        &ydotool_bin,
    )
    .expect("ClipboardOnly must succeed");
    assert_eq!(fs::read_to_string(&clip_log).expect("read clip"), payload);
    assert!(!wtype_log.exists());
    assert!(!ydotool_log.exists());

    // 3. wl-copy + wtype with CtrlShiftV and CtrlV
    let _ = fs::remove_file(&clip_log);
    inject_text_with_tools(
        payload,
        PasteShortcut::CtrlShiftV,
        &wl_copy_bin,
        &wtype_bin,
        &ydotool_bin,
    )
    .expect("wtype CtrlShiftV must succeed");
    assert_eq!(fs::read_to_string(&clip_log).expect("read clip"), payload);
    assert_eq!(
        read_args(&wtype_log),
        vec![
            "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl"
        ]
    );
    assert!(!ydotool_log.exists());

    let _ = fs::remove_file(&wtype_log);
    inject_text_with_tools(
        payload,
        PasteShortcut::CtrlV,
        &wl_copy_bin,
        &wtype_bin,
        &ydotool_bin,
    )
    .expect("wtype CtrlV must succeed");
    assert_eq!(
        read_args(&wtype_log),
        vec!["-M", "ctrl", "-k", "v", "-m", "ctrl"]
    );
    assert!(!ydotool_log.exists());

    // 4. wtype missing -> falls back to ydotool with exact keycodes
    let _ = fs::remove_file(&clip_log);
    inject_text_with_tools(
        payload,
        PasteShortcut::CtrlShiftV,
        &wl_copy_bin,
        "voxlink-no-wtype",
        &ydotool_bin,
    )
    .expect("ydotool CtrlShiftV fallback must succeed");
    assert_eq!(fs::read_to_string(&clip_log).expect("read clip"), payload);
    assert_eq!(
        read_args(&ydotool_log),
        vec!["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"]
    );

    let _ = fs::remove_file(&ydotool_log);
    inject_text_with_tools(
        payload,
        PasteShortcut::CtrlV,
        &wl_copy_bin,
        "voxlink-no-wtype",
        &ydotool_bin,
    )
    .expect("ydotool CtrlV fallback must succeed");
    assert_eq!(
        read_args(&ydotool_log),
        vec!["key", "29:1", "47:1", "47:0", "29:0"]
    );

    // 5. Neither wtype nor ydotool -> clipboard STILL gets payload, returns error
    let _ = fs::remove_file(&clip_log);
    let err = inject_text_with_tools(
        payload,
        PasteShortcut::CtrlShiftV,
        &wl_copy_bin,
        "voxlink-no-wtype",
        "voxlink-no-ydotool",
    )
    .expect_err("missing both wtype and ydotool must error");
    assert_eq!(fs::read_to_string(&clip_log).expect("read clip"), payload);
    match err {
        VoxError::Inject(msg) => assert!(
            msg.contains("neither wtype nor ydotool"),
            "expected missing paste tools error, got: {msg}"
        ),
        other => panic!("expected VoxError::Inject, got {other:?}"),
    }
}

#[test]
fn inject_text_auto_enter_sends_return_for_wtype_ydotool_and_skips_clipboard_only() {
    use voxlink::inject::inject_text_with_tools_and_options;

    struct StubDir(PathBuf);
    impl Drop for StubDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let id = DAEMON_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("voxlink-enter-stubs-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create stub dir");
    let _guard = StubDir(dir.clone());

    let shell_quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    let write_stub = |name: &str, body: String| -> String {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod stub");
        path.display().to_string()
    };

    let clip_log = dir.join("clip.txt");
    let wtype_log = dir.join("wtype.calls");
    let ydotool_log = dir.join("ydotool.calls");

    let wl_copy_bin = write_stub("wl-copy", format!("cat > {}", shell_quote(&clip_log)));
    let wtype_bin = write_stub(
        "wtype",
        format!("printf '%s\\n' \"$*\" >> {}", shell_quote(&wtype_log)),
    );
    let ydotool_bin = write_stub(
        "ydotool",
        format!("printf '%s\\n' \"$*\" >> {}", shell_quote(&ydotool_log)),
    );

    // 1. wtype + auto_enter=true -> pastes then sends Return
    inject_text_with_tools_and_options(
        "run cargo test",
        PasteShortcut::CtrlShiftV,
        true,
        &wl_copy_bin,
        &wtype_bin,
        &ydotool_bin,
    )
    .expect("wtype paste + auto_enter must succeed");
    let wtype_calls: Vec<String> = fs::read_to_string(&wtype_log)
        .expect("read wtype log")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        wtype_calls,
        vec!["-M ctrl -M shift -k v -m shift -m ctrl", "-k Return"]
    );
    assert!(!ydotool_log.exists());

    // 2. ydotool fallback + auto_enter=true -> pastes then sends KEY_ENTER (28)
    let _ = fs::remove_file(&wtype_log);
    inject_text_with_tools_and_options(
        "ship it",
        PasteShortcut::CtrlV,
        true,
        &wl_copy_bin,
        "voxlink-no-wtype",
        &ydotool_bin,
    )
    .expect("ydotool paste + auto_enter must succeed");
    let ydo_calls: Vec<String> = fs::read_to_string(&ydotool_log)
        .expect("read ydotool log")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(ydo_calls, vec!["key 29:1 47:1 47:0 29:0", "key 28:1 28:0"]);

    // 3. ClipboardOnly + auto_enter=true -> never sends Return
    let _ = fs::remove_file(&wtype_log);
    let _ = fs::remove_file(&ydotool_log);
    inject_text_with_tools_and_options(
        "clip only",
        PasteShortcut::ClipboardOnly,
        true,
        &wl_copy_bin,
        &wtype_bin,
        &ydotool_bin,
    )
    .expect("clipboard only with auto_enter must succeed");
    assert_eq!(
        fs::read_to_string(&clip_log).expect("read clip"),
        "clip only"
    );
    assert!(!wtype_log.exists());
    assert!(!ydotool_log.exists());
}

// --- Phase 2 Task 7: Daemon IPC, Concurrency-Race & CLI Tests ---

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use voxlink::audio::{RecordedClip, UploadAudio};
use voxlink::config::{Config, SttProvider};
use voxlink::daemon::{
    BoxFuture, DaemonBackend, DaemonOptions, DaemonStateKind, RecordingSession, run_daemon,
};
use voxlink::error::VoxError;
use voxlink::git_context::GitContext;
use voxlink::inject::FocusedWindow;
use voxlink::ipc::{DaemonEvent, EventSubscription, IpcRequest, IpcResponse, send_request};
use voxlink::mic::MicStatus;
use voxlink::parakeet::ModelStatus;
use voxlink::stt::{SttRequest, SttResult};

static DAEMON_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDaemonEnv {
    dir: PathBuf,
    socket_path: PathBuf,
    config_path: PathBuf,
    history_path: PathBuf,
}

impl TempDaemonEnv {
    fn new(prefix: &str) -> Self {
        let id = DAEMON_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "voxlink-daemon-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp daemon dir");
        let socket_path = dir.join("daemon.sock");
        let config_path = dir.join("config.toml");
        let history_path = dir.join("history.db");

        let cfg = Config {
            provider: SttProvider::Local,
            custom_glossary: vec!["PipeWire".into(), "voxlink".into()],
            ..Config::default()
        };
        cfg.save(&config_path).expect("save test config");

        Self {
            dir,
            socket_path,
            config_path,
            history_path,
        }
    }
}

impl Drop for TempDaemonEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[derive(Default)]
struct FakeBackendConfig {
    connect_delay: Duration,
    stt_delay: Duration,
    stt_text: String,
    start_rec_calls: AtomicUsize,
    paste_calls: AtomicUsize,
    rec_started_notify: Notify,
    stt_started_notify: Notify,
    focused_window: std::sync::Mutex<Option<FocusedWindow>>,
    pasted_shortcuts: std::sync::Mutex<Vec<PasteShortcut>>,
    recorded_wav_paths: std::sync::Mutex<Vec<PathBuf>>,
    stt_error: std::sync::Mutex<Option<String>>,
    dropped_as_silence: AtomicBool,
    inject_error: std::sync::Mutex<Option<String>>,
    stt_delay_override: std::sync::Mutex<Option<Duration>>,
    stt_text_override: std::sync::Mutex<Option<String>>,
    ignore_cancel_once: AtomicBool,
    download_delay: std::sync::Mutex<Duration>,
    download_calls: AtomicUsize,
    unload_calls: AtomicUsize,
    delete_calls: AtomicUsize,
    model_installed: AtomicBool,
    download_started_notify: Notify,
    probe_mic_alive_override: std::sync::Mutex<Option<bool>>,
    mic_active_override: std::sync::Mutex<Option<bool>>,
    ensure_mic_source_override: std::sync::Mutex<Option<String>>,
    ensure_mic_calls: AtomicUsize,
    ensure_mic_reconnect_on_call: AtomicBool,
    ensure_mic_no_mic: AtomicBool,
}

struct FakeBackend {
    state: Arc<FakeBackendConfig>,
}

impl FakeBackend {
    fn new(cfg: Arc<FakeBackendConfig>) -> Self {
        Self { state: cfg }
    }
}

impl DaemonBackend for FakeBackend {
    fn detect_focused_window(&self) -> FocusedWindow {
        if let Some(custom) = self.state.focused_window.lock().unwrap().clone() {
            return custom;
        }
        FocusedWindow {
            app_id: "foot-grid".to_string(),
            title: "voxlink".to_string(),
            pid: Some(std::process::id()),
            compositor: CompositorKind::Niri,
        }
    }

    fn extract_context(&self, _win: &FocusedWindow, glossary: &[String]) -> GitContext {
        GitContext {
            repo_root: Some(PathBuf::from("/tmp/fake-repo")),
            repo_name: Some("fake-repo".to_string()),
            branch: Some("main".to_string()),
            changed_files: vec!["src/daemon.rs".to_string()],
            symbols: vec!["voxlink".to_string()],
            prompt: glossary.join(", "),
        }
    }

    fn mic_status<'a>(
        &'a self,
        cfg: &'a Config,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = MicStatus> + Send + 'a>> {
        let source_name = cfg.virtual_mic_name.clone();
        let active = self
            .state
            .mic_active_override
            .lock()
            .unwrap()
            .unwrap_or(true);
        Box::pin(async move {
            MicStatus {
                active,
                source_name,
                device_serial: if active {
                    Some("fake-serial".to_string())
                } else {
                    None
                },
                device_model: if active {
                    Some("FakePhone".to_string())
                } else {
                    None
                },
                transport: None,
                scrcpy_pid: None,
                fallback_hardware_source: None,
            }
        })
    }

    fn probe_mic_alive<'a>(
        &'a self,
        _cfg: &'a Config,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<bool>> + Send + 'a>> {
        let val = *self.state.probe_mic_alive_override.lock().unwrap();
        Box::pin(async move { val })
    }

    fn ensure_mic_source<'a>(
        &'a self,
        cfg: &'a Config,
        cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, VoxError>> + Send + 'a>>
    {
        let delay = self.state.connect_delay;
        let source = self
            .state
            .ensure_mic_source_override
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| cfg.virtual_mic_name.clone());
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            state.ensure_mic_calls.fetch_add(1, Ordering::SeqCst);
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(VoxError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }
            if state.ensure_mic_no_mic.load(Ordering::SeqCst) {
                return Err(VoxError::NoMicrophone);
            }
            if state.ensure_mic_reconnect_on_call.load(Ordering::SeqCst) {
                *state.probe_mic_alive_override.lock().unwrap() = Some(true);
                *state.mic_active_override.lock().unwrap() = Some(true);
            }
            Ok(source)
        })
    }

    fn start_recording(
        &self,
        _source_name: &str,
        out_wav: PathBuf,
        _max_duration_secs: u64,
        rms_tx: Option<watch::Sender<f32>>,
    ) -> Result<RecordingSession, VoxError> {
        self.state.start_rec_calls.fetch_add(1, Ordering::SeqCst);
        self.state
            .recorded_wav_paths
            .lock()
            .unwrap()
            .push(out_wav.clone());
        fs::write(&out_wav, vec![0u8; 16_000])?;
        if let Some(tx) = rms_tx {
            tx.send_replace(0.25);
        }
        self.state.rec_started_notify.notify_waiters();

        let stop_token = CancellationToken::new();
        let cancel_token = CancellationToken::new();
        let s_tok = stop_token.clone();
        let c_tok = cancel_token.clone();
        let wav_clone = out_wav.clone();

        let handle = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = c_tok.cancelled() => {
                    let _ = fs::remove_file(&wav_clone);
                    Err(VoxError::Cancelled)
                }
                _ = s_tok.cancelled() => {
                    Ok(RecordedClip {
                        wav_path: wav_clone,
                        duration_ms: 420,
                        byte_len: 16_000,
                        peak_db: -12.0,
                    })
                }
            }
        });

        Ok(RecordingSession::from_parts(
            stop_token,
            cancel_token,
            handle,
            out_wav,
        ))
    }

    fn prepare_upload(
        &self,
        wav_path: &Path,
        _provider: SttProvider,
    ) -> Result<UploadAudio, VoxError> {
        Ok(UploadAudio {
            path: wav_path.to_path_buf(),
            mime: "audio/wav",
            cleanup_temp: false,
        })
    }

    fn transcribe<'a>(
        &'a self,
        _cfg: &'a Config,
        _req: SttRequest,
        cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<SttResult, VoxError>> + Send + 'a>>
    {
        let delay = self
            .state
            .stt_delay_override
            .lock()
            .unwrap()
            .unwrap_or(self.state.stt_delay);
        let text = self
            .state
            .stt_text_override
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self.state.stt_text.clone());
        let stt_error = self.state.stt_error.lock().unwrap().clone();
        let dropped_as_silence = self.state.dropped_as_silence.load(Ordering::SeqCst);
        let ignore_cancel = self.state.ignore_cancel_once.swap(false, Ordering::SeqCst);
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            state.stt_started_notify.notify_waiters();
            if !delay.is_zero() {
                if ignore_cancel {
                    tokio::time::sleep(delay).await;
                } else {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(VoxError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
            if !ignore_cancel && cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }
            if let Some(message) = stt_error {
                return Err(VoxError::SttHttp {
                    status: 429,
                    message,
                });
            }
            if dropped_as_silence {
                return Ok(SttResult {
                    text: String::new(),
                    latency_ms: 123,
                    dropped_as_silence: true,
                    provider_label: "local".to_string(),
                });
            }
            Ok(SttResult {
                text,
                latency_ms: 123,
                dropped_as_silence: false,
                provider_label: "local".to_string(),
            })
        })
    }

    fn inject_text(&self, _text: &str, shortcut: PasteShortcut) -> Result<(), VoxError> {
        if let Some(message) = self.state.inject_error.lock().unwrap().clone() {
            return Err(VoxError::Inject(message));
        }
        self.state.pasted_shortcuts.lock().unwrap().push(shortcut);
        self.state.paste_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn start_mic<'a>(
        &'a self,
        cfg: &'a Config,
        _target: Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<MicStatus, VoxError>> + Send + 'a>>
    {
        let source_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            Ok(MicStatus {
                active: true,
                source_name,
                device_serial: Some("fake-serial".to_string()),
                device_model: Some("FakePhone".to_string()),
                transport: None,
                scrcpy_pid: None,
                fallback_hardware_source: None,
            })
        })
    }

    fn stop_mic<'a>(
        &'a self,
        cfg: &'a Config,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<MicStatus, VoxError>> + Send + 'a>>
    {
        let source_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            Ok(MicStatus {
                active: false,
                source_name,
                device_serial: None,
                device_model: None,
                transport: None,
                scrcpy_pid: None,
                fallback_hardware_source: None,
            })
        })
    }

    fn model_status(&self, cfg: &Config) -> ModelStatus {
        let installed = self.state.model_installed.load(Ordering::SeqCst);
        let total_bytes = 1_000_000;
        ModelStatus {
            installed,
            model_dir: cfg.effective_parakeet_model_dir(),
            bytes_on_disk: if installed { total_bytes } else { 0 },
            total_bytes,
            downloading: false,
            downloaded_bytes: if installed { total_bytes } else { 0 },
            error: None,
        }
    }

    fn unload_model(&self) {
        self.state.unload_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn download_model<'a>(
        &'a self,
        cfg: &'a Config,
        cancel: CancellationToken,
        on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> BoxFuture<'a, Result<ModelStatus, VoxError>> {
        let state = Arc::clone(&self.state);
        let model_dir = cfg.effective_parakeet_model_dir();
        Box::pin(async move {
            state.download_calls.fetch_add(1, Ordering::SeqCst);
            state.download_started_notify.notify_waiters();
            let delay = *state.download_delay.lock().unwrap();
            let total_bytes = 1_000_000_u64;
            on_progress(250_000, total_bytes);
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(VoxError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }
            on_progress(total_bytes, total_bytes);
            state.model_installed.store(true, Ordering::SeqCst);
            Ok(ModelStatus {
                installed: true,
                model_dir,
                bytes_on_disk: total_bytes,
                total_bytes,
                downloading: false,
                downloaded_bytes: total_bytes,
                error: None,
            })
        })
    }

    fn delete_model(&self, _cfg: &Config) -> Result<u64, VoxError> {
        self.state.delete_calls.fetch_add(1, Ordering::SeqCst);
        let was_installed = self.state.model_installed.swap(false, Ordering::SeqCst);
        Ok(if was_installed { 1_000_000 } else { 0 })
    }
}

async fn wait_for_socket(path: &Path) {
    for _ in 0..100 {
        if path.exists()
            && send_request(path, IpcRequest::Status, Duration::from_millis(200))
                .await
                .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("daemon socket did not become ready at {}", path.display());
}

#[tokio::test]
async fn daemon_ipc_roundtrip_latency_context_and_history() {
    let env = TempDaemonEnv::new("roundtrip");
    let fake_cfg = Arc::new(FakeBackendConfig {
        stt_text: "тест истории".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let sock_mode = fs::metadata(&env.socket_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon socket must be 0o600");

    // 1. Status round-trip < 25ms
    let t0 = Instant::now();
    let status_resp = send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("status ipc");
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(25),
        "Status IPC round-trip too slow: {elapsed:?}"
    );
    match status_resp {
        IpcResponse::Status(st) => assert_eq!(st.state, DaemonStateKind::Idle),
        other => panic!("expected Status response, got {other:?}"),
    }

    // 2. GetContext round-trip
    let ctx_resp = send_request(
        &env.socket_path,
        IpcRequest::GetContext,
        Duration::from_secs(1),
    )
    .await
    .expect("context ipc");
    match ctx_resp {
        IpcResponse::Context(ctx) => {
            assert_eq!(ctx.repo_name.as_deref(), Some("fake-repo"));
            assert!(ctx.prompt.contains("PipeWire"));
        }
        other => panic!("expected Context response, got {other:?}"),
    }

    // 3. Complete one dictation -> verify ListHistory & ClearHistory
    let rec_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec_notified);
    rec_notified.as_mut().enable();
    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle start");
    tokio::time::timeout(Duration::from_secs(2), rec_notified)
        .await
        .expect("recording started");
    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle stop");

    // Wait for completion back to Idle
    for _ in 0..50 {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Idle
            && st.last_text.as_deref() == Some("тест истории")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 1);

    let list_resp = send_request(
        &env.socket_path,
        IpcRequest::ListHistory {
            query: None,
            limit: 10,
        },
        Duration::from_secs(1),
    )
    .await
    .expect("list history");
    match list_resp {
        IpcResponse::History(items) => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].text, "тест истории");
        }
        other => panic!("expected History response, got {other:?}"),
    }

    let clear_resp = send_request(
        &env.socket_path,
        IpcRequest::ClearHistory,
        Duration::from_secs(1),
    )
    .await
    .expect("clear history");
    assert!(matches!(clear_resp, IpcResponse::Ok { .. }));

    let after_clear = send_request(
        &env.socket_path,
        IpcRequest::ListHistory {
            query: None,
            limit: 10,
        },
        Duration::from_secs(1),
    )
    .await
    .expect("list after clear");
    match after_clear {
        IpcResponse::History(items) => assert!(items.is_empty()),
        other => panic!("expected empty History, got {other:?}"),
    }

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
    assert!(
        !env.socket_path.exists(),
        "daemon must unlink socket on shutdown"
    );
}

#[tokio::test]
async fn daemon_cleans_stale_socket_and_rejects_active_socket() {
    let env = TempDaemonEnv::new("stale-sock");

    // Create a dead/stale unix socket file (bind and drop listener without unlinking)
    {
        let _dead = std::os::unix::net::UnixListener::bind(&env.socket_path).expect("bind dead");
    }
    assert!(env.socket_path.exists());

    let fake_cfg = Arc::new(FakeBackendConfig::default());
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let sock_mode = fs::metadata(&env.socket_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon socket must be 0o600");

    // Starting a second daemon on the active socket must fail cleanly with VoxError::Ipc
    let dup_opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };
    let dup_err = run_daemon(dup_opts, CancellationToken::new())
        .await
        .expect_err("active socket must reject second daemon");
    assert!(
        matches!(dup_err, VoxError::Ipc(_)),
        "expected VoxError::Ipc, got {dup_err:?}"
    );

    shutdown.cancel();
    task.await.expect("join").expect("clean exit");
}

#[tokio::test]
async fn daemon_rapid_double_tap_toggle_spawns_at_most_one_recorder_and_ignores_toggle_while_transcribing()
 {
    let env = TempDaemonEnv::new("double-tap");
    let fake_cfg = Arc::new(FakeBackendConfig {
        connect_delay: Duration::from_millis(120),
        stt_delay: Duration::from_millis(300),
        stt_text: "single session".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let sock_mode = fs::metadata(&env.socket_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon socket must be 0o600");

    // Fire two simultaneous Toggle requests while Idle
    let (r1, r2) = tokio::join!(
        send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1)),
        send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1)),
    );
    let st1 = match r1.expect("toggle 1") {
        IpcResponse::Status(s) => s,
        other => panic!("unexpected r1: {other:?}"),
    };
    let st2 = match r2.expect("toggle 2") {
        IpcResponse::Status(s) => s,
        other => panic!("unexpected r2: {other:?}"),
    };
    assert_eq!(st1.session_id, st2.session_id);
    assert_eq!(st1.state, DaemonStateKind::Connecting);
    assert_eq!(st2.state, DaemonStateKind::Connecting);

    tokio::time::timeout(
        Duration::from_secs(2),
        fake_cfg.rec_started_notify.notified(),
    )
    .await
    .expect("single recording started");
    assert_eq!(
        fake_cfg.start_rec_calls.load(Ordering::SeqCst),
        1,
        "rapid double-tap must spawn at most 1 recorder"
    );

    // Toggle to stop recording -> Transcribing
    let stop_resp = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle stop");
    match stop_resp {
        IpcResponse::Status(s) => assert_eq!(s.state, DaemonStateKind::Transcribing),
        other => panic!("expected Transcribing, got {other:?}"),
    }

    tokio::time::timeout(
        Duration::from_secs(2),
        fake_cfg.stt_started_notify.notified(),
    )
    .await
    .expect("stt started");

    // Toggle while Transcribing must be a non-destructive no-op returning Transcribing
    let noop_resp = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle during transcribing");
    match noop_resp {
        IpcResponse::Status(s) => assert_eq!(s.state, DaemonStateKind::Transcribing),
        other => panic!("expected Transcribing no-op, got {other:?}"),
    }
    assert_eq!(fake_cfg.start_rec_calls.load(Ordering::SeqCst), 1);

    // Wait for finish -> paste called exactly once
    for _ in 0..50 {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Idle
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 1);

    shutdown.cancel();
    task.await.expect("join").expect("clean exit");
}

#[tokio::test]
async fn daemon_cancel_during_connecting_and_transcribing_aborts_immediately_and_never_pastes() {
    let env = TempDaemonEnv::new("cancel-race");
    let fake_cfg = Arc::new(FakeBackendConfig {
        connect_delay: Duration::from_secs(5),
        stt_delay: Duration::from_secs(5),
        stt_text: "must never be pasted".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let sock_mode = fs::metadata(&env.socket_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon socket must be 0o600");

    // 1. Cancel during long Connecting phase must return immediately (<200ms)
    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("start connecting");
    let t0 = Instant::now();
    let cancel_resp = send_request(&env.socket_path, IpcRequest::Cancel, Duration::from_secs(1))
        .await
        .expect("cancel connecting");
    assert!(
        t0.elapsed() < Duration::from_millis(200),
        "Cancel blocked by held mutex during Connecting!"
    );
    match cancel_resp {
        IpcResponse::Status(s) => assert_eq!(s.state, DaemonStateKind::Idle),
        other => panic!("expected Idle after cancel, got {other:?}"),
    }
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 0);

    // 2. Test Cancel during long Transcribing phase (zero connect delay, 5s STT delay)
    shutdown.cancel();
    task.await.expect("join 1").expect("exit 1");

    let env2 = TempDaemonEnv::new("cancel-stt");
    let fake_cfg2 = Arc::new(FakeBackendConfig {
        connect_delay: Duration::ZERO,
        stt_delay: Duration::from_secs(5),
        stt_text: "stale text must never paste".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown2 = CancellationToken::new();
    let opts2 = DaemonOptions {
        socket_path: env2.socket_path.clone(),
        config_path: env2.config_path.clone(),
        history_path: env2.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg2)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };
    let task2 = tokio::spawn(run_daemon(opts2, shutdown2.clone()));
    wait_for_socket(&env2.socket_path).await;

    // 2. Test Cancel during Recording phase
    let rec_notified = fake_cfg2.rec_started_notify.notified();
    tokio::pin!(rec_notified);
    rec_notified.as_mut().enable();
    let _ = send_request(
        &env2.socket_path,
        IpcRequest::Toggle,
        Duration::from_secs(1),
    )
    .await
    .expect("toggle start rec cancel");
    tokio::time::timeout(Duration::from_secs(2), rec_notified)
        .await
        .expect("rec started for recording-cancel");
    let cancel_rec = send_request(
        &env2.socket_path,
        IpcRequest::Cancel,
        Duration::from_secs(1),
    )
    .await
    .expect("cancel during recording");
    match cancel_rec {
        IpcResponse::Status(s) => assert_eq!(s.state, DaemonStateKind::Idle),
        other => panic!("expected Idle after recording cancel, got {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(fake_cfg2.paste_calls.load(Ordering::SeqCst), 0);

    // 3. Test Cancel during long Transcribing phase (zero connect delay, 5s STT delay)
    let rec_notified2 = fake_cfg2.rec_started_notify.notified();
    tokio::pin!(rec_notified2);
    rec_notified2.as_mut().enable();
    let _ = send_request(
        &env2.socket_path,
        IpcRequest::Toggle,
        Duration::from_secs(1),
    )
    .await
    .expect("toggle start");
    tokio::time::timeout(Duration::from_secs(2), rec_notified2)
        .await
        .expect("rec started");
    let _ = send_request(
        &env2.socket_path,
        IpcRequest::Toggle,
        Duration::from_secs(1),
    )
    .await
    .expect("toggle stop");
    tokio::time::timeout(
        Duration::from_secs(2),
        fake_cfg2.stt_started_notify.notified(),
    )
    .await
    .expect("stt started");

    let t1 = Instant::now();
    let cancel_stt = send_request(
        &env2.socket_path,
        IpcRequest::Cancel,
        Duration::from_secs(1),
    )
    .await
    .expect("cancel during stt");
    assert!(
        t1.elapsed() < Duration::from_millis(200),
        "Cancel blocked during Transcribing!"
    );
    match cancel_stt {
        IpcResponse::Status(s) => assert_eq!(s.state, DaemonStateKind::Idle),
        other => panic!("expected Idle after stt cancel, got {other:?}"),
    }

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        fake_cfg2.paste_calls.load(Ordering::SeqCst),
        0,
        "cancelled session must NEVER invoke paste"
    );

    // Ensure no leftover .wav files inside temp daemon dir
    let leftover_wavs: Vec<_> = fs::read_dir(&env2.dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "wav"))
        .collect();
    assert!(
        leftover_wavs.is_empty(),
        "leftover wav files after cancel: {leftover_wavs:?}"
    );

    shutdown2.cancel();
    task2.await.expect("join 2").expect("exit 2");
}

#[tokio::test]
async fn daemon_subscribe_delivers_state_changes_and_survives_subscriber_disconnect() {
    let env = TempDaemonEnv::new("subscribe");
    let fake_cfg = Arc::new(FakeBackendConfig {
        stt_text: "stream ok".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let sock_mode = fs::metadata(&env.socket_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon socket must be 0o600");

    let stream = UnixStream::connect(&env.socket_path)
        .await
        .expect("connect subscriber");
    let (read_half, mut write_half) = stream.into_split();
    let sub_line = format!(
        "{}\n",
        serde_json::to_string(&IpcRequest::Subscribe).unwrap()
    );
    write_half.write_all(sub_line.as_bytes()).await.unwrap();
    write_half.flush().await.unwrap();

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    // Initial StateChanged(Idle) delivered immediately
    tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line))
        .await
        .expect("initial event timeout")
        .expect("read initial event");
    let ev0: DaemonEvent = serde_json::from_str(line.trim()).expect("parse initial event");
    assert!(matches!(
        ev0,
        DaemonEvent::StateChanged(ref st) if st.state == DaemonStateKind::Idle
    ));

    // Trigger Toggle and verify subscriber receives Connecting/Recording StateChanged
    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle");

    let mut saw_non_idle = false;
    for _ in 0..8 {
        line.clear();
        if tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line))
            .await
            .is_ok()
            && let Ok(DaemonEvent::StateChanged(st)) =
                serde_json::from_str::<DaemonEvent>(line.trim())
            && st.state != DaemonStateKind::Idle
        {
            saw_non_idle = true;
            break;
        }
    }
    assert!(saw_non_idle, "subscriber must receive StateChanged events");

    // Abruptly drop subscriber and verify daemon stays healthy
    drop(reader);
    drop(write_half);

    let _ = send_request(&env.socket_path, IpcRequest::Cancel, Duration::from_secs(1))
        .await
        .expect("daemon stays healthy after subscriber disconnect");

    shutdown.cancel();
    task.await.expect("join").expect("clean exit");
}

#[test]
fn cli_context_offline_status_and_mic_status_exit_zero_without_daemon() {
    let bin = env!("CARGO_BIN_EXE_voxlink");
    let tmp = TempDaemonEnv::new("cli-offline");
    let absent_sock = tmp.dir.join("absent.sock");

    // 1. voxlink context
    let ctx_out = StdCommand::new(bin)
        .arg("context")
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink context");
    assert!(
        ctx_out.status.success(),
        "voxlink context failed: {}",
        String::from_utf8_lossy(&ctx_out.stderr)
    );
    let ctx_stdout = String::from_utf8_lossy(&ctx_out.stdout);
    assert!(
        ctx_stdout.contains("Prompt:") || ctx_stdout.contains("Repo:"),
        "unexpected context output: {ctx_stdout}"
    );

    // 2. voxlink status (daemon offline -> exit 0)
    let st_out = StdCommand::new(bin)
        .arg("status")
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink status");
    assert!(
        st_out.status.success(),
        "offline voxlink status failed: {}",
        String::from_utf8_lossy(&st_out.stderr)
    );
    let st_stdout = String::from_utf8_lossy(&st_out.stdout);
    assert!(
        st_stdout.to_ascii_lowercase().contains("offline"),
        "expected offline daemon status output, got: {st_stdout}"
    );

    // 3. voxlink mic status (daemon offline -> exit 0)
    let mic_out = StdCommand::new(bin)
        .args(["mic", "status"])
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink mic status");
    assert!(
        mic_out.status.success(),
        "offline voxlink mic status failed: {}",
        String::from_utf8_lossy(&mic_out.stderr)
    );
    let mic_stdout = String::from_utf8_lossy(&mic_out.stdout);
    assert!(
        mic_stdout.contains("Virtual mic:"),
        "unexpected mic status output: {mic_stdout}"
    );

    // 4. Positive & negative CLI probes for `voxlink model` and `voxlink test-audio` (Parakeet)
    let xdg_cfg = tmp.dir.join("xdg-cfg");
    let xdg_data = tmp.dir.join("xdg-data");
    fs::create_dir_all(xdg_cfg.join("voxlink")).expect("create xdg cfg dir");
    fs::create_dir_all(&xdg_data).expect("create xdg data dir");
    Config {
        provider: SttProvider::Parakeet,
        ..Config::default()
    }
    .save(&xdg_cfg.join("voxlink").join("config.toml"))
    .expect("save parakeet cli probe config");

    let ms_out = StdCommand::new(bin)
        .args(["model", "status"])
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink model status");
    assert!(
        ms_out.status.success(),
        "offline voxlink model status failed: {}",
        String::from_utf8_lossy(&ms_out.stderr)
    );
    let ms_stdout = String::from_utf8_lossy(&ms_out.stdout);
    assert!(ms_stdout.contains("Model: parakeet-tdt-0.6b-v3-int8"));
    assert!(ms_stdout.contains("Installed: no"));

    let md_out = StdCommand::new(bin)
        .args(["model", "delete"])
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink model delete");
    assert!(
        md_out.status.success(),
        "offline voxlink model delete failed: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md_stdout = String::from_utf8_lossy(&md_out.stdout);
    assert!(md_stdout.contains("0 bytes freed"));

    let bad_model = StdCommand::new(bin)
        .args(["model", "invalid-action"])
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink model invalid-action");
    assert!(
        !bad_model.status.success(),
        "invalid model subcommand must fail"
    );

    // Minimal valid 1-second 16kHz mono PCM16 WAV (32,000 bytes payload)
    let wav_path = tmp.dir.join("probe.wav");
    let mut wav = Vec::with_capacity(44 + 32_000);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + 32_000).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.resize(44 + 32_000, 0);
    fs::write(&wav_path, &wav).expect("write probe wav");

    let ta_out = StdCommand::new(bin)
        .args(["test-audio", wav_path.to_str().unwrap()])
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("VOXLINK_SOCKET", &absent_sock)
        .env("VOXLINK_NO_NOTIFY", "1")
        .output()
        .expect("run voxlink test-audio");
    assert!(
        !ta_out.status.success(),
        "test-audio with missing parakeet model must exit non-zero"
    );
    let ta_stderr = String::from_utf8_lossy(&ta_out.stderr);
    if cfg!(feature = "parakeet") {
        assert!(
            ta_stderr.contains("Parakeet offline model is not downloaded yet"),
            "unexpected test-audio stderr: {ta_stderr}"
        );
    } else {
        assert!(
            ta_stderr.contains("without the 'parakeet' feature"),
            "unexpected no-default-features test-audio stderr: {ta_stderr}"
        );
    }
}

#[tokio::test]
async fn daemon_paste_uses_post_recording_focused_window_and_falls_back_when_unknown() {
    let env = TempDaemonEnv::new("post-rec-focus");
    let fake_cfg = Arc::new(FakeBackendConfig {
        stt_text: "switched window text".to_string(),
        ..FakeBackendConfig::default()
    });
    // Start recording in terminal (foot-grid -> CtrlShiftV)
    *fake_cfg.focused_window.lock().unwrap() = Some(FocusedWindow {
        app_id: "foot-grid".to_string(),
        title: "voxlink".to_string(),
        pid: Some(std::process::id()),
        compositor: CompositorKind::Niri,
    });

    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    // Session 1: Start in terminal, switch to firefox while recording -> must paste with CtrlV
    let rec1_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec1_notified);
    rec1_notified.as_mut().enable();
    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle start 1");
    tokio::time::timeout(Duration::from_secs(2), rec1_notified)
        .await
        .expect("recording 1 started");

    *fake_cfg.focused_window.lock().unwrap() = Some(FocusedWindow {
        app_id: "firefox".to_string(),
        title: "Docs".to_string(),
        pid: Some(std::process::id()),
        compositor: CompositorKind::Niri,
    });

    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle stop 1");

    for _ in 0..50 {
        if fake_cfg.paste_calls.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *fake_cfg.pasted_shortcuts.lock().unwrap(),
        vec![PasteShortcut::CtrlV],
        "switching from terminal to firefox before paste must use CtrlV"
    );

    // Wait for Idle before starting Session 2
    for _ in 0..50 {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Idle
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Session 2: Start in terminal (foot-grid), then post-recording query returns Unknown ->
    // must fall back to initial focused window (foot-grid -> CtrlShiftV)
    *fake_cfg.focused_window.lock().unwrap() = Some(FocusedWindow {
        app_id: "foot-grid".to_string(),
        title: "voxlink".to_string(),
        pid: Some(std::process::id()),
        compositor: CompositorKind::Niri,
    });

    let rec2_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec2_notified);
    rec2_notified.as_mut().enable();
    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle start 2");
    tokio::time::timeout(Duration::from_secs(2), rec2_notified)
        .await
        .expect("recording 2 started");
    // Give the parallel background context capture a moment to observe the initial window.
    tokio::time::sleep(Duration::from_millis(20)).await;

    *fake_cfg.focused_window.lock().unwrap() = Some(FocusedWindow::default());

    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle stop 2");

    for _ in 0..50 {
        if fake_cfg.paste_calls.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *fake_cfg.pasted_shortcuts.lock().unwrap(),
        vec![PasteShortcut::CtrlV, PasteShortcut::CtrlShiftV],
        "unknown post-recording window must fall back to initial terminal window (CtrlShiftV)"
    );

    shutdown.cancel();
    task.await.expect("join").expect("clean exit");
}

struct SocketCleanupGuard(PathBuf);

impl Drop for SocketCleanupGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn daemon_socket_directly_in_tmp_keeps_socket_0600_and_uses_private_0700_work_dir() {
    let env = TempDaemonEnv::new("tmp-direct");
    let tmp_socket = PathBuf::from(format!(
        "/tmp/voxlink-tmp-sock-test-{}.sock",
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp_socket);
    let _cleanup = SocketCleanupGuard(tmp_socket.clone());

    let tmp_mode_before = fs::metadata("/tmp")
        .expect("/tmp metadata")
        .permissions()
        .mode()
        & 0o7777;

    let fake_cfg = Arc::new(FakeBackendConfig {
        stt_text: "tmp socket ok".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: tmp_socket.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&tmp_socket).await;

    let sock_mode = fs::metadata(&tmp_socket)
        .expect("tmp socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "socket directly in /tmp must be 0o600");

    let tmp_mode_after = fs::metadata("/tmp")
        .expect("/tmp metadata after start")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(
        tmp_mode_after, tmp_mode_before,
        "daemon must never chmod /tmp"
    );

    let status_resp = send_request(&tmp_socket, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("status ipc over /tmp socket");
    match status_resp {
        IpcResponse::Status(st) => assert_eq!(st.state, DaemonStateKind::Idle),
        other => panic!("expected Status response, got {other:?}"),
    }

    // Trigger recording to verify temp WAV lands in a dedicated 0700 euid-owned work_dir, not /tmp
    let rec_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec_notified);
    rec_notified.as_mut().enable();
    let _ = send_request(&tmp_socket, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle start");
    tokio::time::timeout(Duration::from_secs(2), rec_notified)
        .await
        .expect("recording started");
    let _ = send_request(&tmp_socket, IpcRequest::Cancel, Duration::from_secs(1))
        .await
        .expect("cancel recording");

    let recorded = fake_cfg.recorded_wav_paths.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "expected one recorded wav path");
    let work_dir = recorded[0].parent().expect("wav parent dir");
    assert_ne!(
        work_dir,
        Path::new("/tmp"),
        "temp WAV must never be placed directly inside shared /tmp"
    );
    let work_meta = fs::symlink_metadata(work_dir).expect("work_dir metadata");
    assert!(
        work_meta.file_type().is_dir(),
        "private work_dir must be a real directory"
    );
    assert_eq!(
        work_meta.uid(),
        unsafe { libc::geteuid() },
        "private work_dir must be owned by current euid"
    );
    assert_eq!(
        work_meta.mode() & 0o777,
        0o700,
        "private work_dir must have 0o700 permissions"
    );

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
    assert!(
        !tmp_socket.exists(),
        "daemon must unlink /tmp socket on shutdown"
    );
}

#[tokio::test]
async fn daemon_record_start_stop_and_reload_hotkey_config() {
    use voxlink::config::HotkeyMode;

    let env = TempDaemonEnv::new("rec-start-stop");
    let fake_cfg = Arc::new(FakeBackendConfig {
        connect_delay: Duration::from_millis(120),
        stt_delay: Duration::from_millis(10),
        stt_text: "hold dictation works".to_string(),
        ..FakeBackendConfig::default()
    });
    let backend: Arc<dyn DaemonBackend> = Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)));

    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(backend),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };
    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    // 1. RecordStart -> released during Connecting -> RecordStop cleanly cancels back to Idle with 0 pastes.
    let resp = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("record start");
    match resp {
        IpcResponse::Status(st) => assert_eq!(st.state, DaemonStateKind::Connecting),
        other => panic!("expected Connecting, got {other:?}"),
    }
    let resp_stop = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("record stop during connecting");
    match resp_stop {
        IpcResponse::Status(st) => assert_eq!(st.state, DaemonStateKind::Idle),
        other => panic!("expected Idle after stop during connecting, got {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        fake_cfg.paste_calls.load(Ordering::SeqCst),
        0,
        "early RecordStop during Connecting must never paste"
    );

    // 2. RecordStart -> wait until Recording -> RecordStop transcribes and pastes cleanly.
    let rec_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec_notified);
    rec_notified.as_mut().enable();
    let _ = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("record start 2");
    tokio::time::timeout(Duration::from_secs(2), rec_notified)
        .await
        .expect("recording entered");

    let stop2 = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("record stop 2");
    match stop2 {
        IpcResponse::Status(st) => assert_eq!(st.state, DaemonStateKind::Transcribing),
        other => panic!("expected Transcribing, got {other:?}"),
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if fake_cfg.paste_calls.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 1);

    // 3. ReloadConfig hot-updates daemon status.hotkey fields.
    let mut updated_cfg = Config::load(&env.config_path).expect("load cfg");
    updated_cfg.hotkey_mode = HotkeyMode::Toggle;
    updated_cfg.hotkey_key = "f9".to_string();
    updated_cfg.hold_threshold_ms = 300;
    updated_cfg.hotkey_tap_passthrough = false;
    updated_cfg.save(&env.config_path).expect("save cfg");

    let reloaded = send_request(
        &env.socket_path,
        IpcRequest::ReloadConfig,
        Duration::from_secs(1),
    )
    .await
    .expect("reload config");
    match reloaded {
        IpcResponse::Status(st) => {
            assert_eq!(st.hotkey.mode, HotkeyMode::Toggle);
            assert_eq!(st.hotkey.key, "f9");
            assert_eq!(st.hotkey.hold_threshold_ms, 300);
            assert!(!st.hotkey.tap_passthrough);
        }
        other => panic!("expected Status on ReloadConfig, got {other:?}"),
    }

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

async fn wait_for_idle_status(socket_path: &Path) -> voxlink::daemon::DaemonStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(IpcResponse::Status(st)) =
            send_request(socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Idle
        {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("daemon did not return to Idle within timeout");
}

async fn wait_for_all_wavs_removed(fake_cfg: &FakeBackendConfig) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        let remaining: Vec<PathBuf> = fake_cfg
            .recorded_wav_paths
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.exists())
            .cloned()
            .collect();
        if remaining.is_empty() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "leaked temp wav files: {remaining:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn daemon_record_start_stop_edge_races_and_stale_session_isolation() {
    let env = TempDaemonEnv::new("edge-races");
    let fake_cfg = Arc::new(FakeBackendConfig {
        connect_delay: Duration::ZERO,
        stt_delay: Duration::from_millis(20),
        stt_text: "default".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    // 1. RecordStop while Idle is a safe noop returning Idle with session_id == 0.
    let stop_idle = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("record stop while idle");
    match stop_idle {
        IpcResponse::Status(st) => {
            assert_eq!(st.state, DaemonStateKind::Idle);
            assert_eq!(st.session_id, 0);
        }
        other => panic!("expected Idle Status on RecordStop while idle, got {other:?}"),
    }

    // 2. Double RecordStart while Recording spawns at most 1 recorder.
    let rec1_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec1_notified);
    rec1_notified.as_mut().enable();

    let start1 = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("record start 1");
    let first_session_id = match start1 {
        IpcResponse::Status(st) => st.session_id,
        other => panic!("expected Status on RecordStart 1, got {other:?}"),
    };
    tokio::time::timeout(Duration::from_secs(2), rec1_notified)
        .await
        .expect("recording 1 started");

    // Wait until state visibly transitions to Recording.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Recording
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "daemon never reached Recording"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let dup_start = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("duplicate record start while recording");
    match dup_start {
        IpcResponse::Status(st) => {
            assert_eq!(st.state, DaemonStateKind::Recording);
            assert_eq!(st.session_id, first_session_id);
        }
        other => panic!("expected Recording Status on dup RecordStart, got {other:?}"),
    }
    assert_eq!(
        fake_cfg.start_rec_calls.load(Ordering::SeqCst),
        1,
        "double RecordStart while Recording must spawn at most 1 recorder"
    );

    // 3. Enter Transcribing with slow un-cancellable stale STT, verify RecordStart is ignored,
    // then Cancel and run a fresh session that completes before the stale STT returns.
    fake_cfg.ignore_cancel_once.store(true, Ordering::SeqCst);
    *fake_cfg.stt_delay_override.lock().unwrap() = Some(Duration::from_millis(300));
    *fake_cfg.stt_text_override.lock().unwrap() = Some("STALE_SESSION".to_string());

    let stt1_notified = fake_cfg.stt_started_notify.notified();
    tokio::pin!(stt1_notified);
    stt1_notified.as_mut().enable();

    let stop1 = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("record stop 1");
    match stop1 {
        IpcResponse::Status(st) => {
            assert_eq!(st.state, DaemonStateKind::Transcribing);
            assert_eq!(st.session_id, first_session_id);
        }
        other => panic!("expected Transcribing on RecordStop 1, got {other:?}"),
    }
    tokio::time::timeout(Duration::from_secs(2), stt1_notified)
        .await
        .expect("stale stt started");

    // RecordStart while Transcribing must be ignored (session_id unchanged).
    let start_during_stt = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("record start while transcribing");
    match start_during_stt {
        IpcResponse::Status(st) => {
            assert_eq!(st.state, DaemonStateKind::Transcribing);
            assert_eq!(st.session_id, first_session_id);
        }
        other => panic!("expected Transcribing Status, got {other:?}"),
    }
    assert_eq!(fake_cfg.start_rec_calls.load(Ordering::SeqCst), 1);

    // Cancel stale session, switch overrides to fresh fast session, and run a new dictation.
    let cancelled = send_request(&env.socket_path, IpcRequest::Cancel, Duration::from_secs(1))
        .await
        .expect("cancel stale session");
    match cancelled {
        IpcResponse::Status(st) => {
            assert_eq!(st.state, DaemonStateKind::Idle);
            assert!(st.session_id > first_session_id);
        }
        other => panic!("expected Idle on Cancel, got {other:?}"),
    }

    *fake_cfg.stt_delay_override.lock().unwrap() = Some(Duration::from_millis(10));
    *fake_cfg.stt_text_override.lock().unwrap() = Some("FRESH_SESSION".to_string());

    let rec2_notified = fake_cfg.rec_started_notify.notified();
    tokio::pin!(rec2_notified);
    rec2_notified.as_mut().enable();

    let _ = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("fresh record start");
    tokio::time::timeout(Duration::from_secs(2), rec2_notified)
        .await
        .expect("fresh recording started");

    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Recording
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline2,
            "fresh session never reached Recording"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _ = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("fresh record stop");

    let fresh_status = wait_for_idle_status(&env.socket_path).await;
    assert_eq!(fresh_status.last_text.as_deref(), Some("FRESH_SESSION"));
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 1);

    // Wait 350ms past the stale 300ms STT completion to prove stale result is dropped.
    tokio::time::sleep(Duration::from_millis(350)).await;

    assert_eq!(
        fake_cfg.paste_calls.load(Ordering::SeqCst),
        1,
        "stale cancelled session must never trigger an extra paste"
    );
    let final_status =
        match send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
            .await
            .expect("final status")
        {
            IpcResponse::Status(st) => st,
            other => panic!("expected Status, got {other:?}"),
        };
    assert_eq!(final_status.state, DaemonStateKind::Idle);
    assert_eq!(
        final_status.last_text.as_deref(),
        Some("FRESH_SESSION"),
        "stale session must never overwrite last_text"
    );

    wait_for_all_wavs_removed(&fake_cfg).await;

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_recovers_to_idle_and_cleans_wav_on_stt_error_silence_and_paste_failure() {
    let env = TempDaemonEnv::new("error-recovery");
    let fake_cfg = Arc::new(FakeBackendConfig {
        connect_delay: Duration::ZERO,
        stt_delay: Duration::from_millis(10),
        stt_text: "recovery success".to_string(),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("connect event subscription");
    // Drain initial StateChanged(Idle).
    let init_ev = tokio::time::timeout(Duration::from_secs(1), sub.next_event())
        .await
        .expect("initial event timeout")
        .expect("initial event io")
        .expect("initial event some");
    assert!(matches!(
        init_ev,
        DaemonEvent::StateChanged(ref st) if st.state == DaemonStateKind::Idle
    ));

    async fn run_one_dictation(
        socket_path: &Path,
        fake_cfg: &FakeBackendConfig,
        sub: &mut EventSubscription,
    ) -> Vec<(String, String, String)> {
        let rec_notified = fake_cfg.rec_started_notify.notified();
        tokio::pin!(rec_notified);
        rec_notified.as_mut().enable();

        let _ = send_request(socket_path, IpcRequest::RecordStart, Duration::from_secs(1))
            .await
            .expect("record start");
        tokio::time::timeout(Duration::from_secs(2), rec_notified)
            .await
            .expect("recording started");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(IpcResponse::Status(st)) =
                send_request(socket_path, IpcRequest::Status, Duration::from_secs(1)).await
                && st.state == DaemonStateKind::Recording
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "did not enter Recording"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let _ = send_request(socket_path, IpcRequest::RecordStop, Duration::from_secs(1))
            .await
            .expect("record stop");

        let mut toasts = Vec::new();
        let mut saw_idle = false;
        let collect_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < collect_deadline {
            let remaining = collect_deadline.saturating_duration_since(tokio::time::Instant::now());
            let step_timeout = if saw_idle {
                Duration::from_millis(80)
            } else {
                remaining
            };
            match tokio::time::timeout(step_timeout, sub.next_event()).await {
                Ok(Ok(Some(DaemonEvent::Toast { level, title, body }))) => {
                    toasts.push((level, title, body));
                    if saw_idle {
                        break;
                    }
                }
                Ok(Ok(Some(DaemonEvent::StateChanged(st)))) => {
                    if st.state == DaemonStateKind::Idle {
                        saw_idle = true;
                    }
                }
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) => panic!("event stream closed unexpectedly"),
                Ok(Err(e)) => panic!("event stream error: {e}"),
                Err(_) if saw_idle => break,
                Err(_) => panic!("timed out waiting for daemon Idle + Toast"),
            }
        }
        assert!(saw_idle, "daemon must return to Idle after dictation");
        toasts
    }

    // (a) STT HTTP 429 error -> Idle, error toast, 0 history rows, 0 leaked wavs.
    *fake_cfg.stt_error.lock().unwrap() = Some("rate limited".to_string());
    let toasts_a = run_one_dictation(&env.socket_path, &fake_cfg, &mut sub).await;
    assert!(
        toasts_a.iter().any(|(lvl, _, _)| lvl == "error"),
        "expected error toast on STT failure, got {toasts_a:?}"
    );
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 0);
    let hist_a = match send_request(
        &env.socket_path,
        IpcRequest::ListHistory {
            query: None,
            limit: 10,
        },
        Duration::from_secs(1),
    )
    .await
    .expect("history after stt error")
    {
        IpcResponse::History(rows) => rows,
        other => panic!("expected History, got {other:?}"),
    };
    assert!(hist_a.is_empty(), "STT error must write 0 history rows");
    wait_for_all_wavs_removed(&fake_cfg).await;

    // (b) Silence drop -> Idle, Silence info toast, 0 pastes, 0 history rows, 0 leaked wavs.
    *fake_cfg.stt_error.lock().unwrap() = None;
    fake_cfg.dropped_as_silence.store(true, Ordering::SeqCst);
    let toasts_b = run_one_dictation(&env.socket_path, &fake_cfg, &mut sub).await;
    assert!(
        toasts_b
            .iter()
            .any(|(lvl, title, _)| lvl == "info" && title == "Silence"),
        "expected Silence info toast, got {toasts_b:?}"
    );
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 0);
    let hist_b = match send_request(
        &env.socket_path,
        IpcRequest::ListHistory {
            query: None,
            limit: 10,
        },
        Duration::from_secs(1),
    )
    .await
    .expect("history after silence")
    {
        IpcResponse::History(rows) => rows,
        other => panic!("expected History, got {other:?}"),
    };
    assert!(hist_b.is_empty(), "silence drop must write 0 history rows");
    wait_for_all_wavs_removed(&fake_cfg).await;

    // (c) Paste / inject failure -> Idle, Paste failed error toast, 0 leaked wavs.
    fake_cfg.dropped_as_silence.store(false, Ordering::SeqCst);
    *fake_cfg.inject_error.lock().unwrap() = Some("wtype failed".to_string());
    let toasts_c = run_one_dictation(&env.socket_path, &fake_cfg, &mut sub).await;
    assert!(
        toasts_c
            .iter()
            .any(|(lvl, title, _)| lvl == "error" && title == "Paste failed"),
        "expected Paste failed error toast, got {toasts_c:?}"
    );
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 0);
    wait_for_all_wavs_removed(&fake_cfg).await;

    // (d) Normal 4th dictation proves daemon is never wedged and records/pastes cleanly.
    *fake_cfg.inject_error.lock().unwrap() = None;
    let _toasts_d = run_one_dictation(&env.socket_path, &fake_cfg, &mut sub).await;
    let status_d = wait_for_idle_status(&env.socket_path).await;
    assert_eq!(status_d.last_text.as_deref(), Some("recovery success"));
    assert_eq!(fake_cfg.paste_calls.load(Ordering::SeqCst), 1);
    let hist_d = match send_request(
        &env.socket_path,
        IpcRequest::ListHistory {
            query: None,
            limit: 10,
        },
        Duration::from_secs(1),
    )
    .await
    .expect("history after recovery")
    {
        IpcResponse::History(rows) => rows,
        other => panic!("expected History, got {other:?}"),
    };
    assert_eq!(hist_d.len(), 1);
    assert_eq!(hist_d[0].text, "recovery success");
    wait_for_all_wavs_removed(&fake_cfg).await;

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_survives_corrupt_config_reload_without_clobbering_active_config() {
    let env = TempDaemonEnv::new("corrupt-reload");
    let fake_cfg = Arc::new(FakeBackendConfig::default());
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let before = match send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("status before corrupt reload")
    {
        IpcResponse::Status(st) => st,
        other => panic!("expected Status, got {other:?}"),
    };
    assert_eq!(before.provider, SttProvider::Local);

    fs::write(&env.config_path, "provider = [broken").expect("write broken toml");

    let reload_resp = send_request(
        &env.socket_path,
        IpcRequest::ReloadConfig,
        Duration::from_secs(1),
    )
    .await
    .expect("reload config ipc");
    assert!(
        matches!(reload_resp, IpcResponse::Error { .. }),
        "expected Error on corrupt ReloadConfig, got {reload_resp:?}"
    );

    let after = match send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("status after corrupt reload")
    {
        IpcResponse::Status(st) => st,
        other => panic!("expected Status, got {other:?}"),
    };
    assert_eq!(after.provider, SttProvider::Local);
    assert_eq!(after.hotkey, before.hotkey);

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_rejects_oversized_and_malformed_ipc_without_poisoning_next_client() {
    let env = TempDaemonEnv::new("ipc-abuse");
    let fake_cfg = Arc::new(FakeBackendConfig::default());
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    // 1. Malformed JSON must return IpcResponse::Error mentioning invalid request JSON.
    {
        let stream = UnixStream::connect(&env.socket_path)
            .await
            .expect("connect malformed client");
        let (read_half, mut write_half) = stream.into_split();
        write_half
            .write_all(b"{not_json\n")
            .await
            .expect("write malformed json");
        write_half.flush().await.expect("flush malformed json");

        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        let bytes = tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line))
            .await
            .expect("read malformed response timeout")
            .expect("read malformed response io");
        assert!(bytes > 0, "expected error response line");
        let resp: IpcResponse =
            serde_json::from_str(line.trim()).expect("parse malformed error response");
        match resp {
            IpcResponse::Error { message } => {
                assert!(
                    message.contains("invalid request JSON"),
                    "unexpected error message: {message}"
                );
            }
            other => panic!("expected IpcResponse::Error, got {other:?}"),
        }
    }

    // 2. Oversized (> 256 KB) payload must be rejected cleanly without panic or OOM.
    {
        let stream = UnixStream::connect(&env.socket_path)
            .await
            .expect("connect oversized client");
        let (read_half, mut write_half) = stream.into_split();
        let mut payload = vec![b'x'; 300 * 1024];
        payload.push(b'\n');
        // Peer may close after reading 256 KB cap, so BrokenPipe/ConnectionReset is expected.
        let _ = write_half.write_all(&payload).await;
        let _ = write_half.shutdown().await;

        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        match tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line)).await {
            Ok(Ok(0)) => {} // Clean disconnect is acceptable.
            Ok(Ok(_)) => {
                let resp: IpcResponse =
                    serde_json::from_str(line.trim()).expect("parse oversized error response");
                assert!(
                    matches!(resp, IpcResponse::Error { .. }),
                    "expected Error on oversized payload, got {resp:?}"
                );
            }
            Ok(Err(_)) => {} // Clean reset is acceptable.
            Err(_) => panic!("daemon hung on oversized IPC payload"),
        }
    }

    // 3. Subsequent valid client succeeds within 500ms.
    let status = send_request(
        &env.socket_path,
        IpcRequest::Status,
        Duration::from_millis(500),
    )
    .await
    .expect("valid status after malformed + oversized ipc");
    match status {
        IpcResponse::Status(st) => assert_eq!(st.state, DaemonStateKind::Idle),
        other => panic!("expected Idle Status, got {other:?}"),
    }

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_fails_cleanly_on_corrupt_sqlite_history_without_leaving_socket() {
    let env = TempDaemonEnv::new("corrupt-sqlite");
    fs::write(&env.history_path, b"not a sqlite database").expect("write corrupt history db");

    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::new(
            FakeBackendConfig::default(),
        )))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let res = run_daemon(opts, shutdown).await;
    assert!(
        matches!(res, Err(VoxError::Sqlite(_))),
        "expected VoxError::Sqlite on corrupt history.db, got {res:?}"
    );
    assert!(
        !env.socket_path.exists(),
        "daemon must not leave a socket behind when startup fails on corrupt history.db"
    );
}

async fn wait_for_model_not_downloading(socket_path: &Path) -> voxlink::daemon::DaemonStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(IpcResponse::Status(st)) =
            send_request(socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && !st.model.downloading
        {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("daemon model download did not finish within timeout");
}

#[tokio::test]
async fn daemon_model_download_is_single_flight_streams_progress_and_supports_cancel() {
    let env = TempDaemonEnv::new("model-download");
    let fake_cfg = Arc::new(FakeBackendConfig {
        download_delay: std::sync::Mutex::new(Duration::from_millis(120)),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("subscribe");
    let _ = sub.next_event().await.expect("initial state event");

    // 1. Two concurrent ModelDownload requests serialize to a single in-flight transfer.
    let (r1, r2) = tokio::join!(
        send_request(
            &env.socket_path,
            IpcRequest::ModelDownload,
            Duration::from_secs(1)
        ),
        send_request(
            &env.socket_path,
            IpcRequest::ModelDownload,
            Duration::from_secs(1)
        ),
    );
    assert!(matches!(r1, Ok(IpcResponse::Status(_))));
    assert!(matches!(r2, Ok(IpcResponse::Status(_))));

    let done_status = wait_for_model_not_downloading(&env.socket_path).await;
    assert!(done_status.model.installed);
    assert_eq!(fake_cfg.download_calls.load(Ordering::SeqCst), 1);

    let mut saw_progress = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(80), sub.next_event()).await {
            Ok(Ok(Some(DaemonEvent::ModelProgress(m)))) => {
                saw_progress = true;
                if m.installed && !m.downloading {
                    break;
                }
            }
            Ok(Ok(Some(_))) => {}
            _ => break,
        }
    }
    assert!(
        saw_progress,
        "subscriber must receive DaemonEvent::ModelProgress"
    );

    // 2. Slow second download + ModelCancelDownload cancels promptly.
    fake_cfg.model_installed.store(false, Ordering::SeqCst);
    *fake_cfg.download_delay.lock().unwrap() = Duration::from_secs(5);
    let started = fake_cfg.download_started_notify.notified();
    let dl2 = send_request(
        &env.socket_path,
        IpcRequest::ModelDownload,
        Duration::from_secs(1),
    )
    .await
    .expect("start second download");
    assert!(matches!(dl2, IpcResponse::Status(st) if st.model.downloading));
    tokio::time::timeout(Duration::from_secs(1), started)
        .await
        .expect("second download started");

    let cancel_resp = send_request(
        &env.socket_path,
        IpcRequest::ModelCancelDownload,
        Duration::from_secs(1),
    )
    .await
    .expect("cancel download");
    assert!(
        matches!(cancel_resp, IpcResponse::Ok { ref message } if message.contains("Cancelled")),
        "expected cancelled Ok response, got {cancel_resp:?}"
    );
    let after_cancel = wait_for_model_not_downloading(&env.socket_path).await;
    assert!(!after_cancel.model.downloading);
    assert!(!after_cancel.model.installed);

    let idle_cancel = send_request(
        &env.socket_path,
        IpcRequest::ModelCancelDownload,
        Duration::from_secs(1),
    )
    .await
    .expect("cancel when idle");
    assert!(
        matches!(idle_cancel, IpcResponse::Ok { ref message } if message.contains("No active")),
        "expected no-active Ok response, got {idle_cancel:?}"
    );

    // 3. Third slow download + ModelDelete rejects while downloading and cancels cleanly.
    let started3 = fake_cfg.download_started_notify.notified();
    let dl3 = send_request(
        &env.socket_path,
        IpcRequest::ModelDownload,
        Duration::from_secs(1),
    )
    .await
    .expect("start third download");
    assert!(matches!(dl3, IpcResponse::Status(st) if st.model.downloading));
    tokio::time::timeout(Duration::from_secs(1), started3)
        .await
        .expect("third download started");

    let del_during_dl = send_request(
        &env.socket_path,
        IpcRequest::ModelDelete,
        Duration::from_secs(1),
    )
    .await
    .expect("delete during download");
    assert!(
        matches!(del_during_dl, IpcResponse::Error { .. }),
        "expected Error when deleting during download, got {del_during_dl:?}"
    );
    assert_eq!(fake_cfg.delete_calls.load(Ordering::SeqCst), 0);

    let after_del_cancel = wait_for_model_not_downloading(&env.socket_path).await;
    assert!(!after_del_cancel.model.downloading);
    assert!(!after_del_cancel.model.installed);
    assert_eq!(fake_cfg.delete_calls.load(Ordering::SeqCst), 0);

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_model_delete_rejects_while_transcribing_parakeet_and_succeeds_when_idle() {
    let env = TempDaemonEnv::new("model-delete-busy");
    let cfg = Config {
        provider: SttProvider::Parakeet,
        ..Config::default()
    };
    cfg.save(&env.config_path).expect("save parakeet config");

    let fake_cfg = Arc::new(FakeBackendConfig {
        stt_delay: Duration::from_millis(350),
        stt_text: "offline parakeet text".to_string(),
        model_installed: AtomicBool::new(true),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let rec_started = fake_cfg.rec_started_notify.notified();
    let stt_started = fake_cfg.stt_started_notify.notified();

    let _ = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("record start");
    tokio::time::timeout(Duration::from_secs(1), rec_started)
        .await
        .expect("recording started");

    // Wait until state reaches Recording before sending RecordStop.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while tokio::time::Instant::now() < deadline {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.state == DaemonStateKind::Recording
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _ = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("record stop");
    tokio::time::timeout(Duration::from_secs(1), stt_started)
        .await
        .expect("transcription started");

    let busy_del = send_request(
        &env.socket_path,
        IpcRequest::ModelDelete,
        Duration::from_secs(1),
    )
    .await
    .expect("delete while transcribing");
    assert!(
        matches!(busy_del, IpcResponse::Error { .. }),
        "expected Error when deleting model during Parakeet transcription, got {busy_del:?}"
    );
    assert_eq!(fake_cfg.delete_calls.load(Ordering::SeqCst), 0);

    let _ = wait_for_idle_status(&env.socket_path).await;

    let idle_del = send_request(
        &env.socket_path,
        IpcRequest::ModelDelete,
        Duration::from_secs(1),
    )
    .await
    .expect("delete when idle");
    match idle_del {
        IpcResponse::Status(st) => assert!(!st.model.installed),
        other => panic!("expected Status after idle ModelDelete, got {other:?}"),
    }
    assert!(fake_cfg.unload_calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(fake_cfg.delete_calls.load(Ordering::SeqCst), 1);

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_reload_config_unloads_parakeet_when_switching_to_cloud_provider() {
    let env = TempDaemonEnv::new("model-reload-unload");
    let cfg = Config {
        provider: SttProvider::Parakeet,
        ..Config::default()
    };
    cfg.save(&env.config_path).expect("save parakeet config");

    let fake_cfg = Arc::new(FakeBackendConfig {
        model_installed: AtomicBool::new(true),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let initial = send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("initial status");
    assert!(matches!(
        initial,
        IpcResponse::Status(st) if st.provider == SttProvider::Parakeet && st.model.installed
    ));
    assert_eq!(fake_cfg.unload_calls.load(Ordering::SeqCst), 0);

    let new_cfg = Config {
        provider: SttProvider::Groq,
        ..Config::default()
    };
    new_cfg.save(&env.config_path).expect("save groq config");

    let reload = send_request(
        &env.socket_path,
        IpcRequest::ReloadConfig,
        Duration::from_secs(1),
    )
    .await
    .expect("reload config");
    match reload {
        IpcResponse::Status(st) => assert_eq!(st.provider, SttProvider::Groq),
        other => panic!("expected Status on ReloadConfig, got {other:?}"),
    }
    assert!(fake_cfg.unload_calls.load(Ordering::SeqCst) >= 1);

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_status_marks_dropped_virtual_mic_inactive_when_probe_fails() {
    let env = TempDaemonEnv::new("status-probe-drop");
    Config::default()
        .save(&env.config_path)
        .expect("save default config");

    let fake_cfg = Arc::new(FakeBackendConfig::default());
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("subscribe");
    let first = sub
        .next_event()
        .await
        .expect("initial event")
        .expect("some event");
    assert!(matches!(
        first,
        DaemonEvent::StateChanged(st) if st.mic.active
    ));

    // Simulate scrcpy dying while daemon is idle
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(false);

    let resp = send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("status after drop");
    match resp {
        IpcResponse::Status(st) => {
            assert!(
                !st.mic.active,
                "status must flip mic.active=false when probe reports dead bridge"
            );
            assert_eq!(st.mic.scrcpy_pid, None);
        }
        other => panic!("expected Status, got {other:?}"),
    }

    let ev = tokio::time::timeout(Duration::from_secs(1), sub.next_event())
        .await
        .expect("state broadcast timeout")
        .expect("read event")
        .expect("some event");
    assert!(matches!(
        ev,
        DaemonEvent::StateChanged(st) if !st.mic.active
    ));

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_watchdog_recovers_dropped_virtual_mic_and_respects_mic_stop() {
    let env = TempDaemonEnv::new("watchdog-recover-stop");
    Config::default()
        .save(&env.config_path)
        .expect("save default config");

    let fake_cfg = Arc::new(FakeBackendConfig {
        probe_mic_alive_override: std::sync::Mutex::new(Some(false)),
        mic_active_override: std::sync::Mutex::new(Some(false)),
        ensure_mic_reconnect_on_call: AtomicBool::new(true),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: Some(Duration::from_millis(30)),
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    // 1. Initial watchdog run warms up the virtual mic automatically.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.mic.active
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "watchdog must bring virtual mic active on startup"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let after_boot_calls = fake_cfg.ensure_mic_calls.load(Ordering::SeqCst);
    assert!(after_boot_calls >= 1);

    // 2. Drop the bridge and verify watchdog self-heals it automatically.
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(false);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(false);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if fake_cfg.ensure_mic_calls.load(Ordering::SeqCst) > after_boot_calls
            && let Ok(IpcResponse::Status(st)) =
                send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.mic.active
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "watchdog must reconnect dropped virtual mic"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 3. Explicit MicStop must suppress watchdog auto-reconnect.
    let stop_resp = send_request(&env.socket_path, IpcRequest::MicStop, Duration::from_secs(1))
        .await
        .expect("mic stop");
    assert!(matches!(stop_resp, IpcResponse::Status(st) if !st.mic.active));
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(false);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(false);
    let calls_at_stop = fake_cfg.ensure_mic_calls.load(Ordering::SeqCst);

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fake_cfg.ensure_mic_calls.load(Ordering::SeqCst),
        calls_at_stop,
        "watchdog must not reconnect after explicit MicStop"
    );

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_watchdog_backs_off_on_hardware_fallback_without_broadcast_storm() {
    let env = TempDaemonEnv::new("watchdog-hw-backoff");
    Config::default()
        .save(&env.config_path)
        .expect("save default config");

    let fake_cfg = Arc::new(FakeBackendConfig {
        probe_mic_alive_override: std::sync::Mutex::new(Some(false)),
        mic_active_override: std::sync::Mutex::new(Some(false)),
        ensure_mic_source_override: std::sync::Mutex::new(Some(
            "alsa_input.pci-host-mic".to_string(),
        )),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: Some(Duration::from_millis(40)),
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("subscribe");
    let _initial = sub
        .next_event()
        .await
        .expect("initial event")
        .expect("some event");

    // Observe for 260ms: with 40ms poll + exponential backoff (40 -> 80 -> 160 -> 320),
    // hardware fallback must back off and emit zero redundant unchanged StateChanged events.
    let mut extra_state_events = 0usize;
    let observe_until = tokio::time::Instant::now() + Duration::from_millis(260);
    while tokio::time::Instant::now() < observe_until {
        let rem = observe_until.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Ok(Some(DaemonEvent::StateChanged(_)))) =
            tokio::time::timeout(rem, sub.next_event()).await
        {
            extra_state_events += 1;
        }
    }

    let calls = fake_cfg.ensure_mic_calls.load(Ordering::SeqCst);
    assert!(
        (1..=4).contains(&calls),
        "expected exponential backoff (1..=4 calls in 260ms), got {calls}"
    );
    assert_eq!(
        extra_state_events, 0,
        "unchanged hardware fallback must not spam StateChanged broadcasts"
    );

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_cancel_connecting_wakes_watchdog_to_finish_mic_warmup() {
    let env = TempDaemonEnv::new("watchdog-cancel-wake");
    Config::default()
        .save(&env.config_path)
        .expect("save default config");

    // Start alive so the initial watchdog pass doesn't reconnect, then drop before RecordStart.
    let fake_cfg = Arc::new(FakeBackendConfig {
        connect_delay: Duration::from_millis(120),
        probe_mic_alive_override: std::sync::Mutex::new(Some(true)),
        mic_active_override: std::sync::Mutex::new(Some(true)),
        ensure_mic_reconnect_on_call: AtomicBool::new(true),
        ..FakeBackendConfig::default()
    });
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        // Long poll interval proves recovery came from CancelConnecting wake, not periodic poll.
        mic_watchdog_interval: Some(Duration::from_secs(30)),
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;
    tokio::time::sleep(Duration::from_millis(40)).await;

    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(false);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(false);

    // Hold press enters Connecting, then brief release triggers CancelConnecting.
    let start_resp = send_request(
        &env.socket_path,
        IpcRequest::RecordStart,
        Duration::from_secs(1),
    )
    .await
    .expect("record start");
    assert!(matches!(
        start_resp,
        IpcResponse::Status(st) if st.state == DaemonStateKind::Connecting
    ));

    tokio::time::sleep(Duration::from_millis(25)).await;
    let stop_resp = send_request(
        &env.socket_path,
        IpcRequest::RecordStop,
        Duration::from_secs(1),
    )
    .await
    .expect("record stop during connecting");
    assert!(matches!(
        stop_resp,
        IpcResponse::Status(st) if st.state == DaemonStateKind::Idle
    ));

    // Watchdog woken by CancelConnecting must finish reconnecting within <1s (not 30s).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        if *fake_cfg.probe_mic_alive_override.lock().unwrap() == Some(true)
            && let Ok(IpcResponse::Status(st)) =
                send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.mic.active
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "CancelConnecting must wake watchdog immediately to finish warming up mic"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_mic_start_persists_explicit_preferred_device_across_restart() {
    let env = TempDaemonEnv::new("preferred-device-persist");
    Config::default()
        .save(&env.config_path)
        .expect("save default config");

    let fake_cfg = Arc::new(FakeBackendConfig::default());
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let resp = send_request(
        &env.socket_path,
        IpcRequest::MicStart {
            target: Some("192.168.1.77:43210".to_string()),
        },
        Duration::from_secs(1),
    )
    .await
    .expect("mic start with explicit target");
    assert!(matches!(resp, IpcResponse::Status(st) if st.mic.active));

    let on_disk = Config::load(&env.config_path).expect("reload config");
    assert_eq!(
        on_disk.preferred_device.as_deref(),
        Some("192.168.1.77:43210")
    );
    let mode = fs::metadata(&env.config_path)
        .expect("config metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_dictation_without_mic_emits_localized_actionable_error_toast() {
    let env = TempDaemonEnv::new("no-mic-error-toast");
    let mut cfg = Config::default();
    cfg.ui_language = voxlink::config::UiLang::Ru;
    cfg.save(&env.config_path).expect("save config");

    let fake_cfg = Arc::new(FakeBackendConfig::default());
    fake_cfg.ensure_mic_no_mic.store(true, Ordering::SeqCst);

    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("subscribe");

    let _ = send_request(&env.socket_path, IpcRequest::Toggle, Duration::from_secs(1))
        .await
        .expect("toggle");

    let mut error_toast = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), sub.next_event()).await {
            Ok(Ok(Some(DaemonEvent::Toast { level, title, body }))) if level == "error" => {
                error_toast = Some((title, body));
                break;
            }
            Ok(Ok(Some(_))) => {}
            _ => {}
        }
    }

    let (title, body) = error_toast.expect("expected error toast when no mic is available");
    assert_eq!(title, "Микрофон недоступен");
    assert!(
        body.contains("Wi-Fi") && body.contains("USB"),
        "expected actionable recovery hint in toast body, got: {body}"
    );

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_watchdog_notifies_once_when_active_virtual_mic_drops_and_stays_down() {
    let env = TempDaemonEnv::new("watchdog-drop-warn-once");
    let mut cfg = Config::default();
    cfg.ui_language = voxlink::config::UiLang::En;
    cfg.save(&env.config_path).expect("save config");

    let fake_cfg = Arc::new(FakeBackendConfig::default());
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(true);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(true);

    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        mic_watchdog_interval: Some(Duration::from_millis(30)),
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    // Wait until initial watchdog tick marks mic active.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.mic.active
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mic must become active before simulating drop"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("subscribe");

    // Simulate phone ADB drop where reconnect fails repeatedly.
    fake_cfg.ensure_mic_no_mic.store(true, Ordering::SeqCst);
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(false);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(false);

    let mut warn_toasts = Vec::new();
    let collect_until = tokio::time::Instant::now() + Duration::from_millis(350);
    while tokio::time::Instant::now() < collect_until {
        match tokio::time::timeout(Duration::from_millis(40), sub.next_event()).await {
            Ok(Ok(Some(DaemonEvent::Toast { level, title, body }))) if level == "warn" => {
                warn_toasts.push((title, body));
            }
            _ => {}
        }
    }

    assert_eq!(
        warn_toasts.len(),
        1,
        "dropped mic must emit exactly one warn toast, got: {warn_toasts:?}"
    );
    assert_eq!(warn_toasts[0].0, "Phone microphone disconnected");
    assert!(warn_toasts[0].1.contains("Wireless Debugging"));

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

#[tokio::test]
async fn daemon_status_observed_mic_drop_still_emits_disconnect_warn_toast() {
    let env = TempDaemonEnv::new("status-observed-drop-warn");
    let mut cfg = Config::default();
    cfg.ui_language = voxlink::config::UiLang::Ru;
    cfg.save(&env.config_path).expect("save config");

    let fake_cfg = Arc::new(FakeBackendConfig::default());
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(true);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(true);

    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(Arc::new(FakeBackend::new(Arc::clone(&fake_cfg)))),
        notify_enabled: false,
        // Long poll interval guarantees IpcRequest::Status observes the drop before the next tick.
        mic_watchdog_interval: Some(Duration::from_secs(30)),
    };

    let task = tokio::spawn(run_daemon(opts, shutdown.clone()));
    wait_for_socket(&env.socket_path).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.mic.active
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mic must become active on initial watchdog tick"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut sub = EventSubscription::connect(&env.socket_path, Duration::from_secs(1))
        .await
        .expect("subscribe");

    // Drop the bridge, then trigger IpcRequest::Status first (which flips active=false and wakes watchdog).
    fake_cfg.ensure_mic_no_mic.store(true, Ordering::SeqCst);
    *fake_cfg.probe_mic_alive_override.lock().unwrap() = Some(false);
    *fake_cfg.mic_active_override.lock().unwrap() = Some(false);

    let st = send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1))
        .await
        .expect("status probe");
    assert!(matches!(st, IpcResponse::Status(s) if !s.mic.active));

    let mut warn_toast = None;
    let wait_until = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < wait_until {
        match tokio::time::timeout(Duration::from_millis(200), sub.next_event()).await {
            Ok(Ok(Some(DaemonEvent::Toast { level, title, body }))) if level == "warn" => {
                warn_toast = Some((title, body));
                break;
            }
            Ok(Ok(Some(_))) => {}
            _ => {}
        }
    }

    let (title, body) = warn_toast.expect("Status-observed drop must still emit warn toast");
    assert_eq!(title, "Микрофон телефона отключился");
    assert!(body.contains("ADB"));

    shutdown.cancel();
    task.await.expect("daemon join").expect("daemon clean exit");
}

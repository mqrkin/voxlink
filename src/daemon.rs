use std::fs;
use std::future::Future;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::adb;
use crate::audio::{self, RecordedClip, RecordingHandle, UploadAudio};
use crate::config::{Config, SttProvider};
use crate::error::VoxError;
use crate::git_context::{self, DEFAULT_PROMPT_MAX_CHARS, GitContext};
use crate::history::{HistoryEntry, HistoryStore, NewEntry};
use crate::hotkey::{HotkeyEngineHandle, HotkeyStatus, HotkeyTrigger};
use crate::inject::{self, FocusedWindow, PasteShortcut};
use crate::ipc::{self, DaemonEvent, IpcRequest, IpcResponse};
use crate::mic::{MicBridge, MicStatus};
use crate::parakeet::{self, ModelStatus, ParakeetEngine};
use crate::stt::{SttClient, SttRequest, SttResult};

const EVENT_CHANNEL_CAPACITY: usize = 128;
const MAX_REQ_LINE_BYTES: u64 = 256 * 1024;
const STALE_PROBE_TIMEOUT: Duration = Duration::from_millis(200);
const PAIR_TIMEOUT: Duration = Duration::from_secs(10);
const MIC_WATCHDOG_POLL_INTERVAL: Duration = Duration::from_secs(5);
const MIC_RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_secs(5);
const MIC_RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DaemonStateKind {
    #[default]
    Idle,
    Connecting,
    Recording,
    Transcribing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub state: DaemonStateKind,
    pub session_id: u64,
    pub mic: MicStatus,
    pub last_latency_ms: Option<u64>,
    pub last_text: Option<String>,
    pub active_repo: Option<String>,
    pub active_branch: Option<String>,
    pub provider: SttProvider,
    pub hotkey: HotkeyStatus,
    #[serde(default)]
    pub model: ModelStatus,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub enum RecordingSession {
    Real(RecordingHandle),
    Custom {
        stop_token: CancellationToken,
        cancel_token: CancellationToken,
        join_handle: JoinHandle<Result<RecordedClip, VoxError>>,
        out_wav: PathBuf,
    },
}

impl RecordingSession {
    pub fn from_handle(handle: RecordingHandle) -> Self {
        Self::Real(handle)
    }

    pub fn from_parts(
        stop_token: CancellationToken,
        cancel_token: CancellationToken,
        join_handle: JoinHandle<Result<RecordedClip, VoxError>>,
        out_wav: PathBuf,
    ) -> Self {
        Self::Custom {
            stop_token,
            cancel_token,
            join_handle,
            out_wav,
        }
    }

    pub fn stop_token(&self) -> CancellationToken {
        match self {
            Self::Real(h) => h.stop_token(),
            Self::Custom { stop_token, .. } => stop_token.clone(),
        }
    }

    pub fn cancel_token(&self) -> CancellationToken {
        match self {
            Self::Real(h) => h.cancel_token(),
            Self::Custom { cancel_token, .. } => cancel_token.clone(),
        }
    }

    pub async fn wait(self) -> Result<RecordedClip, VoxError> {
        match self {
            Self::Real(h) => h.wait().await,
            Self::Custom {
                join_handle,
                out_wav,
                ..
            } => match join_handle.await {
                Ok(res) => res,
                Err(err) => {
                    let _ = fs::remove_file(&out_wav);
                    Err(VoxError::Audio(format!("recorder task join error: {err}")))
                }
            },
        }
    }
}

pub trait DaemonBackend: Send + Sync {
    fn detect_focused_window(&self) -> FocusedWindow;

    fn extract_context(&self, win: &FocusedWindow, glossary: &[String]) -> GitContext;

    fn mic_status<'a>(&'a self, cfg: &'a Config) -> BoxFuture<'a, MicStatus>;

    /// Fast health probe (~4 ms) returning `Some(true)` if the managed virtual mic
    /// is actively streaming, `Some(false)` if it dropped, or `None` if unsupported.
    fn probe_mic_alive<'a>(&'a self, _cfg: &'a Config) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async { None })
    }

    fn ensure_mic_source<'a>(
        &'a self,
        cfg: &'a Config,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, VoxError>>;

    fn start_recording(
        &self,
        source_name: &str,
        out_wav: PathBuf,
        max_duration_secs: u64,
        rms_tx: Option<watch::Sender<f32>>,
    ) -> Result<RecordingSession, VoxError>;

    fn prepare_upload(
        &self,
        wav_path: &Path,
        provider: SttProvider,
    ) -> Result<UploadAudio, VoxError>;

    fn transcribe<'a>(
        &'a self,
        cfg: &'a Config,
        req: SttRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<SttResult, VoxError>>;

    fn inject_text(&self, text: &str, shortcut: PasteShortcut) -> Result<(), VoxError>;

    fn inject_text_with_options(
        &self,
        text: &str,
        shortcut: PasteShortcut,
        _auto_enter: bool,
    ) -> Result<(), VoxError> {
        self.inject_text(text, shortcut)
    }

    fn start_mic<'a>(
        &'a self,
        cfg: &'a Config,
        target: Option<String>,
    ) -> BoxFuture<'a, Result<MicStatus, VoxError>>;

    fn stop_mic<'a>(&'a self, cfg: &'a Config) -> BoxFuture<'a, Result<MicStatus, VoxError>>;

    fn model_status(&self, _cfg: &Config) -> ModelStatus {
        ModelStatus::default()
    }

    fn unload_model(&self) {}

    fn download_model<'a>(
        &'a self,
        _cfg: &'a Config,
        _cancel: CancellationToken,
        _on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> BoxFuture<'a, Result<ModelStatus, VoxError>> {
        Box::pin(async {
            Err(VoxError::Ipc(
                "model download unsupported by test backend".to_string(),
            ))
        })
    }

    fn delete_model(&self, _cfg: &Config) -> Result<u64, VoxError> {
        Ok(0)
    }
}

pub struct RealDaemonBackend {
    bridge: AsyncMutex<Option<MicBridge>>,
    preroll: Mutex<Option<audio::PreRollTap>>,
    parakeet: Arc<ParakeetEngine>,
}

impl Default for RealDaemonBackend {
    fn default() -> Self {
        Self {
            bridge: AsyncMutex::new(None),
            preroll: Mutex::new(None),
            parakeet: Arc::new(ParakeetEngine::default()),
        }
    }
}

impl RealDaemonBackend {
    fn ensure_preroll(&self, source_name: &str) {
        let mut slot = self.preroll.lock().expect("preroll lock poisoned");
        let reusable = slot
            .as_ref()
            .is_some_and(|tap| tap.source_name() == source_name && tap.is_alive());
        if reusable {
            return;
        }
        *slot = audio::PreRollTap::start(source_name).ok();
    }

    fn stop_preroll(&self) {
        let mut slot = self.preroll.lock().expect("preroll lock poisoned");
        *slot = None;
    }
}

async fn start_mic_bridge_with_preferred(
    explicit_target: Option<&str>,
    preferred_device: Option<&str>,
    mic_name: &str,
) -> Result<MicBridge, VoxError> {
    if let Some(target) = explicit_target.map(str::trim).filter(|s| !s.is_empty()) {
        return MicBridge::start(Some(target), mic_name).await;
    }
    if let Some(pref) = preferred_device.map(str::trim).filter(|s| !s.is_empty()) {
        match MicBridge::start(Some(pref), mic_name).await {
            Ok(bridge) => return Ok(bridge),
            Err(err) => {
                tracing::warn!(
                    "preferred device '{pref}' unavailable ({err}); falling back to auto-discovery"
                );
            }
        }
    }
    MicBridge::start(None, mic_name).await
}

async fn teardown_bridge(slot: &mut Option<MicBridge>) {
    if let Some(mut old) = slot.take() {
        let _ = old.teardown().await;
    }
}

impl DaemonBackend for RealDaemonBackend {
    fn detect_focused_window(&self) -> FocusedWindow {
        inject::detect_focused_window()
    }

    fn extract_context(&self, win: &FocusedWindow, glossary: &[String]) -> GitContext {
        let cwd = win
            .pid
            .and_then(git_context::resolve_cwd_for_pid)
            .or_else(|| std::env::current_dir().ok());

        match cwd {
            Some(dir) => git_context::extract_git_context(&dir, glossary, DEFAULT_PROMPT_MAX_CHARS),
            None => GitContext {
                prompt: glossary.join(", "),
                ..GitContext::default()
            },
        }
    }

    fn mic_status<'a>(&'a self, cfg: &'a Config) -> BoxFuture<'a, MicStatus> {
        let mic_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            let mut guard = self.bridge.lock().await;
            if let Some(bridge) = guard.as_mut() {
                return bridge.status().await;
            }
            let fallback = MicBridge::detect_hardware_mic_fallback(Some(&mic_name)).await;
            MicStatus {
                active: false,
                source_name: mic_name,
                device_serial: None,
                device_model: None,
                transport: None,
                scrcpy_pid: None,
                fallback_hardware_source: fallback,
            }
        })
    }

    fn probe_mic_alive<'a>(&'a self, cfg: &'a Config) -> BoxFuture<'a, Option<bool>> {
        let mic_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            // Never stall IPC status behind a slow MicStart/MicStop/reconnect.
            let Ok(mut guard) = self.bridge.try_lock() else {
                return None;
            };
            let streaming = match guard.as_mut() {
                Some(bridge) => bridge.is_streaming_fast().await,
                None => false,
            };
            if streaming {
                self.ensure_preroll(&mic_name);
            }
            Some(streaming)
        })
    }

    fn ensure_mic_source<'a>(
        &'a self,
        cfg: &'a Config,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, VoxError>> {
        let mic_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }

            let mut guard = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(VoxError::Cancelled),
                g = self.bridge.lock() => g,
            };

            if let Some(bridge) = guard.as_mut()
                && bridge.is_streaming_fast().await
            {
                self.ensure_preroll(&mic_name);
                return Ok(mic_name);
            }

            // Tear down any stale bridge and unload its VirtualMicHandle before
            // MicBridge::start() so dropping the old bridge never unloads the new mic.
            self.stop_preroll();
            teardown_bridge(&mut guard).await;
            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }

            let preferred = cfg.preferred_device.clone();

            let start_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(VoxError::Cancelled),
                res = start_mic_bridge_with_preferred(None, preferred.as_deref(), &mic_name) => res,
            };

            match start_res {
                Ok(bridge) => {
                    *guard = Some(bridge);
                    self.ensure_preroll(&mic_name);
                    Ok(mic_name)
                }
                Err(err) => {
                    tracing::warn!("virtual mic start failed for '{mic_name}': {err}");
                    drop(guard);
                    if cancel.is_cancelled() {
                        return Err(VoxError::Cancelled);
                    }
                    if let Some(hw) = MicBridge::detect_hardware_mic_fallback(Some(&mic_name)).await
                    {
                        Ok(hw)
                    } else {
                        Err(VoxError::NoMicrophone)
                    }
                }
            }
        })
    }

    fn start_recording(
        &self,
        source_name: &str,
        out_wav: PathBuf,
        max_duration_secs: u64,
        rms_tx: Option<watch::Sender<f32>>,
    ) -> Result<RecordingSession, VoxError> {
        {
            let slot = self.preroll.lock().expect("preroll lock poisoned");
            if let Some(tap) = slot.as_ref()
                && tap.source_name() == source_name
                && tap.is_alive()
                && let Ok(handle) =
                    tap.start_recording(out_wav.clone(), max_duration_secs, rms_tx.clone())
            {
                return Ok(RecordingSession::from_handle(handle));
            }
        }
        let handle = audio::start_recording(source_name, out_wav, max_duration_secs, rms_tx)?;
        Ok(RecordingSession::from_handle(handle))
    }

    fn prepare_upload(
        &self,
        wav_path: &Path,
        provider: SttProvider,
    ) -> Result<UploadAudio, VoxError> {
        audio::prepare_upload_audio(wav_path, audio::upload_compress_threshold_for(provider))
    }

    fn transcribe<'a>(
        &'a self,
        cfg: &'a Config,
        req: SttRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<SttResult, VoxError>> {
        if cfg.provider == SttProvider::Parakeet {
            let engine = Arc::clone(&self.parakeet);
            let model_dir = cfg.effective_parakeet_model_dir();
            let glossary = cfg.custom_glossary.clone();
            return Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(VoxError::Cancelled);
                }
                match tokio::task::spawn_blocking(move || {
                    engine.transcribe(&model_dir, req, &glossary, cancel)
                })
                .await
                {
                    Ok(res) => res,
                    Err(err) => Err(VoxError::Audio(format!(
                        "Parakeet worker join error: {err}"
                    ))),
                }
            });
        }
        Box::pin(async move {
            let client = SttClient::new(cfg)?;
            client.transcribe(req, cancel).await
        })
    }

    fn inject_text(&self, text: &str, shortcut: PasteShortcut) -> Result<(), VoxError> {
        inject::inject_text(text, shortcut)
    }

    fn inject_text_with_options(
        &self,
        text: &str,
        shortcut: PasteShortcut,
        auto_enter: bool,
    ) -> Result<(), VoxError> {
        inject::inject_text_with_options(text, shortcut, auto_enter)
    }

    fn start_mic<'a>(
        &'a self,
        cfg: &'a Config,
        target: Option<String>,
    ) -> BoxFuture<'a, Result<MicStatus, VoxError>> {
        let mic_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            let mut guard = self.bridge.lock().await;
            if let Some(existing) = guard.as_mut()
                && target.is_none()
                && existing.is_streaming().await
            {
                self.ensure_preroll(&mic_name);
                return Ok(existing.status().await);
            }
            self.stop_preroll();
            teardown_bridge(&mut guard).await;
            let mut bridge = start_mic_bridge_with_preferred(
                target.as_deref(),
                cfg.preferred_device.as_deref(),
                &mic_name,
            )
            .await?;
            let status = bridge.status().await;
            *guard = Some(bridge);
            self.ensure_preroll(&mic_name);
            Ok(status)
        })
    }

    fn stop_mic<'a>(&'a self, cfg: &'a Config) -> BoxFuture<'a, Result<MicStatus, VoxError>> {
        let mic_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            let mut guard = self.bridge.lock().await;
            self.stop_preroll();
            teardown_bridge(&mut guard).await;
            let fallback = MicBridge::detect_hardware_mic_fallback(Some(&mic_name)).await;
            Ok(MicStatus {
                active: false,
                source_name: mic_name,
                device_serial: None,
                device_model: None,
                transport: None,
                scrcpy_pid: None,
                fallback_hardware_source: fallback,
            })
        })
    }

    fn model_status(&self, cfg: &Config) -> ModelStatus {
        parakeet::inspect_model_dir(&cfg.effective_parakeet_model_dir())
    }

    fn unload_model(&self) {
        self.parakeet.unload();
    }

    fn download_model<'a>(
        &'a self,
        cfg: &'a Config,
        cancel: CancellationToken,
        on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> BoxFuture<'a, Result<ModelStatus, VoxError>> {
        let model_dir = cfg.effective_parakeet_model_dir();
        Box::pin(async move {
            parakeet::download_model(&model_dir, cancel, move |downloaded, total| {
                on_progress(downloaded, total);
            })
            .await
        })
    }

    fn delete_model(&self, cfg: &Config) -> Result<u64, VoxError> {
        parakeet::delete_model_dir(&cfg.effective_parakeet_model_dir())
    }
}

pub struct DaemonOptions {
    pub socket_path: PathBuf,
    pub config_path: PathBuf,
    pub history_path: PathBuf,
    pub backend: Option<Arc<dyn DaemonBackend>>,
    pub notify_enabled: bool,
    /// Optional override for the background mic watchdog poll interval.
    /// Defaults to `Some(5s)` for real daemon runs (`backend: None`); custom test backends
    /// leave it `None` unless explicitly testing watchdog recovery.
    pub mic_watchdog_interval: Option<Duration>,
}

impl DaemonOptions {
    pub fn from_defaults() -> Self {
        Self {
            socket_path: ipc::default_socket_path(),
            config_path: Config::default_path(),
            history_path: HistoryStore::default_path(),
            backend: None,
            notify_enabled: !notifications_suppressed_by_env(),
            mic_watchdog_interval: Some(MIC_WATCHDOG_POLL_INTERVAL),
        }
    }
}

struct DaemonInner {
    config: Config,
    status: DaemonStatus,
    active_cancel: Option<CancellationToken>,
    active_stop: Option<CancellationToken>,
    model_download_cancel: Option<CancellationToken>,
    mic_manually_stopped: bool,
    mic_warmup_cancel: Option<CancellationToken>,
    mic_drop_notify_pending: bool,
    mic_disconnect_notified: bool,
}

struct DaemonShared {
    inner: Mutex<DaemonInner>,
    history: Mutex<HistoryStore>,
    backend: Arc<dyn DaemonBackend>,
    events_tx: broadcast::Sender<DaemonEvent>,
    config_path: PathBuf,
    work_dir: PathBuf,
    notify_enabled: bool,
    hotkey_handle: Mutex<Option<HotkeyEngineHandle>>,
    mic_wake: Arc<Notify>,
}

impl DaemonShared {
    fn snapshot(&self) -> DaemonStatus {
        self.inner
            .lock()
            .expect("daemon state lock poisoned")
            .status
            .clone()
    }

    fn broadcast_state(&self, status: DaemonStatus) {
        let _ = self.events_tx.send(DaemonEvent::StateChanged(status));
    }

    fn broadcast_model_progress(&self, model: ModelStatus) {
        let _ = self.events_tx.send(DaemonEvent::ModelProgress(model));
    }

    fn emit_toast(&self, level: &str, title: &str, body: &str) {
        let _ = self.events_tx.send(DaemonEvent::Toast {
            level: level.to_string(),
            title: title.to_string(),
            body: body.to_string(),
        });
        send_desktop_notification(self.notify_enabled, level, title, body);
    }
}

struct TempWavGuard(PathBuf);

impl Drop for TempWavGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub async fn run_daemon(opts: DaemonOptions, shutdown: CancellationToken) -> Result<(), VoxError> {
    let config = Config::load(&opts.config_path)?;
    let history =
        HistoryStore::open_with_max_entries(&opts.history_path, config.history_max_entries)?;
    let custom_backend = opts.backend.is_some();
    let backend: Arc<dyn DaemonBackend> = opts
        .backend
        .unwrap_or_else(|| Arc::new(RealDaemonBackend::default()));

    let work_dir = prepare_socket_parent_and_work_dir(&opts.socket_path)?;

    prepare_socket_path(&opts.socket_path).await?;

    let listener = UnixListener::bind(&opts.socket_path).map_err(|err| {
        VoxError::Ipc(format!(
            "failed to bind daemon socket {}: {err}",
            opts.socket_path.display()
        ))
    })?;
    fs::set_permissions(&opts.socket_path, fs::Permissions::from_mode(0o600))?;

    let initial_mic = backend.mic_status(&config).await;
    let initial_hotkey = HotkeyStatus::from_config(&config);
    let initial_model = backend.model_status(&config);
    let initial_status = DaemonStatus {
        state: DaemonStateKind::Idle,
        session_id: 0,
        mic: initial_mic,
        last_latency_ms: None,
        last_text: None,
        active_repo: None,
        active_branch: None,
        provider: config.provider,
        hotkey: initial_hotkey,
        model: initial_model,
    };

    let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
    let shared = Arc::new(DaemonShared {
        inner: Mutex::new(DaemonInner {
            config: config.clone(),
            status: initial_status,
            active_cancel: None,
            active_stop: None,
            model_download_cancel: None,
            mic_manually_stopped: false,
            mic_warmup_cancel: None,
            mic_drop_notify_pending: false,
            mic_disconnect_notified: false,
        }),
        history: Mutex::new(history),
        backend,
        events_tx,
        config_path: opts.config_path,
        work_dir,
        notify_enabled: opts.notify_enabled && !notifications_suppressed_by_env(),
        hotkey_handle: Mutex::new(None),
        mic_wake: Arc::new(Notify::new()),
    });

    // Enable native evdev/uinput global hotkey engine only for real daemon runs (never grab host keyboard in tests).
    let hotkey_suppressed = custom_backend
        || std::env::var("VOXLINK_NO_HOTKEY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
    if !hotkey_suppressed {
        let (trig_tx, mut trig_rx) = tokio::sync::mpsc::unbounded_channel::<HotkeyTrigger>();
        let shared_for_status = Arc::clone(&shared);
        let handle = HotkeyEngineHandle::spawn(
            config.clone(),
            trig_tx,
            Arc::new(move |hk_status| {
                let st = {
                    let mut inner = shared_for_status
                        .inner
                        .lock()
                        .expect("daemon state lock poisoned");
                    inner.status.hotkey = hk_status;
                    inner.status.clone()
                };
                shared_for_status.broadcast_state(st);
            }),
        );
        {
            let mut slot = shared
                .hotkey_handle
                .lock()
                .expect("hotkey handle lock poisoned");
            *slot = Some(handle);
        }

        let shared_for_trig = Arc::clone(&shared);
        let shutdown_for_trig = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown_for_trig.cancelled() => break,
                    maybe_trig = trig_rx.recv() => {
                        match maybe_trig {
                            Some(HotkeyTrigger::StartRecording) => {
                                let _ = handle_record_start(&shared_for_trig);
                            }
                            Some(HotkeyTrigger::StopRecording) => {
                                let _ = handle_record_stop(&shared_for_trig);
                            }
                            Some(HotkeyTrigger::ToggleRecording) => {
                                let _ = handle_toggle(&shared_for_trig);
                            }
                            None => break,
                        }
                    }
                }
            }
        });
    }

    // Decoupled from VOXLINK_NO_HOTKEY so headless/no-hotkey daemons still warm up and
    // self-heal dropped Wi-Fi ADB/scrcpy links (and tests can opt in with a fast interval).
    let watchdog_interval = opts
        .mic_watchdog_interval
        .or_else(|| (!custom_backend).then_some(MIC_WATCHDOG_POLL_INTERVAL));
    if let Some(poll_interval) = watchdog_interval {
        let shared_for_watchdog = Arc::clone(&shared);
        let shutdown_for_watchdog = shutdown.clone();
        tokio::spawn(async move {
            run_mic_watchdog(shared_for_watchdog, shutdown_for_watchdog, poll_interval).await;
        });
    }

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _)) => {
                        let shared_clone = Arc::clone(&shared);
                        let shutdown_clone = shutdown.clone();
                        tokio::spawn(async move {
                            handle_client(stream, shared_clone, shutdown_clone).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!("daemon socket accept error: {err}");
                    }
                }
            }
        }
    }

    // Release keyboard grabs before shutting down.
    if let Some(mut hk) = shared
        .hotkey_handle
        .lock()
        .expect("hotkey handle lock poisoned")
        .take()
    {
        hk.shutdown();
    }

    // Cancel any active dictation/model download and stop owned scrcpy bridge before unlinking socket.
    let cfg_for_stop = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if let Some(cancel) = inner.active_cancel.take() {
            cancel.cancel();
        }
        if let Some(dl_cancel) = inner.model_download_cancel.take() {
            dl_cancel.cancel();
        }
        inner.active_stop = None;
        inner.status.state = DaemonStateKind::Idle;
        inner.config.clone()
    };
    shared.backend.unload_model();
    let _ = shared.backend.stop_mic(&cfg_for_stop).await;
    let _ = fs::remove_file(&opts.socket_path);
    Ok(())
}

fn is_shared_or_foreign_dir(dir: &Path, meta: &fs::Metadata, euid: u32) -> bool {
    let mode = meta.mode();
    let is_owned = meta.uid() == euid;
    let is_sticky = (mode & 0o1000) != 0;
    let is_world_writable = (mode & 0o0002) != 0;
    let is_protected_dir = dir == Path::new("/")
        || dir == Path::new("/tmp")
        || dir == Path::new("/var/tmp")
        || dir == Path::new(".")
        || dirs::home_dir().as_deref() == Some(dir);
    !is_owned || is_sticky || is_world_writable || is_protected_dir
}

fn init_owned_private_dir(dir: &Path, euid: u32) -> Result<(), VoxError> {
    if fs::symlink_metadata(dir).is_err() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }

    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(VoxError::Ipc(format!(
            "private work directory {} is not a real directory",
            dir.display()
        )));
    }
    if meta.uid() != euid {
        return Err(VoxError::Ipc(format!(
            "private work directory {} is owned by uid {} instead of {}",
            dir.display(),
            meta.uid(),
            euid
        )));
    }
    if (meta.mode() & 0o777) != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn ensure_private_work_dir(euid: u32) -> Result<PathBuf, VoxError> {
    let mut candidates = Vec::new();
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = runtime_dir.trim();
        if !trimmed.is_empty() {
            let base = PathBuf::from(trimmed);
            if let Ok(base_meta) = fs::metadata(&base)
                && base_meta.is_dir()
                && base_meta.uid() == euid
                && (base_meta.mode() & 0o1002) == 0
            {
                candidates.push(base.join("voxlink"));
            }
        }
    }
    candidates.push(std::env::temp_dir().join(format!("voxlink-work-{euid}")));
    candidates
        .push(std::env::temp_dir().join(format!("voxlink-work-{euid}-{}", std::process::id())));

    let mut last_err = None;
    for candidate in candidates {
        match init_owned_private_dir(&candidate, euid) {
            Ok(()) => return Ok(candidate),
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        VoxError::Ipc("failed to initialize private daemon work directory".to_string())
    }))
}

fn prepare_socket_parent_and_work_dir(socket_path: &Path) -> Result<PathBuf, VoxError> {
    let socket_parent = socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let euid = unsafe { libc::geteuid() };

    if fs::symlink_metadata(socket_parent).is_err() {
        fs::create_dir_all(socket_parent)?;
    }

    let meta = fs::metadata(socket_parent)?;
    if !is_shared_or_foreign_dir(socket_parent, &meta, euid) {
        if (meta.mode() & 0o777) != 0o700 {
            fs::set_permissions(socket_parent, fs::Permissions::from_mode(0o700))?;
        }
        return Ok(socket_parent.to_path_buf());
    }

    // Never chmod shared/sticky/non-user-owned parent directories (e.g. /tmp);
    // keep the socket 0600 and isolate temp WAVs in a dedicated 0700 work_dir.
    ensure_private_work_dir(euid)
}

async fn prepare_socket_path(socket_path: &Path) -> Result<(), VoxError> {
    if fs::symlink_metadata(socket_path).is_err() {
        return Ok(());
    }

    let active = matches!(
        tokio::time::timeout(STALE_PROBE_TIMEOUT, UnixStream::connect(socket_path)).await,
        Ok(Ok(_))
    );

    if active {
        return Err(VoxError::Ipc(format!(
            "another voxlink daemon is already listening on {}",
            socket_path.display()
        )));
    }

    fs::remove_file(socket_path).map_err(|err| {
        VoxError::Ipc(format!(
            "failed to remove stale socket {}: {err}",
            socket_path.display()
        ))
    })
}

async fn handle_client(stream: UnixStream, shared: Arc<DaemonShared>, shutdown: CancellationToken) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    let read_res = (&mut reader)
        .take(MAX_REQ_LINE_BYTES)
        .read_line(&mut line)
        .await;

    let Ok(bytes) = read_res else {
        return;
    };
    if bytes == 0 {
        return;
    }

    let req: IpcRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(err) => {
            let _ = write_json_line(
                &mut write_half,
                &IpcResponse::Error {
                    message: format!("invalid request JSON: {err}"),
                },
            )
            .await;
            return;
        }
    };

    if matches!(req, IpcRequest::Subscribe) {
        let mut rx = shared.events_tx.subscribe();
        let initial = DaemonEvent::StateChanged(shared.snapshot());
        if write_json_line(&mut write_half, &initial).await.is_err() {
            return;
        }

        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                ev = rx.recv() => {
                    match ev {
                        Ok(event) => {
                            if write_json_line(&mut write_half, &event).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let resync = DaemonEvent::StateChanged(shared.snapshot());
                            if write_json_line(&mut write_half, &resync).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
        return;
    }

    let response = dispatch_request(req, &shared).await;
    let _ = write_json_line(&mut write_half, &response).await;
}

async fn write_json_line<T: Serialize>(
    write_half: &mut tokio::net::unix::OwnedWriteHalf,
    value: &T,
) -> Result<(), std::io::Error> {
    let mut line = serde_json::to_string(value).unwrap_or_else(|err| {
        tracing::error!("IPC JSON serialization failed: {err}");
        r#"{"type":"error","data":{"message":"serialization failed"}}"#.to_string()
    });
    line.push('\n');
    write_half.write_all(line.as_bytes()).await?;
    write_half.flush().await
}

async fn dispatch_request(req: IpcRequest, shared: &Arc<DaemonShared>) -> IpcResponse {
    match req {
        IpcRequest::Status => {
            let (should_probe, cfg) = {
                let inner = shared.inner.lock().expect("daemon state lock poisoned");
                (
                    inner.status.state == DaemonStateKind::Idle && inner.status.mic.active,
                    inner.config.clone(),
                )
            };
            if should_probe
                && shared.backend.probe_mic_alive(&cfg).await == Some(false)
            {
                let updated = {
                    let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                    if inner.status.state == DaemonStateKind::Idle && inner.status.mic.active {
                        inner.status.mic.active = false;
                        inner.status.mic.scrcpy_pid = None;
                        inner.mic_drop_notify_pending = true;
                        Some(inner.status.clone())
                    } else {
                        None
                    }
                };
                if let Some(st) = updated {
                    tracing::warn!("virtual mic bridge found dead on status check; waking watchdog");
                    shared.broadcast_state(st);
                    shared.mic_wake.notify_one();
                }
            }
            IpcResponse::Status(shared.snapshot())
        }

        IpcRequest::Toggle => handle_toggle(shared),

        IpcRequest::RecordStart => handle_record_start(shared),

        IpcRequest::RecordStop => handle_record_stop(shared),

        IpcRequest::Cancel => handle_cancel(shared),

        IpcRequest::MicStart { target } => {
            let explicit_target = target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let cfg = {
                let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                inner.mic_manually_stopped = false;
                if let Some(tok) = inner.mic_warmup_cancel.take() {
                    tok.cancel();
                }
                inner.config.clone()
            };
            match shared.backend.start_mic(&cfg, target).await {
                Ok(mic) => {
                    if let Some(ref pref) = explicit_target
                        && let Err(err) = persist_preferred_device(&shared.config_path, Some(pref))
                    {
                        tracing::warn!("failed to persist preferred_device '{pref}': {err}");
                    }
                    let status = {
                        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                        if let Some(pref) = explicit_target {
                            inner.config.preferred_device = Some(pref);
                        }
                        if mic.active {
                            inner.mic_drop_notify_pending = false;
                            inner.mic_disconnect_notified = false;
                        }
                        inner.status.mic = mic;
                        inner.status.clone()
                    };
                    shared.broadcast_state(status.clone());
                    IpcResponse::Status(status)
                }
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            }
        }

        IpcRequest::MicStop => {
            let cfg = {
                let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                inner.mic_manually_stopped = true;
                inner.mic_drop_notify_pending = false;
                inner.mic_disconnect_notified = false;
                if let Some(tok) = inner.mic_warmup_cancel.take() {
                    tok.cancel();
                }
                inner.config.clone()
            };
            match shared.backend.stop_mic(&cfg).await {
                Ok(mic) => {
                    let status = {
                        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                        inner.status.mic = mic;
                        inner.status.clone()
                    };
                    shared.broadcast_state(status.clone());
                    IpcResponse::Status(status)
                }
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            }
        }

        IpcRequest::MicPair { endpoint, code } => {
            match adb::pair_with_code(&endpoint, &code, PAIR_TIMEOUT).await {
                Ok(message) => IpcResponse::Ok { message },
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            }
        }

        IpcRequest::GetContext => {
            let glossary = {
                shared
                    .inner
                    .lock()
                    .expect("daemon state lock poisoned")
                    .config
                    .custom_glossary
                    .clone()
            };
            let backend = Arc::clone(&shared.backend);
            let ctx = tokio::task::spawn_blocking(move || {
                let win = backend.detect_focused_window();
                backend.extract_context(&win, &glossary)
            })
            .await
            .unwrap_or_default();
            IpcResponse::Context(ctx)
        }

        IpcRequest::ListHistory { query, limit } => {
            let store = shared.history.lock().expect("history lock poisoned");
            match store.list(query.as_deref(), limit) {
                Ok(entries) => IpcResponse::History(entries),
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            }
        }

        IpcRequest::DeleteHistory { id } => {
            let store = shared.history.lock().expect("history lock poisoned");
            match store.delete(id) {
                Ok(true) => IpcResponse::Ok {
                    message: format!("deleted entry #{id}"),
                },
                Ok(false) => IpcResponse::Error {
                    message: format!("entry #{id} not found"),
                },
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            }
        }

        IpcRequest::ClearHistory => {
            let store = shared.history.lock().expect("history lock poisoned");
            match store.clear() {
                Ok(n) => IpcResponse::Ok {
                    message: format!("cleared {n} history entries"),
                },
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            }
        }

        IpcRequest::ReloadConfig => match Config::load(&shared.config_path) {
            Ok(new_cfg) => {
                let max_entries = new_cfg.history_max_entries;
                {
                    let mut store = shared.history.lock().expect("history lock poisoned");
                    store.set_max_entries(max_entries);
                }
                if let Some(hk) = shared
                    .hotkey_handle
                    .lock()
                    .expect("hotkey handle lock poisoned")
                    .as_ref()
                {
                    hk.update_config(new_cfg.clone());
                }
                let refreshed_model = shared.backend.model_status(&new_cfg);
                let (status, should_unload) = {
                    let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                    let old_dir = inner.config.effective_parakeet_model_dir();
                    let new_dir = new_cfg.effective_parakeet_model_dir();
                    let should_unload =
                        new_cfg.provider != SttProvider::Parakeet || new_dir != old_dir;
                    inner.status.provider = new_cfg.provider;
                    inner.status.mic.source_name = new_cfg.virtual_mic_name.clone();
                    inner.status.hotkey.mode = new_cfg.hotkey_mode;
                    inner.status.hotkey.key = new_cfg.hotkey_key.clone();
                    inner.status.hotkey.hold_threshold_ms =
                        crate::hotkey::clamp_hold_threshold(new_cfg.hold_threshold_ms);
                    inner.status.hotkey.tap_passthrough = new_cfg.hotkey_tap_passthrough;
                    if !inner.status.model.downloading {
                        inner.status.model = refreshed_model;
                    }
                    inner.config = new_cfg;
                    (inner.status.clone(), should_unload)
                };
                if should_unload {
                    shared.backend.unload_model();
                }
                shared.broadcast_state(status.clone());
                IpcResponse::Status(status)
            }
            Err(err) => IpcResponse::Error {
                message: err.to_string(),
            },
        },

        IpcRequest::ModelDownload => {
            let start = {
                let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                if inner.status.model.downloading {
                    return IpcResponse::Status(inner.status.clone());
                }
                let cancel = CancellationToken::new();
                inner.model_download_cancel = Some(cancel.clone());
                inner.status.model.downloading = true;
                inner.status.model.downloaded_bytes = 0;
                inner.status.model.error = None;
                (inner.config.clone(), cancel, inner.status.clone())
            };
            let (cfg, cancel, status) = start;
            shared.broadcast_model_progress(status.model.clone());
            shared.broadcast_state(status.clone());

            let shared_task = Arc::clone(shared);
            tokio::spawn(async move {
                let shared_prog = Arc::clone(&shared_task);
                let on_progress: Arc<dyn Fn(u64, u64) + Send + Sync> =
                    Arc::new(move |downloaded, total| {
                        let model_snap = {
                            let mut inner = shared_prog
                                .inner
                                .lock()
                                .expect("daemon state lock poisoned");
                            inner.status.model.downloading = true;
                            inner.status.model.downloaded_bytes = downloaded;
                            if total > 0 {
                                inner.status.model.total_bytes = total;
                            }
                            inner.status.model.clone()
                        };
                        shared_prog.broadcast_model_progress(model_snap);
                    });

                let res = shared_task
                    .backend
                    .download_model(&cfg, cancel, on_progress)
                    .await;

                // Refresh disk status outside DaemonInner lock.
                let current_cfg = {
                    shared_task
                        .inner
                        .lock()
                        .expect("daemon state lock poisoned")
                        .config
                        .clone()
                };
                let refreshed = match &res {
                    Ok(st)
                        if current_cfg.effective_parakeet_model_dir()
                            == cfg.effective_parakeet_model_dir() =>
                    {
                        st.clone()
                    }
                    _ => shared_task.backend.model_status(&current_cfg),
                };

                let (final_status, toast) = {
                    let mut inner = shared_task
                        .inner
                        .lock()
                        .expect("daemon state lock poisoned");
                    inner.model_download_cancel = None;
                    let mut model = refreshed;
                    model.downloading = false;
                    let toast = match res {
                        Ok(_) => {
                            model.error = None;
                            (
                                "info",
                                "Parakeet model ready",
                                "Offline model downloaded".to_string(),
                            )
                        }
                        Err(VoxError::Cancelled) => {
                            model.error = None;
                            (
                                "info",
                                "Download cancelled",
                                "Parakeet model download cancelled".to_string(),
                            )
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            model.error = Some(msg.clone());
                            ("error", "Model download failed", msg)
                        }
                    };
                    inner.status.model = model;
                    (inner.status.clone(), toast)
                };

                shared_task.broadcast_model_progress(final_status.model.clone());
                shared_task.broadcast_state(final_status);
                shared_task.emit_toast(toast.0, toast.1, &toast.2);
            });

            IpcResponse::Status(status)
        }

        IpcRequest::ModelCancelDownload => {
            let cancel_tok = {
                let inner = shared.inner.lock().expect("daemon state lock poisoned");
                inner.model_download_cancel.clone()
            };
            if let Some(tok) = cancel_tok {
                tok.cancel();
                IpcResponse::Ok {
                    message: "Cancelled model download".to_string(),
                }
            } else {
                IpcResponse::Ok {
                    message: "No active model download".to_string(),
                }
            }
        }

        IpcRequest::ModelDelete => {
            enum DeleteGuard {
                BusyTranscribing,
                BusyDownloading(Option<CancellationToken>),
                Proceed(Box<Config>),
            }

            let action = {
                let inner = shared.inner.lock().expect("daemon state lock poisoned");
                if inner.status.state == DaemonStateKind::Transcribing
                    && inner.config.provider == SttProvider::Parakeet
                {
                    DeleteGuard::BusyTranscribing
                } else if inner.status.model.downloading {
                    DeleteGuard::BusyDownloading(inner.model_download_cancel.clone())
                } else {
                    DeleteGuard::Proceed(Box::new(inner.config.clone()))
                }
            };

            match action {
                DeleteGuard::BusyTranscribing => IpcResponse::Error {
                    message: "Cannot delete Parakeet model while transcription is in progress"
                        .to_string(),
                },
                DeleteGuard::BusyDownloading(tok) => {
                    if let Some(cancel) = tok {
                        cancel.cancel();
                    }
                    IpcResponse::Error {
                        message:
                            "Model download in progress — cancelled download; retry delete once stopped"
                                .to_string(),
                    }
                }
                DeleteGuard::Proceed(cfg) => {
                    shared.backend.unload_model();
                    if let Err(err) = shared.backend.delete_model(&cfg) {
                        return IpcResponse::Error {
                            message: err.to_string(),
                        };
                    }
                    let refreshed = shared.backend.model_status(&cfg);
                    let status = {
                        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                        if !inner.status.model.downloading {
                            inner.status.model = refreshed;
                        }
                        inner.status.clone()
                    };
                    shared.broadcast_model_progress(status.model.clone());
                    shared.broadcast_state(status.clone());
                    IpcResponse::Status(status)
                }
            }
        }

        IpcRequest::Subscribe => IpcResponse::Ok {
            message: "subscribed".to_string(),
        },
    }
}

fn handle_record_start(shared: &Arc<DaemonShared>) -> IpcResponse {
    let start_action = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.state != DaemonStateKind::Idle {
            return IpcResponse::Status(inner.status.clone());
        }
        inner.status.session_id += 1;
        let session_id = inner.status.session_id;
        let cancel = CancellationToken::new();
        let stop = CancellationToken::new();
        inner.mic_manually_stopped = false;
        inner.status.state = DaemonStateKind::Connecting;
        inner.active_cancel = Some(cancel.clone());
        inner.active_stop = Some(stop.clone());
        (
            session_id,
            inner.config.clone(),
            cancel,
            stop,
            inner.status.clone(),
        )
    };
    let (session_id, cfg, cancel, stop, status) = start_action;
    shared.broadcast_state(status.clone());
    let shared_task = Arc::clone(shared);
    tokio::spawn(async move {
        run_dictation_session(shared_task, session_id, cfg, cancel, stop).await;
    });
    IpcResponse::Status(status)
}

fn handle_record_stop(shared: &Arc<DaemonShared>) -> IpcResponse {
    enum StopAction {
        StopRecording {
            stop: Option<CancellationToken>,
            status: DaemonStatus,
        },
        CancelConnecting,
        Noop(DaemonStatus),
    }

    let action = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        match inner.status.state {
            DaemonStateKind::Recording => {
                let stop = inner.active_stop.take();
                inner.status.state = DaemonStateKind::Transcribing;
                StopAction::StopRecording {
                    stop,
                    status: inner.status.clone(),
                }
            }
            DaemonStateKind::Connecting => StopAction::CancelConnecting,
            DaemonStateKind::Idle | DaemonStateKind::Transcribing => {
                StopAction::Noop(inner.status.clone())
            }
        }
    };

    match action {
        StopAction::StopRecording { stop, status } => {
            if let Some(tok) = stop {
                tok.cancel();
            }
            shared.broadcast_state(status.clone());
            IpcResponse::Status(status)
        }
        StopAction::CancelConnecting => {
            let resp = handle_cancel(shared);
            // Keep warming up the virtual mic in the background so a brief hold-release
            // during cold reconnect doesn't leave the next press stuck in Connecting again.
            shared.mic_wake.notify_one();
            resp
        }
        StopAction::Noop(status) => IpcResponse::Status(status),
    }
}

fn handle_toggle(shared: &Arc<DaemonShared>) -> IpcResponse {
    enum ToggleAction {
        StartSession {
            session_id: u64,
            cfg: Box<Config>,
            cancel: CancellationToken,
            stop: CancellationToken,
            status: DaemonStatus,
        },
        StopRecording {
            stop: Option<CancellationToken>,
            status: DaemonStatus,
        },
        Noop {
            status: DaemonStatus,
        },
    }

    let action = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        match inner.status.state {
            DaemonStateKind::Idle => {
                inner.status.session_id += 1;
                let session_id = inner.status.session_id;
                let cancel = CancellationToken::new();
                let stop = CancellationToken::new();
                inner.mic_manually_stopped = false;
                inner.status.state = DaemonStateKind::Connecting;
                inner.active_cancel = Some(cancel.clone());
                inner.active_stop = Some(stop.clone());
                ToggleAction::StartSession {
                    session_id,
                    cfg: Box::new(inner.config.clone()),
                    cancel,
                    stop,
                    status: inner.status.clone(),
                }
            }
            DaemonStateKind::Recording => {
                let stop = inner.active_stop.take();
                inner.status.state = DaemonStateKind::Transcribing;
                ToggleAction::StopRecording {
                    stop,
                    status: inner.status.clone(),
                }
            }
            DaemonStateKind::Connecting | DaemonStateKind::Transcribing => ToggleAction::Noop {
                status: inner.status.clone(),
            },
        }
    };

    match action {
        ToggleAction::StartSession {
            session_id,
            cfg,
            cancel,
            stop,
            status,
        } => {
            shared.broadcast_state(status.clone());
            let shared_task = Arc::clone(shared);
            tokio::spawn(async move {
                run_dictation_session(shared_task, session_id, *cfg, cancel, stop).await;
            });
            IpcResponse::Status(status)
        }
        ToggleAction::StopRecording { stop, status } => {
            if let Some(tok) = stop {
                tok.cancel();
            }
            shared.broadcast_state(status.clone());
            IpcResponse::Status(status)
        }
        ToggleAction::Noop { status } => IpcResponse::Status(status),
    }
}

fn handle_cancel(shared: &Arc<DaemonShared>) -> IpcResponse {
    let (cancelled_active, cancel_tok, status) = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.state == DaemonStateKind::Idle {
            (false, None, inner.status.clone())
        } else {
            let tok = inner.active_cancel.take();
            inner.active_stop = None;
            // Advance session_id so any in-flight worker can never commit or paste.
            inner.status.session_id += 1;
            inner.status.state = DaemonStateKind::Idle;
            (true, tok, inner.status.clone())
        }
    };

    if let Some(tok) = cancel_tok {
        tok.cancel();
    }

    if cancelled_active {
        shared.broadcast_state(status.clone());
        shared.emit_toast("info", "Cancelled", "Dictation cancelled");
    }

    IpcResponse::Status(status)
}

async fn run_dictation_session(
    shared: Arc<DaemonShared>,
    session_id: u64,
    cfg: Config,
    cancel: CancellationToken,
    stop: CancellationToken,
) {
    // 1. Kick off focused-window + Git-context extraction in parallel so recording never
    // waits on `niri` / `git` subprocesses before capturing opening syllables.
    let backend_ctx = Arc::clone(&shared.backend);
    let glossary = cfg.custom_glossary.clone();
    let ctx_task = tokio::task::spawn_blocking(move || {
        let win = backend_ctx.detect_focused_window();
        let ctx = backend_ctx.extract_context(&win, &glossary);
        (win, ctx)
    });

    // 2. Ensure Android virtual mic or hardware mic fallback.
    let source_name = match shared.backend.ensure_mic_source(&cfg, cancel.clone()).await {
        Ok(src) => src,
        Err(VoxError::Cancelled) => {
            ctx_task.abort();
            return;
        }
        Err(err) => {
            ctx_task.abort();
            let (title, body) = mic_unavailable_toast(cfg.ui_language, &err);
            finish_session_with_error(&shared, session_id, title, &body);
            return;
        }
    };

    if !is_session_active(&shared, session_id, &cancel) {
        ctx_task.abort();
        return;
    }

    // 3. Start recording immediately (uses 0 ms pre-roll tap when available on voxlink_mic).
    let out_wav = shared
        .work_dir
        .join(format!("rec-{}-{session_id}.wav", std::process::id()));
    let _wav_guard = TempWavGuard(out_wav.clone());

    let (rms_tx, mut rms_rx) = watch::channel(0.0_f32);
    let session = match shared.backend.start_recording(
        &source_name,
        out_wav.clone(),
        cfg.max_record_secs,
        Some(rms_tx),
    ) {
        Ok(s) => s,
        Err(err) => {
            ctx_task.abort();
            finish_session_with_error(&shared, session_id, "Recording error", &err.to_string());
            return;
        }
    };

    // Bridge daemon cancel/stop tokens into the recorder's own tokens.
    let rec_stop = session.stop_token();
    let rec_cancel = session.cancel_token();
    let stop_bridge = tokio::spawn({
        let stop = stop.clone();
        let cancel = cancel.clone();
        let rec_cancel = rec_cancel.clone();
        async move {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => rec_cancel.cancel(),
                _ = stop.cancelled() => rec_stop.cancel(),
            }
        }
    });

    // Forward RMS updates to subscribed GUI/HUD clients.
    let events_tx = shared.events_tx.clone();
    let rms_cancel = cancel.clone();
    let rms_forwarder = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = rms_cancel.cancelled() => break,
                changed = rms_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let rms = *rms_rx.borrow();
                    let db = if rms <= 0.0 {
                        -96.0
                    } else {
                        (20.0 * rms.log10()).clamp(-96.0, 0.0)
                    };
                    let _ = events_tx.send(DaemonEvent::RmsLevel { rms, db });
                }
            }
        }
    });

    // Transition Connecting -> Recording atomically if still current session.
    let recording_status = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.session_id != session_id || cancel.is_cancelled() {
            None
        } else {
            inner.status.mic.source_name = source_name.clone();
            inner.status.mic.active = source_name == cfg.virtual_mic_name;
            if inner.status.mic.active {
                inner.mic_drop_notify_pending = false;
                inner.mic_disconnect_notified = false;
            }
            inner.status.state = DaemonStateKind::Recording;
            Some(inner.status.clone())
        }
    };

    if let Some(status) = recording_status {
        shared.broadcast_state(status);
        shared.emit_toast("info", "Listening", &format!("Source: {source_name}"));
    } else {
        ctx_task.abort();
        stop_bridge.abort();
        rms_forwarder.abort();
        rec_cancel.cancel();
        let _ = session.wait().await;
        return;
    }

    // Refresh full mic metadata asynchronously after recording is already running.
    let shared_for_mic = Arc::clone(&shared);
    let cfg_for_mic = cfg.clone();
    let cancel_for_mic = cancel.clone();
    tokio::spawn(async move {
        let updated_mic = shared_for_mic.backend.mic_status(&cfg_for_mic).await;
        let maybe_status = {
            let mut inner = shared_for_mic
                .inner
                .lock()
                .expect("daemon state lock poisoned");
            if inner.status.session_id == session_id && !cancel_for_mic.is_cancelled() {
                inner.status.mic = updated_mic;
                Some(inner.status.clone())
            } else {
                None
            }
        };
        if let Some(st) = maybe_status {
            shared_for_mic.broadcast_state(st);
        }
    });

    // Wait for recording to stop (via second Toggle, RecordStop, max_record_secs cap, or Cancel).
    let clip = match session.wait().await {
        Ok(c) => {
            stop_bridge.abort();
            rms_forwarder.abort();
            c
        }
        Err(VoxError::Cancelled) => {
            ctx_task.abort();
            stop_bridge.abort();
            rms_forwarder.abort();
            return;
        }
        Err(err) => {
            ctx_task.abort();
            stop_bridge.abort();
            rms_forwarder.abort();
            finish_session_with_error(&shared, session_id, "Recording error", &err.to_string());
            return;
        }
    };

    if !is_session_active(&shared, session_id, &cancel) {
        ctx_task.abort();
        return;
    }

    // Collect parallel Git context (normally already completed while user was speaking).
    let (focused_win, git_ctx) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        res = ctx_task => res.unwrap_or_default(),
    };
    {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.session_id == session_id && !cancel.is_cancelled() {
            inner.status.active_repo = git_ctx.repo_name.clone();
            inner.status.active_branch = git_ctx.branch.clone();
        }
    }

    // Ensure state is Transcribing (handles auto-cap where user didn't press second Toggle).
    {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.session_id != session_id || cancel.is_cancelled() {
            return;
        }
        if inner.status.state != DaemonStateKind::Transcribing {
            inner.status.state = DaemonStateKind::Transcribing;
            inner.active_stop = None;
            let status = inner.status.clone();
            drop(inner);
            shared.broadcast_state(status);
        }
    }

    // 4. Prepare audio upload (rejects too-short clips, optional Opus compression for cloud STT).
    let backend_prep = Arc::clone(&shared.backend);
    let wav_for_prep = clip.wav_path.clone();
    let provider_for_prep = cfg.provider;
    let upload = match tokio::task::spawn_blocking(move || {
        backend_prep.prepare_upload(&wav_for_prep, provider_for_prep)
    })
    .await
    {
        Ok(Ok(up)) => up,
        Ok(Err(VoxError::RecordingTooShort)) => {
            finish_session_idle(
                &shared,
                session_id,
                Some(("info", "Too short", "Recording too short")),
            );
            return;
        }
        Ok(Err(err)) => {
            finish_session_with_error(&shared, session_id, "Audio error", &err.to_string());
            return;
        }
        Err(err) => {
            finish_session_with_error(&shared, session_id, "Audio error", &err.to_string());
            return;
        }
    };

    if !is_session_active(&shared, session_id, &cancel) {
        return;
    }

    // 5. Transcribe via configured STT backend (racing against cancel token).
    let stt_req = SttRequest {
        audio: upload,
        prompt: git_ctx.prompt.clone(),
        language: cfg.language.clone(),
    };
    let stt_res = match shared
        .backend
        .transcribe(&cfg, stt_req, cancel.clone())
        .await
    {
        Ok(r) => r,
        Err(VoxError::Cancelled) => return,
        Err(err) => {
            finish_session_with_error(
                &shared,
                session_id,
                "Transcription failed",
                &err.to_string(),
            );
            return;
        }
    };

    if !is_session_active(&shared, session_id, &cancel) {
        return;
    }

    if stt_res.dropped_as_silence || stt_res.text.is_empty() {
        finish_session_idle(
            &shared,
            session_id,
            Some(("info", "Silence", "No speech detected")),
        );
        return;
    }

    // 6. Re-detect the focused window right before pasting (user may have switched
    // between terminal and GUI app while talking), falling back to initial if unknown.
    let backend_win = Arc::clone(&shared.backend);
    let live_win = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        res = tokio::task::spawn_blocking(move || backend_win.detect_focused_window()) => {
            res.unwrap_or_default()
        }
    };

    // Final race-check right before pasting so a cancelled session NEVER injects text.
    if !is_session_active(&shared, session_id, &cancel) {
        return;
    }

    let paste_app_id = if live_win.compositor != inject::CompositorKind::Unknown
        || !live_win.app_id.trim().is_empty()
    {
        &live_win.app_id
    } else {
        &focused_win.app_id
    };
    let shortcut = inject::classify_paste_shortcut(paste_app_id, cfg.paste_mode);
    let auto_enter = cfg.auto_enter;
    let text_to_paste = stt_res.text.clone();
    let backend_inject = Arc::clone(&shared.backend);
    let inject_res = tokio::task::spawn_blocking(move || {
        backend_inject.inject_text_with_options(&text_to_paste, shortcut, auto_enter)
    })
    .await;

    match inject_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            finish_session_with_error(&shared, session_id, "Paste failed", &err.to_string());
            return;
        }
        Err(err) => {
            finish_session_with_error(&shared, session_id, "Paste failed", &err.to_string());
            return;
        }
    }

    // 7. Commit to SQLite history and transition back to Idle.
    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let new_entry = NewEntry {
        text: stt_res.text.clone(),
        language: cfg.language.clone(),
        provider: stt_res.provider_label.clone(),
        model: cfg.model.clone(),
        duration_ms: clip.duration_ms,
        latency_ms: stt_res.latency_ms,
        git_repo: git_ctx.repo_name.clone(),
        git_branch: git_ctx.branch.clone(),
        created_at: Some(created_at),
    };

    let saved_entry = {
        let store = shared.history.lock().expect("history lock poisoned");
        store.insert(&new_entry).ok().map(|id| HistoryEntry {
            id,
            created_at,
            text: new_entry.text,
            language: new_entry.language,
            provider: new_entry.provider,
            model: new_entry.model,
            duration_ms: new_entry.duration_ms,
            latency_ms: new_entry.latency_ms,
            git_repo: new_entry.git_repo,
            git_branch: new_entry.git_branch,
        })
    };

    let final_status = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.session_id != session_id || cancel.is_cancelled() {
            return;
        }
        inner.status.state = DaemonStateKind::Idle;
        inner.active_cancel = None;
        inner.active_stop = None;
        inner.status.last_latency_ms = Some(stt_res.latency_ms);
        inner.status.last_text = Some(stt_res.text.clone());
        inner.status.clone()
    };

    if let Some(entry) = saved_entry {
        let _ = shared.events_tx.send(DaemonEvent::DictationDone(entry));
    }
    shared.broadcast_state(final_status);

    let preview: String = stt_res.text.chars().take(90).collect();
    shared.emit_toast(
        "info",
        &format!("Pasted ({} ms)", stt_res.latency_ms),
        &preview,
    );
}

fn is_session_active(shared: &DaemonShared, session_id: u64, cancel: &CancellationToken) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    let inner = shared.inner.lock().expect("daemon state lock poisoned");
    inner.status.session_id == session_id
}

fn finish_session_idle(shared: &DaemonShared, session_id: u64, toast: Option<(&str, &str, &str)>) {
    let status = {
        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
        if inner.status.session_id != session_id {
            return;
        }
        inner.status.state = DaemonStateKind::Idle;
        inner.active_cancel = None;
        inner.active_stop = None;
        inner.status.clone()
    };
    shared.broadcast_state(status);
    if let Some((level, title, body)) = toast {
        shared.emit_toast(level, title, body);
    }
}

async fn run_mic_watchdog(
    shared: Arc<DaemonShared>,
    shutdown: CancellationToken,
    poll_interval: Duration,
) {
    let initial_backoff = poll_interval.min(MIC_RECONNECT_INITIAL_BACKOFF);
    let max_backoff = (initial_backoff * 12).min(MIC_RECONNECT_MAX_BACKOFF);
    let mut backoff = initial_backoff;
    let mut next_reconnect_at = tokio::time::Instant::now();
    let mut first_run = true;

    loop {
        if !first_run {
            let woken = tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = shared.mic_wake.notified() => true,
                _ = tokio::time::sleep(poll_interval) => false,
            };
            if woken {
                next_reconnect_at = tokio::time::Instant::now();
                backoff = initial_backoff;
            }
        }
        first_run = false;

        let (skip, cfg, cached_active) = {
            let inner = shared.inner.lock().expect("daemon state lock poisoned");
            (
                inner.status.state != DaemonStateKind::Idle || inner.mic_manually_stopped,
                inner.config.clone(),
                inner.status.mic.active,
            )
        };
        if skip {
            continue;
        }

        match shared.backend.probe_mic_alive(&cfg).await {
            Some(true) => {
                backoff = initial_backoff;
                {
                    let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                    inner.mic_drop_notify_pending = false;
                    inner.mic_disconnect_notified = false;
                }
                if !cached_active {
                    let mic = shared.backend.mic_status(&cfg).await;
                    let st = {
                        let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                        if inner.status.mic != mic {
                            inner.status.mic = mic;
                            Some(inner.status.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(status) = st {
                        shared.broadcast_state(status);
                    }
                }
                continue;
            }
            None => continue,
            Some(false) => {}
        }

        if cached_active {
            tracing::warn!("virtual mic bridge dropped; marking idle and scheduling reconnect");
            let st = {
                let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                if inner.status.state == DaemonStateKind::Idle && inner.status.mic.active {
                    inner.status.mic.active = false;
                    inner.status.mic.scrcpy_pid = None;
                    inner.mic_drop_notify_pending = true;
                    Some(inner.status.clone())
                } else {
                    None
                }
            };
            if let Some(status) = st {
                shared.broadcast_state(status);
            }
        }

        let now = tokio::time::Instant::now();
        if now < next_reconnect_at {
            continue;
        }

        let warmup_cancel = shutdown.child_token();
        {
            let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
            if inner.status.state != DaemonStateKind::Idle || inner.mic_manually_stopped {
                continue;
            }
            inner.mic_warmup_cancel = Some(warmup_cancel.clone());
        }

        let res = shared
            .backend
            .ensure_mic_source(&cfg, warmup_cancel.clone())
            .await;

        {
            let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
            inner.mic_warmup_cancel = None;
        }

        if shutdown.is_cancelled() {
            break;
        }

        match res {
            Ok(source) if source == cfg.virtual_mic_name => {
                let mic = shared.backend.mic_status(&cfg).await;
                if mic.active {
                    backoff = initial_backoff;
                } else {
                    next_reconnect_at = tokio::time::Instant::now() + backoff;
                    backoff = (backoff * 2).min(max_backoff);
                }
                let should_publish = {
                    let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                    if mic.active {
                        inner.mic_drop_notify_pending = false;
                        inner.mic_disconnect_notified = false;
                    }
                    if !inner.mic_manually_stopped && inner.status.mic != mic {
                        inner.status.mic = mic;
                        Some(inner.status.clone())
                    } else {
                        None
                    }
                };
                if let Some(st) = should_publish {
                    shared.broadcast_state(st);
                }
            }
            Ok(fallback_hw) => {
                // Hardware mic fallback means the Android virtual mic bridge is still down;
                // back off exponentially instead of entering a tight reconnect/broadcast storm.
                tracing::warn!(
                    "virtual mic unavailable (host fallback '{fallback_hw}'); retrying in {}s",
                    backoff.as_secs()
                );
                let mic = shared.backend.mic_status(&cfg).await;
                let should_publish = {
                    let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
                    if !inner.mic_manually_stopped && inner.status.mic != mic {
                        inner.status.mic = mic;
                        Some(inner.status.clone())
                    } else {
                        None
                    }
                };
                if let Some(st) = should_publish {
                    shared.broadcast_state(st);
                }
                if take_pending_mic_drop_notify(&shared) {
                    let (title, body) = mic_disconnected_toast(cfg.ui_language);
                    shared.emit_toast("warn", title, body);
                }
                next_reconnect_at = tokio::time::Instant::now() + backoff;
                backoff = (backoff * 2).min(max_backoff);
            }
            Err(VoxError::Cancelled) => {
                next_reconnect_at = tokio::time::Instant::now() + initial_backoff;
            }
            Err(err) => {
                tracing::warn!(
                    "virtual mic watchdog reconnect failed (retry in {}s): {err}",
                    backoff.as_secs()
                );
                if take_pending_mic_drop_notify(&shared) {
                    let (title, body) = mic_disconnected_toast(cfg.ui_language);
                    shared.emit_toast("warn", title, body);
                }
                next_reconnect_at = tokio::time::Instant::now() + backoff;
                backoff = (backoff * 2).min(max_backoff);
            }
        }
    }
}

fn persist_preferred_device(config_path: &Path, device: Option<&str>) -> Result<(), VoxError> {
    let mut on_disk = Config::load(config_path)?;
    let next = device
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if on_disk.preferred_device == next {
        return Ok(());
    }
    on_disk.preferred_device = next;
    on_disk.save(config_path)
}

fn finish_session_with_error(shared: &DaemonShared, session_id: u64, title: &str, body: &str) {
    tracing::warn!(session_id, title, body, "dictation session failed");
    finish_session_idle(shared, session_id, Some(("error", title, body)));
}

fn mic_unavailable_toast(lang: crate::config::UiLang, err: &VoxError) -> (&'static str, String) {
    use crate::config::UiLang;
    let title = match lang {
        UiLang::Ru => "Микрофон недоступен",
        UiLang::En => "Microphone unavailable",
        UiLang::Es => "Micrófono no disponible",
        UiLang::De => "Mikrofon nicht verfügbar",
        UiLang::Fr => "Micro indisponible",
        UiLang::Zh => "麦克风不可用",
    };
    let body = if matches!(err, VoxError::NoMicrophone) {
        match lang {
            UiLang::Ru => "Нет активного микрофона. Включите Отладку по Wi-Fi на телефоне, подключите USB или системный микрофон.".to_string(),
            UiLang::En => "No microphone available. Enable Wireless Debugging on your phone, connect USB, or attach a system mic.".to_string(),
            UiLang::Es => "No hay micrófono disponible. Activa Depuración inalámbrica en tu teléfono, conecta USB o un micrófono.".to_string(),
            UiLang::De => "Kein Mikrofon verfügbar. Aktiviere WLAN-Debugging auf dem Telefon, verbinde USB oder ein Mikrofon.".to_string(),
            UiLang::Fr => "Aucun micro disponible. Activez le débogage sans fil sur le téléphone, branchez l'USB ou un micro.".to_string(),
            UiLang::Zh => "没有可用的麦克风。请在手机上开启无线调试、连接 USB 或接入系统麦克风。".to_string(),
        }
    } else {
        err.to_string()
    };
    (title, body)
}

fn mic_disconnected_toast(lang: crate::config::UiLang) -> (&'static str, &'static str) {
    use crate::config::UiLang;
    match lang {
        UiLang::Ru => (
            "Микрофон телефона отключился",
            "Связь по ADB прервалась. Включите Отладку по Wi-Fi или подключите USB.",
        ),
        UiLang::En => (
            "Phone microphone disconnected",
            "ADB audio link dropped. Enable Wireless Debugging or plug in USB.",
        ),
        UiLang::Es => (
            "Micrófono del teléfono desconectado",
            "Se perdió el enlace ADB. Activa Depuración inalámbrica o conecta USB.",
        ),
        UiLang::De => (
            "Telefon-Mikrofon getrennt",
            "ADB-Audioverbindung abgebrochen. Aktiviere WLAN-Debugging oder verbinde USB.",
        ),
        UiLang::Fr => (
            "Micro du téléphone déconnecté",
            "Lien audio ADB perdu. Activez le débogage sans fil ou branchez l'USB.",
        ),
        UiLang::Zh => (
            "手机麦克风已断开",
            "ADB 音频连接中断。请开启无线调试或连接 USB。",
        ),
    }
}

fn notifications_suppressed_by_env() -> bool {
    std::env::var("VOXLINK_NO_NOTIFY").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn info_notifications_enabled_by_env() -> bool {
    std::env::var("VOXLINK_NOTIFY_ALL").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn take_pending_mic_drop_notify(shared: &DaemonShared) -> bool {
    let mut inner = shared.inner.lock().expect("daemon state lock poisoned");
    if inner.mic_drop_notify_pending && !inner.mic_disconnect_notified && !inner.mic_manually_stopped
    {
        inner.mic_drop_notify_pending = false;
        inner.mic_disconnect_notified = true;
        true
    } else {
        false
    }
}

fn should_send_desktop_notification_with(
    enabled: bool,
    suppressed: bool,
    notify_all: bool,
    level: &str,
) -> bool {
    if !enabled || suppressed {
        return false;
    }
    matches!(level, "error" | "warn") || notify_all
}

fn should_send_desktop_notification(enabled: bool, level: &str) -> bool {
    should_send_desktop_notification_with(
        enabled,
        notifications_suppressed_by_env(),
        info_notifications_enabled_by_env(),
        level,
    )
}

fn send_desktop_notification(enabled: bool, level: &str, title: &str, body: &str) {
    if !should_send_desktop_notification(enabled, level) {
        return;
    }
    let level = level.to_string();
    let title = title.to_string();
    let body = body.to_string();
    tokio::task::spawn_blocking(move || {
        // Stable replace IDs keep repeated hotkey errors from stacking duplicate popups.
        let (replace_id, urgency, timeout_ms) = match level.as_str() {
            "error" => (0x564F_5801, notify_rust::Urgency::Critical, 5000),
            "warn" => (0x564F_5802, notify_rust::Urgency::Normal, 4500),
            _ => (0x564F_5803, notify_rust::Urgency::Low, 2500),
        };
        if let Err(err) = notify_rust::Notification::new()
            .id(replace_id)
            .appname("VoxLink")
            .icon("voxlink")
            .summary(&title)
            .body(&body)
            .urgency(urgency)
            .timeout(notify_rust::Timeout::Milliseconds(timeout_ms))
            .show()
        {
            tracing::debug!("desktop notification failed: {err}");
        }
    });
}

#[cfg(test)]
mod notification_policy_tests {
    use super::*;
    use crate::config::UiLang;

    #[test]
    fn desktop_notification_policy_defaults_to_warn_and_error() {
        assert!(should_send_desktop_notification_with(true, false, false, "error"));
        assert!(should_send_desktop_notification_with(true, false, false, "warn"));
        assert!(!should_send_desktop_notification_with(true, false, false, "info"));
        assert!(should_send_desktop_notification_with(true, false, true, "info"));
        assert!(!should_send_desktop_notification_with(true, true, true, "error"));
        assert!(!should_send_desktop_notification_with(true, true, false, "warn"));
        assert!(!should_send_desktop_notification_with(false, false, true, "error"));
        assert!(!should_send_desktop_notification_with(false, false, false, "warn"));
    }

    #[test]
    fn mic_toasts_are_actionable_in_all_supported_ui_languages() {
        for lang in UiLang::ALL {
            let (title, body) = mic_unavailable_toast(lang, &VoxError::NoMicrophone);
            assert!(!title.is_empty());
            assert!(body.contains("USB"), "missing USB hint for {lang:?}: {body}");
            let (d_title, d_body) = mic_disconnected_toast(lang);
            assert!(!d_title.is_empty());
            assert!(d_body.contains("ADB"), "missing ADB hint for {lang:?}: {d_body}");
        }
    }
}

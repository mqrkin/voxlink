use std::collections::HashSet;
use std::fs::{self, File};
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use voxlink::audio::{RecordedClip, UploadAudio};
use voxlink::config::{Config, SttProvider, ThemeMode};
use voxlink::daemon::{
    DaemonBackend, DaemonOptions, DaemonStateKind, RecordingSession, run_daemon,
};
use voxlink::error::VoxError;
use voxlink::git_context::GitContext;
use voxlink::gui::headless::render_screenshots;
use voxlink::gui::views::{GuiAction, render_main_ui};
use voxlink::gui::widgets::BadgeTone;
use voxlink::gui::{GuiIpcClient, GuiIpcConfig, GuiState, GuiTab};
use voxlink::history::{HistoryStore, NewEntry};
use voxlink::inject::{CompositorKind, FocusedWindow, PasteShortcut};
use voxlink::mic::MicStatus;
use voxlink::parakeet::ModelStatus;
use voxlink::stt::{SttRequest, SttResult};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "voxlink-headless-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn offscreen_wgpu_renders_all_six_pngs_with_real_ui_content() {
    let env_dir = std::env::var_os("VOXLINK_TEST_SHOT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let (out_dir, cleanup) = match env_dir {
        Some(dir) => {
            fs::create_dir_all(&dir).expect("create VOXLINK_TEST_SHOT_DIR");
            (dir, false)
        }
        None => (make_temp_dir("shots"), true),
    };
    let written = render_screenshots(&out_dir).expect("offscreen render must succeed");

    let expected: &[(&str, u32, u32)] = &[
        ("dashboard-dark.png", 1120, 720),
        ("dashboard-light.png", 1120, 720),
        ("pairing-dark.png", 1120, 720),
        ("history-dark.png", 1120, 720),
        ("settings-dark.png", 1120, 720),
        ("hud-dark.png", 340, 76),
    ];

    assert_eq!(written.len(), expected.len());

    let mut dark_luma = 0.0_f64;
    let mut light_luma = 0.0_f64;

    for &(name, exp_w, exp_h) in expected {
        let path = out_dir.join(name);
        assert!(path.is_file(), "missing rendered PNG {}", path.display());

        let file = File::open(&path).expect("open rendered png");
        let decoder = png::Decoder::new(BufReader::new(file));
        let mut reader = decoder.read_info().expect("decode png header");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("buffer size")];
        let info = reader.next_frame(&mut buf).expect("decode png pixels");

        assert_eq!(info.width, exp_w, "width mismatch for {name}");
        assert_eq!(info.height, exp_h, "height mismatch for {name}");
        assert_eq!(info.color_type, png::ColorType::Rgba);

        let bytes = &buf[..info.buffer_size()];
        let mut unique_rgb: HashSet<(u8, u8, u8)> = HashSet::new();
        let mut min_luma = 255u8;
        let mut max_luma = 0u8;
        let mut sum_luma = 0u64;
        let mut pixel_count = 0u64;

        for px in bytes.as_chunks::<4>().0 {
            unique_rgb.insert((px[0], px[1], px[2]));
            let luma = ((u16::from(px[0]) * 54 + u16::from(px[1]) * 183 + u16::from(px[2]) * 19)
                >> 8) as u8;
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);
            sum_luma += u64::from(luma);
            pixel_count += 1;
        }

        assert!(
            unique_rgb.len() > 50,
            "{name} has too few distinct colors ({}) — UI may not have rendered",
            unique_rgb.len()
        );
        assert!(
            max_luma.saturating_sub(min_luma) >= 80,
            "{name} has near-uniform luminance (min={min_luma}, max={max_luma})"
        );

        let avg = sum_luma as f64 / pixel_count.max(1) as f64;
        if name == "dashboard-dark.png" {
            dark_luma = avg;
        } else if name == "dashboard-light.png" {
            light_luma = avg;
        }
    }

    assert!(
        light_luma > dark_luma + 100.0,
        "expected Light dashboard avg luma ({light_luma:.1}) to be much brighter than Dark ({dark_luma:.1})"
    );

    if cleanup {
        let _ = fs::remove_dir_all(&out_dir);
    }
}

#[test]
fn offscreen_render_rejects_unwritable_output_dir_cleanly() {
    let err = render_screenshots(Path::new("/proc/voxlink-nope"))
        .expect_err("unwritable /proc directory must return Err");
    assert!(
        matches!(err, VoxError::Io(_)),
        "expected VoxError::Io, got {err:?}"
    );
}

#[test]
fn settings_tab_fits_min_inner_width_860px_without_horizontal_overflow() {
    let ctx = egui::Context::default();
    let mut state = GuiState::demo_fixture(ThemeMode::Dark);
    state.tab = GuiTab::Settings;

    let mut max_shape_right = 0.0_f32;
    for _ in 0..3 {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(860.0, 560.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| render_main_ui(ui, &mut state));
        max_shape_right = out
            .shapes
            .iter()
            .filter_map(|cs| {
                let rect = cs.shape.visual_bounding_rect();
                rect.is_finite().then_some(rect.right())
            })
            .fold(0.0_f32, f32::max);
        out.textures_delta.clear();
    }

    assert!(
        max_shape_right <= 860.5,
        "Settings view overflowed min_inner_size width 860px (right={max_shape_right:.1})"
    );
}

#[test]
fn all_six_locales_and_four_tabs_fit_min_inner_width_860px_without_overflow() {
    use voxlink::config::UiLang;

    let tabs = [
        GuiTab::Dashboard,
        GuiTab::Pairing,
        GuiTab::History,
        GuiTab::Settings,
    ];
    let mut failures = Vec::new();

    for lang in UiLang::ALL {
        for tab in tabs {
            let themes: &[ThemeMode] = if tab == GuiTab::Settings {
                &[ThemeMode::Dark, ThemeMode::Light]
            } else {
                &[ThemeMode::Dark]
            };
            for &theme in themes {
                let ctx = egui::Context::default();
                let mut state = GuiState::demo_fixture(theme);
                state.tab = tab;
                state.ui_lang = lang;
                state.config.ui_language = lang;

                let mut max_shape_right = 0.0_f32;
                for _ in 0..3 {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(860.0, 560.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| render_main_ui(ui, &mut state));
                    max_shape_right = out
                        .shapes
                        .iter()
                        .filter_map(|cs| {
                            let rect = cs.shape.visual_bounding_rect();
                            rect.is_finite().then_some(rect.right())
                        })
                        .fold(0.0_f32, f32::max);
                    out.textures_delta.clear();
                }

                if max_shape_right > 860.5 {
                    failures.push(format!(
                        "{lang:?}/{tab:?}/{theme:?}: right={max_shape_right:.1} > 860.5"
                    ));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "860px horizontal overflow detected:\n{}",
        failures.join("\n")
    );
}

#[test]
fn all_six_locales_parakeet_settings_fit_860px_without_overflow() {
    use voxlink::config::UiLang;

    let scenarios: [(&str, ModelStatus, &str, bool); 4] = [
        (
            "not-downloaded",
            ModelStatus {
                installed: false,
                total_bytes: 660_024_212,
                ..Default::default()
            },
            "en",
            false,
        ),
        (
            "downloading-45pct",
            ModelStatus {
                installed: false,
                downloading: true,
                downloaded_bytes: 297_010_895,
                total_bytes: 660_024_212,
                ..Default::default()
            },
            "en",
            false,
        ),
        (
            "installed",
            ModelStatus {
                installed: true,
                bytes_on_disk: 660_024_212,
                total_bytes: 660_024_212,
                downloaded_bytes: 660_024_212,
                ..Default::default()
            },
            "en",
            false,
        ),
        (
            "installed-zh-confirm-delete",
            ModelStatus {
                installed: true,
                bytes_on_disk: 660_024_212,
                total_bytes: 660_024_212,
                downloaded_bytes: 660_024_212,
                ..Default::default()
            },
            "zh",
            true,
        ),
    ];

    let mut failures = Vec::new();

    for lang in UiLang::ALL {
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            for (label, model, dictation_lang, confirm_delete) in &scenarios {
                let ctx = egui::Context::default();
                let mut state = GuiState::demo_fixture(theme);
                state.tab = GuiTab::Settings;
                state.ui_lang = lang;
                state.config.ui_language = lang;
                state.config.provider = SttProvider::Parakeet;
                state.config.model = SttProvider::Parakeet.default_model().to_string();
                state.config.language = (*dictation_lang).to_string();
                state.status.provider = SttProvider::Parakeet;
                state.status.model = model.clone();
                state.confirm_delete_model = *confirm_delete;

                let mut max_shape_right = 0.0_f32;
                for _ in 0..3 {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(860.0, 560.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| render_main_ui(ui, &mut state));
                    max_shape_right = out
                        .shapes
                        .iter()
                        .filter_map(|cs| {
                            let rect = cs.shape.visual_bounding_rect();
                            rect.is_finite().then_some(rect.right())
                        })
                        .fold(0.0_f32, f32::max);
                    out.textures_delta.clear();
                }

                if max_shape_right > 860.5 {
                    failures.push(format!(
                        "{lang:?}/{theme:?}/{label}: right={max_shape_right:.1} > 860.5"
                    ));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "860px horizontal overflow in Parakeet Settings detected:\n{}",
        failures.join("\n")
    );
}

// --- Live GUI <-> Daemon IPC Worker Behavioral Tests ---

struct TempGuiEnv {
    dir: PathBuf,
    socket_path: PathBuf,
    config_path: PathBuf,
    history_path: PathBuf,
}

impl TempGuiEnv {
    fn new(label: &str, cfg: &Config) -> Self {
        let dir = make_temp_dir(label);
        let socket_path = dir.join("daemon.sock");
        let config_path = dir.join("config.toml");
        let history_path = dir.join("history.db");
        cfg.save(&config_path).expect("save test config");
        Self {
            dir,
            socket_path,
            config_path,
            history_path,
        }
    }

    fn ipc_config(&self) -> GuiIpcConfig {
        GuiIpcConfig {
            socket_path: self.socket_path.clone(),
            config_path: self.config_path.clone(),
            history_path: self.history_path.clone(),
            reconnect_delay: Duration::from_millis(40),
            initial_adb_scan: false,
        }
    }
}

impl Drop for TempGuiEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[derive(Default)]
struct GuiFakeBackendState {
    stt_text: String,
    mic_start_delay: Duration,
    mic_start_fail: AtomicBool,
    rec_started: Notify,
    model_installed: AtomicBool,
    download_delay: Mutex<Duration>,
}

struct GuiFakeBackend {
    inner: Arc<GuiFakeBackendState>,
}

impl GuiFakeBackend {
    fn new(inner: Arc<GuiFakeBackendState>) -> Self {
        Self { inner }
    }
}

impl DaemonBackend for GuiFakeBackend {
    fn detect_focused_window(&self) -> FocusedWindow {
        FocusedWindow {
            app_id: "foot".to_string(),
            title: "voxlink".to_string(),
            pid: Some(std::process::id()),
            compositor: CompositorKind::Niri,
        }
    }

    fn extract_context(&self, _win: &FocusedWindow, glossary: &[String]) -> GitContext {
        GitContext {
            repo_root: Some(PathBuf::from("/tmp/gui-ipc-repo")),
            repo_name: Some("gui-ipc-repo".to_string()),
            branch: Some("feat/gui-ipc".to_string()),
            changed_files: vec!["src/gui/mod.rs".to_string()],
            symbols: vec!["GuiIpcClient".to_string()],
            prompt: glossary.join(", "),
        }
    }

    fn mic_status<'a>(
        &'a self,
        cfg: &'a Config,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = MicStatus> + Send + 'a>> {
        let source_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            MicStatus {
                active: true,
                source_name,
                device_serial: Some("192.168.1.9:37841".to_string()),
                device_model: Some("TestPhone".to_string()),
                transport: None,
                scrcpy_pid: None,
                fallback_hardware_source: None,
            }
        })
    }

    fn ensure_mic_source<'a>(
        &'a self,
        cfg: &'a Config,
        _cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, VoxError>> + Send + 'a>>
    {
        let source = cfg.virtual_mic_name.clone();
        Box::pin(async move { Ok(source) })
    }

    fn start_recording(
        &self,
        _source_name: &str,
        out_wav: PathBuf,
        _max_duration_secs: u64,
        rms_tx: Option<watch::Sender<f32>>,
    ) -> Result<RecordingSession, VoxError> {
        fs::write(&out_wav, vec![0u8; 8192])?;
        let stop_token = CancellationToken::new();
        let cancel_token = CancellationToken::new();
        let s_tok = stop_token.clone();
        let c_tok = cancel_token.clone();
        let wav_clone = out_wav.clone();
        let rec_started = Arc::clone(&self.inner);

        let handle = tokio::spawn(async move {
            // Emit live RMS updates while recording so the daemon broadcasts RmsLevel events.
            if let Some(tx) = rms_tx {
                let _ = tx.send(0.32);
                tokio::time::sleep(Duration::from_millis(60)).await;
                let _ = tx.send(0.45);
            }
            rec_started.rec_started.notify_waiters();
            tokio::select! {
                biased;
                _ = c_tok.cancelled() => {
                    let _ = fs::remove_file(&wav_clone);
                    Err(VoxError::Cancelled)
                }
                _ = s_tok.cancelled() => {
                    Ok(RecordedClip {
                        wav_path: wav_clone,
                        duration_ms: 350,
                        byte_len: 8192,
                        peak_db: -10.5,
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
        _cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<SttResult, VoxError>> + Send + 'a>>
    {
        let text = self.inner.stt_text.clone();
        Box::pin(async move {
            Ok(SttResult {
                text,
                latency_ms: 215,
                dropped_as_silence: false,
                provider_label: "groq".to_string(),
            })
        })
    }

    fn inject_text(&self, _text: &str, _shortcut: PasteShortcut) -> Result<(), VoxError> {
        Ok(())
    }

    fn start_mic<'a>(
        &'a self,
        cfg: &'a Config,
        _target: Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<MicStatus, VoxError>> + Send + 'a>>
    {
        let delay = self.inner.mic_start_delay;
        let fail = self.inner.mic_start_fail.load(Ordering::SeqCst);
        let source_name = cfg.virtual_mic_name.clone();
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if fail {
                return Err(VoxError::NoMicrophone);
            }
            Ok(MicStatus {
                active: true,
                source_name,
                device_serial: Some("192.168.1.9:37841".to_string()),
                device_model: Some("TestPhone".to_string()),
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
        let installed = self.inner.model_installed.load(Ordering::SeqCst);
        let total = 660_024_212;
        ModelStatus {
            installed,
            model_dir: cfg.effective_parakeet_model_dir(),
            bytes_on_disk: if installed { total } else { 0 },
            total_bytes: total,
            downloading: false,
            downloaded_bytes: if installed { total } else { 0 },
            error: None,
        }
    }

    fn download_model<'a>(
        &'a self,
        cfg: &'a Config,
        cancel: CancellationToken,
        on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ModelStatus, VoxError>> + Send + 'a>,
    > {
        let delay = *self
            .inner
            .download_delay
            .lock()
            .expect("download_delay lock poisoned");
        let inner = Arc::clone(&self.inner);
        let model_dir = cfg.effective_parakeet_model_dir();
        Box::pin(async move {
            let total = 660_024_212_u64;
            on_progress(300_000_000, total);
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
            on_progress(total, total);
            inner.model_installed.store(true, Ordering::SeqCst);
            Ok(ModelStatus {
                installed: true,
                model_dir,
                bytes_on_disk: total,
                total_bytes: total,
                downloading: false,
                downloaded_bytes: total,
                error: None,
            })
        })
    }

    fn delete_model(&self, _cfg: &Config) -> Result<u64, VoxError> {
        let was_installed = self.inner.model_installed.swap(false, Ordering::SeqCst);
        Ok(if was_installed { 660_024_212 } else { 0 })
    }
}

async fn poll_until(
    ipc: &GuiIpcClient,
    state: &mut GuiState,
    timeout: Duration,
    mut pred: impl FnMut(&GuiState) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        ipc.drain_into(state);
        if pred(state) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn gui_ipc_worker_offline_reconnect_live_events_history_and_shutdown() {
    let cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_initial_key".to_string(),
        theme: ThemeMode::Dark,
        ..Config::default()
    };
    let env = TempGuiEnv::new("live-sync", &cfg);

    // Seed one history row in SQLite before daemon starts.
    let seeded_id = {
        let store = HistoryStore::open(&env.history_path).expect("open history");
        store
            .insert(&NewEntry {
                text: "seed transcript".to_string(),
                language: "ru".to_string(),
                provider: "groq".to_string(),
                model: "whisper-large-v3-turbo".to_string(),
                latency_ms: 180,
                git_repo: Some("gui-ipc-repo".to_string()),
                git_branch: Some("main".to_string()),
                duration_ms: 500,
                created_at: None,
            })
            .expect("insert seeded row")
    };

    let mut state = GuiState::new(cfg.clone());
    state.daemon_online = true; // Force true to verify initial missing-socket marks offline.
    let ipc = GuiIpcClient::spawn(env.ipc_config(), egui::Context::default());

    // 1. Negative path: missing socket marks daemon offline & still loads offline SQLite history.
    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            !s.daemon_online && s.history.len() == 1 && s.history[0].id == seeded_id
        })
        .await,
        "expected DaemonOffline and offline history fallback on missing socket"
    );

    // 2. Positive path: bring daemon online -> GUI reconnects and loads Status/Context/History.
    let fake_state = Arc::new(GuiFakeBackendState {
        stt_text: "живой тест GUI IPC".to_string(),
        ..GuiFakeBackendState::default()
    });
    let shutdown = CancellationToken::new();
    let daemon_task = tokio::spawn(run_daemon(
        DaemonOptions {
            socket_path: env.socket_path.clone(),
            config_path: env.config_path.clone(),
            history_path: env.history_path.clone(),
            backend: Some(Arc::new(GuiFakeBackend::new(Arc::clone(&fake_state)))),
            notify_enabled: false,
        mic_watchdog_interval: None,
        },
        shutdown.clone(),
    ));

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            s.daemon_online
                && s.context.repo_name.as_deref() == Some("gui-ipc-repo")
                && s.history.len() == 1
        })
        .await,
        "expected GUI IPC worker to reconnect and sync snapshot"
    );

    // 3. Live Toggle -> StateChanged(Recording) + live RmsLevel events update GuiState.
    state.pending_actions.push(GuiAction::ToggleDictation);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            s.status.state == DaemonStateKind::Recording && s.rms_samples.iter().any(|&v| v > 0.1)
        })
        .await,
        "expected live Recording state and non-zero RMS waveform from EventSubscription"
    );

    // 4. Toggle to stop -> DictationDone event updates last_text, latency, and prepends history.
    state.pending_actions.push(GuiAction::ToggleDictation);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            s.status.state == DaemonStateKind::Idle
                && s.status.last_text.as_deref() == Some("живой тест GUI IPC")
                && s.status.last_latency_ms == Some(215)
                && s.history.len() == 2
        })
        .await,
        "expected DictationDone event to update GuiState and history"
    );

    // 5. Negative path: DeleteHistory for non-existent ID after optimistic removal must emit
    //    Danger banner and resync UI history from daemon storage.
    state.history.clear(); // Simulate optimistic UI mutation before error.
    state.banner = None;
    state
        .pending_actions
        .push(GuiAction::DeleteHistory { id: 999_999 });
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.banner
                .as_ref()
                .is_some_and(|b| b.tone == BadgeTone::Danger && b.text.contains("999999"))
                && s.history.len() == 2
        })
        .await,
        "expected Danger banner and history resync on DeleteHistory error"
    );

    // 6. Positive path: DeleteHistory (seeded row) then ClearHistory.
    state
        .pending_actions
        .push(GuiAction::DeleteHistory { id: seeded_id });
    state.pending_actions.push(GuiAction::RefreshHistory);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.history.len() == 1 && s.history[0].text == "живой тест GUI IPC"
        })
        .await,
        "expected DeleteHistory to remove seeded entry"
    );

    state.pending_actions.push(GuiAction::ClearHistory);
    state.pending_actions.push(GuiAction::RefreshHistory);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.history.is_empty()
        })
        .await,
        "expected ClearHistory to empty daemon history"
    );

    // 7. Negative path: Daemon shutdown transitions GUI back to offline.
    shutdown.cancel();
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean shutdown");

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            !s.daemon_online
        })
        .await,
        "expected DaemonOffline after daemon shutdown"
    );
}

#[tokio::test]
async fn toggle_theme_persists_only_theme_without_committing_unsaved_settings_draft() {
    let initial_cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_saved_secret_value".to_string(),
        endpoint_url: None,
        model: "whisper-large-v3-turbo".to_string(),
        custom_glossary: vec!["saved_term".to_string()],
        theme: ThemeMode::Dark,
        ..Config::default()
    };
    let env = TempGuiEnv::new("theme-isolation", &initial_cfg);

    let fake_state = Arc::new(GuiFakeBackendState::default());
    let shutdown = CancellationToken::new();
    let daemon_task = tokio::spawn(run_daemon(
        DaemonOptions {
            socket_path: env.socket_path.clone(),
            config_path: env.config_path.clone(),
            history_path: env.history_path.clone(),
            backend: Some(Arc::new(GuiFakeBackend::new(Arc::clone(&fake_state)))),
            notify_enabled: false,
        mic_watchdog_interval: None,
        },
        shutdown.clone(),
    ));

    let mut state = GuiState::new(initial_cfg.clone());
    let ipc = GuiIpcClient::spawn(env.ipc_config(), egui::Context::default());
    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| s
            .daemon_online)
        .await,
        "expected daemon online"
    );

    // User edits Settings draft WITHOUT clicking Save.
    state.config.provider = SttProvider::OpenAi;
    state.config.api_key = "sk_unsaved_draft_key".to_string();
    state.endpoint_input = "https://draft.example.local/v1".to_string();
    state.glossary_input = "draft_symbol, second_draft".to_string();
    state.settings_dirty = true;
    state.banner = None;

    // User clicks sidebar ToggleTheme -> switches Dark to Light.
    state.theme = ThemeMode::Light;
    state.pending_actions.push(GuiAction::ToggleTheme);
    ipc.dispatch_actions(&mut state);

    // Wait for theme to land on disk.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        ipc.drain_into(&mut state);
        if Config::load(&env.config_path).expect("load cfg").theme == ThemeMode::Light {
            break;
        }
        assert!(Instant::now() < deadline, "theme did not persist to disk");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Verify on-disk config has ONLY `.theme` updated, mode 0600, and NO draft fields committed.
    let on_disk = Config::load(&env.config_path).expect("reload config");
    assert_eq!(on_disk.theme, ThemeMode::Light);
    assert_eq!(on_disk.provider, SttProvider::Groq);
    assert_eq!(on_disk.api_key, "vox_test_saved_secret_value");
    assert_eq!(on_disk.endpoint_url, None);
    assert_eq!(on_disk.custom_glossary, vec!["saved_term".to_string()]);
    let mode = fs::metadata(&env.config_path)
        .expect("config metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "config.toml must retain 0600 after PersistTheme"
    );

    // Verify unsaved draft & dirty state remain intact and no misleading Save banner appeared.
    assert!(state.settings_dirty);
    assert_eq!(state.config.api_key, "sk_unsaved_draft_key");
    assert_eq!(state.status.provider, SttProvider::Groq);
    assert!(
        state.banner.is_none(),
        "ToggleTheme must not emit a misleading 'Saved settings' banner, got {:?}",
        state.banner
    );

    // Now user explicitly clicks Save (0600) -> commits draft with 0600 AND reloads daemon.
    state.settings_dirty = false;
    state.pending_actions.push(GuiAction::SaveConfig);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.status.provider == SttProvider::OpenAi
                && s.settings_saved_at.is_some()
                && s.banner.is_none()
        })
        .await,
        "expected SaveConfig to reload daemon provider and set inline settings_saved_at without a top banner"
    );

    let saved = Config::load(&env.config_path).expect("reload saved config");
    assert_eq!(saved.provider, SttProvider::OpenAi);
    assert_eq!(saved.api_key, "sk_unsaved_draft_key");
    assert_eq!(
        saved.endpoint_url.as_deref(),
        Some("https://draft.example.local/v1")
    );
    assert_eq!(
        saved.custom_glossary,
        vec!["draft_symbol".to_string(), "second_draft".to_string()]
    );
    assert_eq!(saved.theme, ThemeMode::Light);
    let saved_mode = fs::metadata(&env.config_path)
        .expect("saved config metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(saved_mode, 0o600);

    shutdown.cancel();
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean shutdown");
}

#[tokio::test]
async fn change_ui_lang_persists_only_ui_language_with_0600_and_preserves_unsaved_draft() {
    use voxlink::config::UiLang;

    let initial_cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_saved_key".to_string(),
        language: "en".to_string(),
        ui_language: UiLang::En,
        hotkey_key: "grave".to_string(),
        ..Config::default()
    };
    let env = TempGuiEnv::new("uilang-isolation", &initial_cfg);

    let fake_state = Arc::new(GuiFakeBackendState::default());
    let shutdown = CancellationToken::new();
    let daemon_task = tokio::spawn(run_daemon(
        DaemonOptions {
            socket_path: env.socket_path.clone(),
            config_path: env.config_path.clone(),
            history_path: env.history_path.clone(),
            backend: Some(Arc::new(GuiFakeBackend::new(Arc::clone(&fake_state)))),
            notify_enabled: false,
        mic_watchdog_interval: None,
        },
        shutdown.clone(),
    ));

    let mut state = GuiState::new(initial_cfg);
    let ipc = GuiIpcClient::spawn(env.ipc_config(), egui::Context::default());
    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| s
            .daemon_online)
        .await,
        "expected daemon online"
    );

    // Edit in-memory Settings draft WITHOUT clicking Save.
    state.config.provider = SttProvider::OpenAi;
    state.config.api_key = "unsaved_draft".to_string();
    state.settings_dirty = true;
    state.banner = None;

    state.ui_lang = UiLang::Ru;
    state
        .pending_actions
        .push(GuiAction::ChangeUiLang(UiLang::Ru));
    ipc.dispatch_actions(&mut state);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        ipc.drain_into(&mut state);
        if Config::load(&env.config_path)
            .expect("load cfg")
            .ui_language
            == UiLang::Ru
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ui_language did not persist to disk"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let on_disk = Config::load(&env.config_path).expect("reload config");
    assert_eq!(on_disk.ui_language, UiLang::Ru);
    assert_eq!(on_disk.provider, SttProvider::Groq);
    assert_eq!(on_disk.api_key, "vox_test_saved_key");
    assert_eq!(on_disk.language, "en");
    assert_eq!(on_disk.hotkey_key, "grave");

    let mode = fs::metadata(&env.config_path)
        .expect("config metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "config.toml must retain 0600 after PersistUiLang"
    );

    assert!(state.settings_dirty);
    assert_eq!(state.config.api_key, "unsaved_draft");
    assert_eq!(state.config.provider, SttProvider::OpenAi);
    assert!(
        state.banner.is_none(),
        "ChangeUiLang must not emit a save banner, got {:?}",
        state.banner
    );

    shutdown.cancel();
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean shutdown");
}

#[tokio::test]
async fn slow_mic_start_does_not_block_live_events_or_cancel_and_reports_error_banner() {
    let cfg = Config::default();
    let env = TempGuiEnv::new("nonblocking-slow", &cfg);

    let fake_state = Arc::new(GuiFakeBackendState {
        stt_text: "unused".to_string(),
        mic_start_delay: Duration::from_millis(900),
        mic_start_fail: AtomicBool::new(true),
        rec_started: Notify::new(),
        ..Default::default()
    });
    let shutdown = CancellationToken::new();
    let daemon_task = tokio::spawn(run_daemon(
        DaemonOptions {
            socket_path: env.socket_path.clone(),
            config_path: env.config_path.clone(),
            history_path: env.history_path.clone(),
            backend: Some(Arc::new(GuiFakeBackend::new(Arc::clone(&fake_state)))),
            notify_enabled: false,
        mic_watchdog_interval: None,
        },
        shutdown.clone(),
    ));

    let mut state = GuiState::new(cfg);
    let ipc = GuiIpcClient::spawn(env.ipc_config(), egui::Context::default());
    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| s
            .daemon_online)
        .await,
        "expected daemon online"
    );

    // Fire slow 900ms MicStart command first.
    let started_at = Instant::now();
    state
        .pending_actions
        .push(GuiAction::MicStart { target: None });
    ipc.dispatch_actions(&mut state);

    // Immediately fire ToggleDictation -> must reach Recording well before 900ms MicStart finishes.
    state.pending_actions.push(GuiAction::ToggleDictation);
    ipc.dispatch_actions(&mut state);
    assert!(
        poll_until(&ipc, &mut state, Duration::from_millis(500), |s| {
            s.status.state == DaemonStateKind::Recording
        })
        .await,
        "ToggleDictation + StateChanged were blocked by slow MicStart!"
    );

    // Immediately fire CancelDictation -> must return to Idle well before 900ms MicStart finishes.
    state.pending_actions.push(GuiAction::CancelDictation);
    ipc.dispatch_actions(&mut state);
    assert!(
        poll_until(&ipc, &mut state, Duration::from_millis(500), |s| {
            s.status.state == DaemonStateKind::Idle
        })
        .await,
        "CancelDictation was blocked by slow MicStart!"
    );
    assert!(
        started_at.elapsed() < Duration::from_millis(800),
        "expected Toggle + Cancel roundtrip to complete while MicStart is still running (elapsed={:?})",
        started_at.elapsed()
    );

    // When the background MicStart finishes with IpcResponse::Error, GUI gets a Danger banner.
    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.banner
                .as_ref()
                .is_some_and(|b| b.tone == BadgeTone::Danger)
        })
        .await,
        "expected Danger banner from failing MicStart IPC response"
    );

    shutdown.cancel();
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean shutdown");
}

#[tokio::test]
async fn offline_history_delete_and_clear_surface_sqlite_errors_as_danger_banner() {
    let dir = make_temp_dir("offline-err");
    let cfg = Config::default();
    let config_path = dir.join("config.toml");
    cfg.save(&config_path).expect("save cfg");

    let ipc_cfg = GuiIpcConfig {
        socket_path: dir.join("missing.sock"),
        config_path,
        history_path: PathBuf::from("/proc/voxlink-unwritable/history.db"),
        reconnect_delay: Duration::from_secs(60),
        initial_adb_scan: false,
    };

    let mut state = GuiState::new(cfg);
    let ipc = GuiIpcClient::spawn(ipc_cfg, egui::Context::default());

    state
        .pending_actions
        .push(GuiAction::DeleteHistory { id: 42 });
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.banner
                .as_ref()
                .is_some_and(|b| b.tone == BadgeTone::Danger && b.text.contains("delete history"))
        })
        .await,
        "expected Danger banner on offline SQLite DeleteHistory failure"
    );

    state.banner = None;
    state.pending_actions.push(GuiAction::ClearHistory);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            s.banner
                .as_ref()
                .is_some_and(|b| b.tone == BadgeTone::Danger && b.text.contains("clear history"))
        })
        .await,
        "expected Danger banner on offline SQLite ClearHistory failure"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn corrupt_socket_response_marks_daemon_offline_with_banner_without_panic() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    let dir = make_temp_dir("corrupt-ipc");
    let socket_path = dir.join("daemon.sock");
    let config_path = dir.join("config.toml");
    let history_path = dir.join("history.db");
    let cfg = Config::default();
    cfg.save(&config_path).expect("save cfg");

    let listener = UnixListener::bind(&socket_path).expect("bind fake corrupt socket");
    let server = tokio::spawn(async move {
        // Serve a few connections returning malformed JSON then exit.
        for _ in 0..6 {
            if let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut br = BufReader::new(r);
                    let mut line = String::new();
                    let _ = br.read_line(&mut line).await;
                    let _ = w.write_all(b"{corrupt_json\n").await;
                    let _ = w.flush().await;
                });
            }
        }
    });

    let ipc_cfg = GuiIpcConfig {
        socket_path: socket_path.clone(),
        config_path,
        history_path,
        reconnect_delay: Duration::from_secs(60),
        initial_adb_scan: false,
    };
    let mut state = GuiState::new(cfg);
    let ipc = GuiIpcClient::spawn(ipc_cfg, egui::Context::default());

    state.pending_actions.push(GuiAction::ToggleDictation);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(2), |s| {
            !s.daemon_online
                && s.banner
                    .as_ref()
                    .is_some_and(|b| b.text.contains("invalid IPC response JSON"))
        })
        .await,
        "expected corrupt JSON IPC reply to mark daemon offline and show warning banner"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gui_ipc_model_download_streams_progress_and_handles_cancel() {
    let cfg = Config {
        provider: SttProvider::Parakeet,
        model: SttProvider::Parakeet.default_model().to_string(),
        theme: ThemeMode::Dark,
        ..Config::default()
    };
    let env = TempGuiEnv::new("model-progress", &cfg);

    let backend_state = Arc::new(GuiFakeBackendState {
        download_delay: Mutex::new(Duration::from_millis(120)),
        ..Default::default()
    });
    let backend = Arc::new(GuiFakeBackend::new(Arc::clone(&backend_state)));
    let shutdown = CancellationToken::new();
    let opts = DaemonOptions {
        socket_path: env.socket_path.clone(),
        config_path: env.config_path.clone(),
        history_path: env.history_path.clone(),
        backend: Some(backend),
        notify_enabled: false,
        mic_watchdog_interval: None,
    };
    let daemon_task = tokio::spawn(run_daemon(opts, shutdown.clone()));

    let mut state = GuiState::new(cfg);
    let ipc = GuiIpcClient::spawn(env.ipc_config(), egui::Context::default());

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            s.daemon_online && !s.status.model.installed && !s.status.model.downloading
        })
        .await,
        "GUI must connect to daemon and observe initial not-downloaded model status"
    );

    // 1. Trigger download and observe live ModelProgress streaming, then completion.
    state.pending_actions.push(GuiAction::DownloadModel);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            s.status.model.downloading && s.status.model.downloaded_bytes >= 300_000_000
        })
        .await,
        "expected live DaemonEvent::ModelProgress update with downloaded_bytes > 0"
    );

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            !s.status.model.downloading && s.status.model.installed
        })
        .await,
        "expected download completion to set installed=true and downloading=false"
    );

    // 2. Delete installed model via GuiAction::DeleteModel.
    state.pending_actions.push(GuiAction::DeleteModel);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            !s.status.model.installed && !s.status.model.downloading
        })
        .await,
        "expected GuiAction::DeleteModel to clear installed status"
    );

    // 3. Start a slow download and cancel mid-flight via GuiAction::CancelModelDownload.
    *backend_state
        .download_delay
        .lock()
        .expect("download_delay lock") = Duration::from_secs(5);
    state.banner = None;
    state.pending_actions.push(GuiAction::DownloadModel);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            s.status.model.downloading && s.status.model.downloaded_bytes > 0
        })
        .await,
        "expected slow download to enter downloading state with progress"
    );

    state.pending_actions.push(GuiAction::CancelModelDownload);
    ipc.dispatch_actions(&mut state);

    assert!(
        poll_until(&ipc, &mut state, Duration::from_secs(3), |s| {
            !s.status.model.downloading && !s.status.model.installed
        })
        .await,
        "expected CancelModelDownload to cleanly return to downloading=false"
    );
    assert!(
        state.daemon_online,
        "daemon must stay connected after cancel"
    );
    assert!(
        state.status.model.error.is_none(),
        "cancel must not surface a model error: {:?}",
        state.status.model.error
    );
    assert!(
        state
            .banner
            .as_ref()
            .is_none_or(|b| b.tone != BadgeTone::Danger),
        "cancel must not produce a Danger banner: {:?}",
        state.banner
    );

    shutdown.cancel();
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean shutdown");
}

#[test]
fn offscreen_wgpu_renders_parakeet_settings_cleanly() {
    use voxlink::config::UiLang;
    use voxlink::gui::headless::render_parakeet_settings_screenshot;

    let env_dir = std::env::var_os("VOXLINK_TEST_I18N_SHOT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let (out_dir, cleanup) = match env_dir {
        Some(dir) => {
            fs::create_dir_all(&dir).expect("create VOXLINK_TEST_I18N_SHOT_DIR");
            (dir, false)
        }
        None => (make_temp_dir("parakeet-shot"), true),
    };

    let path = out_dir.join("settings-parakeet-dark.png");
    let model = ModelStatus {
        installed: false,
        model_dir: voxlink::parakeet::default_model_dir(),
        bytes_on_disk: 0,
        total_bytes: 660_024_212,
        downloading: false,
        downloaded_bytes: 0,
        error: None,
    };

    render_parakeet_settings_screenshot(&path, ThemeMode::Dark, UiLang::En, model)
        .expect("offscreen parakeet settings render must succeed");

    let meta = fs::metadata(&path).expect("rendered parakeet png metadata");
    assert!(
        meta.len() > 5_000,
        "settings-parakeet-dark.png unexpectedly tiny: {}",
        meta.len()
    );

    let file = File::open(&path).expect("open rendered parakeet png");
    let decoder = png::Decoder::new(BufReader::new(file));
    let mut reader = decoder.read_info().expect("decode png header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode png pixels");
    assert_eq!(
        info.width, 1120,
        "width mismatch for settings-parakeet-dark.png"
    );
    assert_eq!(
        info.height, 720,
        "height mismatch for settings-parakeet-dark.png"
    );
    assert_eq!(info.color_type, png::ColorType::Rgba);

    let mut unique_rgb: HashSet<(u8, u8, u8)> = HashSet::new();
    for px in buf[..info.buffer_size()].as_chunks::<4>().0 {
        unique_rgb.insert((px[0], px[1], px[2]));
    }
    assert!(
        unique_rgb.len() > 20,
        "settings-parakeet-dark.png has too few unique RGB colors ({})",
        unique_rgb.len()
    );

    if cleanup {
        let _ = fs::remove_dir_all(&out_dir);
    }
}

#[test]
fn offscreen_wgpu_renders_ru_and_zh_settings_cleanly() {
    use voxlink::config::UiLang;
    use voxlink::gui::headless::render_tab_screenshot;

    let env_dir = std::env::var_os("VOXLINK_TEST_I18N_SHOT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let (out_dir, cleanup) = match env_dir {
        Some(dir) => {
            fs::create_dir_all(&dir).expect("create VOXLINK_TEST_I18N_SHOT_DIR");
            (dir, false)
        }
        None => (make_temp_dir("i18n-shots"), true),
    };

    for (lang, name) in [
        (UiLang::Ru, "settings-ru-dark.png"),
        (UiLang::Zh, "settings-zh-dark.png"),
    ] {
        let path = out_dir.join(name);
        render_tab_screenshot(&path, ThemeMode::Dark, GuiTab::Settings, lang)
            .expect("offscreen i18n render must succeed");
        let meta = fs::metadata(&path).expect("rendered png metadata");
        assert!(
            meta.len() > 5_000,
            "{name} unexpectedly tiny: {}",
            meta.len()
        );

        let file = File::open(&path).expect("open rendered i18n png");
        let decoder = png::Decoder::new(BufReader::new(file));
        let mut reader = decoder.read_info().expect("decode png header");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("buffer size")];
        let info = reader.next_frame(&mut buf).expect("decode png pixels");
        assert_eq!(info.width, 1120, "width mismatch for {name}");
        assert_eq!(info.height, 720, "height mismatch for {name}");
        assert_eq!(info.color_type, png::ColorType::Rgba);

        let mut unique_rgb: HashSet<(u8, u8, u8)> = HashSet::new();
        for px in buf[..info.buffer_size()].as_chunks::<4>().0 {
            unique_rgb.insert((px[0], px[1], px[2]));
        }
        assert!(
            unique_rgb.len() > 20,
            "{name} has too few unique RGB colors ({})",
            unique_rgb.len()
        );
    }

    if cleanup {
        let _ = fs::remove_dir_all(&out_dir);
    }
}

#[test]
fn real_user_stress_load_six_locales_history_pairing_and_settings_fit_860px() {
    use voxlink::adb::{AdbDevice, MdnsKind, MdnsService, TransportKind};
    use voxlink::config::{PasteMode, UiLang};
    use voxlink::history::HistoryEntry;

    let mut failures = Vec::new();

    for lang in UiLang::ALL {
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            // 1. History under real-user stress: 25 long multi-script items, long repo/branch tags,
            //    AND active search query so the localized Clear button is rendered.
            {
                let ctx = egui::Context::default();
                let mut state = GuiState::demo_fixture(theme);
                state.tab = GuiTab::History;
                state.ui_lang = lang;
                state.config.ui_language = lang;
                state.history_query = "daemon".to_string();
                state.history = (1..=25)
                    .map(|i| HistoryEntry {
                        id: i,
                        created_at: 1_798_000_000_000 + i * 60_000,
                        text: format!(
                            "Длинная реальная диктовка #{i} с проверкой daemon.rs, CancellationToken и переполнением строк в истории на узком окне."
                        ),
                        language: "ru".to_string(),
                        provider: if i % 2 == 0 { "parakeet" } else { "groq" }.to_string(),
                        model: "whisper-large-v3-turbo".to_string(),
                        duration_ms: 21_400,
                        latency_ms: 516,
                        git_repo: Some("very-long-repository-name-example".to_string()),
                        git_branch: Some("feat/very-long-branch-name-stress-test".to_string()),
                    })
                    .collect();

                let mut max_right = 0.0_f32;
                for _ in 0..3 {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(860.0, 560.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| render_main_ui(ui, &mut state));
                    max_right = out
                        .shapes
                        .iter()
                        .filter_map(|cs| {
                            let r = cs.shape.visual_bounding_rect();
                            r.is_finite().then_some(r.right())
                        })
                        .fold(0.0_f32, f32::max);
                    out.textures_delta.clear();
                }
                if max_right > 860.5 {
                    failures.push(format!(
                        "History-stress/{lang:?}/{theme:?}: right={max_right:.1}"
                    ));
                }
            }

            // 2. Pairing under stress: 4 ADB devices + 4 long mDNS services.
            {
                let ctx = egui::Context::default();
                let mut state = GuiState::demo_fixture(theme);
                state.tab = GuiTab::Pairing;
                state.ui_lang = lang;
                state.config.ui_language = lang;
                state.adb_devices = (0..4)
                    .map(|i| AdbDevice {
                        serial: format!("adb-deadbeef-{i}._adb-tls-connect._tcp"),
                        transport: if i == 0 {
                            TransportKind::Usb
                        } else {
                            TransportKind::Wifi
                        },
                        model: Some(format!("Android_Test_Device_Long_Model_{i}")),
                    })
                    .collect();
                state.mdns_services = (0..4)
                    .map(|i| MdnsService {
                        name: format!("studio-long-mdns-service-identifier-{i}"),
                        kind: if i % 2 == 0 {
                            MdnsKind::Connect
                        } else {
                            MdnsKind::Pairing
                        },
                        endpoint: format!("192.0.2.{}:4123{i}", 10 + i),
                    })
                    .collect();

                let mut max_right = 0.0_f32;
                for _ in 0..3 {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(860.0, 560.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| render_main_ui(ui, &mut state));
                    max_right = out
                        .shapes
                        .iter()
                        .filter_map(|cs| {
                            let r = cs.shape.visual_bounding_rect();
                            r.is_finite().then_some(r.right())
                        })
                        .fold(0.0_f32, f32::max);
                    out.textures_delta.clear();
                }
                if max_right > 860.5 {
                    failures.push(format!(
                        "Pairing-stress/{lang:?}/{theme:?}: right={max_right:.1}"
                    ));
                }
            }

            // 3. Settings under edge states: dirty/saved inline status, ClipboardOnly + auto_enter,
            //    capturing hotkey + invalid key name.
            {
                let ctx = egui::Context::default();
                let mut state = GuiState::demo_fixture(theme);
                state.tab = GuiTab::Settings;
                state.ui_lang = lang;
                state.config.ui_language = lang;
                state.config.paste_mode = PasteMode::ClipboardOnly;
                state.config.auto_enter = true;
                state.config.hotkey_key = "not_a_valid_key".to_string();
                state.capturing_hotkey = true;
                state.mark_settings_saved();

                let mut max_right = 0.0_f32;
                for _ in 0..3 {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(860.0, 560.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| render_main_ui(ui, &mut state));
                    max_right = out
                        .shapes
                        .iter()
                        .filter_map(|cs| {
                            let r = cs.shape.visual_bounding_rect();
                            r.is_finite().then_some(r.right())
                        })
                        .fold(0.0_f32, f32::max);
                    out.textures_delta.clear();
                }
                if max_right > 860.5 {
                    failures.push(format!(
                        "Settings-stress/{lang:?}/{theme:?}: right={max_right:.1}"
                    ));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "Real-user stress 860px overflow detected:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn autosave_and_exit_flush_persist_dirty_settings_and_preserve_preferred_device() {
    use std::time::Instant;
    use voxlink::config::{HotkeyMode, PasteMode};
    use voxlink::gui::{flush_dirty_settings_on_exit, maybe_queue_autosave};
    use voxlink::ipc::{IpcRequest, IpcResponse, send_request};

    let initial_cfg = Config {
        provider: SttProvider::Groq,
        api_key: "gsk_initial_key".to_string(),
        language: "ru".to_string(),
        hotkey_key: "grave".to_string(),
        preferred_device: Some("192.168.1.14:35253".to_string()),
        ..Config::default()
    };
    let env = TempGuiEnv::new("autosave-exit-flush", &initial_cfg);

    let fake_state = Arc::new(GuiFakeBackendState::default());
    let shutdown = CancellationToken::new();
    let daemon_task = tokio::spawn(run_daemon(
        DaemonOptions {
            socket_path: env.socket_path.clone(),
            config_path: env.config_path.clone(),
            history_path: env.history_path.clone(),
            backend: Some(Arc::new(GuiFakeBackend::new(Arc::clone(&fake_state)))),
            notify_enabled: false,
            mic_watchdog_interval: None,
        },
        shutdown.clone(),
    ));
    let sock_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !env.socket_path.exists() {
        assert!(
            tokio::time::Instant::now() < sock_deadline,
            "daemon socket did not appear"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 1. Debounced autosave waits for settle window and skips invalid half-typed hotkeys.
    let mut state = GuiState::new(Config {
        // Stale non-None preferred_device (phone-A) while disk already moved to phone-B
        preferred_device: Some("192.168.1.10:11111".to_string()),
        ..initial_cfg.clone()
    });
    state.config.auto_enter = true;
    state.config.paste_mode = PasteMode::Terminal;
    state.config.hotkey_key = "not_a_real_key".to_string();
    state.mark_settings_dirty();

    let far_future = Instant::now() + Duration::from_secs(5);
    assert!(
        !maybe_queue_autosave(&mut state, far_future, Duration::from_millis(600)),
        "autosave must not commit an invalid half-typed hotkey"
    );

    state.config.hotkey_key = "f9".to_string();
    state.mark_settings_dirty();
    let before_debounce = state.settings_last_edit_at.unwrap() + Duration::from_millis(100);
    assert!(
        !maybe_queue_autosave(&mut state, before_debounce, Duration::from_millis(600)),
        "autosave must wait until debounce elapses"
    );
    let after_debounce = state.settings_last_edit_at.unwrap() + Duration::from_millis(700);
    assert!(
        maybe_queue_autosave(&mut state, after_debounce, Duration::from_millis(600)),
        "autosave must queue SaveConfig once edits settle"
    );
    assert!(!state.settings_dirty);
    assert!(
        state
            .pending_actions
            .iter()
            .any(|a| matches!(a, GuiAction::SaveConfig))
    );

    // 1b. Dispatching SaveConfig + ToggleTheme + ChangeUiLang and immediately shutting down
    // via shutdown_and_drain_async must not drop in-flight writes or revert phone-B -> phone-A.
    let mut ipc = GuiIpcClient::spawn(
        GuiIpcConfig {
            socket_path: env.socket_path.clone(),
            config_path: env.config_path.clone(),
            history_path: env.history_path.clone(),
            reconnect_delay: Duration::from_millis(50),
            initial_adb_scan: false,
        },
        egui::Context::default(),
    );
    state.toggle_theme();
    state.pending_actions.push(GuiAction::ToggleTheme);
    state
        .pending_actions
        .push(GuiAction::ChangeUiLang(voxlink::config::UiLang::De));
    ipc.dispatch_actions(&mut state);
    ipc.shutdown_and_drain_async().await;

    let after_drain = Config::load(&env.config_path).expect("reload after worker drain");
    assert_eq!(after_drain.hotkey_key, "f9");
    assert_eq!(after_drain.theme, ThemeMode::Light);
    assert_eq!(after_drain.ui_language, voxlink::config::UiLang::De);
    assert_eq!(
        after_drain.preferred_device.as_deref(),
        Some("192.168.1.14:35253"),
        "worker SaveConfig must preserve disk phone-B over stale GUI phone-A"
    );

    // 2. Exit flush persists dirty settings even with a half-typed hotkey (restoring valid key
    // from disk), preserves daemon-owned preferred_device (phone-B over phone-A), and reloads daemon.
    state.pending_actions.clear();
    state.config.auto_enter = true;
    state.config.hotkey_mode = HotkeyMode::Toggle;
    state.config.hotkey_key = "broken_half_typed".to_string();
    state.config.preferred_device = Some("192.168.1.10:11111".to_string());
    state.mark_settings_dirty();

    let flushed = flush_dirty_settings_on_exit(&mut state, &env.config_path, &env.socket_path)
        .expect("exit flush succeeds");
    assert!(flushed);
    assert!(!state.settings_dirty);

    let on_disk = Config::load(&env.config_path).expect("reload flushed config");
    assert!(on_disk.auto_enter);
    assert_eq!(on_disk.paste_mode, PasteMode::Terminal);
    assert_eq!(on_disk.hotkey_mode, HotkeyMode::Toggle);
    assert_eq!(
        on_disk.hotkey_key, "f9",
        "exit flush must preserve previous valid hotkey from disk instead of broken draft"
    );
    assert_eq!(
        on_disk.preferred_device.as_deref(),
        Some("192.168.1.14:35253"),
        "exit flush must preserve preferred_device written on disk over stale GUI phone-A"
    );

    // Live daemon must reflect ReloadConfig triggered by exit flush.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(IpcResponse::Status(st)) =
            send_request(&env.socket_path, IpcRequest::Status, Duration::from_secs(1)).await
            && st.hotkey.mode == HotkeyMode::Toggle
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "daemon must reload config after GUI exit flush"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    shutdown.cancel();
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean shutdown");
}

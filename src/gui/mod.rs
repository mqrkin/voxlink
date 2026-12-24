pub mod headless;
pub mod i18n;
pub mod motion;
pub mod theme;
pub mod views;
pub mod widgets;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use tokio::sync::mpsc as tokio_mpsc;
use tokio::task::JoinSet;

use crate::adb::{self, AdbDevice, MdnsService};
use crate::cli::GuiArgs;
use crate::config::{Config, HotkeyMode, ThemeMode, UiLang};
use crate::daemon::DaemonStatus;
use crate::error::VoxError;
use crate::git_context::GitContext;
use crate::gui::views::{BannerMessage, GuiAction, render_hud_ui, render_main_ui};
use crate::gui::widgets::BadgeTone;
use crate::history::{HistoryEntry, HistoryStore};
use crate::hotkey;
use crate::ipc::{self, DaemonEvent, EventSubscription, IpcRequest, IpcResponse};
use crate::parakeet::ModelStatus;

pub use views::{GuiState, GuiTab};

const IPC_REQ_TIMEOUT: Duration = Duration::from_secs(3);
const MIC_REQ_TIMEOUT: Duration = Duration::from_secs(12);
const PAIR_REQ_TIMEOUT: Duration = Duration::from_secs(12);
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(600);
const EXIT_RELOAD_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub struct GuiIpcConfig {
    pub socket_path: PathBuf,
    pub config_path: PathBuf,
    pub history_path: PathBuf,
    pub reconnect_delay: Duration,
    pub initial_adb_scan: bool,
}

impl Default for GuiIpcConfig {
    fn default() -> Self {
        Self {
            socket_path: ipc::default_socket_path(),
            config_path: Config::default_path(),
            history_path: HistoryStore::default_path(),
            reconnect_delay: RECONNECT_DELAY,
            initial_adb_scan: true,
        }
    }
}

enum WorkerUpdate {
    DaemonOffline,
    Status(DaemonStatus),
    Context(GitContext),
    History(Vec<HistoryEntry>),
    AdbScan {
        devices: Vec<AdbDevice>,
        mdns: Vec<MdnsService>,
    },
    Rms {
        rms: f32,
        db: f32,
    },
    DictationDone(HistoryEntry),
    ModelProgress(ModelStatus),
    SettingsSaved,
    Banner(BannerMessage),
}

enum WorkerCommand {
    Action(GuiAction),
    SaveConfig(Box<Config>),
    PersistTheme(ThemeMode),
    PersistUiLang(UiLang),
}

pub struct GuiIpcClient {
    cmd_tx: Option<tokio_mpsc::UnboundedSender<WorkerCommand>>,
    ev_rx: std_mpsc::Receiver<WorkerUpdate>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    worker_task: Option<tokio::task::JoinHandle<()>>,
}

impl GuiIpcClient {
    pub fn spawn(cfg: GuiIpcConfig, egui_ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let (worker_thread, worker_task) = spawn_ipc_worker(cfg, egui_ctx, cmd_rx, ev_tx);
        Self {
            cmd_tx: Some(cmd_tx),
            ev_rx,
            worker_thread,
            worker_task,
        }
    }

    /// Closes the command channel and waits for the IPC worker thread to finish
    /// draining all queued persistence commands (`SaveConfig`, `PersistTheme`, `PersistUiLang`).
    pub fn shutdown_and_drain(&mut self) {
        self.cmd_tx.take();
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }

    /// Async variant of `shutdown_and_drain` for tokio-hosted callers and tests.
    pub async fn shutdown_and_drain_async(&mut self) {
        self.cmd_tx.take();
        if let Some(task) = self.worker_task.take() {
            let _ = task.await;
        }
        if let Some(handle) = self.worker_thread.take() {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }

    pub fn drain_into(&self, state: &mut GuiState) -> usize {
        let mut applied = 0usize;
        while let Ok(update) = self.ev_rx.try_recv() {
            applied += 1;
            match update {
                WorkerUpdate::DaemonOffline => {
                    state.daemon_online = false;
                }
                WorkerUpdate::Status(status) => {
                    state.sync_status(status);
                }
                WorkerUpdate::Context(ctx) => {
                    state.context = ctx;
                }
                WorkerUpdate::History(items) => {
                    state.history = items;
                }
                WorkerUpdate::AdbScan { devices, mdns } => {
                    state.adb_devices = devices;
                    state.mdns_services = mdns;
                }
                WorkerUpdate::Rms { rms, db } => {
                    state.push_rms(rms, db);
                }
                WorkerUpdate::DictationDone(entry) => {
                    state.status.last_text = Some(entry.text.clone());
                    state.status.last_latency_ms = Some(entry.latency_ms);
                    state.history.retain(|h| h.id != entry.id);
                    state.history.insert(0, entry);
                }
                WorkerUpdate::ModelProgress(model) => {
                    state.status.model = model;
                }
                WorkerUpdate::SettingsSaved => {
                    state.mark_settings_saved();
                }
                WorkerUpdate::Banner(banner) => {
                    state.banner = Some(banner);
                }
            }
        }
        applied
    }

    pub fn dispatch_actions(&self, state: &mut GuiState) {
        let actions = std::mem::take(&mut state.pending_actions);
        let Some(cmd_tx) = self.cmd_tx.as_ref() else {
            return;
        };
        for action in actions {
            match action {
                GuiAction::SaveConfig => {
                    state.sync_draft_into_config();
                    let _ = cmd_tx.send(WorkerCommand::SaveConfig(Box::new(state.config.clone())));
                }
                GuiAction::ToggleTheme => {
                    // Persist only `.theme` on disk so unsaved Settings drafts are never committed.
                    let _ = cmd_tx.send(WorkerCommand::PersistTheme(state.theme));
                }
                GuiAction::ChangeUiLang(lang) => {
                    // Persist only `.ui_language` on disk so unsaved Settings drafts stay untouched.
                    let _ = cmd_tx.send(WorkerCommand::PersistUiLang(lang));
                }
                GuiAction::CopyText(_) | GuiAction::RegenerateQr => {}
                other => {
                    let _ = cmd_tx.send(WorkerCommand::Action(other));
                }
            }
        }
    }
}

pub fn can_autosave_settings(state: &GuiState) -> bool {
    if state.capturing_hotkey {
        return false;
    }
    state.config.hotkey_mode == HotkeyMode::Disabled
        || hotkey::parse_key_code(&state.config.hotkey_key).is_some()
}

/// Queues `GuiAction::SaveConfig` once dirty edits settle past `debounce` so settings
/// persist automatically even if the user closes the window or reboots without clicking Save.
pub fn maybe_queue_autosave(state: &mut GuiState, now: Instant, debounce: Duration) -> bool {
    if !state.settings_dirty || !can_autosave_settings(state) {
        return false;
    }
    let last_edit = state
        .settings_last_edit_at
        .or(state.settings_dirty_at)
        .unwrap_or(now);
    if now.saturating_duration_since(last_edit) < debounce {
        return false;
    }
    state.sync_draft_into_config();
    state.settings_dirty = false;
    state.settings_dirty_at = None;
    state.settings_last_edit_at = None;
    state.pending_actions.push(GuiAction::SaveConfig);
    true
}

/// Synchronously flushes any pending dirty settings to disk and notifies the running daemon
/// when the GUI exits (window close, logout, or system reboot).
pub fn flush_dirty_settings_on_exit(
    state: &mut GuiState,
    config_path: &Path,
    socket_path: &Path,
) -> Result<bool, VoxError> {
    if !state.settings_dirty {
        return Ok(false);
    }
    state.sync_draft_into_config();
    let on_disk = Config::load(config_path).ok();
    // Never overwrite a valid hotkey on disk with a half-typed invalid key during exit.
    if !can_autosave_settings(state)
        && let Some(disk) = on_disk.as_ref()
    {
        state.config.hotkey_key = disk.hotkey_key.clone();
    }
    // GUI Settings never edits `preferred_device`; always preserve the daemon-owned value on disk.
    if let Some(disk) = on_disk {
        state.config.preferred_device = disk.preferred_device;
    }
    state.config.save(config_path)?;
    state.settings_dirty = false;
    state.settings_dirty_at = None;
    state.settings_last_edit_at = None;
    let _ = notify_daemon_reload_blocking(socket_path);
    Ok(true)
}

fn notify_daemon_reload_blocking(socket_path: &Path) -> std::io::Result<()> {
    let mut stream = StdUnixStream::connect(socket_path)?;
    let _ = stream.set_write_timeout(Some(EXIT_RELOAD_TIMEOUT));
    let _ = stream.set_read_timeout(Some(EXIT_RELOAD_TIMEOUT));
    let mut line = serde_json::to_string(&IpcRequest::ReloadConfig)
        .map_err(std::io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    // Best-effort read of the daemon reply so ReloadConfig finishes before process exit.
    let mut resp = String::new();
    let _ = BufReader::new(stream).read_line(&mut resp);
    Ok(())
}

struct VoxLinkApp {
    state: GuiState,
    hud_mode: bool,
    ipc: GuiIpcClient,
    config_path: PathBuf,
    socket_path: PathBuf,
}

impl VoxLinkApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        config: Config,
        hud_mode: bool,
        theme_override: Option<ThemeMode>,
    ) -> Self {
        let mut state = GuiState::new(config);
        if let Some(t) = theme_override {
            state.theme = t;
        }
        let _ = theme::apply_theme(&cc.egui_ctx, state.theme);
        let ipc_cfg = GuiIpcConfig::default();
        let config_path = ipc_cfg.config_path.clone();
        let socket_path = ipc_cfg.socket_path.clone();
        let ipc = GuiIpcClient::spawn(ipc_cfg, cc.egui_ctx.clone());

        Self {
            state,
            hud_mode,
            ipc,
            config_path,
            socket_path,
        }
    }
}

impl eframe::App for VoxLinkApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.ipc.drain_into(&mut self.state);
        if self.hud_mode {
            render_hud_ui(ui, &mut self.state);
        } else {
            render_main_ui(ui, &mut self.state);
            let now = Instant::now();
            if self.state.settings_dirty
                && can_autosave_settings(&self.state)
                && !maybe_queue_autosave(&mut self.state, now, AUTOSAVE_DEBOUNCE)
            {
                let last = self
                    .state
                    .settings_last_edit_at
                    .or(self.state.settings_dirty_at)
                    .unwrap_or(now);
                let rem = AUTOSAVE_DEBOUNCE.saturating_sub(now.saturating_duration_since(last));
                ui.ctx()
                    .request_repaint_after(rem.max(Duration::from_millis(50)));
            }
        }
        self.ipc.dispatch_actions(&mut self.state);
    }

    fn on_exit(&mut self) {
        // 1. Drain any already-queued SaveConfig / PersistTheme / PersistUiLang writes first
        // so worker tasks finish cleanly and never race with the final synchronous flush.
        self.ipc.shutdown_and_drain();
        // 2. Flush any remaining unqueued dirty settings directly to disk + reload daemon.
        if !self.hud_mode {
            let _ =
                flush_dirty_settings_on_exit(&mut self.state, &self.config_path, &self.socket_path);
        }
    }
}

pub fn parse_theme_override(raw: Option<&str>) -> Result<Option<ThemeMode>, VoxError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    match val.trim().to_lowercase().as_str() {
        "dark" => Ok(Some(ThemeMode::Dark)),
        "light" => Ok(Some(ThemeMode::Light)),
        "system" => Ok(Some(ThemeMode::System)),
        other => Err(VoxError::Config(format!(
            "invalid --theme '{other}' (expected dark, light, or system)"
        ))),
    }
}

pub fn run_gui(args: GuiArgs) -> Result<(), VoxError> {
    let theme_override = parse_theme_override(args.theme.as_deref())?;

    if let Some(out_dir) = args.screenshot {
        let paths = headless::render_screenshots(&out_dir)?;
        for path in paths {
            println!("{}", path.display());
        }
        return Ok(());
    }

    let config = Config::load(&Config::default_path())?;
    let hud_mode = args.hud;
    let viewport = if hud_mode {
        egui::ViewportBuilder::default()
            .with_title("VoxLink HUD")
            .with_inner_size([340.0, 76.0])
            .with_min_inner_size([300.0, 68.0])
            .with_decorations(false)
            .with_always_on_top()
            .with_resizable(false)
    } else {
        egui::ViewportBuilder::default()
            .with_title("VoxLink")
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([860.0, 560.0])
    };

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        if hud_mode { "VoxLink HUD" } else { "VoxLink" },
        options,
        Box::new(move |cc| {
            Ok(Box::new(VoxLinkApp::new(
                cc,
                config,
                hud_mode,
                theme_override,
            )))
        }),
    )
    .map_err(|err| VoxError::Config(format!("failed to launch GUI window: {err}")))
}

fn spawn_ipc_worker(
    cfg: GuiIpcConfig,
    egui_ctx: egui::Context,
    cmd_rx: tokio_mpsc::UnboundedReceiver<WorkerCommand>,
    ev_tx: std_mpsc::Sender<WorkerUpdate>,
) -> (
    Option<std::thread::JoinHandle<()>>,
    Option<tokio::task::JoinHandle<()>>,
) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let task = handle.spawn(run_ipc_worker(cfg, egui_ctx, cmd_rx, ev_tx));
        (None, Some(task))
    } else {
        let thread = std::thread::Builder::new()
            .name("voxlink-gui-ipc".to_string())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(run_ipc_worker(cfg, egui_ctx, cmd_rx, ev_tx));
                }
            })
            .ok();
        (thread, None)
    }
}

type UpdateSink = Arc<dyn Fn(WorkerUpdate) + Send + Sync>;

fn is_slow_command(cmd: &WorkerCommand) -> bool {
    matches!(
        cmd,
        WorkerCommand::Action(
            GuiAction::MicStart { .. }
                | GuiAction::MicStop
                | GuiAction::PairWithCode { .. }
                | GuiAction::RefreshAdb
        )
    )
}

async fn run_ipc_worker(
    cfg: GuiIpcConfig,
    egui_ctx: egui::Context,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<WorkerCommand>,
    ev_tx: std_mpsc::Sender<WorkerUpdate>,
) {
    let send: UpdateSink = Arc::new(move |update: WorkerUpdate| {
        let _ = ev_tx.send(update);
        egui_ctx.request_repaint();
    });

    let mut bg_tasks: JoinSet<()> = JoinSet::new();

    if cfg.initial_adb_scan {
        let send_adb = Arc::clone(&send);
        bg_tasks.spawn(async move {
            refresh_adb(send_adb.as_ref()).await;
        });
    }

    let mut sub: Option<EventSubscription> =
        match EventSubscription::connect(&cfg.socket_path, IPC_REQ_TIMEOUT).await {
            Ok(new_sub) => {
                refresh_snapshot(&cfg.socket_path, &cfg.history_path, send.as_ref()).await;
                Some(new_sub)
            }
            Err(_) => {
                send(WorkerUpdate::DaemonOffline);
                refresh_history(&cfg.socket_path, &cfg.history_path, send.as_ref()).await;
                None
            }
        };

    let mut reconnect_tick = tokio::time::interval(cfg.reconnect_delay);
    reconnect_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    reconnect_tick.tick().await;

    loop {
        while bg_tasks.try_join_next().is_some() {}

        if let Some(active_sub) = sub.as_mut() {
            tokio::select! {
                biased;
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break; };
                    dispatch_worker_command(
                        cmd,
                        &cfg,
                        &send,
                        &mut bg_tasks,
                    )
                    .await;
                }
                ev = active_sub.next_event() => {
                    match ev {
                        Ok(Some(daemon_ev)) => {
                            forward_daemon_event(daemon_ev, send.as_ref());
                        }
                        Ok(None) | Err(_) => {
                            sub = None;
                            send(WorkerUpdate::DaemonOffline);
                        }
                    }
                }
            }
        } else {
            tokio::select! {
                biased;
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break; };
                    dispatch_worker_command(
                        cmd,
                        &cfg,
                        &send,
                        &mut bg_tasks,
                    )
                    .await;
                }
                _ = reconnect_tick.tick() => {
                    match EventSubscription::connect(&cfg.socket_path, IPC_REQ_TIMEOUT).await {
                        Ok(new_sub) => {
                            sub = Some(new_sub);
                            refresh_snapshot(&cfg.socket_path, &cfg.history_path, send.as_ref()).await;
                        }
                        Err(_) => {
                            send(WorkerUpdate::DaemonOffline);
                        }
                    }
                }
            }
        }
    }

    bg_tasks.abort_all();
}

async fn dispatch_worker_command(
    cmd: WorkerCommand,
    cfg: &GuiIpcConfig,
    send: &UpdateSink,
    bg_tasks: &mut JoinSet<()>,
) {
    if is_slow_command(&cmd) {
        let socket_path = cfg.socket_path.clone();
        let config_path = cfg.config_path.clone();
        let history_path = cfg.history_path.clone();
        let send_bg = Arc::clone(send);
        bg_tasks.spawn(async move {
            handle_worker_command(
                cmd,
                &socket_path,
                &config_path,
                &history_path,
                send_bg.as_ref(),
            )
            .await;
        });
    } else {
        handle_worker_command(
            cmd,
            &cfg.socket_path,
            &cfg.config_path,
            &cfg.history_path,
            send.as_ref(),
        )
        .await;
    }
}

fn forward_daemon_event(ev: DaemonEvent, send: &(impl Fn(WorkerUpdate) + ?Sized)) {
    match ev {
        DaemonEvent::StateChanged(st) => send(WorkerUpdate::Status(st)),
        DaemonEvent::RmsLevel { rms, db } => send(WorkerUpdate::Rms { rms, db }),
        DaemonEvent::DictationDone(entry) => send(WorkerUpdate::DictationDone(entry)),
        DaemonEvent::ModelProgress(model) => send(WorkerUpdate::ModelProgress(model)),
        DaemonEvent::Toast { level, title, body } => {
            let tone = match level.as_str() {
                "error" => BadgeTone::Danger,
                "warn" | "warning" => BadgeTone::Warning,
                "info" | "success" => BadgeTone::Success,
                _ => BadgeTone::Neutral,
            };
            send(WorkerUpdate::Banner(BannerMessage {
                tone,
                text: format!("{title}: {body}"),
            }));
        }
    }
}

async fn refresh_snapshot(
    socket_path: &Path,
    history_path: &Path,
    send: &(impl Fn(WorkerUpdate) + ?Sized),
) {
    match ipc::send_request(socket_path, IpcRequest::Status, IPC_REQ_TIMEOUT).await {
        Ok(IpcResponse::Status(st)) => send(WorkerUpdate::Status(st)),
        _ => send(WorkerUpdate::DaemonOffline),
    }

    if let Ok(IpcResponse::Context(ctx)) =
        ipc::send_request(socket_path, IpcRequest::GetContext, IPC_REQ_TIMEOUT).await
    {
        send(WorkerUpdate::Context(ctx));
    }

    refresh_history(socket_path, history_path, send).await;
}

async fn refresh_history(
    socket_path: &Path,
    history_path: &Path,
    send: &(impl Fn(WorkerUpdate) + ?Sized),
) {
    match ipc::send_request(
        socket_path,
        IpcRequest::ListHistory {
            query: None,
            limit: 100,
        },
        IPC_REQ_TIMEOUT,
    )
    .await
    {
        Ok(IpcResponse::History(items)) => send(WorkerUpdate::History(items)),
        Ok(_) => {}
        Err(_) => {
            if let Ok(items) = HistoryStore::open(history_path).and_then(|s| s.list(None, 100)) {
                send(WorkerUpdate::History(items));
            }
        }
    }
}

async fn refresh_adb(send: &(impl Fn(WorkerUpdate) + ?Sized)) {
    let devices = adb::list_online_devices().await.unwrap_or_default();
    let mdns = adb::list_mdns_services().await.unwrap_or_default();
    send(WorkerUpdate::AdbScan { devices, mdns });
}

fn persist_theme_only(config_path: &Path, mode: ThemeMode) -> Result<(), VoxError> {
    let mut on_disk = Config::load(config_path)?;
    on_disk.theme = mode;
    on_disk.save(config_path)
}

fn persist_ui_lang_only(config_path: &Path, lang: UiLang) -> Result<(), VoxError> {
    let mut on_disk = Config::load(config_path)?;
    on_disk.ui_language = lang;
    on_disk.save(config_path)
}

async fn handle_worker_command(
    cmd: WorkerCommand,
    socket_path: &Path,
    config_path: &Path,
    history_path: &Path,
    send: &(impl Fn(WorkerUpdate) + ?Sized),
) {
    match cmd {
        WorkerCommand::SaveConfig(mut cfg) => {
            // GUI Settings never edits `preferred_device`; unconditionally preserve disk value.
            if let Ok(on_disk) = Config::load(config_path) {
                cfg.preferred_device = on_disk.preferred_device;
            }
            match cfg.save(config_path) {
            Ok(()) => {
                match ipc::send_request(socket_path, IpcRequest::ReloadConfig, IPC_REQ_TIMEOUT)
                    .await
                {
                    Ok(IpcResponse::Status(st)) => {
                        send(WorkerUpdate::Status(st));
                        send(WorkerUpdate::SettingsSaved);
                    }
                    Ok(IpcResponse::Error { message }) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Warning,
                            text: format!("Settings saved, daemon reload failed: {message}"),
                        }));
                    }
                    _ => {
                        send(WorkerUpdate::SettingsSaved);
                    }
                }
            }
            Err(err) => send(WorkerUpdate::Banner(BannerMessage {
                tone: BadgeTone::Danger,
                text: format!("Failed to save config: {err}"),
            })),
            }
        }
        WorkerCommand::PersistTheme(mode) => match persist_theme_only(config_path, mode) {
            Ok(()) => {
                if let Ok(IpcResponse::Status(st)) =
                    ipc::send_request(socket_path, IpcRequest::ReloadConfig, IPC_REQ_TIMEOUT).await
                {
                    send(WorkerUpdate::Status(st));
                }
            }
            Err(err) => {
                send(WorkerUpdate::Banner(BannerMessage {
                    tone: BadgeTone::Danger,
                    text: format!("Failed to save theme: {err}"),
                }));
            }
        },
        WorkerCommand::PersistUiLang(lang) => match persist_ui_lang_only(config_path, lang) {
            Ok(()) => {
                if let Ok(IpcResponse::Status(st)) =
                    ipc::send_request(socket_path, IpcRequest::ReloadConfig, IPC_REQ_TIMEOUT).await
                {
                    send(WorkerUpdate::Status(st));
                }
            }
            Err(err) => {
                send(WorkerUpdate::Banner(BannerMessage {
                    tone: BadgeTone::Danger,
                    text: format!("Failed to save interface language: {err}"),
                }));
            }
        },
        WorkerCommand::Action(action) => match action {
            GuiAction::ToggleDictation => {
                apply_ipc_result(
                    ipc::send_request(socket_path, IpcRequest::Toggle, IPC_REQ_TIMEOUT).await,
                    send,
                );
            }
            GuiAction::CancelDictation => {
                apply_ipc_result(
                    ipc::send_request(socket_path, IpcRequest::Cancel, IPC_REQ_TIMEOUT).await,
                    send,
                );
            }
            GuiAction::MicStart { target } => {
                apply_ipc_result(
                    ipc::send_request(
                        socket_path,
                        IpcRequest::MicStart { target },
                        MIC_REQ_TIMEOUT,
                    )
                    .await,
                    send,
                );
            }
            GuiAction::MicStop => {
                apply_ipc_result(
                    ipc::send_request(socket_path, IpcRequest::MicStop, MIC_REQ_TIMEOUT).await,
                    send,
                );
            }
            GuiAction::RefreshAdb => {
                refresh_adb(send).await;
            }
            GuiAction::PairWithCode { endpoint, code } => {
                match ipc::send_request(
                    socket_path,
                    IpcRequest::MicPair {
                        endpoint: endpoint.clone(),
                        code: code.clone(),
                    },
                    PAIR_REQ_TIMEOUT,
                )
                .await
                {
                    Ok(IpcResponse::Ok { message }) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Success,
                            text: message,
                        }));
                        refresh_adb(send).await;
                    }
                    Ok(IpcResponse::Error { message }) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Danger,
                            text: message,
                        }));
                    }
                    _ => match adb::pair_with_code(&endpoint, &code, Duration::from_secs(10)).await
                    {
                        Ok(msg) => {
                            send(WorkerUpdate::Banner(BannerMessage {
                                tone: BadgeTone::Success,
                                text: msg,
                            }));
                            refresh_adb(send).await;
                        }
                        Err(err) => send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Danger,
                            text: err.to_string(),
                        })),
                    },
                }
            }
            GuiAction::RefreshHistory => {
                refresh_history(socket_path, history_path, send).await;
            }
            GuiAction::DeleteHistory { id } => {
                match ipc::send_request(
                    socket_path,
                    IpcRequest::DeleteHistory { id },
                    IPC_REQ_TIMEOUT,
                )
                .await
                {
                    Ok(IpcResponse::Ok { .. }) => {}
                    Ok(IpcResponse::Error { message }) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Danger,
                            text: format!("Failed to delete history entry: {message}"),
                        }));
                        refresh_history(socket_path, history_path, send).await;
                    }
                    Ok(other) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Danger,
                            text: format!("Unexpected response deleting history entry: {other:?}"),
                        }));
                        refresh_history(socket_path, history_path, send).await;
                    }
                    Err(_) => match HistoryStore::open(history_path).and_then(|s| s.delete(id)) {
                        Ok(true) => {}
                        Ok(false) => {
                            send(WorkerUpdate::Banner(BannerMessage {
                                tone: BadgeTone::Danger,
                                text: format!("Failed to delete history entry #{id}: not found"),
                            }));
                            refresh_history(socket_path, history_path, send).await;
                        }
                        Err(err) => {
                            send(WorkerUpdate::Banner(BannerMessage {
                                tone: BadgeTone::Danger,
                                text: format!("Failed to delete history entry: {err}"),
                            }));
                            refresh_history(socket_path, history_path, send).await;
                        }
                    },
                }
            }
            GuiAction::ClearHistory => {
                match ipc::send_request(socket_path, IpcRequest::ClearHistory, IPC_REQ_TIMEOUT)
                    .await
                {
                    Ok(IpcResponse::Ok { .. }) => {}
                    Ok(IpcResponse::Error { message }) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Danger,
                            text: format!("Failed to clear history: {message}"),
                        }));
                        refresh_history(socket_path, history_path, send).await;
                    }
                    Ok(other) => {
                        send(WorkerUpdate::Banner(BannerMessage {
                            tone: BadgeTone::Danger,
                            text: format!("Unexpected response clearing history: {other:?}"),
                        }));
                        refresh_history(socket_path, history_path, send).await;
                    }
                    Err(_) => match HistoryStore::open(history_path).and_then(|s| s.clear()) {
                        Ok(_) => {}
                        Err(err) => {
                            send(WorkerUpdate::Banner(BannerMessage {
                                tone: BadgeTone::Danger,
                                text: format!("Failed to clear history: {err}"),
                            }));
                            refresh_history(socket_path, history_path, send).await;
                        }
                    },
                }
            }
            GuiAction::DownloadModel => {
                apply_ipc_result(
                    ipc::send_request(socket_path, IpcRequest::ModelDownload, IPC_REQ_TIMEOUT)
                        .await,
                    send,
                );
            }
            GuiAction::CancelModelDownload => {
                apply_ipc_result(
                    ipc::send_request(
                        socket_path,
                        IpcRequest::ModelCancelDownload,
                        IPC_REQ_TIMEOUT,
                    )
                    .await,
                    send,
                );
            }
            GuiAction::DeleteModel => {
                apply_ipc_result(
                    ipc::send_request(socket_path, IpcRequest::ModelDelete, IPC_REQ_TIMEOUT).await,
                    send,
                );
            }
            GuiAction::RegenerateQr
            | GuiAction::SaveConfig
            | GuiAction::CopyText(_)
            | GuiAction::ToggleTheme
            | GuiAction::ChangeUiLang(_) => {}
        },
    }
}

fn apply_ipc_result(res: Result<IpcResponse, VoxError>, send: &(impl Fn(WorkerUpdate) + ?Sized)) {
    match res {
        Ok(IpcResponse::Status(st)) => send(WorkerUpdate::Status(st)),
        Ok(IpcResponse::Ok { message }) => send(WorkerUpdate::Banner(BannerMessage {
            tone: BadgeTone::Success,
            text: message,
        })),
        Ok(IpcResponse::Error { message }) => send(WorkerUpdate::Banner(BannerMessage {
            tone: BadgeTone::Danger,
            text: message,
        })),
        Ok(_) => {}
        Err(err) => {
            send(WorkerUpdate::DaemonOffline);
            send(WorkerUpdate::Banner(BannerMessage {
                tone: BadgeTone::Warning,
                text: format!("Daemon unavailable: {err}"),
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_override_parser_accepts_valid_and_rejects_invalid_values() {
        assert_eq!(parse_theme_override(None).unwrap(), None);
        assert_eq!(
            parse_theme_override(Some("dark")).unwrap(),
            Some(ThemeMode::Dark)
        );
        assert_eq!(
            parse_theme_override(Some("LIGHT")).unwrap(),
            Some(ThemeMode::Light)
        );
        assert_eq!(
            parse_theme_override(Some("system")).unwrap(),
            Some(ThemeMode::System)
        );
        assert!(parse_theme_override(Some("neon")).is_err());
    }

    #[test]
    fn persist_ui_lang_only_updates_ui_language_without_clobbering_other_fields() {
        let dir = std::env::temp_dir().join(format!("voxlink-ui-lang-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");

        let cfg = Config {
            language: "de".to_string(),
            hotkey_key: "f9".to_string(),
            ui_language: UiLang::En,
            ..Default::default()
        };
        cfg.save(&path).expect("seed config");

        persist_ui_lang_only(&path, UiLang::Ru).expect("persist ui_language");
        let reloaded = Config::load(&path).expect("reload config");
        assert_eq!(reloaded.ui_language, UiLang::Ru);
        assert_eq!(reloaded.language, "de");
        assert_eq!(reloaded.hotkey_key, "f9");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

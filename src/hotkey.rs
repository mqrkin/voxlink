use std::collections::HashSet;
use std::fs;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, Device, EventType, InputEvent, KeyCode};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::config::{Config, HotkeyMode, UiLang};

pub const VIRTUAL_KEYBOARD_NAME: &str = "voxlink virtual keyboard";
pub const MIN_HOLD_THRESHOLD_MS: u64 = 80;
pub const MAX_HOLD_THRESHOLD_MS: u64 = 1000;
const HOTPLUG_RESCAN_INTERVAL: Duration = Duration::from_secs(3);

pub const HOTKEY_PRESETS: &[(&str, &str)] = &[
    ("grave", "` / ~"),
    ("rightalt", "Right Alt"),
    ("f8", "F8"),
    ("f9", "F9"),
    ("f10", "F10"),
    ("pause", "Pause"),
    ("scrolllock", "Scroll Lock"),
    ("insert", "Insert"),
    ("capslock", "Caps Lock"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyStatus {
    pub active: bool,
    pub mode: HotkeyMode,
    pub key: String,
    pub hold_threshold_ms: u64,
    pub tap_passthrough: bool,
    pub devices_grabbed: usize,
    pub error: Option<String>,
}

impl HotkeyStatus {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            active: false,
            mode: cfg.hotkey_mode,
            key: cfg.hotkey_key.clone(),
            hold_threshold_ms: clamp_hold_threshold(cfg.hold_threshold_ms),
            tap_passthrough: cfg.hotkey_tap_passthrough,
            devices_grabbed: 0,
            error: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyTrigger {
    StartRecording,
    StopRecording,
    ToggleRecording,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub mode: HotkeyMode,
    pub key: KeyCode,
    pub hold_threshold: Duration,
    pub tap_passthrough: bool,
}

impl HotkeyConfig {
    pub fn from_app_config(cfg: &Config) -> Result<Self, String> {
        let key = parse_key_code(&cfg.hotkey_key).ok_or_else(|| {
            format!(
                "unknown hotkey '{}' (try 'grave', 'rightalt', 'f9', 'pause', or 'KEY_*')",
                cfg.hotkey_key
            )
        })?;
        Ok(Self {
            mode: cfg.hotkey_mode,
            key,
            hold_threshold: Duration::from_millis(clamp_hold_threshold(cfg.hold_threshold_ms)),
            tap_passthrough: cfg.hotkey_tap_passthrough,
        })
    }
}

pub fn clamp_hold_threshold(ms: u64) -> u64 {
    ms.clamp(MIN_HOLD_THRESHOLD_MS, MAX_HOLD_THRESHOLD_MS)
}

pub fn parse_key_code(raw: &str) -> Option<KeyCode> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    match lower.as_str() {
        "grave" | "`" | "~" | "ё" | "º" | "ª" | "^" | "°" | "²" | "tilde" | "backtick"
        | "key_grave" => Some(KeyCode::KEY_GRAVE),
        "rightalt" | "ralt" | "altgr" | "right_alt" | "key_rightalt" => Some(KeyCode::KEY_RIGHTALT),
        "leftalt" | "lalt" | "left_alt" | "key_leftalt" => Some(KeyCode::KEY_LEFTALT),
        "rightctrl" | "rctrl" | "right_ctrl" | "key_rightctrl" => Some(KeyCode::KEY_RIGHTCTRL),
        "leftctrl" | "lctrl" | "left_ctrl" | "key_leftctrl" => Some(KeyCode::KEY_LEFTCTRL),
        "capslock" | "caps" | "caps_lock" | "key_capslock" => Some(KeyCode::KEY_CAPSLOCK),
        "pause" | "key_pause" => Some(KeyCode::KEY_PAUSE),
        "scrolllock" | "scroll_lock" | "scrlk" | "key_scrolllock" => Some(KeyCode::KEY_SCROLLLOCK),
        "insert" | "ins" | "key_insert" => Some(KeyCode::KEY_INSERT),
        "menu" | "compose" | "key_compose" => Some(KeyCode::KEY_COMPOSE),
        "f1" => Some(KeyCode::KEY_F1),
        "f2" => Some(KeyCode::KEY_F2),
        "f3" => Some(KeyCode::KEY_F3),
        "f4" => Some(KeyCode::KEY_F4),
        "f5" => Some(KeyCode::KEY_F5),
        "f6" => Some(KeyCode::KEY_F6),
        "f7" => Some(KeyCode::KEY_F7),
        "f8" => Some(KeyCode::KEY_F8),
        "f9" => Some(KeyCode::KEY_F9),
        "f10" => Some(KeyCode::KEY_F10),
        "f11" => Some(KeyCode::KEY_F11),
        "f12" => Some(KeyCode::KEY_F12),
        _ => {
            let upper = trimmed.to_uppercase();
            if let Ok(kc) = KeyCode::from_str(&upper) {
                return Some(kc);
            }
            let prefixed = if upper.starts_with("KEY_") {
                upper
            } else {
                format!("KEY_{upper}")
            };
            KeyCode::from_str(&prefixed).ok()
        }
    }
}

pub fn grave_key_label(lang: UiLang) -> &'static str {
    match lang {
        UiLang::En | UiLang::Zh => "` / ~",
        UiLang::Es => "º / ª",
        UiLang::De => "^ / °",
        UiLang::Ru => "` / ё",
        UiLang::Fr => "²",
    }
}

pub fn key_display_label(raw: &str) -> String {
    key_display_label_for_lang(raw, UiLang::En)
}

pub fn key_display_label_for_lang(raw: &str, lang: UiLang) -> String {
    let lower = raw.trim().to_lowercase();
    if matches!(
        lower.as_str(),
        "grave"
            | "key_grave"
            | "`"
            | "~"
            | "ё"
            | "º"
            | "ª"
            | "^"
            | "°"
            | "²"
            | "tilde"
            | "backtick"
    ) {
        return grave_key_label(lang).to_string();
    }
    for (id, label) in HOTKEY_PRESETS {
        if *id == lower || format!("key_{id}") == lower {
            return (*label).to_string();
        }
    }
    raw.trim().to_uppercase()
}

pub fn is_modifier_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::KEY_LEFTSHIFT
            | KeyCode::KEY_RIGHTSHIFT
            | KeyCode::KEY_LEFTCTRL
            | KeyCode::KEY_RIGHTCTRL
            | KeyCode::KEY_LEFTALT
            | KeyCode::KEY_RIGHTALT
            | KeyCode::KEY_LEFTMETA
            | KeyCode::KEY_RIGHTMETA
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    EmitKey { code: KeyCode, value: i32 },
    EmitTap { code: KeyCode },
    Trigger(HotkeyTrigger),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyPhase {
    Idle,
    PendingTap { pressed_at: Instant },
    Holding,
    ToggleSwallowing,
    PassThroughHeld,
}

#[derive(Debug)]
pub struct HotkeyStateMachine {
    config: HotkeyConfig,
    phase: HotkeyPhase,
    other_modifiers_held: HashSet<KeyCode>,
    forwarded_keys_down: HashSet<KeyCode>,
}

impl HotkeyStateMachine {
    pub fn new(config: HotkeyConfig) -> Self {
        Self {
            config,
            phase: HotkeyPhase::Idle,
            other_modifiers_held: HashSet::new(),
            forwarded_keys_down: HashSet::new(),
        }
    }

    pub fn update_config(&mut self, new_config: HotkeyConfig) -> Vec<HotkeyAction> {
        let mut actions = Vec::new();
        match self.phase {
            HotkeyPhase::Holding => {
                actions.push(HotkeyAction::Trigger(HotkeyTrigger::StopRecording));
            }
            HotkeyPhase::PassThroughHeld => {
                let code = self.config.key;
                self.forwarded_keys_down.remove(&code);
                actions.push(HotkeyAction::EmitKey { code, value: 0 });
            }
            HotkeyPhase::PendingTap { .. } | HotkeyPhase::ToggleSwallowing | HotkeyPhase::Idle => {}
        }
        self.phase = HotkeyPhase::Idle;
        self.other_modifiers_held.remove(&new_config.key);
        self.config = new_config;
        actions
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        match self.phase {
            HotkeyPhase::PendingTap { pressed_at } => Some(pressed_at + self.config.hold_threshold),
            _ => None,
        }
    }

    pub fn has_held_keys(&self) -> bool {
        !self.forwarded_keys_down.is_empty() || self.phase != HotkeyPhase::Idle
    }

    pub fn on_tick(&mut self, now: Instant) -> Vec<HotkeyAction> {
        if let HotkeyPhase::PendingTap { pressed_at } = self.phase
            && now.saturating_duration_since(pressed_at) >= self.config.hold_threshold
        {
            self.phase = HotkeyPhase::Holding;
            return vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)];
        }
        Vec::new()
    }

    pub fn on_key_event(&mut self, code: KeyCode, value: i32, now: Instant) -> Vec<HotkeyAction> {
        let mut actions = Vec::new();

        if self.config.mode == HotkeyMode::Disabled {
            self.track_forwarded(code, value);
            actions.push(HotkeyAction::EmitKey { code, value });
            return actions;
        }

        if code == self.config.key {
            return self.handle_hotkey_event(code, value, now);
        }

        // Track modifiers other than the hotkey itself so Shift+grave / Alt+grave / Ctrl+grave pass through.
        if is_modifier_key(code) {
            match value {
                0 => {
                    self.other_modifiers_held.remove(&code);
                }
                1 | 2 => {
                    self.other_modifiers_held.insert(code);
                }
                _ => {}
            }
        }

        // Rollover while waiting in PendingTap (e.g. fast typing "ёлка" or "`code`"):
        // immediately flush buffered tap before forwarding the next key press.
        if value == 1
            && let HotkeyPhase::PendingTap { .. } = self.phase
        {
            self.phase = HotkeyPhase::Idle;
            if self.config.tap_passthrough {
                actions.push(HotkeyAction::EmitTap {
                    code: self.config.key,
                });
            }
        }

        self.track_forwarded(code, value);
        actions.push(HotkeyAction::EmitKey { code, value });
        actions
    }

    fn handle_hotkey_event(
        &mut self,
        code: KeyCode,
        value: i32,
        now: Instant,
    ) -> Vec<HotkeyAction> {
        match value {
            1 => {
                // Modifier + hotkey (e.g. Shift+grave -> ~ / Ё, Alt+grave -> Niri switcher): pass straight through.
                if !self.other_modifiers_held.is_empty() {
                    self.phase = HotkeyPhase::PassThroughHeld;
                    self.track_forwarded(code, 1);
                    return vec![HotkeyAction::EmitKey { code, value: 1 }];
                }

                match self.config.mode {
                    HotkeyMode::Hold => {
                        if self.phase == HotkeyPhase::Idle {
                            self.phase = HotkeyPhase::PendingTap { pressed_at: now };
                        }
                        Vec::new()
                    }
                    HotkeyMode::Toggle => {
                        if self.phase == HotkeyPhase::Idle {
                            self.phase = HotkeyPhase::ToggleSwallowing;
                            vec![HotkeyAction::Trigger(HotkeyTrigger::ToggleRecording)]
                        } else {
                            Vec::new()
                        }
                    }
                    HotkeyMode::Disabled => {
                        self.track_forwarded(code, 1);
                        vec![HotkeyAction::EmitKey { code, value: 1 }]
                    }
                }
            }
            2 => match self.phase {
                HotkeyPhase::PassThroughHeld => vec![HotkeyAction::EmitKey { code, value: 2 }],
                HotkeyPhase::PendingTap { pressed_at } => {
                    if now.saturating_duration_since(pressed_at) >= self.config.hold_threshold {
                        self.phase = HotkeyPhase::Holding;
                        vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)]
                    } else {
                        Vec::new()
                    }
                }
                HotkeyPhase::Holding | HotkeyPhase::ToggleSwallowing => Vec::new(),
                HotkeyPhase::Idle => Vec::new(),
            },
            0 => match self.phase {
                HotkeyPhase::PendingTap { .. } => {
                    self.phase = HotkeyPhase::Idle;
                    if self.config.tap_passthrough {
                        vec![HotkeyAction::EmitTap { code }]
                    } else {
                        Vec::new()
                    }
                }
                HotkeyPhase::Holding => {
                    self.phase = HotkeyPhase::Idle;
                    vec![HotkeyAction::Trigger(HotkeyTrigger::StopRecording)]
                }
                HotkeyPhase::ToggleSwallowing => {
                    self.phase = HotkeyPhase::Idle;
                    Vec::new()
                }
                HotkeyPhase::PassThroughHeld => {
                    self.phase = HotkeyPhase::Idle;
                    self.track_forwarded(code, 0);
                    vec![HotkeyAction::EmitKey { code, value: 0 }]
                }
                HotkeyPhase::Idle => {
                    if self.forwarded_keys_down.remove(&code) {
                        vec![HotkeyAction::EmitKey { code, value: 0 }]
                    } else {
                        Vec::new()
                    }
                }
            },
            _ => Vec::new(),
        }
    }

    pub fn reset_and_release_all(&mut self) -> Vec<HotkeyAction> {
        let mut actions = Vec::new();
        if self.phase == HotkeyPhase::Holding {
            actions.push(HotkeyAction::Trigger(HotkeyTrigger::StopRecording));
        }
        self.phase = HotkeyPhase::Idle;
        self.other_modifiers_held.clear();
        let held: Vec<KeyCode> = self.forwarded_keys_down.drain().collect();
        for code in held {
            actions.push(HotkeyAction::EmitKey { code, value: 0 });
        }
        actions
    }

    fn track_forwarded(&mut self, code: KeyCode, value: i32) {
        match value {
            0 => {
                self.forwarded_keys_down.remove(&code);
            }
            1 => {
                self.forwarded_keys_down.insert(code);
            }
            _ => {}
        }
    }
}

enum EngineControl {
    UpdateConfig(Box<Config>),
    Shutdown,
}

pub struct HotkeyEngineHandle {
    ctrl_tx: std::sync::mpsc::Sender<EngineControl>,
    wake_wr_fd: i32,
    status: Arc<Mutex<HotkeyStatus>>,
    join: Option<JoinHandle<()>>,
}

impl HotkeyEngineHandle {
    pub fn spawn(
        initial_cfg: Config,
        trigger_tx: mpsc::UnboundedSender<HotkeyTrigger>,
        on_status: Arc<dyn Fn(HotkeyStatus) + Send + Sync>,
    ) -> Self {
        let status = Arc::new(Mutex::new(HotkeyStatus::from_config(&initial_cfg)));
        let (ctrl_tx, ctrl_rx) = std::sync::mpsc::channel();

        let mut pipe_fds = [0i32; 2];
        let pipe_ok =
            unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } == 0;
        let (wake_rd_fd, wake_wr_fd) = if pipe_ok {
            (pipe_fds[0], pipe_fds[1])
        } else {
            (-1, -1)
        };

        let status_clone = Arc::clone(&status);
        let join = thread::Builder::new()
            .name("voxlink-hotkey".to_string())
            .spawn(move || {
                run_hotkey_thread(
                    initial_cfg,
                    ctrl_rx,
                    wake_rd_fd,
                    trigger_tx,
                    status_clone,
                    on_status,
                );
                if wake_rd_fd >= 0 {
                    unsafe {
                        libc::close(wake_rd_fd);
                    }
                }
            })
            .ok();

        Self {
            ctrl_tx,
            wake_wr_fd,
            status,
            join,
        }
    }

    pub fn update_config(&self, cfg: Config) {
        let _ = self
            .ctrl_tx
            .send(EngineControl::UpdateConfig(Box::new(cfg)));
        self.wake();
    }

    pub fn status(&self) -> HotkeyStatus {
        self.status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    pub fn shutdown(&mut self) {
        let _ = self.ctrl_tx.send(EngineControl::Shutdown);
        self.wake();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        if self.wake_wr_fd >= 0 {
            unsafe {
                libc::close(self.wake_wr_fd);
            }
            self.wake_wr_fd = -1;
        }
    }

    fn wake(&self) {
        if self.wake_wr_fd >= 0 {
            let byte: u8 = 1;
            unsafe {
                let _ = libc::write(self.wake_wr_fd, (&byte as *const u8).cast(), 1);
            }
        }
    }
}

impl Drop for HotkeyEngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct GrabbedKeyboard {
    path: PathBuf,
    device: Device,
}

fn run_hotkey_thread(
    mut app_cfg: Config,
    ctrl_rx: std::sync::mpsc::Receiver<EngineControl>,
    wake_rd_fd: i32,
    trigger_tx: mpsc::UnboundedSender<HotkeyTrigger>,
    status_slot: Arc<Mutex<HotkeyStatus>>,
    on_status: Arc<dyn Fn(HotkeyStatus) + Send + Sync>,
) {
    let mut grabbed: Vec<GrabbedKeyboard> = Vec::new();
    let mut vkbd: Option<VirtualDevice> = None;
    let mut sm: Option<HotkeyStateMachine> = None;
    let mut last_scan = Instant::now() - HOTPLUG_RESCAN_INTERVAL;

    let publish = |st: HotkeyStatus| {
        if let Ok(mut guard) = status_slot.lock() {
            *guard = st.clone();
        }
        on_status(st);
    };

    reconfigure_runtime(
        &app_cfg,
        &mut grabbed,
        &mut vkbd,
        &mut sm,
        &trigger_tx,
        &publish,
    );

    loop {
        // Compute poll timeout: exact hold deadline when PendingTap, otherwise periodic hotplug check.
        let timeout_ms: i32 = if let Some(deadline) = sm.as_ref().and_then(|s| s.next_deadline()) {
            let rem = deadline.saturating_duration_since(Instant::now());
            rem.as_millis().clamp(1, 1000) as i32
        } else if app_cfg.hotkey_mode == HotkeyMode::Disabled {
            1000
        } else {
            HOTPLUG_RESCAN_INTERVAL.as_millis() as i32
        };

        let mut pollfds: Vec<libc::pollfd> = Vec::with_capacity(grabbed.len() + 1);
        if wake_rd_fd >= 0 {
            pollfds.push(libc::pollfd {
                fd: wake_rd_fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        for gk in &grabbed {
            pollfds.push(libc::pollfd {
                fd: gk.device.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }

        if !pollfds.is_empty() {
            let _ = unsafe {
                libc::poll(
                    pollfds.as_mut_ptr(),
                    pollfds.len() as libc::nfds_t,
                    timeout_ms,
                )
            };
        } else {
            thread::sleep(Duration::from_millis(timeout_ms.max(20) as u64));
        }

        // Drain wakeup pipe.
        if wake_rd_fd >= 0 {
            let mut buf = [0u8; 64];
            unsafe { while libc::read(wake_rd_fd, buf.as_mut_ptr().cast(), buf.len()) > 0 {} }
        }

        // Handle control commands.
        let mut should_exit = false;
        while let Ok(cmd) = ctrl_rx.try_recv() {
            match cmd {
                EngineControl::Shutdown => {
                    should_exit = true;
                }
                EngineControl::UpdateConfig(new_cfg) => {
                    app_cfg = *new_cfg;
                    reconfigure_runtime(
                        &app_cfg,
                        &mut grabbed,
                        &mut vkbd,
                        &mut sm,
                        &trigger_tx,
                        &publish,
                    );
                }
            }
        }
        if should_exit {
            break;
        }

        // Fire hold timer tick if PendingTap threshold elapsed.
        let now = Instant::now();
        if let Some(machine) = sm.as_mut() {
            let tick_actions = machine.on_tick(now);
            apply_actions(&tick_actions, &mut vkbd, &trigger_tx);
        }

        // Read all pending events from grabbed keyboards.
        let mut disconnected_indices = Vec::new();
        for (idx, gk) in grabbed.iter_mut().enumerate() {
            match gk.device.fetch_events() {
                Ok(iter) => {
                    for ev in iter {
                        match ev.event_type() {
                            EventType::KEY => {
                                let code = KeyCode::new(ev.code());
                                if let Some(machine) = sm.as_mut() {
                                    let actions =
                                        machine.on_key_event(code, ev.value(), Instant::now());
                                    apply_actions(&actions, &mut vkbd, &trigger_tx);
                                } else if let Some(vdev) = vkbd.as_mut() {
                                    // Safety net: never swallow keys if state machine is absent.
                                    let _ = vdev.emit(&[ev]);
                                }
                            }
                            EventType::SYNCHRONIZATION => {
                                // Emit actions emit their own SYN_REPORT frames.
                            }
                            _ => {
                                // Pass through non-key events (e.g. MSC_SCAN) cleanly.
                                if let Some(vdev) = vkbd.as_mut() {
                                    let _ = vdev.emit(&[ev]);
                                }
                            }
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    tracing::warn!("hotkey device {} disconnected: {err}", gk.path.display());
                    disconnected_indices.push(idx);
                }
            }
        }

        if !disconnected_indices.is_empty() {
            // Release any keys held on disconnected devices (USB unplug / keyd restart)
            // so nothing sticks down and hotplug rescan is never permanently blocked.
            if let Some(machine) = sm.as_mut() {
                let actions = machine.reset_and_release_all();
                apply_actions(&actions, &mut vkbd, &trigger_tx);
            }
            for idx in disconnected_indices.into_iter().rev() {
                let mut removed = grabbed.remove(idx);
                let _ = removed.device.ungrab();
            }
            if grabbed.is_empty() {
                vkbd = None;
            }
            update_status_from_grabbed(&app_cfg, &grabbed, None, &publish);
        }

        // Periodically scan for newly plugged keyboards ONLY when state machine is active and idle.
        if should_rescan_hotplug(app_cfg.hotkey_mode, sm.as_ref())
            && last_scan.elapsed() >= HOTPLUG_RESCAN_INTERVAL
        {
            last_scan = Instant::now();
            if grab_missing_keyboards(&mut grabbed, &mut vkbd) {
                update_status_from_grabbed(&app_cfg, &grabbed, None, &publish);
            }
        }
    }

    // Clean shutdown: release any held keys, ungrab devices, drop virtual keyboard.
    if let Some(machine) = sm.as_mut() {
        let actions = machine.reset_and_release_all();
        apply_actions(&actions, &mut vkbd, &trigger_tx);
    }
    release_all_grabs(&mut grabbed, &mut vkbd);
}

fn reconfigure_runtime(
    app_cfg: &Config,
    grabbed: &mut Vec<GrabbedKeyboard>,
    vkbd: &mut Option<VirtualDevice>,
    sm: &mut Option<HotkeyStateMachine>,
    trigger_tx: &mpsc::UnboundedSender<HotkeyTrigger>,
    publish: &impl Fn(HotkeyStatus),
) {
    if app_cfg.hotkey_mode == HotkeyMode::Disabled {
        if let Some(machine) = sm.as_mut() {
            let actions = machine.reset_and_release_all();
            apply_actions(&actions, vkbd, trigger_tx);
        }
        *sm = None;
        release_all_grabs(grabbed, vkbd);
        let mut st = HotkeyStatus::from_config(app_cfg);
        st.active = false;
        publish(st);
        return;
    }

    let parsed = match HotkeyConfig::from_app_config(app_cfg) {
        Ok(cfg) => cfg,
        Err(msg) => {
            if let Some(machine) = sm.as_mut() {
                let actions = machine.reset_and_release_all();
                apply_actions(&actions, vkbd, trigger_tx);
            }
            *sm = None;
            release_all_grabs(grabbed, vkbd);
            let mut st = HotkeyStatus::from_config(app_cfg);
            st.active = false;
            st.devices_grabbed = 0;
            st.error = Some(msg);
            publish(st);
            return;
        }
    };

    if let Some(machine) = sm.as_mut() {
        let actions = machine.update_config(parsed);
        apply_actions(&actions, vkbd, trigger_tx);
    } else {
        *sm = Some(HotkeyStateMachine::new(parsed));
    }

    if grabbed.is_empty() || vkbd.is_none() {
        match init_grabs_and_uinput(grabbed, vkbd) {
            Ok(()) => update_status_from_grabbed(app_cfg, grabbed, None, publish),
            Err(err) => {
                release_all_grabs(grabbed, vkbd);
                update_status_from_grabbed(app_cfg, grabbed, Some(err), publish);
            }
        }
    } else {
        update_status_from_grabbed(app_cfg, grabbed, None, publish);
    }
}

fn update_status_from_grabbed(
    app_cfg: &Config,
    grabbed: &[GrabbedKeyboard],
    err: Option<String>,
    publish: &impl Fn(HotkeyStatus),
) {
    let mut st = HotkeyStatus::from_config(app_cfg);
    st.devices_grabbed = grabbed.len();
    st.active = app_cfg.hotkey_mode != HotkeyMode::Disabled && !grabbed.is_empty() && err.is_none();
    st.error = err.or_else(|| {
        if app_cfg.hotkey_mode != HotkeyMode::Disabled && grabbed.is_empty() {
            Some("no accessible keyboard devices (check 'input' group membership)".to_string())
        } else {
            None
        }
    });
    publish(st);
}

fn release_all_grabs(grabbed: &mut Vec<GrabbedKeyboard>, vkbd: &mut Option<VirtualDevice>) {
    for mut gk in grabbed.drain(..) {
        let _ = gk.device.ungrab();
    }
    *vkbd = None;
}

fn is_candidate_keyboard(dev: &Device) -> bool {
    if let Some(name) = dev.name() {
        let lower = name.to_lowercase();
        if lower.contains(VIRTUAL_KEYBOARD_NAME) {
            return false;
        }
    }
    let Some(keys) = dev.supported_keys() else {
        return false;
    };
    keys.contains(KeyCode::KEY_A)
        && keys.contains(KeyCode::KEY_ENTER)
        && keys.contains(KeyCode::KEY_SPACE)
}

fn discover_keyboard_paths() -> Vec<(PathBuf, bool)> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.starts_with("event") {
            continue;
        }
        if let Ok(dev) = Device::open(&path)
            && is_candidate_keyboard(&dev)
        {
            let is_keyd = dev
                .name()
                .map(|n| n.to_lowercase().contains("keyd virtual keyboard"))
                .unwrap_or(false);
            found.push((path, is_keyd));
        }
    }
    // Prefer keyd virtual keyboard first if present.
    found.sort_by_key(|(p, is_keyd)| (!*is_keyd, p.clone()));
    found
}

fn build_virtual_keyboard(grabbed: &[GrabbedKeyboard]) -> Result<VirtualDevice, String> {
    let mut keys = AttributeSet::<KeyCode>::new();
    for gk in grabbed {
        if let Some(supported) = gk.device.supported_keys() {
            for k in supported.iter() {
                keys.insert(k);
            }
        }
    }
    // Always include common keys + grave so synthetic taps work even on minimal virtual keyboards.
    for extra in [
        KeyCode::KEY_GRAVE,
        KeyCode::KEY_RIGHTALT,
        KeyCode::KEY_F8,
        KeyCode::KEY_F9,
        KeyCode::KEY_F10,
        KeyCode::KEY_PAUSE,
        KeyCode::KEY_SCROLLLOCK,
        KeyCode::KEY_INSERT,
        KeyCode::KEY_CAPSLOCK,
    ] {
        keys.insert(extra);
    }

    VirtualDevice::builder()
        .map_err(|e| format!("failed to open /dev/uinput ({e}); add user to 'input' group"))?
        .name(VIRTUAL_KEYBOARD_NAME)
        .with_keys(&keys)
        .map_err(|e| format!("failed to register virtual keyboard keys: {e}"))?
        .build()
        .map_err(|e| format!("failed to create virtual keyboard device: {e}"))
}

fn set_nonblocking(dev: &Device) {
    let fd = dev.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn wait_until_keys_released(dev: &Device) {
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        match dev.get_key_state() {
            Ok(state) if state.iter().next().is_none() => break,
            Ok(_) => thread::sleep(Duration::from_millis(15)),
            Err(_) => break,
        }
    }
}

fn init_grabs_and_uinput(
    grabbed: &mut Vec<GrabbedKeyboard>,
    vkbd: &mut Option<VirtualDevice>,
) -> Result<(), String> {
    let candidates = discover_keyboard_paths();
    let has_keyd = candidates.iter().any(|(_, is_keyd)| *is_keyd);

    for (path, is_keyd) in candidates {
        // When keyd is active, avoid double-grabbing ungrabbed mirror HID interfaces of physical keyboards
        // if keyd virtual keyboard is already grabbed; still grab keyd virtual keyboard cleanly.
        if has_keyd
            && !is_keyd
            && grabbed.iter().any(|g| {
                g.device
                    .name()
                    .is_some_and(|n| n.to_lowercase().contains("keyd"))
            })
        {
            // Try grab only if device isn't already owned by keyd? Wait: on HFD keyboards, event15
            // is an ungrabbed auxiliary HID keyboard interface — keep grabbing ONLY keyd virtual keyboard
            // when keyd is active so we never interfere with keyd's remapping layer.
            continue;
        }

        let Ok(mut dev) = Device::open(&path) else {
            continue;
        };
        wait_until_keys_released(&dev);
        match dev.grab() {
            Ok(()) => {
                set_nonblocking(&dev);
                tracing::info!(
                    "hotkey engine grabbed {} ({})",
                    path.display(),
                    dev.name().unwrap_or("unknown")
                );
                grabbed.push(GrabbedKeyboard { path, device: dev });
            }
            Err(err) => {
                // EBUSY is expected for physical keyboards already grabbed by keyd.
                tracing::debug!("skipping {} on grab: {err}", path.display());
            }
        }
    }

    if grabbed.is_empty() {
        return Err("no keyboard devices could be grabbed (check 'input' group)".to_string());
    }

    let vdev = build_virtual_keyboard(grabbed)?;
    *vkbd = Some(vdev);
    Ok(())
}

fn should_rescan_hotplug(mode: HotkeyMode, sm: Option<&HotkeyStateMachine>) -> bool {
    mode != HotkeyMode::Disabled && sm.is_some_and(|machine| !machine.has_held_keys())
}

fn grab_missing_keyboards(
    grabbed: &mut Vec<GrabbedKeyboard>,
    vkbd: &mut Option<VirtualDevice>,
) -> bool {
    let existing: HashSet<PathBuf> = grabbed.iter().map(|g| g.path.clone()).collect();
    let candidates = discover_keyboard_paths();
    let has_keyd = candidates.iter().any(|(_, is_keyd)| *is_keyd);
    let mut added = false;

    for (path, is_keyd) in candidates {
        if existing.contains(&path) {
            continue;
        }
        if has_keyd && !is_keyd {
            continue;
        }
        let Ok(mut dev) = Device::open(&path) else {
            continue;
        };
        wait_until_keys_released(&dev);
        if dev.grab().is_ok() {
            set_nonblocking(&dev);
            grabbed.push(GrabbedKeyboard { path, device: dev });
            added = true;
        }
    }

    if added && vkbd.is_none() {
        match build_virtual_keyboard(grabbed) {
            Ok(vdev) => *vkbd = Some(vdev),
            Err(err) => {
                // Never keep exclusive keyboard grabs without a working uinput output device.
                tracing::error!("hotplug virtual keyboard creation failed: {err}");
                release_all_grabs(grabbed, vkbd);
                return false;
            }
        }
    }
    added
}

fn apply_actions(
    actions: &[HotkeyAction],
    vkbd: &mut Option<VirtualDevice>,
    trigger_tx: &mpsc::UnboundedSender<HotkeyTrigger>,
) {
    for action in actions {
        match *action {
            HotkeyAction::EmitKey { code, value } => {
                if let Some(vdev) = vkbd.as_mut() {
                    let ev = InputEvent::new(EventType::KEY.0, code.0, value);
                    let _ = vdev.emit(&[ev]);
                }
            }
            HotkeyAction::EmitTap { code } => {
                if let Some(vdev) = vkbd.as_mut() {
                    let down = InputEvent::new(EventType::KEY.0, code.0, 1);
                    let up = InputEvent::new(EventType::KEY.0, code.0, 0);
                    let _ = vdev.emit(&[down]);
                    let _ = vdev.emit(&[up]);
                }
            }
            HotkeyAction::Trigger(trig) => {
                let _ = trigger_tx.send(trig);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold_sm(key: KeyCode, threshold_ms: u64, tap_passthrough: bool) -> HotkeyStateMachine {
        HotkeyStateMachine::new(HotkeyConfig {
            mode: HotkeyMode::Hold,
            key,
            hold_threshold: Duration::from_millis(threshold_ms),
            tap_passthrough,
        })
    }

    #[test]
    fn parse_key_code_handles_friendly_aliases_and_rejects_garbage() {
        assert_eq!(parse_key_code("grave"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(parse_key_code("`"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(parse_key_code("ё"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(parse_key_code("º"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(parse_key_code("^"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(parse_key_code("²"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(key_display_label_for_lang("grave", UiLang::En), "` / ~");
        assert_eq!(key_display_label_for_lang("grave", UiLang::Es), "º / ª");
        assert_eq!(key_display_label_for_lang("grave", UiLang::De), "^ / °");
        assert_eq!(key_display_label_for_lang("grave", UiLang::Ru), "` / ё");
        assert_eq!(key_display_label_for_lang("grave", UiLang::Fr), "²");
        assert_eq!(key_display_label_for_lang("grave", UiLang::Zh), "` / ~");
        assert_eq!(key_display_label("grave"), "` / ~");
        assert_eq!(parse_key_code("KEY_GRAVE"), Some(KeyCode::KEY_GRAVE));
        assert_eq!(parse_key_code("rightalt"), Some(KeyCode::KEY_RIGHTALT));
        assert_eq!(parse_key_code("f9"), Some(KeyCode::KEY_F9));
        assert_eq!(parse_key_code("pause"), Some(KeyCode::KEY_PAUSE));
        assert_eq!(parse_key_code("not_a_real_key_xyz"), None);
        assert_eq!(parse_key_code(""), None);
    }

    #[test]
    fn hold_mode_short_tap_emits_original_grave_letter_without_recording() {
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 220, true);
        let t0 = Instant::now();

        assert!(sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0).is_empty());
        assert!(sm.next_deadline().is_some());

        let t1 = t0 + Duration::from_millis(120);
        let actions = sm.on_key_event(KeyCode::KEY_GRAVE, 0, t1);
        assert_eq!(
            actions,
            vec![HotkeyAction::EmitTap {
                code: KeyCode::KEY_GRAVE
            }]
        );
        assert!(sm.next_deadline().is_none());
    }

    #[test]
    fn hold_mode_long_press_starts_swallows_repeats_and_stops_on_release() {
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 220, true);
        let t0 = Instant::now();

        assert!(sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0).is_empty());
        assert!(sm.on_tick(t0 + Duration::from_millis(150)).is_empty());

        let start = sm.on_tick(t0 + Duration::from_millis(220));
        assert_eq!(
            start,
            vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)]
        );

        // OS key repeats while holding must never emit stray ` / ё characters.
        assert!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 2, t0 + Duration::from_millis(300))
                .is_empty()
        );

        let stop = sm.on_key_event(KeyCode::KEY_GRAVE, 0, t0 + Duration::from_millis(900));
        assert_eq!(
            stop,
            vec![HotkeyAction::Trigger(HotkeyTrigger::StopRecording)]
        );
    }

    #[test]
    fn hold_mode_fast_typing_rollover_flushes_grave_before_next_letter() {
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 220, true);
        let t0 = Instant::now();

        assert!(sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0).is_empty());
        // Pressing 'L' 60ms later while typing "ёлка" flushes grave tap first, then L.
        let actions = sm.on_key_event(KeyCode::KEY_L, 1, t0 + Duration::from_millis(60));
        assert_eq!(
            actions,
            vec![
                HotkeyAction::EmitTap {
                    code: KeyCode::KEY_GRAVE
                },
                HotkeyAction::EmitKey {
                    code: KeyCode::KEY_L,
                    value: 1
                }
            ]
        );
        // Subsequent release of grave must not double-emit.
        assert!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 0, t0 + Duration::from_millis(110))
                .is_empty()
        );
    }

    #[test]
    fn hold_mode_modifier_combos_pass_straight_through() {
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 220, true);
        let t0 = Instant::now();

        assert_eq!(
            sm.on_key_event(KeyCode::KEY_LEFTSHIFT, 1, t0),
            vec![HotkeyAction::EmitKey {
                code: KeyCode::KEY_LEFTSHIFT,
                value: 1
            }]
        );
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0 + Duration::from_millis(10)),
            vec![HotkeyAction::EmitKey {
                code: KeyCode::KEY_GRAVE,
                value: 1
            }]
        );
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 0, t0 + Duration::from_millis(50)),
            vec![HotkeyAction::EmitKey {
                code: KeyCode::KEY_GRAVE,
                value: 0
            }]
        );
        assert!(sm.next_deadline().is_none());
    }

    #[test]
    fn hold_mode_modifier_as_hotkey_does_not_block_itself() {
        let mut sm = hold_sm(KeyCode::KEY_RIGHTALT, 200, false);
        let t0 = Instant::now();

        assert!(sm.on_key_event(KeyCode::KEY_RIGHTALT, 1, t0).is_empty());
        assert_eq!(
            sm.on_tick(t0 + Duration::from_millis(200)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)]
        );
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_RIGHTALT, 0, t0 + Duration::from_millis(500)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StopRecording)]
        );
    }

    #[test]
    fn toggle_mode_triggers_on_bare_press_and_passes_modifier_combos() {
        let mut sm = HotkeyStateMachine::new(HotkeyConfig {
            mode: HotkeyMode::Toggle,
            key: KeyCode::KEY_GRAVE,
            hold_threshold: Duration::from_millis(220),
            tap_passthrough: true,
        });
        let t0 = Instant::now();

        assert_eq!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0),
            vec![HotkeyAction::Trigger(HotkeyTrigger::ToggleRecording)]
        );
        assert!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 2, t0 + Duration::from_millis(200))
                .is_empty()
        );
        assert!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 0, t0 + Duration::from_millis(250))
                .is_empty()
        );

        // Shift+grave still passes through in Toggle mode.
        let _ = sm.on_key_event(KeyCode::KEY_LEFTSHIFT, 1, t0 + Duration::from_millis(300));
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0 + Duration::from_millis(310)),
            vec![HotkeyAction::EmitKey {
                code: KeyCode::KEY_GRAVE,
                value: 1
            }]
        );
    }

    #[test]
    fn reset_and_update_config_stop_active_hold_and_release_held_keys() {
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 200, true);
        let t0 = Instant::now();

        // Hold a normal key + enter Holding phase, then disconnect/reset.
        let _ = sm.on_key_event(KeyCode::KEY_A, 1, t0);
        assert!(sm.has_held_keys());
        let _ = sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0 + Duration::from_millis(10));
        assert_eq!(
            sm.on_tick(t0 + Duration::from_millis(220)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)]
        );

        let reset_actions = sm.reset_and_release_all();
        assert!(reset_actions.contains(&HotkeyAction::Trigger(HotkeyTrigger::StopRecording)));
        assert!(reset_actions.contains(&HotkeyAction::EmitKey {
            code: KeyCode::KEY_A,
            value: 0
        }));
        assert!(
            !sm.has_held_keys(),
            "reset must clear held keys so hotplug rescan is never blocked"
        );

        // Switching config during Holding stops the active recording cleanly.
        let _ = sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0 + Duration::from_millis(300));
        let _ = sm.on_tick(t0 + Duration::from_millis(550));
        let switch_actions = sm.update_config(HotkeyConfig {
            mode: HotkeyMode::Toggle,
            key: KeyCode::KEY_F9,
            hold_threshold: Duration::from_millis(200),
            tap_passthrough: false,
        });
        assert_eq!(
            switch_actions,
            vec![HotkeyAction::Trigger(HotkeyTrigger::StopRecording)]
        );
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_F9, 1, t0 + Duration::from_millis(600)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::ToggleRecording)]
        );
    }

    #[test]
    fn hotplug_rescan_never_grabs_when_state_machine_is_none_or_disabled() {
        assert!(!should_rescan_hotplug(HotkeyMode::Hold, None));
        assert!(!should_rescan_hotplug(HotkeyMode::Toggle, None));
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 200, true);
        assert!(should_rescan_hotplug(HotkeyMode::Hold, Some(&sm)));
        assert!(!should_rescan_hotplug(HotkeyMode::Disabled, Some(&sm)));
        let _ = sm.on_key_event(KeyCode::KEY_A, 1, Instant::now());
        assert!(!should_rescan_hotplug(HotkeyMode::Hold, Some(&sm)));
    }

    #[test]
    fn hold_mode_tap_passthrough_false_suppresses_short_tap_and_rollover_hotkey() {
        let mut sm = hold_sm(KeyCode::KEY_GRAVE, 200, false);
        let t0 = Instant::now();

        // Short tap is completely suppressed (no EmitTap, no StartRecording).
        assert!(sm.on_key_event(KeyCode::KEY_GRAVE, 1, t0).is_empty());
        assert!(sm.next_deadline().is_some());
        let tap_actions = sm.on_key_event(KeyCode::KEY_GRAVE, 0, t0 + Duration::from_millis(80));
        assert!(
            tap_actions.is_empty(),
            "tap_passthrough=false must suppress short tap, got {tap_actions:?}"
        );
        assert!(sm.next_deadline().is_none());
        assert!(!sm.has_held_keys());

        // Rollover into another key forwards only KEY_A without re-emitting KEY_GRAVE.
        let t1 = t0 + Duration::from_millis(200);
        assert!(sm.on_key_event(KeyCode::KEY_GRAVE, 1, t1).is_empty());
        let rollover = sm.on_key_event(KeyCode::KEY_A, 1, t1 + Duration::from_millis(40));
        assert_eq!(
            rollover,
            vec![HotkeyAction::EmitKey {
                code: KeyCode::KEY_A,
                value: 1
            }]
        );
        assert!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 0, t1 + Duration::from_millis(70))
                .is_empty()
        );
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_A, 0, t1 + Duration::from_millis(90)),
            vec![HotkeyAction::EmitKey {
                code: KeyCode::KEY_A,
                value: 0
            }]
        );
        assert!(!sm.has_held_keys());

        // Subsequent normal hold still triggers StartRecording -> StopRecording cleanly.
        let t2 = t1 + Duration::from_millis(200);
        assert!(sm.on_key_event(KeyCode::KEY_GRAVE, 1, t2).is_empty());
        assert_eq!(
            sm.on_tick(t2 + Duration::from_millis(200)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)]
        );
        assert_eq!(
            sm.on_key_event(KeyCode::KEY_GRAVE, 0, t2 + Duration::from_millis(450)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StopRecording)]
        );
        assert!(!sm.has_held_keys());
    }

    #[test]
    fn clamp_hold_threshold_enforces_exact_min_and_max_bounds() {
        assert_eq!(MIN_HOLD_THRESHOLD_MS, 80);
        assert_eq!(MAX_HOLD_THRESHOLD_MS, 1000);
        assert_eq!(clamp_hold_threshold(0), 80);
        assert_eq!(clamp_hold_threshold(79), 80);
        assert_eq!(clamp_hold_threshold(80), 80);
        assert_eq!(clamp_hold_threshold(220), 220);
        assert_eq!(clamp_hold_threshold(1000), 1000);
        assert_eq!(clamp_hold_threshold(1001), 1000);
        assert_eq!(clamp_hold_threshold(5000), 1000);
    }

    #[test]
    fn orphan_key_release_without_prior_press_does_not_trigger_or_stick_state() {
        let t0 = Instant::now();

        // Hold mode: orphan release while Idle emits nothing and does not stick state.
        let mut hold = hold_sm(KeyCode::KEY_GRAVE, 200, true);
        let orphan_hold = hold.on_key_event(KeyCode::KEY_GRAVE, 0, t0);
        assert!(
            orphan_hold.is_empty(),
            "orphan release in Hold mode must produce no actions, got {orphan_hold:?}"
        );
        assert!(!hold.has_held_keys());
        assert!(hold.next_deadline().is_none());

        // Normal hold immediately after works cleanly.
        let t1 = t0 + Duration::from_millis(20);
        assert!(hold.on_key_event(KeyCode::KEY_GRAVE, 1, t1).is_empty());
        assert_eq!(
            hold.on_tick(t1 + Duration::from_millis(250)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StartRecording)]
        );
        assert_eq!(
            hold.on_key_event(KeyCode::KEY_GRAVE, 0, t1 + Duration::from_millis(500)),
            vec![HotkeyAction::Trigger(HotkeyTrigger::StopRecording)]
        );
        assert!(!hold.has_held_keys());

        // Toggle mode: orphan release while Idle emits nothing and leaves state clean.
        let mut toggle = HotkeyStateMachine::new(HotkeyConfig {
            mode: HotkeyMode::Toggle,
            key: KeyCode::KEY_GRAVE,
            hold_threshold: Duration::from_millis(200),
            tap_passthrough: true,
        });
        let orphan_toggle = toggle.on_key_event(KeyCode::KEY_GRAVE, 0, t0);
        assert!(
            orphan_toggle.is_empty(),
            "orphan release in Toggle mode must produce no actions, got {orphan_toggle:?}"
        );
        assert!(!toggle.has_held_keys());
        assert_eq!(
            toggle.on_key_event(KeyCode::KEY_GRAVE, 1, t1),
            vec![HotkeyAction::Trigger(HotkeyTrigger::ToggleRecording)]
        );
        assert!(
            toggle
                .on_key_event(KeyCode::KEY_GRAVE, 0, t1 + Duration::from_millis(50))
                .is_empty()
        );
        assert!(!toggle.has_held_keys());
    }
}

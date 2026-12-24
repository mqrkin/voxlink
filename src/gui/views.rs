use std::collections::VecDeque;
use std::time::{Duration, Instant, UNIX_EPOCH};

use egui::{
    Align, CentralPanel, CornerRadius, Frame, Layout, Margin, Panel, RichText, ScrollArea, Sense,
    Slider, Stroke, TextEdit, Ui, vec2,
};

use crate::adb::{self, AdbDevice, MdnsKind, MdnsService, TransportKind};
use crate::config::{Config, HotkeyMode, PasteMode, SttProvider, ThemeMode, UiLang};
use crate::daemon::{DaemonStateKind, DaemonStatus};
use crate::git_context::GitContext;
use crate::gui::i18n::{self, Strings};
use crate::gui::motion;
use crate::gui::theme::{self, Palette};
use crate::gui::widgets::{
    BadgeTone, IconKind, animated_progress_bar, chip, destructive_button, ghost_button,
    icon_outline_button, inline_save_status, key_value_row, option_button, outline_button,
    paint_gliding_sidebar_indicator, paint_icon, paint_qr_code, primary_button, section_header,
    shadcn_card, sidebar_nav_item, status_badge, waveform_meter,
};
use crate::history::HistoryEntry;
use crate::hotkey::{self, HOTKEY_PRESETS, HotkeyStatus};
use crate::mic::MicStatus;

pub const WAVEFORM_BARS: usize = 48;
pub const HUD_WAVEFORM_BARS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuiTab {
    #[default]
    Dashboard,
    Pairing,
    History,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeybindCompositor {
    #[default]
    Niri,
    Hyprland,
    Sway,
    GnomeKde,
}

impl KeybindCompositor {
    pub fn label(self) -> &'static str {
        match self {
            Self::Niri => "Niri",
            Self::Hyprland => "Hyprland",
            Self::Sway => "Sway",
            Self::GnomeKde => "GNOME / KDE",
        }
    }

    pub fn snippet(self) -> &'static str {
        match self {
            Self::Niri => concat!(
                "// ~/.config/niri/config.kdl\n",
                "Mod+V       { spawn \"voxlink\" \"toggle\"; }\n",
                "Mod+Shift+V { spawn \"voxlink\" \"cancel\"; }"
            ),
            Self::Hyprland => concat!(
                "# ~/.config/hypr/hyprland.conf\n",
                "bind = $mainMod, V, exec, voxlink toggle\n",
                "bind = $mainMod SHIFT, V, exec, voxlink cancel"
            ),
            Self::Sway => concat!(
                "# ~/.config/sway/config\n",
                "bindsym $mod+v exec voxlink toggle\n",
                "bindsym $mod+Shift+v exec voxlink cancel"
            ),
            Self::GnomeKde => concat!(
                "# Settings -> Keyboard -> Custom Shortcuts\n",
                "Toggle dictation: voxlink toggle   (Super+V)\n",
                "Cancel dictation: voxlink cancel   (Super+Shift+V)"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerMessage {
    pub tone: BadgeTone,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiAction {
    ToggleDictation,
    CancelDictation,
    MicStart { target: Option<String> },
    MicStop,
    RefreshAdb,
    PairWithCode { endpoint: String, code: String },
    RegenerateQr,
    RefreshHistory,
    DeleteHistory { id: i64 },
    ClearHistory,
    SaveConfig,
    CopyText(String),
    ToggleTheme,
    ChangeUiLang(UiLang),
    DownloadModel,
    CancelModelDownload,
    DeleteModel,
}

pub struct GuiState {
    pub tab: GuiTab,
    pub theme: ThemeMode,
    pub theme_from: ThemeMode,
    pub theme_transition_at: Option<Instant>,
    pub ui_lang: UiLang,
    pub daemon_online: bool,
    pub status: DaemonStatus,
    pub rms_samples: VecDeque<f32>,
    pub current_rms_db: f32,
    pub recording_elapsed_secs: f32,
    pub recording_started_at: Option<Instant>,
    pub context: GitContext,
    pub adb_devices: Vec<AdbDevice>,
    pub mdns_services: Vec<MdnsService>,
    pub pair_endpoint: String,
    pub pair_code: String,
    pub qr_service: String,
    pub qr_password: String,
    pub qr_payload: String,
    pub history: Vec<HistoryEntry>,
    pub history_query: String,
    pub confirm_clear_history: bool,
    pub confirm_delete_model: bool,
    pub config: Config,
    pub endpoint_input: String,
    pub glossary_input: String,
    pub reveal_api_key: bool,
    pub capturing_hotkey: bool,
    pub settings_dirty: bool,
    pub settings_dirty_at: Option<Instant>,
    pub settings_last_edit_at: Option<Instant>,
    pub settings_saved_at: Option<Instant>,
    pub copied_feedback: Option<(String, Instant)>,
    pub keybind_compositor: KeybindCompositor,
    pub banner: Option<BannerMessage>,
    pub pending_actions: Vec<GuiAction>,
}

impl GuiState {
    pub fn new(config: Config) -> Self {
        let (qr_service, qr_password, qr_payload) = adb::generate_pairing_session();
        let theme = config.theme;
        let ui_lang = config.ui_language;
        let provider = config.provider;
        let virtual_mic_name = config.virtual_mic_name.clone();
        let endpoint_input = config.endpoint_url.clone().unwrap_or_default();
        let glossary_input = config.custom_glossary.join(", ");
        let initial_hotkey = HotkeyStatus::from_config(&config);

        Self {
            tab: GuiTab::Dashboard,
            theme,
            theme_from: theme,
            theme_transition_at: None,
            ui_lang,
            daemon_online: false,
            status: DaemonStatus {
                state: DaemonStateKind::Idle,
                session_id: 0,
                mic: MicStatus {
                    active: false,
                    source_name: virtual_mic_name,
                    device_serial: None,
                    device_model: None,
                    transport: None,
                    scrcpy_pid: None,
                    fallback_hardware_source: None,
                },
                last_latency_ms: None,
                last_text: None,
                active_repo: None,
                active_branch: None,
                provider,
                hotkey: initial_hotkey,
                model: crate::parakeet::ModelStatus::default(),
            },
            rms_samples: VecDeque::from(vec![0.0_f32; WAVEFORM_BARS]),
            current_rms_db: -60.0,
            recording_elapsed_secs: 0.0,
            recording_started_at: None,
            context: GitContext::default(),
            adb_devices: Vec::new(),
            mdns_services: Vec::new(),
            pair_endpoint: String::new(),
            pair_code: String::new(),
            qr_service,
            qr_password,
            qr_payload,
            history: Vec::new(),
            history_query: String::new(),
            confirm_clear_history: false,
            confirm_delete_model: false,
            config,
            endpoint_input,
            glossary_input,
            reveal_api_key: false,
            capturing_hotkey: false,
            settings_dirty: false,
            settings_dirty_at: None,
            settings_last_edit_at: None,
            settings_saved_at: None,
            copied_feedback: None,
            keybind_compositor: KeybindCompositor::Niri,
            banner: None,
            pending_actions: Vec::new(),
        }
    }

    pub fn push_rms(&mut self, rms: f32, db: f32) {
        let normalized = (rms * 3.2).clamp(0.0, 1.0);
        if self.rms_samples.len() >= WAVEFORM_BARS {
            self.rms_samples.pop_front();
        }
        self.rms_samples.push_back(normalized);
        self.current_rms_db = db.clamp(-90.0, 0.0);
    }

    pub fn sync_status(&mut self, status: DaemonStatus) {
        let was_recording = self.status.state == DaemonStateKind::Recording;
        let is_recording = status.state == DaemonStateKind::Recording;
        if is_recording && !was_recording {
            self.recording_started_at = Some(Instant::now());
            self.recording_elapsed_secs = 0.0;
        } else if !is_recording {
            self.recording_started_at = None;
            if status.state == DaemonStateKind::Idle {
                self.recording_elapsed_secs = 0.0;
            }
        }
        self.status = status;
        self.daemon_online = true;
    }

    pub fn regenerate_qr(&mut self) {
        let (service, password, payload) = adb::generate_pairing_session();
        self.qr_service = service;
        self.qr_password = password;
        self.qr_payload = payload;
    }

    pub fn mark_settings_dirty(&mut self) {
        let now = Instant::now();
        self.settings_dirty = true;
        self.settings_saved_at = None;
        self.settings_last_edit_at = Some(now);
        if self.settings_dirty_at.is_none() {
            self.settings_dirty_at = Some(now);
        }
    }

    pub fn mark_settings_saved(&mut self) {
        if !self.settings_dirty {
            self.settings_dirty_at = None;
            self.settings_last_edit_at = None;
            self.settings_saved_at = Some(Instant::now());
        }
    }

    pub fn switch_tab(&mut self, next: GuiTab) {
        self.tab = next;
    }

    pub fn mark_copied(&mut self, key: impl Into<String>) {
        self.copied_feedback = Some((key.into(), Instant::now()));
    }

    fn is_copied_active(&mut self, ctx: &egui::Context, key: &str) -> bool {
        const COPIED_HOLD_SECS: f32 = 1.6;
        if let Some((cur_key, at)) = self.copied_feedback.as_ref() {
            let elapsed = at.elapsed().as_secs_f32();
            if elapsed >= COPIED_HOLD_SECS {
                self.copied_feedback = None;
                return false;
            }
            if cur_key == key {
                ctx.request_repaint_after(Duration::from_secs_f32(
                    (COPIED_HOLD_SECS - elapsed).max(0.05),
                ));
                return true;
            }
        }
        false
    }

    pub fn toggle_theme(&mut self) {
        self.theme_from = self.theme;
        self.theme = if matches!(self.theme, ThemeMode::Light) {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        self.theme_transition_at = Some(Instant::now());
        self.pending_actions.push(GuiAction::ToggleTheme);
    }

    fn resolve_palette(&mut self, ctx: &egui::Context) -> Palette {
        let target = Palette::for_mode(self.theme);
        if let Some(started) = self.theme_transition_at {
            let raw = motion::progress_since(ctx, started, 0.22);
            if raw >= 1.0 {
                self.theme_transition_at = None;
                self.theme_from = self.theme;
                target
            } else {
                let eased = motion::ease_out_cubic(raw);
                Palette::lerp(Palette::for_mode(self.theme_from), target, eased)
            }
        } else {
            target
        }
    }

    pub fn sync_draft_into_config(&mut self) {
        let ep = self.endpoint_input.trim();
        self.config.endpoint_url = if ep.is_empty() {
            None
        } else {
            Some(ep.to_string())
        };
        self.config.custom_glossary = self
            .glossary_input
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        self.config.theme = self.theme;
        self.config.ui_language = self.ui_lang;
        self.config.snapshot_active_provider_profile();
    }

    pub fn rms_slice(&self) -> Vec<f32> {
        self.rms_samples.iter().copied().collect()
    }

    pub fn demo_fixture(theme: ThemeMode) -> Self {
        let mut cfg = Config {
            provider: SttProvider::Groq,
            api_key: "vox_demo_redacted_000000000000".to_string(),
            endpoint_url: None,
            model: "whisper-large-v3-turbo".to_string(),
            language: "en".to_string(),
            custom_glossary: vec![
                "PipeWire".to_string(),
                "Wayland".to_string(),
                "egui".to_string(),
                "voxlink_mic".to_string(),
                "Niri".to_string(),
            ],
            paste_mode: PasteMode::Auto,
            theme,
            max_record_secs: 300,
            virtual_mic_name: "voxlink_mic".to_string(),
            history_max_entries: 500,
            ..Config::default()
        };
        cfg.theme = theme;

        let mut state = Self::new(cfg);
        state.daemon_online = true;
        state.theme = theme;
        state.recording_elapsed_secs = 4.2;
        state.current_rms_db = -14.6;

        let wave: [f32; WAVEFORM_BARS] = [
            0.12, 0.16, 0.22, 0.34, 0.48, 0.62, 0.55, 0.41, 0.28, 0.19, 0.25, 0.46, 0.71, 0.82,
            0.64, 0.52, 0.38, 0.29, 0.22, 0.35, 0.58, 0.74, 0.68, 0.54, 0.44, 0.31, 0.24, 0.39,
            0.66, 0.79, 0.91, 0.73, 0.56, 0.42, 0.30, 0.21, 0.27, 0.49, 0.63, 0.58, 0.45, 0.33,
            0.26, 0.38, 0.52, 0.44, 0.28, 0.18,
        ];
        state.rms_samples = VecDeque::from(wave.to_vec());

        state.status = DaemonStatus {
            state: DaemonStateKind::Recording,
            session_id: 14,
            mic: MicStatus {
                active: true,
                source_name: "voxlink_mic".to_string(),
                device_serial: Some("192.0.2.42:37841".to_string()),
                device_model: Some("Pixel_8".to_string()),
                transport: Some(TransportKind::Wifi),
                scrcpy_pid: Some(48210),
                fallback_hardware_source: Some("alsa_input.pci-0000_00_1f.3.analog-stereo".to_string()),
            },
            last_latency_ms: Some(392),
            last_text: Some(
                "Добавь проверку CancellationToken в daemon.rs и убедись, что pw-link вяжет scrcpy к voxlink_mic."
                    .to_string(),
            ),
            active_repo: Some("voxlink".to_string()),
            active_branch: Some("main".to_string()),
            provider: SttProvider::Groq,
            hotkey: HotkeyStatus {
                active: true,
                mode: HotkeyMode::Hold,
                key: "grave".to_string(),
                hold_threshold_ms: 220,
                tap_passthrough: true,
                devices_grabbed: 1,
                error: None,
            },
            model: crate::parakeet::ModelStatus::default(),
        };

        state.context = GitContext {
            repo_root: Some("/home/dev/projects/voxlink".into()),
            repo_name: Some("voxlink".to_string()),
            branch: Some("main".to_string()),
            changed_files: vec![
                "src/daemon.rs".to_string(),
                "src/gui/views.rs".to_string(),
                "src/mic.rs".to_string(),
            ],
            symbols: vec![
                "VoxLinkApp".to_string(),
                "DaemonStatus".to_string(),
                "MicBridge".to_string(),
                "CancellationToken".to_string(),
                "voxlink_mic".to_string(),
                "Audio/Source/Virtual".to_string(),
                "egui_wgpu".to_string(),
            ],
            prompt: "Repository: voxlink (branch: main). Terms: PipeWire, Wayland, VoxLinkApp, DaemonStatus."
                .to_string(),
        };

        state.adb_devices = vec![AdbDevice {
            serial: "192.0.2.42:37841".to_string(),
            transport: TransportKind::Wifi,
            model: Some("Pixel_8".to_string()),
        }];
        state.mdns_services = vec![
            MdnsService {
                name: "adb-pixel8-x7k2p1".to_string(),
                kind: MdnsKind::Connect,
                endpoint: "192.0.2.42:37841".to_string(),
            },
            MdnsService {
                name: "adb-pixel8-pair".to_string(),
                kind: MdnsKind::Pairing,
                endpoint: "192.0.2.42:41907".to_string(),
            },
        ];

        state.pair_endpoint = "192.0.2.42:41907".to_string();
        state.pair_code = "482915".to_string();
        state.qr_service = "studio-voxlink-a4c91e".to_string();
        state.qr_password = "7b3e90f2".to_string();
        state.qr_payload = adb::build_qr_pairing_payload(&state.qr_service, &state.qr_password);

        state.history = vec![
            HistoryEntry {
                id: 42,
                created_at: 1_798_008_060_000,
                text: "Добавь проверку CancellationToken в daemon.rs и убедись, что pw-link вяжет scrcpy к voxlink_mic."
                    .to_string(),
                language: "ru".to_string(),
                provider: "groq".to_string(),
                model: "whisper-large-v3-turbo".to_string(),
                duration_ms: 4120,
                latency_ms: 392,
                git_repo: Some("voxlink".to_string()),
                git_branch: Some("main".to_string()),
            },
            HistoryEntry {
                id: 41,
                created_at: 1_798_007_820_000,
                text: "Refactor egui_wgpu offscreen screenshot pipeline to enforce 256-byte row alignment before PNG encoding."
                    .to_string(),
                language: "en".to_string(),
                provider: "groq".to_string(),
                model: "whisper-large-v3-turbo".to_string(),
                duration_ms: 5340,
                latency_ms: 418,
                git_repo: Some("voxlink".to_string()),
                git_branch: Some("main".to_string()),
            },
            HistoryEntry {
                id: 40,
                created_at: 1_798_007_210_000,
                text: "Проверь права 0600 на config.toml и добавь тест на редактирование api_key в Debug."
                    .to_string(),
                language: "ru".to_string(),
                provider: "groq".to_string(),
                model: "whisper-large-v3-turbo".to_string(),
                duration_ms: 3480,
                latency_ms: 361,
                git_repo: Some("voxlink".to_string()),
                git_branch: Some("exec/voxlink".to_string()),
            },
            HistoryEntry {
                id: 39,
                created_at: 1_798_006_500_000,
                text: "Run cargo clippy --all-targets with -D warnings and verify zero GLX dependency on Wayland."
                    .to_string(),
                language: "en".to_string(),
                provider: "local".to_string(),
                model: "whisper-1".to_string(),
                duration_ms: 4610,
                latency_ms: 540,
                git_repo: Some("voxlink".to_string()),
                git_branch: Some("main".to_string()),
            },
        ];

        state
    }
}

pub fn render_main_ui(ui: &mut Ui, state: &mut GuiState) {
    let ctx = ui.ctx().clone();
    let palette = state.resolve_palette(&ctx);
    theme::apply_palette(&ctx, palette);
    if state.ui_lang == UiLang::Zh {
        let _ = theme::ensure_cjk_font_loaded(&ctx);
    }
    let t = i18n::tr(state.ui_lang);

    if let Some(started) = state.recording_started_at {
        state.recording_elapsed_secs = started.elapsed().as_secs_f32();
    }

    let sidebar_frame = Frame::new()
        .fill(palette.sidebar_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .inner_margin(Margin::symmetric(14, 16));

    Panel::left("voxlink_sidebar")
        .resizable(false)
        .exact_size(204.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            render_sidebar(ui, &palette, t, state);
        });

    let central_frame = Frame::new().fill(palette.bg).inner_margin(Margin::ZERO);

    CentralPanel::default().frame(central_frame).show(ui, |ui| {
        let has_top_banner = !state.daemon_online || state.banner.is_some();
        if has_top_banner {
            Frame::new()
                .inner_margin(Margin {
                    left: 24,
                    right: 24,
                    top: 16,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    if !state.daemon_online {
                        render_inline_banner(
                            ui,
                            &palette,
                            BadgeTone::Warning,
                            t.daemon_offline_banner,
                            false,
                        );
                        ui.add_space(10.0);
                    }

                    if let Some(banner) = state.banner.clone() {
                        if render_inline_banner(ui, &palette, banner.tone, &banner.text, true) {
                            state.banner = None;
                        }
                        ui.add_space(10.0);
                    }
                });
        }

        let content_top = if has_top_banner { 10 } else { 20 };
        ScrollArea::vertical()
            .id_salt(("voxlink_tab_scroll", state.tab as u8))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin {
                        left: 24,
                        right: 24,
                        top: content_top,
                        bottom: 20,
                    })
                    .show(ui, |ui| match state.tab {
                        GuiTab::Dashboard => render_dashboard_tab(ui, &palette, t, state),
                        GuiTab::Pairing => render_pairing_tab(ui, &palette, t, state),
                        GuiTab::History => render_history_tab(ui, &palette, t, state),
                        GuiTab::Settings => render_settings_tab(ui, &palette, t, state),
                    });
            });
    });
}

pub fn render_hud_ui(ui: &mut Ui, state: &mut GuiState) {
    let ctx = ui.ctx().clone();
    let palette = state.resolve_palette(&ctx);
    theme::apply_palette(&ctx, palette);
    if state.ui_lang == UiLang::Zh {
        let _ = theme::ensure_cjk_font_loaded(&ctx);
    }
    let t = i18n::tr(state.ui_lang);

    if let Some(started) = state.recording_started_at {
        state.recording_elapsed_secs = started.elapsed().as_secs_f32();
    }

    let outer = Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10));

    CentralPanel::default().frame(outer).show(ui, |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;

            let (dot_color, short_state) = match state.status.state {
                DaemonStateKind::Recording => (palette.rose, "REC"),
                DaemonStateKind::Connecting => (palette.amber, "ADB"),
                DaemonStateKind::Transcribing => (palette.amber, "STT"),
                DaemonStateKind::Idle => (
                    if state.daemon_online {
                        palette.emerald
                    } else {
                        palette.muted_fg
                    },
                    if state.daemon_online { "IDLE" } else { "OFF" },
                ),
            };

            let (dot_rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
            if state.status.state == DaemonStateKind::Recording {
                let phase = (ui.ctx().input(|i| i.time) as f32 * 3.4).sin() * 0.5 + 0.5;
                let ring_r = 4.5 + phase * 3.2;
                let ring_alpha = ((1.0 - phase) * 110.0).round().clamp(0.0, 255.0) as u8;
                ui.painter().circle_filled(
                    dot_rect.center(),
                    ring_r,
                    Palette::tint(dot_color, ring_alpha),
                );
                ui.ctx().request_repaint();
            }
            ui.painter()
                .circle_filled(dot_rect.center(), 4.2, dot_color);

            ui.allocate_ui_with_layout(vec2(44.0, 34.0), Layout::top_down(Align::LEFT), |ui| {
                ui.add_space(3.0);
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new(short_state)
                        .size(11.5)
                        .strong()
                        .color(palette.fg),
                );
                ui.label(
                    RichText::new(format_elapsed(state.recording_elapsed_secs))
                        .monospace()
                        .size(11.0)
                        .color(palette.muted_fg),
                );
            });

            let samples = state.rms_slice();
            let active = state.status.state == DaemonStateKind::Recording;
            let right_controls_w = 104.0;
            let wave_w = (ui.available_width() - right_controls_w).max(88.0);
            ui.allocate_ui_with_layout(
                vec2(wave_w, 36.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    waveform_meter(ui, &palette, &samples, HUD_WAVEFORM_BARS, 34.0, active);
                },
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if outline_button(ui, &palette, "×").clicked() {
                    state.pending_actions.push(GuiAction::CancelDictation);
                }
                let toggle_label = if active { t.hud_stop } else { t.hud_rec };
                let toggle_resp = if active {
                    destructive_button(ui, &palette, toggle_label)
                } else {
                    primary_button(ui, &palette, toggle_label)
                };
                if toggle_resp.clicked() {
                    state.pending_actions.push(GuiAction::ToggleDictation);
                }
            });
        });
    });
}

fn render_sidebar(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (badge_rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            ui.painter()
                .rect_filled(badge_rect, CornerRadius::same(6), palette.primary_bg);
            paint_icon(
                ui.painter(),
                badge_rect.shrink(6.0),
                IconKind::Mic,
                palette.primary_fg,
            );
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(
                    RichText::new("VoxLink")
                        .size(15.5)
                        .strong()
                        .color(palette.fg),
                );
                ui.label(
                    RichText::new(concat!("v", env!("CARGO_PKG_VERSION"), " · PipeWire"))
                        .size(11.0)
                        .color(palette.muted_fg),
                );
            });
        });

        ui.add_space(6.0);
        if state.daemon_online {
            status_badge(ui, palette, t.daemon_online, BadgeTone::Success);
        } else {
            status_badge(ui, palette, t.daemon_offline, BadgeTone::Warning);
        }

        ui.add_space(12.0);
        ui.label(
            RichText::new(t.workspace)
                .size(10.5)
                .strong()
                .color(palette.muted_fg),
        );
        ui.add_space(2.0);

        let nav_bg_slot = ui.painter().add(egui::Shape::Noop);
        let mut active_nav_rect = None;

        let (dash_resp, dash_rect) = sidebar_nav_item(
            ui,
            palette,
            IconKind::Mic,
            t.nav_dashboard,
            state.tab == GuiTab::Dashboard,
        );
        if state.tab == GuiTab::Dashboard {
            active_nav_rect = Some(dash_rect);
        }
        if dash_resp.clicked() {
            state.switch_tab(GuiTab::Dashboard);
        }

        let (pair_resp, pair_rect) = sidebar_nav_item(
            ui,
            palette,
            IconKind::Phone,
            t.nav_pairing,
            state.tab == GuiTab::Pairing,
        );
        if state.tab == GuiTab::Pairing {
            active_nav_rect = Some(pair_rect);
        }
        if pair_resp.clicked() {
            state.switch_tab(GuiTab::Pairing);
            state.pending_actions.push(GuiAction::RefreshAdb);
        }

        let (hist_resp, hist_rect) = sidebar_nav_item(
            ui,
            palette,
            IconKind::History,
            t.nav_history,
            state.tab == GuiTab::History,
        );
        if state.tab == GuiTab::History {
            active_nav_rect = Some(hist_rect);
        }
        if hist_resp.clicked() {
            state.switch_tab(GuiTab::History);
            state.pending_actions.push(GuiAction::RefreshHistory);
        }

        let (set_resp, set_rect) = sidebar_nav_item(
            ui,
            palette,
            IconKind::Settings,
            t.nav_settings,
            state.tab == GuiTab::Settings,
        );
        if state.tab == GuiTab::Settings {
            active_nav_rect = Some(set_rect);
        }
        if set_resp.clicked() {
            state.switch_tab(GuiTab::Settings);
        }

        if let Some(target_rect) = active_nav_rect {
            paint_gliding_sidebar_indicator(ui, palette, nav_bg_slot, target_rect);
        }
    });

    ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        let hk_hint = format_hotkey_footer_hint(&state.config, state.ui_lang, t);
        ui.label(RichText::new(hk_hint).size(10.5).color(palette.muted_fg));

        let (icon, label) = if palette.is_dark {
            (IconKind::Sun, t.switch_to_light)
        } else {
            (IconKind::Moon, t.switch_to_dark)
        };
        if icon_outline_button(ui, palette, icon, label).clicked() {
            state.toggle_theme();
        }
    });
}

fn render_inline_banner(
    ui: &mut Ui,
    palette: &Palette,
    tone: BadgeTone,
    text: &str,
    dismissible: bool,
) -> bool {
    let accent = match tone {
        BadgeTone::Success => palette.emerald,
        BadgeTone::Danger => palette.rose,
        BadgeTone::Warning => palette.amber,
        BadgeTone::Neutral => palette.muted_fg,
    };
    let mut dismissed = false;
    Frame::new()
        .fill(Palette::tint(accent, if palette.is_dark { 24 } else { 18 }))
        .stroke(Stroke::new(1.0, Palette::tint(accent, 96)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(text).size(12.5).color(palette.fg));
                if dismissible {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ghost_button(ui, palette, "×").clicked() {
                            dismissed = true;
                        }
                    });
                }
            });
        });
    dismissed
}

fn render_dashboard_tab(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    ui.horizontal(|ui| {
        section_header(ui, palette, t.dashboard_title, t.dashboard_subtitle);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (label, tone) = daemon_state_badge(&state.status.state, t);
            status_badge(ui, palette, label, tone);
        });
    });

    ui.add_space(10.0);

    // Hero waveform + controls card
    shadcn_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} — {}",
                    t.live_input, state.status.mic.source_name
                ))
                .size(14.0)
                .strong()
                .color(palette.fg),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    RichText::new(format!("{:.1} dB", state.current_rms_db))
                        .monospace()
                        .size(12.0)
                        .color(palette.muted_fg),
                );
                if state.status.state == DaemonStateKind::Recording
                    || state.recording_elapsed_secs > 0.0
                {
                    ui.label(
                        RichText::new(format_elapsed(state.recording_elapsed_secs))
                            .monospace()
                            .size(12.0)
                            .strong()
                            .color(palette.rose),
                    );
                }
            });
        });

        ui.add_space(8.0);
        let samples = state.rms_slice();
        let active = state.status.state == DaemonStateKind::Recording;
        waveform_meter(ui, palette, &samples, WAVEFORM_BARS, 62.0, active);

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let hk_short = format_hotkey_button_hint(&state.config, state.ui_lang, t);
            let toggle_resp = if active {
                destructive_button(ui, palette, &format!("{} ({hk_short})", t.stop_dictation))
            } else {
                primary_button(ui, palette, &format!("{} ({hk_short})", t.start_dictation))
            };
            if toggle_resp.clicked() {
                state.pending_actions.push(GuiAction::ToggleDictation);
            }

            if outline_button(ui, palette, t.cancel).clicked() {
                state.pending_actions.push(GuiAction::CancelDictation);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                chip(
                    ui,
                    palette,
                    &format!(
                        "{} · {}",
                        state.status.provider.as_str(),
                        state.config.model
                    ),
                );
            });
        });
    });

    ui.add_space(10.0);

    // Two-column row: Android Phone Mic + Active Git Context
    let gap = 12.0;
    let col_w = ((ui.available_width() - gap) * 0.5).floor().max(240.0);
    let inner_col_w = (col_w - 34.0).max(180.0);
    let card_min_h = 180.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        ui.allocate_ui_with_layout(
            vec2(col_w, card_min_h),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_max_width(col_w);
                shadcn_card(ui, palette, |ui| {
                    ui.set_width(inner_col_w);
                    ui.set_min_height(card_min_h - 32.0);
                    ui.horizontal(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        paint_icon(ui.painter(), icon_rect, IconKind::Phone, palette.fg);
                        ui.label(
                            RichText::new(t.android_phone_mic)
                                .size(14.0)
                                .strong()
                                .color(palette.fg),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if state.status.mic.active {
                                status_badge(ui, palette, t.streaming, BadgeTone::Success);
                            } else {
                                status_badge(ui, palette, t.disconnected, BadgeTone::Neutral);
                            }
                        });
                    });

                    ui.add_space(10.0);
                    let device = state
                        .status
                        .mic
                        .device_model
                        .as_deref()
                        .or(state.status.mic.device_serial.as_deref())
                        .unwrap_or(t.not_connected);
                    let transport = match state.status.mic.transport {
                        Some(TransportKind::Wifi) => "ADB Wi-Fi (Opus)",
                        Some(TransportKind::Usb) => "ADB USB (RAW)",
                        None => "—",
                    };
                    let serial = state.status.mic.device_serial.as_deref().unwrap_or("—");

                    key_value_row(ui, palette, t.device, device);
                    key_value_row(ui, palette, t.transport, transport);
                    key_value_row(ui, palette, t.endpoint, serial);
                    key_value_row(
                        ui,
                        palette,
                        t.pipewire_source,
                        &state.status.mic.source_name,
                    );

                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if state.status.mic.active {
                            if outline_button(ui, palette, t.stop_mic).clicked() {
                                state.pending_actions.push(GuiAction::MicStop);
                            }
                        } else if primary_button(ui, palette, t.start_mic).clicked() {
                            state
                                .pending_actions
                                .push(GuiAction::MicStart { target: None });
                        }

                        if outline_button(ui, palette, t.pair_phone).clicked() {
                            state.switch_tab(GuiTab::Pairing);
                            state.pending_actions.push(GuiAction::RefreshAdb);
                        }
                    });
                });
            },
        );

        ui.allocate_ui_with_layout(
            vec2(col_w, card_min_h),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_max_width(col_w);
                shadcn_card(ui, palette, |ui| {
                    ui.set_width(inner_col_w);
                    ui.set_min_height(card_min_h - 32.0);
                    ui.horizontal(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        paint_icon(ui.painter(), icon_rect, IconKind::GitBranch, palette.fg);
                        ui.label(
                            RichText::new(t.active_git_context)
                                .size(14.0)
                                .strong()
                                .color(palette.fg),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let branch = state
                                .context
                                .branch
                                .as_deref()
                                .or(state.status.active_branch.as_deref())
                                .unwrap_or(t.no_repo);
                            let tone = if state.context.repo_name.is_some()
                                || state.status.active_repo.is_some()
                            {
                                BadgeTone::Success
                            } else {
                                BadgeTone::Neutral
                            };
                            status_badge(ui, palette, branch, tone);
                        });
                    });

                    ui.add_space(10.0);
                    let repo = state
                        .context
                        .repo_name
                        .as_deref()
                        .or(state.status.active_repo.as_deref())
                        .unwrap_or(t.no_repo);
                    key_value_row(ui, palette, t.repository, repo);
                    key_value_row(
                        ui,
                        palette,
                        t.changed_files,
                        &format!("{}", state.context.changed_files.len()),
                    );

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(t.whisper_vocab_chips)
                            .size(11.5)
                            .color(palette.muted_fg),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        let mut shown = 0usize;
                        for term in state
                            .context
                            .symbols
                            .iter()
                            .chain(state.context.changed_files.iter())
                            .take(8)
                        {
                            chip(ui, palette, term);
                            shown += 1;
                        }
                        if shown == 0 {
                            ui.label(
                                RichText::new(t.git_context_hint)
                                    .size(12.0)
                                    .color(palette.muted_fg),
                            );
                        }
                    });
                });
            },
        );
    });

    ui.add_space(10.0);

    // Bottom card: Last Dictation
    shadcn_card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t.last_dictation)
                    .size(14.0)
                    .strong()
                    .color(palette.fg),
            );
            if let Some(ms) = state.status.last_latency_ms {
                status_badge(ui, palette, &format!("{ms} ms"), BadgeTone::Success);
            }
            chip(ui, palette, state.status.provider.as_str());

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let copied = state.is_copied_active(ui.ctx(), "last_dictation");
                let lbl = if copied { t.copied } else { t.copy };
                if let Some(text) = state.status.last_text.clone()
                    && icon_outline_button(ui, palette, IconKind::Copy, lbl).clicked()
                {
                    ui.ctx().copy_text(text.clone());
                    state.pending_actions.push(GuiAction::CopyText(text));
                    state.mark_copied("last_dictation");
                }
            });
        });

        ui.add_space(8.0);
        if let Some(text) = state.status.last_text.as_deref() {
            ui.label(RichText::new(text).size(14.0).color(palette.fg));
        } else {
            ui.label(
                RichText::new(t.no_dictations_yet)
                    .size(13.0)
                    .color(palette.muted_fg),
            );
        }
    });
}

fn render_pairing_tab(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    ui.horizontal(|ui| {
        section_header(ui, palette, t.pairing_title, t.pairing_subtitle);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if outline_button(ui, palette, t.scan_adb_mdns).clicked() {
                state.pending_actions.push(GuiAction::RefreshAdb);
            }
        });
    });

    ui.add_space(14.0);

    let gap = 14.0;
    let total_w = ui.available_width();
    let right_w = 320.0_f32.min((total_w - gap) * 0.44).floor();
    let left_w = (total_w - gap - right_w).floor().max(260.0);
    let left_inner_w = (left_w - 34.0).max(200.0);
    let right_inner_w = (right_w - 34.0).max(200.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        ui.allocate_ui_with_layout(vec2(left_w, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_max_width(left_w);
            ui.spacing_mut().item_spacing.y = 12.0;

            shadcn_card(ui, palette, |ui| {
                ui.set_width(left_inner_w);
                ui.label(
                    RichText::new(t.pair_6digit_title)
                        .size(14.0)
                        .strong()
                        .color(palette.fg),
                );
                ui.label(
                    RichText::new(t.pair_6digit_hint)
                        .size(12.0)
                        .color(palette.muted_fg),
                );
                ui.add_space(10.0);

                ui.label(
                    RichText::new(t.pairing_endpoint_label)
                        .size(12.0)
                        .color(palette.muted_fg),
                );
                ui.add_sized(
                    [ui.available_width(), 32.0],
                    TextEdit::singleline(&mut state.pair_endpoint).hint_text("192.168.1.42:41907"),
                );
                ui.add_space(8.0);

                ui.label(
                    RichText::new(t.six_digit_code_label)
                        .size(12.0)
                        .color(palette.muted_fg),
                );
                ui.add_sized(
                    [ui.available_width(), 32.0],
                    TextEdit::singleline(&mut state.pair_code).hint_text("482915"),
                );

                ui.add_space(10.0);
                if primary_button(ui, palette, t.pair_and_connect).clicked() {
                    state.pending_actions.push(GuiAction::PairWithCode {
                        endpoint: state.pair_endpoint.trim().to_string(),
                        code: state.pair_code.trim().to_string(),
                    });
                }
            });

            shadcn_card(ui, palette, |ui| {
                ui.set_width(left_inner_w);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t.discovered_devices)
                            .size(14.0)
                            .strong()
                            .color(palette.fg),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        chip(
                            ui,
                            palette,
                            &format!(
                                "{} ADB · {} mDNS",
                                state.adb_devices.len(),
                                state.mdns_services.len()
                            ),
                        );
                    });
                });

                ui.add_space(10.0);
                if state.adb_devices.is_empty() && state.mdns_services.is_empty() {
                    ui.label(
                        RichText::new(t.no_devices_found)
                            .size(12.5)
                            .color(palette.muted_fg),
                    );
                } else {
                    for dev in &state.adb_devices {
                        Frame::new()
                            .fill(palette.muted_bg)
                            .stroke(Stroke::new(1.0, palette.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.label(
                                            RichText::new(
                                                dev.model.as_deref().unwrap_or(t.android_phone_mic),
                                            )
                                            .size(13.0)
                                            .strong()
                                            .color(palette.fg),
                                        );
                                        ui.label(
                                            RichText::new(truncate_ui_text(&dev.serial, 28))
                                                .monospace()
                                                .size(11.5)
                                                .color(palette.muted_fg),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if outline_button(ui, palette, t.btn_use).clicked() {
                                            state.pending_actions.push(GuiAction::MicStart {
                                                target: Some(dev.serial.clone()),
                                            });
                                        }
                                        let label = match dev.transport {
                                            TransportKind::Usb => "USB",
                                            TransportKind::Wifi => "Wi-Fi",
                                        };
                                        status_badge(ui, palette, label, BadgeTone::Success);
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }

                    for svc in &state.mdns_services {
                        let endpoint = svc.endpoint.clone();
                        let kind = svc.kind;
                        Frame::new()
                            .fill(palette.muted_bg)
                            .stroke(Stroke::new(1.0, palette.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.label(
                                            RichText::new(truncate_ui_text(&svc.name, 26))
                                                .size(12.5)
                                                .strong()
                                                .color(palette.fg),
                                        );
                                        ui.label(
                                            RichText::new(truncate_ui_text(&svc.endpoint, 28))
                                                .monospace()
                                                .size(11.5)
                                                .color(palette.muted_fg),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let btn_label = match kind {
                                            MdnsKind::Pairing => t.btn_fill,
                                            MdnsKind::Connect => t.btn_connect,
                                        };
                                        if outline_button(ui, palette, btn_label).clicked() {
                                            match kind {
                                                MdnsKind::Pairing => {
                                                    state.pair_endpoint = endpoint.clone();
                                                }
                                                MdnsKind::Connect => {
                                                    state.pending_actions.push(
                                                        GuiAction::MicStart {
                                                            target: Some(endpoint.clone()),
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                        let (tag, tone) = match kind {
                                            MdnsKind::Connect => {
                                                (t.btn_connect, BadgeTone::Neutral)
                                            }
                                            MdnsKind::Pairing => ("mDNS", BadgeTone::Warning),
                                        };
                                        status_badge(ui, palette, tag, tone);
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }
            });
        });

        ui.allocate_ui_with_layout(vec2(right_w, 0.0), Layout::top_down(Align::LEFT), |ui| {
            ui.set_max_width(right_w);
            shadcn_card(ui, palette, |ui| {
                ui.set_width(right_inner_w);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t.qr_pairing_title)
                            .size(14.0)
                            .strong()
                            .color(palette.fg),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if outline_button(ui, palette, t.regenerate).clicked() {
                            state.regenerate_qr();
                            state.pending_actions.push(GuiAction::RegenerateQr);
                        }
                    });
                });

                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    if let Err(err) = paint_qr_code(ui, &state.qr_payload, 184.0) {
                        ui.label(RichText::new(err.to_string()).color(palette.rose));
                    }
                });

                ui.add_space(10.0);
                key_value_row(ui, palette, t.qr_service, &state.qr_service);
                key_value_row(ui, palette, t.qr_password, &state.qr_password);

                ui.add_space(10.0);
                ui.label(
                    RichText::new(t.quick_setup)
                        .size(12.0)
                        .strong()
                        .color(palette.fg),
                );
                ui.add_space(4.0);
                for step in [t.quick_step_1, t.quick_step_2, t.quick_step_3] {
                    ui.label(RichText::new(step).size(11.5).color(palette.muted_fg));
                }
            });
        });
    });
}

fn render_history_tab(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    let query_lower = state.history_query.trim().to_lowercase();
    let filtered: Vec<HistoryEntry> = state
        .history
        .iter()
        .filter(|e| {
            if query_lower.is_empty() {
                return true;
            }
            e.text.to_lowercase().contains(&query_lower)
                || e.git_repo
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&query_lower)
                || e.git_branch
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&query_lower)
        })
        .cloned()
        .collect();

    ui.horizontal(|ui| {
        section_header(ui, palette, t.history_title, t.history_subtitle);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if state.confirm_clear_history {
                if destructive_button(ui, palette, t.confirm_clear).clicked() {
                    state.confirm_clear_history = false;
                    state.history.clear();
                    state.pending_actions.push(GuiAction::ClearHistory);
                }
                if outline_button(ui, palette, t.cancel).clicked() {
                    state.confirm_clear_history = false;
                }
            } else if outline_button(ui, palette, t.clear_all).clicked()
                && !state.history.is_empty()
            {
                state.confirm_clear_history = true;
            }

            chip(
                ui,
                palette,
                &format!("{} {}", filtered.len(), t.entries_suffix),
            );
        });
    });

    ui.add_space(12.0);

    ui.horizontal(|ui| {
        let clear_w = if state.history_query.is_empty() {
            0.0
        } else {
            let g = ui.painter().layout_no_wrap(
                t.clear.to_string(),
                egui::FontId::proportional(13.0),
                palette.fg,
            );
            (g.size().x + 22.0).max(32.0) + ui.spacing().item_spacing.x
        };
        let search_w = (ui.available_width() - clear_w).max(160.0);
        ui.add_sized(
            [search_w, 34.0],
            TextEdit::singleline(&mut state.history_query).hint_text(t.search_history_hint),
        );
        if !state.history_query.is_empty() && outline_button(ui, palette, t.clear).clicked() {
            state.history_query.clear();
        }
    });

    ui.add_space(12.0);

    if filtered.is_empty() {
        shadcn_card(ui, palette, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(t.no_history_yet)
                    .size(13.5)
                    .color(palette.muted_fg),
            );
        });
        return;
    }

    for entry in filtered {
        shadcn_card(ui, palette, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new(format_timestamp_ms(entry.created_at))
                        .monospace()
                        .size(11.5)
                        .color(palette.muted_fg),
                );
                if let Some(repo) = entry.git_repo.as_deref() {
                    let raw_tag = match entry.git_branch.as_deref() {
                        Some(b) => format!("{repo} · {b}"),
                        None => repo.to_string(),
                    };
                    chip(ui, palette, &truncate_ui_text(&raw_tag, 28));
                }
                status_badge(
                    ui,
                    palette,
                    &format!("{} ms", entry.latency_ms),
                    BadgeTone::Success,
                );
                chip(ui, palette, &entry.provider);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if icon_outline_button(ui, palette, IconKind::Trash, "").clicked() {
                        state.history.retain(|h| h.id != entry.id);
                        state
                            .pending_actions
                            .push(GuiAction::DeleteHistory { id: entry.id });
                    }
                    let copy_key = format!("hist_{}", entry.id);
                    let copied = state.is_copied_active(ui.ctx(), &copy_key);
                    let copy_lbl = if copied { t.copied } else { t.copy };
                    if icon_outline_button(ui, palette, IconKind::Copy, copy_lbl).clicked() {
                        ui.ctx().copy_text(entry.text.clone());
                        state
                            .pending_actions
                            .push(GuiAction::CopyText(entry.text.clone()));
                        state.mark_copied(copy_key);
                    }
                });
            });

            ui.add_space(8.0);
            ui.label(RichText::new(&entry.text).size(13.5).color(palette.fg));
        });
        ui.add_space(10.0);
    }
}

fn render_settings_tab(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    ui.horizontal(|ui| {
        section_header(ui, palette, t.settings_title, t.settings_subtitle);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if primary_button(ui, palette, t.save).clicked() {
                state.sync_draft_into_config();
                state.settings_dirty = false;
                state.settings_dirty_at = None;
                state.settings_last_edit_at = None;
                state.pending_actions.push(GuiAction::SaveConfig);
            }
            if state.settings_dirty {
                let raw = state
                    .settings_dirty_at
                    .map(|started| motion::progress_since(ui.ctx(), started, 0.16))
                    .unwrap_or(1.0);
                let eased = motion::ease_out_cubic(raw);
                inline_save_status(
                    ui,
                    palette,
                    t.unsaved,
                    BadgeTone::Warning,
                    eased,
                    (1.0 - eased) * 4.0,
                    None,
                );
            } else if let Some(saved_at) = state.settings_saved_at {
                const TOTAL_SECS: f32 = 2.8;
                const FADE_IN_SECS: f32 = 0.18;
                const CHECK_END_SECS: f32 = 0.28;
                const FADE_OUT_START: f32 = 2.35;
                let elapsed = saved_at.elapsed().as_secs_f32();
                if elapsed >= TOTAL_SECS {
                    state.settings_saved_at = None;
                } else {
                    if elapsed < CHECK_END_SECS || elapsed >= FADE_OUT_START {
                        ui.ctx().request_repaint();
                    } else {
                        ui.ctx().request_repaint_after(Duration::from_secs_f32(
                            (FADE_OUT_START - elapsed).max(0.016),
                        ));
                    }
                    let fade_in = motion::ease_out_cubic((elapsed / FADE_IN_SECS).clamp(0.0, 1.0));
                    let fade_out = if elapsed > FADE_OUT_START {
                        1.0 - motion::ease_out_cubic(
                            ((elapsed - FADE_OUT_START) / (TOTAL_SECS - FADE_OUT_START))
                                .clamp(0.0, 1.0),
                        )
                    } else {
                        1.0
                    };
                    let check_p = motion::ease_out_cubic(((elapsed - 0.02) / 0.26).clamp(0.0, 1.0));
                    inline_save_status(
                        ui,
                        palette,
                        t.saved,
                        BadgeTone::Success,
                        fade_in * fade_out,
                        (1.0 - fade_in) * 5.0,
                        Some(check_p),
                    );
                }
            }
        });
    });

    ui.add_space(12.0);

    // Interface Language card (instant switch + immediate disk persistence)
    shadcn_card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            ui.label(
                RichText::new(t.interface_language)
                    .size(13.5)
                    .strong()
                    .color(palette.fg),
            );
            ui.add_space(4.0);
            for lang in UiLang::ALL {
                let selected = state.ui_lang == lang;
                let btn_label = ui_lang_button_label(lang, state.ui_lang);
                let resp =
                    option_button(ui, palette, ("ui_lang", lang.code()), btn_label, selected);
                if resp.clicked() && !selected {
                    state.ui_lang = lang;
                    state.config.ui_language = lang;
                    state.pending_actions.push(GuiAction::ChangeUiLang(lang));
                }
            }
        });
    });

    ui.add_space(12.0);

    let gap = 12.0;
    let col_w = ((ui.available_width() - gap) * 0.5).floor().max(260.0);
    let inner_col_w = (col_w - 34.0).max(200.0);
    let settings_card_h = 342.0;

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // Left: STT Provider & Credentials
        ui.allocate_ui_with_layout(
            vec2(col_w, settings_card_h),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_max_width(col_w);
                shadcn_card(ui, palette, |ui| {
                    ui.set_width(inner_col_w);
                    ui.set_min_height(settings_card_h - 32.0);
                    ui.label(
                        RichText::new(t.stt_backend)
                            .size(14.0)
                            .strong()
                            .color(palette.fg),
                    );
                    ui.add_space(8.0);

                    ui.label(RichText::new(t.provider).size(12.0).color(palette.muted_fg));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for (prov, label) in [
                            (SttProvider::Groq, "Groq"),
                            (SttProvider::OpenAi, "OpenAI"),
                            (SttProvider::Local, t.local_whisper_server),
                            (SttProvider::Parakeet, t.parakeet_offline),
                        ] {
                            let selected = state.config.provider == prov;
                            let resp = option_button(
                                ui,
                                palette,
                                ("provider", prov.as_str()),
                                label,
                                selected,
                            );
                            if resp.clicked() && !selected {
                                state.sync_draft_into_config();
                                state.config.switch_provider(prov);
                                state.endpoint_input =
                                    state.config.endpoint_url.clone().unwrap_or_default();
                                state.confirm_delete_model = false;
                                state.mark_settings_dirty();
                            }
                        }
                    });

                    ui.add_space(10.0);
                    if state.config.provider == SttProvider::Parakeet {
                        render_parakeet_model_panel(ui, palette, t, state);
                    } else {
                        ui.label(RichText::new(t.api_key).size(12.0).color(palette.muted_fg));
                        ui.horizontal(|ui| {
                            let toggle_lbl = if state.reveal_api_key { t.hide } else { t.show };
                            let toggle_galley = ui.painter().layout_no_wrap(
                                toggle_lbl.to_string(),
                                egui::FontId::proportional(13.0),
                                palette.fg,
                            );
                            let toggle_btn_w = (toggle_galley.size().x + 22.0).max(32.0);
                            let field_w =
                                (ui.available_width() - toggle_btn_w - ui.spacing().item_spacing.x)
                                    .max(100.0);
                            let resp = ui.add_sized(
                                [field_w, 32.0],
                                TextEdit::singleline(&mut state.config.api_key)
                                    .password(!state.reveal_api_key)
                                    .hint_text(t.api_key_hint),
                            );
                            if resp.changed() {
                                state.mark_settings_dirty();
                            }
                            if outline_button(ui, palette, toggle_lbl).clicked() {
                                state.reveal_api_key = !state.reveal_api_key;
                            }
                        });

                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(t.custom_endpoint)
                                .size(12.0)
                                .color(palette.muted_fg),
                        );
                        if ui
                            .add_sized(
                                [ui.available_width(), 32.0],
                                TextEdit::singleline(&mut state.endpoint_input)
                                    .hint_text(state.config.provider.default_endpoint()),
                            )
                            .changed()
                        {
                            state.mark_settings_dirty();
                        }

                        ui.add_space(8.0);
                        ui.label(RichText::new(t.model).size(12.0).color(palette.muted_fg));
                        if ui
                            .add_sized(
                                [ui.available_width(), 32.0],
                                TextEdit::singleline(&mut state.config.model),
                            )
                            .changed()
                        {
                            state.mark_settings_dirty();
                        }
                    }

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(t.dictation_language)
                            .size(12.0)
                            .color(palette.muted_fg),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        let cur_lang = state.config.language.trim().to_lowercase();
                        let zh_label = if state.ui_lang == UiLang::Zh {
                            "ZH · 中文"
                        } else {
                            "ZH · Chinese"
                        };
                        for (code, label) in [
                            ("en", "EN · English"),
                            ("es", "ES · Español"),
                            ("de", "DE · Deutsch"),
                            ("ru", "RU · Русский"),
                            ("fr", "FR · Français"),
                            ("zh", zh_label),
                            ("auto", t.paste_auto),
                        ] {
                            let selected =
                                cur_lang == code || (code == "auto" && cur_lang.is_empty());
                            let resp =
                                option_button(ui, palette, ("dict_lang", code), label, selected);
                            if resp.clicked() && !selected {
                                state.config.language = code.to_string();
                                state.mark_settings_dirty();
                            }
                        }
                    });
                    ui.add_space(4.0);
                    if ui
                        .add_sized(
                            [ui.available_width(), 28.0],
                            TextEdit::singleline(&mut state.config.language)
                                .hint_text("ISO code (en, es, de, ru, fr, zh, auto)"),
                        )
                        .changed()
                    {
                        state.mark_settings_dirty();
                    }
                });
            },
        );

        // Right: Recording, Paste Mode & Glossary
        ui.allocate_ui_with_layout(
            vec2(col_w, settings_card_h),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_max_width(col_w);
                shadcn_card(ui, palette, |ui| {
                    ui.set_width(inner_col_w);
                    ui.set_min_height(settings_card_h - 32.0);
                    ui.label(
                        RichText::new(t.recording_paste_title)
                            .size(14.0)
                            .strong()
                            .color(palette.fg),
                    );
                    ui.add_space(8.0);

                    ui.label(
                        RichText::new(t.wayland_paste_mode)
                            .size(12.0)
                            .color(palette.muted_fg),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for (idx, (mode, label)) in [
                            (PasteMode::Auto, t.paste_auto),
                            (PasteMode::Terminal, t.paste_terminal),
                            (PasteMode::Gui, t.paste_gui),
                            (PasteMode::ClipboardOnly, t.paste_clipboard),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let selected = state.config.paste_mode == mode;
                            let resp =
                                option_button(ui, palette, ("paste_mode", idx), label, selected);
                            if resp.clicked() && !selected {
                                state.config.paste_mode = mode;
                                state.mark_settings_dirty();
                            }
                        }
                    });

                    ui.add_space(6.0);
                    let can_auto_enter = state.config.paste_mode != PasteMode::ClipboardOnly;
                    if ui
                        .add_enabled(
                            can_auto_enter,
                            egui::Checkbox::new(
                                &mut state.config.auto_enter,
                                t.auto_enter_checkbox,
                            ),
                        )
                        .changed()
                    {
                        state.mark_settings_dirty();
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t.max_recording_duration)
                                .size(12.0)
                                .color(palette.muted_fg),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{} s", state.config.max_record_secs))
                                    .monospace()
                                    .size(12.0)
                                    .strong()
                                    .color(palette.fg),
                            );
                        });
                    });
                    let mut secs = state.config.max_record_secs.clamp(30, 600);
                    if ui
                        .add(Slider::new(&mut secs, 30..=600).show_value(false))
                        .changed()
                    {
                        state.config.max_record_secs = secs;
                        state.mark_settings_dirty();
                    }

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(t.custom_glossary)
                            .size(12.0)
                            .color(palette.muted_fg),
                    );
                    if ui
                        .add_sized(
                            [ui.available_width(), 68.0],
                            TextEdit::multiline(&mut state.glossary_input)
                                .hint_text("PipeWire, Wayland, egui, voxlink_mic..."),
                        )
                        .changed()
                    {
                        state.mark_settings_dirty();
                    }
                });
            },
        );
    });

    ui.add_space(12.0);

    // Global Hotkey & Trigger Mode Card (Hold with tap pass-through vs Toggle vs Disabled)
    render_hotkey_settings_card(ui, palette, t, state);

    ui.add_space(12.0);

    // Compositor Keybind Snippets Card
    shadcn_card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t.compositor_keybinds)
                    .size(14.0)
                    .strong()
                    .color(palette.fg),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let snippet = state.keybind_compositor.snippet().to_string();
                let copy_key = format!("snippet_{}", state.keybind_compositor.label());
                let copied = state.is_copied_active(ui.ctx(), &copy_key);
                let copy_lbl = if copied { t.copied } else { t.copy_snippet };
                if icon_outline_button(ui, palette, IconKind::Copy, copy_lbl).clicked() {
                    ui.ctx().copy_text(snippet.clone());
                    state.pending_actions.push(GuiAction::CopyText(snippet));
                    state.mark_copied(copy_key);
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for comp in [
                KeybindCompositor::Niri,
                KeybindCompositor::Hyprland,
                KeybindCompositor::Sway,
                KeybindCompositor::GnomeKde,
            ] {
                let selected = state.keybind_compositor == comp;
                let resp =
                    option_button(ui, palette, ("comp", comp.label()), comp.label(), selected);
                if resp.clicked() {
                    state.keybind_compositor = comp;
                }
            }
        });

        ui.add_space(8.0);
        Frame::new()
            .fill(palette.muted_bg)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(state.keybind_compositor.snippet())
                        .monospace()
                        .size(12.5)
                        .color(palette.fg),
                );
            });
    });
}

fn render_hotkey_settings_card(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    // Capture next pressed key when interactive capture mode is active.
    if state.capturing_hotkey {
        let captured = ui.ctx().input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    } => return Some(None),
                    egui::Event::Key {
                        key, pressed: true, ..
                    } => {
                        if let Some(name) = egui_key_to_evdev_name(*key) {
                            return Some(Some(name.to_string()));
                        }
                    }
                    egui::Event::Text(txt)
                        if matches!(
                            txt.as_str(),
                            "`" | "~" | "ё" | "Ё" | "º" | "ª" | "^" | "°" | "²"
                        ) =>
                    {
                        return Some(Some("grave".to_string()));
                    }
                    _ => {}
                }
            }
            None
        });
        if let Some(result) = captured {
            state.capturing_hotkey = false;
            if let Some(key_name) = result {
                state.config.hotkey_key = key_name;
                state.mark_settings_dirty();
            }
        }
    }

    shadcn_card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t.hotkey_card_title)
                    .size(14.0)
                    .strong()
                    .color(palette.fg),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (badge_text, badge_tone) = if state.config.hotkey_mode == HotkeyMode::Disabled {
                    (t.hotkey_compositor_only.to_string(), BadgeTone::Neutral)
                } else if state.status.hotkey.active {
                    (
                        format!("evdev · {} kbd", state.status.hotkey.devices_grabbed),
                        BadgeTone::Success,
                    )
                } else if let Some(err) = state.status.hotkey.error.as_deref() {
                    if err.to_lowercase().contains("unknown hotkey") {
                        (t.hotkey_invalid_key.to_string(), BadgeTone::Danger)
                    } else if err.to_lowercase().contains("input") {
                        (t.hotkey_needs_input_group.to_string(), BadgeTone::Warning)
                    } else {
                        (t.hotkey_inactive.to_string(), BadgeTone::Warning)
                    }
                } else {
                    (t.hotkey_pending.to_string(), BadgeTone::Neutral)
                };
                status_badge(ui, palette, &badge_text, badge_tone);
            });
        });

        ui.add_space(6.0);
        ui.label(
            RichText::new(t.trigger_mode)
                .size(12.0)
                .color(palette.muted_fg),
        );
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (idx, (mode, label)) in [
                (HotkeyMode::Hold, t.mode_hold),
                (HotkeyMode::Toggle, t.mode_toggle),
                (HotkeyMode::Disabled, t.mode_off),
            ]
            .into_iter()
            .enumerate()
            {
                let selected = state.config.hotkey_mode == mode;
                let resp = option_button(ui, palette, ("hk_mode", idx), label, selected);
                if resp.clicked() && !selected {
                    state.config.hotkey_mode = mode;
                    state.mark_settings_dirty();
                }
            }
        });

        if state.config.hotkey_mode != HotkeyMode::Disabled {
            ui.add_space(10.0);
            ui.label(
                RichText::new(t.hotkey_key_label)
                    .size(12.0)
                    .color(palette.muted_fg),
            );
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                let cur_norm = state.config.hotkey_key.trim().to_lowercase();
                for (id, label) in HOTKEY_PRESETS {
                    let display_label = if *id == "grave" {
                        hotkey::grave_key_label(state.ui_lang)
                    } else {
                        *label
                    };
                    let selected = cur_norm == *id || cur_norm == format!("key_{id}");
                    let resp =
                        option_button(ui, palette, ("hk_preset", *id), display_label, selected);
                    if resp.clicked() && !selected {
                        state.config.hotkey_key = (*id).to_string();
                        state.capturing_hotkey = false;
                        state.mark_settings_dirty();
                    }
                }
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                let key_valid = hotkey::parse_key_code(&state.config.hotkey_key).is_some();
                if ui
                    .add_sized(
                        [180.0, 32.0],
                        TextEdit::singleline(&mut state.config.hotkey_key)
                            .hint_text("grave, f9, rightalt, KEY_*"),
                    )
                    .changed()
                {
                    state.mark_settings_dirty();
                }

                let cap_label = if state.capturing_hotkey {
                    t.capture_key_prompt
                } else {
                    t.capture_key
                };
                let cap_resp = if state.capturing_hotkey {
                    destructive_button(ui, palette, cap_label)
                } else {
                    outline_button(ui, palette, cap_label)
                };
                if cap_resp.clicked() {
                    state.capturing_hotkey = !state.capturing_hotkey;
                }

                if !key_valid {
                    status_badge(ui, palette, t.unknown_key, BadgeTone::Danger);
                } else {
                    chip(
                        ui,
                        palette,
                        &format!(
                            "{}: {}",
                            t.active_key_prefix,
                            hotkey::key_display_label_for_lang(
                                &state.config.hotkey_key,
                                state.ui_lang
                            )
                        ),
                    );
                }
            });

            if state.config.hotkey_mode == HotkeyMode::Hold {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t.hold_threshold_label)
                            .size(12.0)
                            .color(palette.muted_fg),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} ms", state.config.hold_threshold_ms))
                                .monospace()
                                .size(12.0)
                                .strong()
                                .color(palette.fg),
                        );
                    });
                });
                let mut ms = state.config.hold_threshold_ms.clamp(80, 600);
                if ui
                    .add(Slider::new(&mut ms, 80..=600).show_value(false))
                    .changed()
                {
                    state.config.hold_threshold_ms = ms;
                    state.mark_settings_dirty();
                }

                ui.add_space(4.0);
                if ui
                    .checkbox(
                        &mut state.config.hotkey_tap_passthrough,
                        t.tap_passthrough_checkbox,
                    )
                    .changed()
                {
                    state.mark_settings_dirty();
                }
            } else {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t.toggle_mode_help)
                        .size(11.5)
                        .color(palette.muted_fg),
                );
            }

            if let Some(err) = state.status.hotkey.error.as_deref() {
                ui.add_space(6.0);
                ui.label(RichText::new(err).size(11.5).color(palette.amber));
            }
        }
    });
}

fn ui_lang_button_label(lang: UiLang, active: UiLang) -> &'static str {
    if lang == UiLang::Zh && active != UiLang::Zh {
        "ZH · Chinese"
    } else {
        lang.label()
    }
}

fn egui_key_to_evdev_name(key: egui::Key) -> Option<&'static str> {
    match key {
        egui::Key::Backtick => Some("grave"),
        egui::Key::Insert => Some("insert"),
        egui::Key::Delete => Some("delete"),
        egui::Key::Home => Some("home"),
        egui::Key::End => Some("end"),
        egui::Key::PageUp => Some("pageup"),
        egui::Key::PageDown => Some("pagedown"),
        egui::Key::ArrowUp => Some("up"),
        egui::Key::ArrowDown => Some("down"),
        egui::Key::ArrowLeft => Some("left"),
        egui::Key::ArrowRight => Some("right"),
        egui::Key::Space => Some("space"),
        egui::Key::Tab => Some("tab"),
        egui::Key::Enter => Some("enter"),
        egui::Key::Backspace => Some("backspace"),
        egui::Key::Minus => Some("minus"),
        egui::Key::Equals => Some("equal"),
        egui::Key::OpenBracket => Some("leftbrace"),
        egui::Key::CloseBracket => Some("rightbrace"),
        egui::Key::Backslash => Some("backslash"),
        egui::Key::Semicolon => Some("semicolon"),
        egui::Key::Quote => Some("apostrophe"),
        egui::Key::Comma => Some("comma"),
        egui::Key::Period => Some("dot"),
        egui::Key::Slash => Some("slash"),
        egui::Key::Num0 => Some("0"),
        egui::Key::Num1 => Some("1"),
        egui::Key::Num2 => Some("2"),
        egui::Key::Num3 => Some("3"),
        egui::Key::Num4 => Some("4"),
        egui::Key::Num5 => Some("5"),
        egui::Key::Num6 => Some("6"),
        egui::Key::Num7 => Some("7"),
        egui::Key::Num8 => Some("8"),
        egui::Key::Num9 => Some("9"),
        egui::Key::A => Some("a"),
        egui::Key::B => Some("b"),
        egui::Key::C => Some("c"),
        egui::Key::D => Some("d"),
        egui::Key::E => Some("e"),
        egui::Key::F => Some("f"),
        egui::Key::G => Some("g"),
        egui::Key::H => Some("h"),
        egui::Key::I => Some("i"),
        egui::Key::J => Some("j"),
        egui::Key::K => Some("k"),
        egui::Key::L => Some("l"),
        egui::Key::M => Some("m"),
        egui::Key::N => Some("n"),
        egui::Key::O => Some("o"),
        egui::Key::P => Some("p"),
        egui::Key::Q => Some("q"),
        egui::Key::R => Some("r"),
        egui::Key::S => Some("s"),
        egui::Key::T => Some("t"),
        egui::Key::U => Some("u"),
        egui::Key::V => Some("v"),
        egui::Key::W => Some("w"),
        egui::Key::X => Some("x"),
        egui::Key::Y => Some("y"),
        egui::Key::Z => Some("z"),
        egui::Key::F1 => Some("f1"),
        egui::Key::F2 => Some("f2"),
        egui::Key::F3 => Some("f3"),
        egui::Key::F4 => Some("f4"),
        egui::Key::F5 => Some("f5"),
        egui::Key::F6 => Some("f6"),
        egui::Key::F7 => Some("f7"),
        egui::Key::F8 => Some("f8"),
        egui::Key::F9 => Some("f9"),
        egui::Key::F10 => Some("f10"),
        egui::Key::F11 => Some("f11"),
        egui::Key::F12 => Some("f12"),
        _ => None,
    }
}

fn format_hotkey_footer_hint(cfg: &Config, lang: UiLang, t: &Strings) -> String {
    match cfg.hotkey_mode {
        HotkeyMode::Hold => format!(
            "{}: {}  ·  {}: Mod+Shift+V",
            t.hint_hold,
            hotkey::key_display_label_for_lang(&cfg.hotkey_key, lang),
            t.hint_cancel,
        ),
        HotkeyMode::Toggle => format!(
            "{}: {}  ·  {}: Mod+Shift+V",
            t.hint_toggle,
            hotkey::key_display_label_for_lang(&cfg.hotkey_key, lang),
            t.hint_cancel,
        ),
        HotkeyMode::Disabled => format!(
            "{}: Mod+V  ·  {}: Mod+Shift+V",
            t.hint_toggle, t.hint_cancel
        ),
    }
}

fn render_parakeet_model_panel(ui: &mut Ui, palette: &Palette, t: &Strings, state: &mut GuiState) {
    if !state.status.model.installed || state.status.model.downloading {
        state.confirm_delete_model = false;
    }

    let model = state.status.model.clone();
    let default_total: u64 = crate::parakeet::MODEL_FILES
        .iter()
        .map(|f| f.expected_bytes)
        .sum();
    let effective_total = if model.total_bytes > 0 {
        model.total_bytes
    } else {
        default_total
    };
    let total_mb = effective_total.div_ceil(1_048_576);

    let (badge_label, badge_tone) = if model.downloading {
        (t.model_downloading, BadgeTone::Warning)
    } else if model.installed {
        (t.model_installed, BadgeTone::Success)
    } else {
        (t.model_not_downloaded, BadgeTone::Neutral)
    };

    Frame::new()
        .fill(palette.muted_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            let panel_w = ui.available_width();
            ui.set_width(panel_w);
            ui.set_max_width(panel_w);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                ui.label(
                    RichText::new(SttProvider::Parakeet.default_model())
                        .monospace()
                        .size(12.0)
                        .strong()
                        .color(palette.fg),
                );
                ui.label(
                    RichText::new(format!("~{total_mb} MB"))
                        .monospace()
                        .size(11.5)
                        .color(palette.muted_fg),
                );
                status_badge(ui, palette, badge_label, badge_tone);
            });

            ui.add_space(8.0);

            if model.downloading {
                let total = model.total_bytes;
                let dl = model.downloaded_bytes;
                let fraction = if total > 0 {
                    (dl as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dl_mb = dl / 1_048_576;
                let denom_mb = if total > 0 {
                    total.div_ceil(1_048_576)
                } else {
                    total_mb
                };
                animated_progress_bar(ui, palette, "parakeet_dl", fraction, palette.amber);
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    ui.label(
                        RichText::new(format!("{dl_mb} / {denom_mb} MB"))
                            .monospace()
                            .size(11.5)
                            .color(palette.muted_fg),
                    );
                    if outline_button(ui, palette, t.cancel).clicked() {
                        state.pending_actions.push(GuiAction::CancelModelDownload);
                    }
                });
            } else if !model.installed {
                ui.label(
                    RichText::new(t.parakeet_no_api_key_note)
                        .size(11.5)
                        .color(palette.muted_fg),
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    if primary_button(ui, palette, t.download_model).clicked() {
                        state.pending_actions.push(GuiAction::DownloadModel);
                    }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    if state.confirm_delete_model {
                        if destructive_button(ui, palette, t.confirm_delete_model).clicked() {
                            state.confirm_delete_model = false;
                            state.pending_actions.push(GuiAction::DeleteModel);
                        }
                        if outline_button(ui, palette, t.cancel).clicked() {
                            state.confirm_delete_model = false;
                        }
                    } else if outline_button(ui, palette, t.delete_model).clicked() {
                        state.confirm_delete_model = true;
                    }
                });
            }

            if let Some(err) = model.error.as_deref().filter(|s| !s.trim().is_empty()) {
                ui.add_space(6.0);
                ui.label(RichText::new(err).size(11.5).color(palette.rose));
            }

            ui.add_space(6.0);
            ui.label(
                RichText::new(t.parakeet_hotwords_note)
                    .size(11.5)
                    .color(palette.muted_fg),
            );

            if state.config.language.trim().eq_ignore_ascii_case("zh") {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(t.parakeet_zh_unsupported_hint)
                        .size(11.5)
                        .color(palette.amber),
                );
            }
        });
}

fn format_hotkey_button_hint(cfg: &Config, lang: UiLang, t: &Strings) -> String {
    match cfg.hotkey_mode {
        HotkeyMode::Hold => format!(
            "{} {}",
            t.hint_hold,
            hotkey::key_display_label_for_lang(&cfg.hotkey_key, lang)
        ),
        HotkeyMode::Toggle => hotkey::key_display_label_for_lang(&cfg.hotkey_key, lang),
        HotkeyMode::Disabled => "Mod+V".to_string(),
    }
}

fn daemon_state_badge(kind: &DaemonStateKind, t: &Strings) -> (&'static str, BadgeTone) {
    match kind {
        DaemonStateKind::Idle => (t.state_idle, BadgeTone::Neutral),
        DaemonStateKind::Connecting => (t.state_connecting, BadgeTone::Warning),
        DaemonStateKind::Recording => (t.state_recording, BadgeTone::Danger),
        DaemonStateKind::Transcribing => (t.state_transcribing, BadgeTone::Warning),
    }
}

fn format_elapsed(secs: f32) -> String {
    let total = secs.max(0.0).floor() as u64;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins:02}:{rem:02}")
}

fn format_timestamp_ms(epoch_ms: i64) -> String {
    if epoch_ms <= 0 {
        return "—".to_string();
    }
    let total_secs = (epoch_ms / 1000) as u64;
    let _ = UNIX_EPOCH + Duration::from_secs(total_secs);
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

fn civil_from_days(days_since_unix: i64) -> (i64, u32, u32) {
    let z = days_since_unix + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

fn truncate_ui_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 4 {
        return text.to_string();
    }
    let keep = max_chars - 1;
    let prefix: String = text.chars().take(keep).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_headless_passes(size: [f32; 2], mut draw: impl FnMut(&mut Ui)) -> usize {
        let ctx = egui::Context::default();
        let mut shapes_count = 0usize;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(size[0], size[1]),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| draw(ui));
            shapes_count = output.shapes.len();
            output.textures_delta.clear();
        }
        shapes_count
    }

    #[test]
    fn all_tabs_and_hud_render_cleanly_in_dark_and_light_modes() {
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            for tab in [
                GuiTab::Dashboard,
                GuiTab::Pairing,
                GuiTab::History,
                GuiTab::Settings,
            ] {
                let mut state = GuiState::demo_fixture(theme);
                state.tab = tab;
                let shapes = run_headless_passes([1120.0, 720.0], |ui| {
                    render_main_ui(ui, &mut state);
                });
                assert!(
                    shapes > 10,
                    "expected non-empty painted shapes for {tab:?}/{theme:?}, got {shapes}"
                );
            }

            let mut hud_state = GuiState::demo_fixture(theme);
            let hud_shapes = run_headless_passes([340.0, 76.0], |ui| {
                render_hud_ui(ui, &mut hud_state);
            });
            assert!(hud_shapes > 5);
        }
    }

    #[test]
    fn offline_daemon_renders_graceful_banner_without_panicking() {
        let mut state = GuiState::new(Config::default());
        assert!(!state.daemon_online);
        let shapes = run_headless_passes([1120.0, 720.0], |ui| {
            render_main_ui(ui, &mut state);
        });
        assert!(shapes > 10);
    }

    #[test]
    fn all_six_ui_locales_render_every_tab_and_hud_cleanly() {
        for lang in UiLang::ALL {
            for tab in [
                GuiTab::Dashboard,
                GuiTab::Pairing,
                GuiTab::History,
                GuiTab::Settings,
            ] {
                let mut state = GuiState::demo_fixture(ThemeMode::Dark);
                state.ui_lang = lang;
                state.config.ui_language = lang;
                state.tab = tab;
                let shapes = run_headless_passes([1120.0, 720.0], |ui| {
                    render_main_ui(ui, &mut state);
                });
                assert!(
                    shapes > 10,
                    "expected painted shapes for {lang:?}/{tab:?}, got {shapes}"
                );
            }

            let mut hud_state = GuiState::demo_fixture(ThemeMode::Dark);
            hud_state.ui_lang = lang;
            hud_state.config.ui_language = lang;
            let hud_shapes = run_headless_passes([340.0, 76.0], |ui| {
                render_hud_ui(ui, &mut hud_state);
            });
            assert!(hud_shapes > 5, "expected HUD shapes for {lang:?}");
        }
    }

    #[test]
    fn parakeet_settings_renders_all_model_states_including_zero_total_without_nan() {
        let states = [
            crate::parakeet::ModelStatus {
                installed: false,
                downloading: false,
                total_bytes: 660_024_212,
                ..Default::default()
            },
            crate::parakeet::ModelStatus {
                installed: false,
                downloading: true,
                downloaded_bytes: 0,
                total_bytes: 0,
                ..Default::default()
            },
            crate::parakeet::ModelStatus {
                installed: false,
                downloading: true,
                downloaded_bytes: 300_000_000,
                total_bytes: 660_024_212,
                ..Default::default()
            },
            crate::parakeet::ModelStatus {
                installed: true,
                downloading: false,
                bytes_on_disk: 660_024_212,
                total_bytes: 660_024_212,
                downloaded_bytes: 660_024_212,
                error: Some("previous network timeout".to_string()),
                ..Default::default()
            },
        ];

        for model in states {
            let mut state = GuiState::demo_fixture(ThemeMode::Dark);
            state.tab = GuiTab::Settings;
            state.config.provider = SttProvider::Parakeet;
            state.config.model = SttProvider::Parakeet.default_model().to_string();
            state.config.language = "zh".to_string();
            state.status.provider = SttProvider::Parakeet;
            state.status.model = model;
            state.confirm_delete_model = state.status.model.installed;

            let shapes = run_headless_passes([860.0, 560.0], |ui| {
                render_main_ui(ui, &mut state);
            });
            assert!(shapes > 10);
        }
    }

    #[test]
    fn mid_save_dirty_edit_prevents_stale_saved_confirmation_from_clobbering_unsaved_state() {
        let mut state = GuiState::new(Config::default());
        state.mark_settings_dirty();
        assert!(state.settings_dirty);
        assert!(state.settings_saved_at.is_none());

        // Simulate Save clicked -> worker in flight -> user edits another field before reply.
        state.settings_dirty = false;
        state.mark_settings_dirty();
        state.mark_settings_saved();

        assert!(
            state.settings_dirty,
            "dirty state must stay true when edited during save"
        );
        assert!(
            state.settings_saved_at.is_none(),
            "stale SettingsSaved reply must not show Saved indicator over unsaved edits"
        );

        // Once clean save completes without intervening edits, Saved indicator appears.
        state.settings_dirty = false;
        state.mark_settings_saved();
        assert!(state.settings_saved_at.is_some());

        // Editing again immediately clears Saved indicator and restores Unsaved.
        state.mark_settings_dirty();
        assert!(state.settings_dirty);
        assert!(state.settings_saved_at.is_none());
    }
}

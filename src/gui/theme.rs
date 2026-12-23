use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use egui::epaint::text::{FontData, FontDefinitions, FontFamily};
use egui::{Color32, CornerRadius, FontId, Margin, Stroke, TextStyle, Vec2, Visuals};

use crate::config::ThemeMode;
use crate::gui::motion;

const SYSTEM_SANS_FALLBACKS: &[&str] = &[
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
    "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
];

const SYSTEM_MONO_FALLBACKS: &[&str] = &[
    "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
    "/usr/share/fonts/liberation-mono-fonts/LiberationMono-Regular.ttf",
];

const SYSTEM_CJK_FALLBACKS: &[(&str, u32)] = &[
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
    (
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        2,
    ),
    ("/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf", 0),
];

const FC_MATCH_TIMEOUT: Duration = Duration::from_secs(2);

struct CachedFonts {
    sans: Option<Vec<u8>>,
    mono: Option<Vec<u8>>,
}

static CACHED_FONTS: OnceLock<CachedFonts> = OnceLock::new();
static CACHED_CJK_FONT: OnceLock<Option<(Vec<u8>, u32)>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub is_dark: bool,
    pub bg: Color32,
    pub sidebar_bg: Color32,
    pub card: Color32,
    pub muted_bg: Color32,
    pub hover_bg: Color32,
    pub border: Color32,
    pub fg: Color32,
    pub muted_fg: Color32,
    pub primary_bg: Color32,
    pub primary_fg: Color32,
    pub emerald: Color32,
    pub rose: Color32,
    pub amber: Color32,
}

impl Palette {
    pub const fn dark() -> Self {
        Self {
            is_dark: true,
            bg: Color32::from_rgb(0x09, 0x09, 0x0B),
            sidebar_bg: Color32::from_rgb(0x0C, 0x0C, 0x0E),
            card: Color32::from_rgb(0x11, 0x11, 0x13),
            muted_bg: Color32::from_rgb(0x18, 0x18, 0x1B),
            hover_bg: Color32::from_rgb(0x22, 0x22, 0x26),
            border: Color32::from_rgb(0x27, 0x27, 0x2A),
            fg: Color32::from_rgb(0xFA, 0xFA, 0xFA),
            muted_fg: Color32::from_rgb(0xA1, 0xA1, 0xAA),
            primary_bg: Color32::from_rgb(0xFA, 0xFA, 0xFA),
            primary_fg: Color32::from_rgb(0x09, 0x09, 0x0B),
            emerald: Color32::from_rgb(0x10, 0xB9, 0x81),
            rose: Color32::from_rgb(0xF4, 0x3F, 0x5E),
            amber: Color32::from_rgb(0xF5, 0x9E, 0x0B),
        }
    }

    pub const fn light() -> Self {
        Self {
            is_dark: false,
            bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            sidebar_bg: Color32::from_rgb(0xFA, 0xFA, 0xFA),
            card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            muted_bg: Color32::from_rgb(0xF4, 0xF4, 0xF5),
            hover_bg: Color32::from_rgb(0xEC, 0xEC, 0xEE),
            border: Color32::from_rgb(0xE4, 0xE4, 0xE7),
            fg: Color32::from_rgb(0x09, 0x09, 0x0B),
            muted_fg: Color32::from_rgb(0x71, 0x71, 0x7A),
            primary_bg: Color32::from_rgb(0x18, 0x18, 0x1B),
            primary_fg: Color32::from_rgb(0xFA, 0xFA, 0xFA),
            emerald: Color32::from_rgb(0x04, 0x78, 0x57),
            rose: Color32::from_rgb(0xE1, 0x1D, 0x48),
            amber: Color32::from_rgb(0xB4, 0x53, 0x09),
        }
    }

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::light(),
            ThemeMode::Dark | ThemeMode::System => Self::dark(),
        }
    }

    pub fn tint(color: Color32, alpha: u8) -> Color32 {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
    }

    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        let x = t.clamp(0.0, 1.0);
        if x <= 0.0 {
            return a;
        }
        if x >= 1.0 {
            return b;
        }
        Self {
            is_dark: if x < 0.5 { a.is_dark } else { b.is_dark },
            bg: motion::lerp_color(a.bg, b.bg, x),
            sidebar_bg: motion::lerp_color(a.sidebar_bg, b.sidebar_bg, x),
            card: motion::lerp_color(a.card, b.card, x),
            muted_bg: motion::lerp_color(a.muted_bg, b.muted_bg, x),
            hover_bg: motion::lerp_color(a.hover_bg, b.hover_bg, x),
            border: motion::lerp_color(a.border, b.border, x),
            fg: motion::lerp_color(a.fg, b.fg, x),
            muted_fg: motion::lerp_color(a.muted_fg, b.muted_fg, x),
            primary_bg: motion::lerp_color(a.primary_bg, b.primary_bg, x),
            primary_fg: motion::lerp_color(a.primary_fg, b.primary_fg, x),
            emerald: motion::lerp_color(a.emerald, b.emerald, x),
            rose: motion::lerp_color(a.rose, b.rose, x),
            amber: motion::lerp_color(a.amber, b.amber, x),
        }
    }
}

pub fn relative_luminance(c: Color32) -> f32 {
    fn channel(v: u8) -> f32 {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

pub fn load_system_font_bytes() -> (Option<&'static [u8]>, Option<&'static [u8]>) {
    let cached = CACHED_FONTS.get_or_init(|| {
        let sans = resolve_cyrillic_sans_path()
            .and_then(|p| std::fs::read(p).ok())
            .filter(|b| !b.is_empty());
        let mono = SYSTEM_MONO_FALLBACKS
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .and_then(|p| std::fs::read(p).ok())
            .filter(|b| !b.is_empty());
        CachedFonts { sans, mono }
    });

    (cached.sans.as_deref(), cached.mono.as_deref())
}

fn load_cjk_font_bytes() -> Option<(&'static [u8], u32)> {
    let cached = CACHED_CJK_FONT.get_or_init(|| {
        let (path, index) = resolve_cjk_sans_path()?;
        let bytes = std::fs::read(path).ok()?;
        (!bytes.is_empty()).then_some((bytes, index))
    });
    cached.as_ref().map(|(bytes, idx)| (bytes.as_slice(), *idx))
}

fn build_font_definitions(include_cjk: bool) -> (FontDefinitions, bool) {
    let (sans, mono) = load_system_font_bytes();
    let mut defs = FontDefinitions::default();
    let mut loaded_any = false;

    if let Some(bytes) = sans {
        defs.font_data.insert(
            "voxlink-sans".to_string(),
            Arc::new(FontData::from_owned(bytes.to_vec())),
        );
        if let Some(family) = defs.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "voxlink-sans".to_string());
        }
        loaded_any = true;
    }

    if let Some(bytes) = mono {
        defs.font_data.insert(
            "voxlink-mono".to_string(),
            Arc::new(FontData::from_owned(bytes.to_vec())),
        );
        if let Some(family) = defs.families.get_mut(&FontFamily::Monospace) {
            family.insert(0, "voxlink-mono".to_string());
        }
        loaded_any = true;
    }

    if include_cjk && let Some((bytes, index)) = load_cjk_font_bytes() {
        let mut data = FontData::from_owned(bytes.to_vec());
        data.index = index;
        defs.font_data
            .insert("voxlink-cjk".to_string(), Arc::new(data));
        if let Some(family) = defs.families.get_mut(&FontFamily::Proportional) {
            family.push("voxlink-cjk".to_string());
        }
        if let Some(family) = defs.families.get_mut(&FontFamily::Monospace) {
            family.push("voxlink-cjk".to_string());
        }
        loaded_any = true;
    }

    (defs, loaded_any)
}

pub fn register_system_fonts(ctx: &egui::Context) -> bool {
    let font_init_id = egui::Id::NULL.with("voxlink_fonts_registered");
    let already_done = ctx.data(|d| d.get_temp::<bool>(font_init_id).unwrap_or(false));
    if already_done {
        return true;
    }

    let (defs, loaded_any) = build_font_definitions(false);
    ctx.set_fonts(defs);
    ctx.data_mut(|d| d.insert_temp(font_init_id, true));
    loaded_any
}

/// Lazily loads a CJK fallback font into the egui context only when the Chinese UI locale is used.
pub fn ensure_cjk_font_loaded(ctx: &egui::Context) -> bool {
    let cjk_init_id = egui::Id::NULL.with("voxlink_cjk_font_registered");
    let already_done = ctx.data(|d| d.get_temp::<bool>(cjk_init_id).unwrap_or(false));
    if already_done {
        return true;
    }

    let (defs, loaded_any) = build_font_definitions(true);
    ctx.set_fonts(defs);
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::NULL.with("voxlink_fonts_registered"), true);
        d.insert_temp(cjk_init_id, true);
    });
    loaded_any
}

pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) -> Palette {
    let p = Palette::for_mode(mode);
    apply_palette(ctx, p);
    p
}

pub fn apply_palette(ctx: &egui::Context, p: Palette) {
    let _ = register_system_fonts(ctx);

    let mut visuals = if p.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.dark_mode = p.is_dark;
    visuals.override_text_color = Some(p.fg);
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.card;
    visuals.faint_bg_color = p.muted_bg;
    visuals.extreme_bg_color = p.muted_bg;
    visuals.weak_text_color = Some(p.muted_fg);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.menu_corner_radius = CornerRadius::same(6);
    visuals.hyperlink_color = p.emerald;
    visuals.warn_fg_color = p.amber;
    visuals.error_fg_color = p.rose;

    let control_radius = CornerRadius::same(6);

    visuals.widgets.noninteractive.bg_fill = p.card;
    visuals.widgets.noninteractive.weak_bg_fill = p.muted_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.fg);
    visuals.widgets.noninteractive.corner_radius = control_radius;

    visuals.widgets.inactive.bg_fill = p.muted_bg;
    visuals.widgets.inactive.weak_bg_fill = p.muted_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.fg);
    visuals.widgets.inactive.corner_radius = control_radius;

    visuals.widgets.hovered.bg_fill = p.hover_bg;
    visuals.widgets.hovered.weak_bg_fill = p.hover_bg;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.muted_fg);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.fg);
    visuals.widgets.hovered.corner_radius = control_radius;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = p.hover_bg;
    visuals.widgets.active.weak_bg_fill = p.hover_bg;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.fg);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.fg);
    visuals.widgets.active.corner_radius = control_radius;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = p.muted_bg;
    visuals.widgets.open.weak_bg_fill = p.muted_bg;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.muted_fg);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.fg);
    visuals.widgets.open.corner_radius = control_radius;

    visuals.selection.bg_fill = Palette::tint(p.emerald, if p.is_dark { 64 } else { 44 });
    visuals.selection.stroke = Stroke::new(1.0, p.emerald);

    let mut style = (*ctx.global_style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.window_margin = Margin::same(16);
    style.spacing.indent = 16.0;
    style.spacing.slider_width = 180.0;
    style.spacing.interact_size = Vec2::new(36.0, 28.0);
    style.spacing.scroll = egui::style::ScrollStyle {
        floating: true,
        bar_width: 6.0,
        floating_width: 4.0,
        bar_outer_margin: 3.0,
        bar_inner_margin: 4.0,
        ..egui::style::ScrollStyle::floating()
    };
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(20.0, FontFamily::Proportional),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(13.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(11.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.5, FontFamily::Monospace),
    );

    ctx.set_global_style(style);
}

fn resolve_cyrillic_sans_path() -> Option<PathBuf> {
    if let Some(matched) = run_fc_match_bounded("%{file}", "sans:lang=ru") {
        let p = PathBuf::from(matched);
        if p.is_file() {
            return Some(p);
        }
    }
    SYSTEM_SANS_FALLBACKS
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

pub fn resolve_cjk_sans_path() -> Option<(PathBuf, u32)> {
    resolve_cjk_sans_path_with(run_fc_match_bounded, SYSTEM_CJK_FALLBACKS)
}

fn resolve_cjk_sans_path_with<F>(
    mut match_font: F,
    fallbacks: &[(&str, u32)],
) -> Option<(PathBuf, u32)>
where
    F: FnMut(&str, &str) -> Option<String>,
{
    if let Some(matched) = match_font("%{file}\n%{index}\n%{family}", "Noto Sans CJK SC") {
        let mut lines = matched.lines();
        let file = lines.next().map(str::trim).filter(|s| !s.is_empty());
        let idx = lines
            .next()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let family = lines.next().map(str::trim).unwrap_or("");
        if let Some(file) = file {
            let p = PathBuf::from(file);
            if p.is_file() && family.to_ascii_lowercase().contains("cjk sc") {
                return Some((p, idx));
            }
        }
    }

    if let Some(matched) = match_font("%{file}\n%{index}", "sans:lang=zh-cn") {
        let mut lines = matched.lines();
        if let Some(file) = lines.next().map(str::trim).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(file);
            if p.is_file() {
                let idx = lines
                    .next()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(0);
                return Some((p, idx));
            }
        }
    }

    fallbacks.iter().find_map(|(path, idx)| {
        let p = PathBuf::from(path);
        p.is_file().then_some((p, *idx))
    })
}

fn run_fc_match_bounded(format: &str, pattern: &str) -> Option<String> {
    let mut child = Command::new("fc-match")
        .args(["-f", format, pattern])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + FC_MATCH_TIMEOUT;
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            let output = child.wait_with_output().ok()?;
            if !output.status.success() {
                return None;
            }
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return (!path.is_empty()).then_some(path);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_light_palettes_have_expected_polarity_and_wcag_contrast() {
        let dark = Palette::dark();
        let light = Palette::light();

        assert!(dark.is_dark);
        assert!(!light.is_dark);
        assert!(relative_luminance(dark.bg) < 0.02);
        assert!(relative_luminance(light.bg) > 0.95);

        assert!(contrast_ratio(dark.fg, dark.bg) >= 12.0);
        assert!(contrast_ratio(dark.fg, dark.card) >= 12.0);
        assert!(contrast_ratio(dark.muted_fg, dark.card) >= 5.0);
        assert!(contrast_ratio(dark.primary_fg, dark.primary_bg) >= 12.0);

        assert!(contrast_ratio(light.fg, light.bg) >= 12.0);
        assert!(contrast_ratio(light.muted_fg, light.card) >= 4.5);
        assert!(contrast_ratio(light.primary_fg, light.primary_bg) >= 12.0);
    }

    #[test]
    fn cyrillic_system_font_registers_into_egui_context() {
        let (sans, _) = load_system_font_bytes();
        assert!(
            sans.is_some_and(|b| b.len() > 1024),
            "expected a readable Cyrillic-capable system sans font"
        );

        let ctx = egui::Context::default();
        let palette = apply_theme(&ctx, ThemeMode::Dark);
        assert_eq!(palette, Palette::dark());
        assert!(ctx.global_style().visuals.dark_mode);

        let light_palette = apply_theme(&ctx, ThemeMode::Light);
        assert_eq!(light_palette, Palette::light());
        assert!(!ctx.global_style().visuals.dark_mode);
    }

    #[test]
    fn cjk_font_resolver_prefers_simplified_chinese_face_on_noto_ttc() {
        if let Some((path, index)) = resolve_cjk_sans_path() {
            assert!(path.is_file(), "resolved CJK font path must exist");
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name == "NotoSansCJK-Regular.ttc")
            {
                assert_eq!(
                    index, 2,
                    "NotoSansCJK-Regular.ttc must select face index 2 (Noto Sans CJK SC)"
                );
            }
        }
    }

    #[test]
    fn cjk_font_resolver_rejects_non_cjk_fc_match_and_falls_back_cleanly() {
        struct TempFileGuard(PathBuf);
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let unique = format!(
            "voxlink-cjk-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let latin_file = TempFileGuard(std::env::temp_dir().join(format!("{unique}-latin.ttf")));
        let zh_file = TempFileGuard(std::env::temp_dir().join(format!("{unique}-zh.ttc")));
        let fallback_file =
            TempFileGuard(std::env::temp_dir().join(format!("{unique}-fallback.ttc")));
        std::fs::write(&latin_file.0, b"fake-latin").expect("write temp latin file");
        std::fs::write(&zh_file.0, b"fake-zh").expect("write temp zh file");
        std::fs::write(&fallback_file.0, b"fake-fallback").expect("write temp fallback file");

        let latin_str = latin_file.0.to_string_lossy().into_owned();
        let zh_str = zh_file.0.to_string_lossy().into_owned();
        let fallback_str = fallback_file.0.to_string_lossy().into_owned();

        // (a) Non-CJK family returned for "Noto Sans CJK SC" must be rejected and fall through to "sans:lang=zh-cn".
        let mut queried = Vec::new();
        let resolved = resolve_cjk_sans_path_with(
            |_fmt, pattern| {
                queried.push(pattern.to_string());
                match pattern {
                    "Noto Sans CJK SC" => Some(format!("{latin_str}\n0\nAdwaita Sans")),
                    "sans:lang=zh-cn" => Some(format!("{zh_str}\n2")),
                    _ => None,
                }
            },
            &[("/nonexistent/NotoSansCJK-Regular.ttc", 2)],
        );
        assert_eq!(resolved, Some((zh_file.0.clone(), 2)));
        assert_eq!(queried, vec!["Noto Sans CJK SC", "sans:lang=zh-cn"]);

        // (b) Explicit Noto Sans CJK SC match is accepted immediately without querying sans:lang=zh-cn.
        let mut queried_sc = Vec::new();
        let resolved_sc = resolve_cjk_sans_path_with(
            |_fmt, pattern| {
                queried_sc.push(pattern.to_string());
                match pattern {
                    "Noto Sans CJK SC" => Some(format!("{zh_str}\n2\nNoto Sans CJK SC")),
                    _ => None,
                }
            },
            &[],
        );
        assert_eq!(resolved_sc, Some((zh_file.0.clone(), 2)));
        assert_eq!(queried_sc, vec!["Noto Sans CJK SC"]);

        // (c) When fc-match returns None for both queries, fall back to the first existing entry.
        let resolved_fb = resolve_cjk_sans_path_with(
            |_fmt, _pattern| None,
            &[
                ("/nonexistent/NotoSansCJK-Regular.ttc", 2),
                (fallback_str.as_str(), 2),
            ],
        );
        assert_eq!(resolved_fb, Some((fallback_file.0.clone(), 2)));

        // (d) When fc-match fails and no fallback files exist, return None cleanly.
        let resolved_none = resolve_cjk_sans_path_with(
            |_fmt, _pattern| None,
            &[("/nonexistent/NotoSansCJK-Regular.ttc", 2)],
        );
        assert_eq!(resolved_none, None);
    }
}

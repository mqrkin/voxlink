use std::hash::Hash;

use egui::{
    Align, Color32, CornerRadius, Frame, InnerResponse, Layout, Margin, Painter, Pos2, Rect,
    Response, RichText, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2,
};
use qrcode::{Color as QrColor, QrCode};

use crate::error::VoxError;
use crate::gui::motion;
use crate::gui::theme::Palette;

const MAX_QR_PAYLOAD_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Mic,
    Phone,
    GitBranch,
    History,
    Settings,
    Sun,
    Moon,
    Copy,
    Trash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Success,
    Danger,
    Warning,
}

pub fn shadcn_card<R>(
    ui: &mut Ui,
    palette: &Palette,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
        .show(ui, add_contents)
}

pub fn status_badge(ui: &mut Ui, palette: &Palette, text: &str, tone: BadgeTone) {
    let fg = match tone {
        BadgeTone::Neutral => palette.muted_fg,
        BadgeTone::Success => palette.emerald,
        BadgeTone::Danger => palette.rose,
        BadgeTone::Warning => palette.amber,
    };

    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(12.0), fg);
    let height = galley.size().y.max(18.0);
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x, height), Sense::hover());
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
}

/// Compact inline save-state text rendered next to the Save button with smooth fade/slide
/// and an optional animated checkmark stroke.
pub fn inline_save_status(
    ui: &mut Ui,
    palette: &Palette,
    text: &str,
    tone: BadgeTone,
    alpha: f32,
    slide_x: f32,
    check_progress: Option<f32>,
) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let base_fg = match tone {
        BadgeTone::Neutral => palette.muted_fg,
        BadgeTone::Success => palette.emerald,
        BadgeTone::Danger => palette.rose,
        BadgeTone::Warning => palette.amber,
    };
    let fg = motion::with_alpha_factor(base_fg, a);
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(12.0), fg);
    let check_w = if check_progress.is_some() { 15.0 } else { 0.0 };
    let height = galley.size().y.max(18.0);
    let (rect, _) = ui.allocate_exact_size(vec2(check_w + galley.size().x, height), Sense::hover());

    if let Some(p) = check_progress {
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + 5.5 + slide_x, rect.center().y),
            vec2(11.0, 11.0),
        );
        motion::paint_animated_check(ui.painter(), icon_rect, p, fg);
    }

    ui.painter().galley(
        pos2(
            rect.left() + check_w + slide_x,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
}

pub fn chip(ui: &mut Ui, palette: &Palette, text: &str) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::monospace(11.5), palette.fg);
    let height = (galley.size().y + 8.0).max(22.0);
    let width = galley.size().x + 16.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());

    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        palette.muted_bg,
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(rect.left() + 8.0, rect.center().y - galley.size().y * 0.5),
        galley,
        palette.fg,
    );
}

struct ButtonStyle {
    height: f32,
    pad_x: f32,
    base_fill: Color32,
    hover_fill: Color32,
    base_border: Color32,
    hover_border: Color32,
    fg: Color32,
}

fn animated_text_button(ui: &mut Ui, label: &str, style: ButtonStyle) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(13.0),
        style.fg,
    );
    let width = (galley.size().x + style.pad_x * 2.0).max(32.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, style.height), Sense::click());

    let ctx = ui.ctx();
    let id = resp.id;
    let hov = motion::animate_bool_eased(ctx, id.with("hov"), resp.hovered(), 0.11);
    let prs =
        motion::animate_bool_eased(ctx, id.with("prs"), resp.is_pointer_button_down_on(), 0.07);

    let fill = motion::lerp_color(style.base_fill, style.hover_fill, hov);
    let border = motion::lerp_color(style.base_border, style.hover_border, hov);
    let draw_rect = rect.shrink(prs * 0.75);

    ui.painter().rect(
        draw_rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            draw_rect.center().x - galley.size().x * 0.5,
            draw_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        style.fg,
    );
    resp
}

pub fn primary_button(ui: &mut Ui, palette: &Palette, label: &str) -> Response {
    let hover_fill = motion::lerp_color(palette.primary_bg, palette.muted_fg, 0.16);
    animated_text_button(
        ui,
        label,
        ButtonStyle {
            height: 32.0,
            pad_x: 12.0,
            base_fill: palette.primary_bg,
            hover_fill,
            base_border: palette.primary_bg,
            hover_border: hover_fill,
            fg: palette.primary_fg,
        },
    )
}

pub fn outline_button(ui: &mut Ui, palette: &Palette, label: &str) -> Response {
    animated_text_button(
        ui,
        label,
        ButtonStyle {
            height: 32.0,
            pad_x: 11.0,
            base_fill: palette.card,
            hover_fill: palette.hover_bg,
            base_border: palette.border,
            hover_border: palette.muted_fg,
            fg: palette.fg,
        },
    )
}

/// Smoothly animated selectable chip/option button (`outline` <-> `primary` over 160ms ease-out).
pub fn option_button(
    ui: &mut Ui,
    palette: &Palette,
    id_salt: impl Hash + std::fmt::Debug,
    label: &str,
    selected: bool,
) -> Response {
    let id = ui.make_persistent_id(("opt_btn", id_salt));
    let ctx = ui.ctx().clone();
    let sel = motion::animate_bool_eased(&ctx, id.with("sel"), selected, 0.16);
    let fg = motion::lerp_color(palette.fg, palette.primary_fg, sel);

    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(13.0), fg);
    let width = (galley.size().x + 22.0).max(32.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click());

    let hov = motion::animate_bool_eased(&ctx, id.with("hov"), resp.hovered(), 0.11);
    let prs =
        motion::animate_bool_eased(&ctx, id.with("prs"), resp.is_pointer_button_down_on(), 0.07);

    let unselected_fill = motion::lerp_color(palette.card, palette.hover_bg, hov);
    let selected_fill = motion::lerp_color(palette.primary_bg, palette.muted_fg, hov * 0.14);
    let fill = motion::lerp_color(unselected_fill, selected_fill, sel);

    let unselected_border = motion::lerp_color(palette.border, palette.muted_fg, hov);
    let border = motion::lerp_color(unselected_border, selected_fill, sel);
    let draw_rect = rect.shrink(prs * 0.75);

    ui.painter().rect(
        draw_rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            draw_rect.center().x - galley.size().x * 0.5,
            draw_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp
}

pub fn ghost_button(ui: &mut Ui, palette: &Palette, label: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(12.5),
        palette.muted_fg,
    );
    let width = (galley.size().x + 14.0).max(24.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    let hov = motion::animate_bool_eased(ui.ctx(), resp.id.with("hov"), resp.hovered(), 0.11);
    let fill = motion::lerp_color(Color32::TRANSPARENT, palette.hover_bg, hov);
    let fg = motion::lerp_color(palette.muted_fg, palette.fg, hov);
    if hov > 0.01 {
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    }
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(12.5), fg);
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp
}

pub fn destructive_button(ui: &mut Ui, palette: &Palette, label: &str) -> Response {
    let hover_fill = motion::lerp_color(palette.rose, Color32::BLACK, 0.14);
    animated_text_button(
        ui,
        label,
        ButtonStyle {
            height: 32.0,
            pad_x: 12.0,
            base_fill: palette.rose,
            hover_fill,
            base_border: palette.rose,
            hover_border: hover_fill,
            fg: Color32::WHITE,
        },
    )
}

pub fn icon_outline_button(
    ui: &mut Ui,
    palette: &Palette,
    icon: IconKind,
    label: &str,
) -> Response {
    let desired_h = 30.0;
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(12.5),
        palette.fg,
    );
    let width = if label.is_empty() {
        32.0
    } else {
        10.0 + 14.0 + 6.0 + galley.size().x + 12.0
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, desired_h), Sense::click());
    let id = resp.id;
    let hov = motion::animate_bool_eased(ui.ctx(), id.with("hov"), resp.hovered(), 0.11);
    let prs = motion::animate_bool_eased(
        ui.ctx(),
        id.with("prs"),
        resp.is_pointer_button_down_on(),
        0.07,
    );

    let fill = motion::lerp_color(palette.card, palette.hover_bg, hov);
    let stroke_color = motion::lerp_color(palette.border, palette.muted_fg, hov);
    let draw_rect = rect.shrink(prs * 0.75);

    ui.painter().rect(
        draw_rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0, stroke_color),
        StrokeKind::Inside,
    );

    let icon_rect = if label.is_empty() {
        Rect::from_center_size(draw_rect.center(), vec2(14.0, 14.0))
    } else {
        Rect::from_center_size(
            pos2(draw_rect.left() + 17.0, draw_rect.center().y),
            vec2(14.0, 14.0),
        )
    };
    paint_icon(ui.painter(), icon_rect, icon, palette.fg);

    if !label.is_empty() {
        let text_pos = pos2(
            icon_rect.right() + 6.0,
            draw_rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, palette.fg);
    }
    resp
}

pub fn sidebar_nav_item(
    ui: &mut Ui,
    palette: &Palette,
    icon: IconKind,
    label: &str,
    active: bool,
) -> (Response, Rect) {
    let width = ui.available_width().max(120.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());

    let ctx = ui.ctx();
    let hov = motion::animate_bool_eased(ctx, resp.id.with("hov"), resp.hovered() && !active, 0.12);
    let act = motion::animate_bool_eased(ctx, resp.id.with("act"), active, 0.16);

    if hov > 0.01 {
        let hover_fill = Palette::tint(
            palette.muted_bg,
            (if palette.is_dark { 160.0 } else { 200.0 } * hov).round() as u8,
        );
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), hover_fill);
    }

    let emphasis = act.max(hov * 0.85);
    let fg = motion::lerp_color(palette.muted_fg, palette.fg, emphasis);

    let icon_rect =
        Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(15.0, 15.0));
    paint_icon(ui.painter(), icon_rect, icon, fg);

    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(13.5), fg);
    ui.painter().galley(
        pos2(
            icon_rect.right() + 10.0,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );

    (resp, rect)
}

/// Paints a smoothly gliding active sidebar highlight into a pre-allocated background painter slot.
pub fn paint_gliding_sidebar_indicator(
    ui: &Ui,
    palette: &Palette,
    slot: egui::layers::ShapeIdx,
    target_rect: Rect,
) {
    let y = ui.ctx().animate_value_with_time(
        egui::Id::NULL.with("voxlink_sidebar_indicator_y"),
        target_rect.top(),
        0.18,
    );
    let glide_rect = Rect::from_min_size(pos2(target_rect.left(), y), target_rect.size());
    let bg_shape = Shape::rect_filled(glide_rect, CornerRadius::same(6), palette.muted_bg);
    let border_shape = Shape::rect_stroke(
        glide_rect,
        CornerRadius::same(6),
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );
    let accent_bar = Rect::from_min_size(
        pos2(glide_rect.left() + 2.0, glide_rect.top() + 8.0),
        vec2(2.5, (glide_rect.height() - 16.0).max(6.0)),
    );
    let accent_shape = Shape::rect_filled(accent_bar, CornerRadius::same(2), palette.primary_bg);
    ui.painter()
        .set(slot, Shape::Vec(vec![bg_shape, border_shape, accent_shape]));
}

pub fn animated_progress_bar(
    ui: &mut Ui,
    palette: &Palette,
    id_salt: impl Hash + std::fmt::Debug,
    fraction: f32,
    fill_color: Color32,
) {
    let target = fraction.clamp(0.0, 1.0);
    let smooth = ui
        .ctx()
        .animate_value_with_time(ui.make_persistent_id(("prog", id_salt)), target, 0.18)
        .clamp(0.0, 1.0);
    let width = ui.available_width().max(32.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 8.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), palette.hover_bg);
    if smooth > 0.005 {
        let fill_rect = Rect::from_min_size(rect.min, vec2(rect.width() * smooth, rect.height()));
        ui.painter()
            .rect_filled(fill_rect, CornerRadius::same(4), fill_color);
    }
}

pub fn waveform_meter(
    ui: &mut Ui,
    palette: &Palette,
    samples: &[f32],
    bar_count: usize,
    height: f32,
    active: bool,
) {
    let bars = bar_count.max(4);
    let width = ui.available_width().max(64.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter();

    painter.rect(
        rect,
        CornerRadius::same(6),
        palette.muted_bg,
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );

    let inner = rect.shrink2(vec2(10.0, 8.0));
    if inner.width() <= 4.0 || inner.height() <= 4.0 {
        return;
    }

    let center_y = inner.center().y;
    painter.line_segment(
        [pos2(inner.left(), center_y), pos2(inner.right(), center_y)],
        Stroke::new(1.0, Palette::tint(palette.border, 150)),
    );

    let step = inner.width() / bars as f32;
    let bar_w = (step * 0.56).clamp(2.0, 8.0);
    let radius = CornerRadius::same((bar_w * 0.5).clamp(1.0, 4.0) as u8);

    let wave_id = ui.make_persistent_id(("voxlink_wave_smooth", bars));
    let mut smoothed: Vec<f32> = ui
        .ctx()
        .data(|d| d.get_temp::<Vec<f32>>(wave_id))
        .filter(|v| v.len() == bars)
        .unwrap_or_else(|| {
            (0..bars)
                .map(|i| sample_at(samples, i, bars).clamp(0.0, 1.0))
                .collect()
        });
    let mut needs_repaint = false;
    for (i, cur) in smoothed.iter_mut().enumerate() {
        let target = sample_at(samples, i, bars).clamp(0.0, 1.0);
        let diff = (target - *cur).abs();
        if diff > 0.005 {
            let rate = if target > *cur { 0.42 } else { 0.22 };
            *cur = motion::lerp_f32(*cur, target, rate);
            needs_repaint = true;
        } else {
            *cur = target;
        }
    }
    ui.ctx()
        .data_mut(|d| d.insert_temp(wave_id, smoothed.clone()));
    if active || needs_repaint {
        ui.ctx().request_repaint();
    }

    for (i, &level) in smoothed.iter().enumerate() {
        let scaled = if active {
            (0.08 + level.powf(0.75) * 0.92).clamp(0.08, 1.0)
        } else {
            (0.06 + level * 0.25).clamp(0.06, 0.35)
        };
        let bar_h = (inner.height() * scaled).max(3.0);
        let cx = inner.left() + step * (i as f32 + 0.5);
        let bar_rect = Rect::from_center_size(pos2(cx, center_y), vec2(bar_w, bar_h));

        let color = if !active {
            palette.border
        } else if level > 0.88 {
            palette.rose
        } else if level > 0.68 {
            palette.amber
        } else {
            palette.emerald
        };

        painter.rect_filled(bar_rect, radius, color);
    }
}

fn sample_at(samples: &[f32], index: usize, bars: usize) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    if samples.len() == bars {
        return samples[index];
    }
    let mapped = index * samples.len() / bars;
    samples[mapped.min(samples.len() - 1)]
}

pub fn encode_qr_matrix(payload: &str) -> Result<(usize, Vec<bool>), VoxError> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err(VoxError::Config("QR payload must not be empty".to_string()));
    }
    if trimmed.len() > MAX_QR_PAYLOAD_BYTES {
        return Err(VoxError::Config(format!(
            "QR payload exceeds maximum length ({MAX_QR_PAYLOAD_BYTES} bytes)"
        )));
    }

    let code = QrCode::new(trimmed.as_bytes())
        .map_err(|err| VoxError::Config(format!("failed to encode QR code: {err}")))?;
    let width = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| c == QrColor::Dark)
        .collect();
    Ok((width, modules))
}

pub fn paint_qr_code(ui: &mut Ui, payload: &str, size: f32) -> Result<(), VoxError> {
    let (width, modules) = encode_qr_matrix(payload)?;
    let quiet_zone = 4usize;
    let total_modules = width + quiet_zone * 2;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter();

    painter.rect(
        rect,
        CornerRadius::same(8),
        Color32::WHITE,
        Stroke::new(1.0, Color32::from_rgb(0xE4, 0xE4, 0xE7)),
        StrokeKind::Inside,
    );

    let cell = rect.width() / total_modules as f32;
    let ink = Color32::from_rgb(0x09, 0x09, 0x0B);

    for row in 0..width {
        for col in 0..width {
            if !modules[row * width + col] {
                continue;
            }
            let x0 = (rect.left() + (col + quiet_zone) as f32 * cell).floor();
            let y0 = (rect.top() + (row + quiet_zone) as f32 * cell).floor();
            let x1 = (rect.left() + (col + quiet_zone + 1) as f32 * cell).ceil();
            let y1 = (rect.top() + (row + quiet_zone + 1) as f32 * cell).ceil();
            painter.rect_filled(
                Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)),
                CornerRadius::ZERO,
                ink,
            );
        }
    }
    Ok(())
}

pub fn paint_icon(painter: &Painter, rect: Rect, kind: IconKind, color: Color32) {
    let s = Stroke::new(1.5, color);
    let c = rect.center();
    let w = rect.width();
    let h = rect.height();

    match kind {
        IconKind::Mic => {
            let capsule =
                Rect::from_center_size(pos2(c.x, c.y - h * 0.14), vec2(w * 0.36, h * 0.50));
            painter.rect_stroke(
                capsule,
                CornerRadius::same((w * 0.18).max(2.0) as u8),
                s,
                StrokeKind::Middle,
            );
            let arc_y = c.y + h * 0.06;
            let r = w * 0.30;
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let t = std::f32::consts::PI * (i as f32 / 8.0);
                    pos2(c.x - t.cos() * r, arc_y + t.sin() * r * 0.85)
                })
                .collect();
            painter.line(pts, s);
            painter.line_segment(
                [
                    pos2(c.x, arc_y + r * 0.85),
                    pos2(c.x, rect.bottom() - h * 0.08),
                ],
                s,
            );
            painter.line_segment(
                [
                    pos2(c.x - w * 0.20, rect.bottom() - h * 0.08),
                    pos2(c.x + w * 0.20, rect.bottom() - h * 0.08),
                ],
                s,
            );
        }
        IconKind::Phone => {
            let body = Rect::from_center_size(c, vec2(w * 0.58, h * 0.86));
            painter.rect_stroke(body, CornerRadius::same(2), s, StrokeKind::Middle);
            painter.line_segment(
                [
                    pos2(c.x - w * 0.10, body.bottom() - h * 0.14),
                    pos2(c.x + w * 0.10, body.bottom() - h * 0.14),
                ],
                s,
            );
        }
        IconKind::GitBranch => {
            let top_l = pos2(c.x - w * 0.22, c.y - h * 0.28);
            let bot_l = pos2(c.x - w * 0.22, c.y + h * 0.28);
            let top_r = pos2(c.x + w * 0.24, c.y - h * 0.22);
            let r = (w * 0.11).max(1.8);
            painter.circle_stroke(top_l, r, s);
            painter.circle_stroke(bot_l, r, s);
            painter.circle_stroke(top_r, r, s);
            painter.line_segment([pos2(top_l.x, top_l.y + r), pos2(bot_l.x, bot_l.y - r)], s);
            painter.line(
                vec![
                    pos2(top_r.x, top_r.y + r),
                    pos2(top_r.x, c.y + h * 0.06),
                    pos2(bot_l.x + r, bot_l.y - h * 0.04),
                ],
                s,
            );
        }
        IconKind::History => {
            let r = w * 0.38;
            painter.circle_stroke(c, r, s);
            painter.line_segment([c, pos2(c.x, c.y - r * 0.58)], s);
            painter.line_segment([c, pos2(c.x + r * 0.48, c.y + r * 0.20)], s);
        }
        IconKind::Settings => {
            let outer = w * 0.36;
            let inner = w * 0.16;
            painter.circle_stroke(c, outer * 0.78, s);
            painter.circle_stroke(c, inner, s);
            for i in 0..6 {
                let a = (i as f32) * std::f32::consts::TAU / 6.0;
                let p0 = pos2(c.x + a.cos() * outer * 0.78, c.y + a.sin() * outer * 0.78);
                let p1 = pos2(c.x + a.cos() * (outer + 1.4), c.y + a.sin() * (outer + 1.4));
                painter.line_segment([p0, p1], s);
            }
        }
        IconKind::Sun => {
            let r = w * 0.20;
            painter.circle_stroke(c, r, s);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::TAU / 8.0;
                let p0 = pos2(c.x + a.cos() * (r + 2.0), c.y + a.sin() * (r + 2.0));
                let p1 = pos2(c.x + a.cos() * (w * 0.44), c.y + a.sin() * (h * 0.44));
                painter.line_segment([p0, p1], s);
            }
        }
        IconKind::Moon => {
            let r = w * 0.36;
            let pts: Vec<Pos2> = (0..=10)
                .map(|i| {
                    let a = -0.35 * std::f32::consts::PI
                        + (i as f32 / 10.0) * 1.45 * std::f32::consts::PI;
                    pos2(c.x + a.cos() * r, c.y + a.sin() * r)
                })
                .collect();
            painter.line(pts, s);
            let inner_pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = 1.10 * std::f32::consts::PI
                        - (i as f32 / 8.0) * 1.10 * std::f32::consts::PI;
                    pos2(
                        c.x + w * 0.16 + a.cos() * r * 0.75,
                        c.y - h * 0.10 + a.sin() * r * 0.75,
                    )
                })
                .collect();
            painter.line(inner_pts, s);
        }
        IconKind::Copy => {
            let back = Rect::from_min_size(
                pos2(rect.left() + w * 0.14, rect.top() + h * 0.14),
                vec2(w * 0.50, h * 0.54),
            );
            let front = Rect::from_min_size(
                pos2(rect.left() + w * 0.34, rect.top() + h * 0.32),
                vec2(w * 0.52, h * 0.54),
            );
            painter.rect_stroke(back, CornerRadius::same(1), s, StrokeKind::Middle);
            painter.rect_stroke(front, CornerRadius::same(1), s, StrokeKind::Middle);
        }
        IconKind::Trash => {
            let top_y = rect.top() + h * 0.24;
            painter.line_segment(
                [
                    pos2(rect.left() + w * 0.16, top_y),
                    pos2(rect.right() - w * 0.16, top_y),
                ],
                s,
            );
            painter.line_segment(
                [
                    pos2(c.x - w * 0.14, rect.top() + h * 0.14),
                    pos2(c.x + w * 0.14, rect.top() + h * 0.14),
                ],
                s,
            );
            let bin = Rect::from_min_max(
                pos2(rect.left() + w * 0.24, top_y),
                pos2(rect.right() - w * 0.24, rect.bottom() - h * 0.12),
            );
            painter.rect_stroke(bin, CornerRadius::same(1), s, StrokeKind::Middle);
        }
    }
}

pub fn section_header(ui: &mut Ui, palette: &Palette, title: &str, subtitle: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.label(RichText::new(title).size(20.0).strong().color(palette.fg));
        ui.label(RichText::new(subtitle).size(12.5).color(palette.muted_fg));
    });
}

pub fn key_value_row(ui: &mut Ui, palette: &Palette, key: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).size(12.5).color(palette.muted_fg));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).size(12.5).strong().color(palette.fg));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_encoder_handles_valid_adb_payload() {
        let payload = "WIFI:T:ADB;S:voxlink-test;P:123456;;";
        let (width, modules) = encode_qr_matrix(payload).expect("valid payload must encode");
        assert!(width >= 21);
        assert_eq!(modules.len(), width * width);
        assert!(modules.iter().any(|&m| m));
        assert!(modules.iter().any(|&m| !m));
    }

    #[test]
    fn qr_encoder_rejects_empty_and_oversized_payloads() {
        assert!(encode_qr_matrix("").is_err());
        assert!(encode_qr_matrix("   ").is_err());
        let oversized = "A".repeat(MAX_QR_PAYLOAD_BYTES + 1);
        assert!(encode_qr_matrix(&oversized).is_err());
    }
}

//! Lightweight micro-interaction curves, color interpolation, and vector motion
//! primitives inspired by transitions.dev (fast 120-220ms ease-out curves,
//! zero idle repaint cost).

use std::time::Instant;

use egui::{Color32, Painter, Rect, Stroke, pos2};

/// Fast ease-out cubic (`cubic-bezier(0.33, 1, 0.68, 1)`).
pub fn ease_out_cubic(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

/// Snappier ease-out quint (`cubic-bezier(0.22, 1, 0.36, 1)`) for tab reveals and slides.
pub fn ease_out_quint(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(5)
}

pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    a + (b - a) * x
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let x = t.clamp(0.0, 1.0);
    if x <= 0.0 {
        return a;
    }
    if x >= 1.0 {
        return b;
    }
    let ch = |c0: u8, c1: u8| -> u8 {
        (f32::from(c0) + (f32::from(c1) - f32::from(c0)) * x)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        ch(a.r(), b.r()),
        ch(a.g(), b.g()),
        ch(a.b(), b.b()),
        ch(a.a(), b.a()),
    )
}

pub fn with_alpha_factor(color: Color32, factor: f32) -> Color32 {
    let f = factor.clamp(0.0, 1.0);
    let a = (f32::from(color.a()) * f).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Advances a timed one-shot animation in `[0.0, 1.0]` and requests repaint only while active.
pub fn progress_since(ctx: &egui::Context, started_at: Instant, duration_secs: f32) -> f32 {
    if duration_secs <= 0.0 {
        return 1.0;
    }
    let raw = (started_at.elapsed().as_secs_f32() / duration_secs).clamp(0.0, 1.0);
    if raw < 1.0 {
        ctx.request_repaint();
    }
    raw
}

/// Smoothly animates a boolean in `[0.0, 1.0]` over `duration_secs` with symmetric ease-out-cubic.
pub fn animate_bool_eased(
    ctx: &egui::Context,
    id: egui::Id,
    value: bool,
    duration_secs: f32,
) -> f32 {
    let raw = ctx.animate_bool_with_time(id, value, duration_secs);
    if value {
        ease_out_cubic(raw)
    } else {
        1.0 - ease_out_cubic(1.0 - raw)
    }
}

/// Paints a crisp 2-segment vector checkmark drawn progressively as `progress` moves `0.0..=1.0`.
pub fn paint_animated_check(painter: &Painter, rect: Rect, progress: f32, color: Color32) {
    let p = progress.clamp(0.0, 1.0);
    if p <= 0.01 {
        return;
    }
    let w = rect.width();
    let h = rect.height();
    let p0 = pos2(rect.left() + w * 0.14, rect.top() + h * 0.54);
    let p1 = pos2(rect.left() + w * 0.40, rect.top() + h * 0.78);
    let p2 = pos2(rect.left() + w * 0.86, rect.top() + h * 0.24);
    let stroke = Stroke::new(1.6, color);

    let split = 0.40;
    if p <= split {
        let t = p / split;
        let cur = pos2(lerp_f32(p0.x, p1.x, t), lerp_f32(p0.y, p1.y, t));
        painter.line_segment([p0, cur], stroke);
    } else {
        let t = (p - split) / (1.0 - split);
        let cur = pos2(lerp_f32(p1.x, p2.x, t), lerp_f32(p1.y, p2.y, t));
        painter.line(vec![p0, p1, cur], stroke);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_curves_are_bounded_and_monotonic() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_quint(0.0), 0.0);
        assert_eq!(ease_out_quint(1.0), 1.0);
        assert!(ease_out_quint(0.25) > ease_out_cubic(0.25));
        assert!(ease_out_cubic(0.5) > 0.5);
    }

    #[test]
    fn color_lerp_hits_exact_endpoints_and_midpoint() {
        let black = Color32::from_rgb(0, 0, 0);
        let white = Color32::from_rgb(200, 100, 50);
        assert_eq!(lerp_color(black, white, 0.0), black);
        assert_eq!(lerp_color(black, white, 1.0), white);
        assert_eq!(
            lerp_color(black, white, 0.5),
            Color32::from_rgb(100, 50, 25)
        );
    }
}

// Ported from the author's own panels for VIctory and Darner (their `hud.rs`): the palette.
//! What a painted panel is drawn from: the figures of the moment ([`Snapshot`]) and the palette.

/// The figures a painted panel is drawn from, taken every half second.
#[derive(Clone)]
pub(super) struct Snapshot {
    /// The title's frame rate, its frame time and the 1 % low's rate.
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    /// Frame generation: frames shown for each of the title's (0: off), and whether it is AMD's.
    pub(super) generation: (u32, bool),
    /// The frames a second the screen shows (generated ones included).
    pub(super) screen_fps: f64,
    /// Whether any frame counts yet (until then the figures show "--").
    pub(super) counted: bool,
    /// GPU busy share (%) from the last second, if known.
    pub(super) gpu_busy: Option<f32>,
    pub(super) height: u32,
}

/// Extended telemetry figures for the compact top-right 2nd F9 card, gathered
/// on the background `larp-perf-panel` thread so the frame thread pays zero cost.
#[derive(Clone)]
pub(super) struct MediumSnapshot {
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) generation: (u32, bool),
    pub(super) screen_fps: f64,
    /// `[1% low ms, 0.1% low ms, longest ms]` over the last 60 s, once >=100 frames.
    pub(super) lows_ms: Option<[f32; 3]>,
    /// Last ~90 title frame times in milliseconds (oldest first) for the sparkline.
    pub(super) history: Vec<f32>,
    pub(super) gpu_name: String,
    pub(super) gpu_busy: Option<f32>,
    pub(super) copied_mb: Option<f32>,
    pub(super) cpu_name: String,
    /// Process (game) CPU utilization % (`0..=100`).
    pub(super) cpu_proc_pct: Option<f32>,
    /// System-wide PC CPU utilization % (`0..=100`).
    pub(super) cpu_sys_pct: Option<f32>,
    pub(super) vram_used_gb: f64,
    pub(super) vram_budget_gb: f64,
    pub(super) shared_used_gb: f64,
    pub(super) shared_budget_gb: f64,
    /// Stacked pool fractions (`0..=1` of bar scale) + RGB color.
    pub(super) vram_pools: Vec<(f32, [u8; 3])>,
    /// Top 4 named VRAM pools `(label, gb, color)` for the compact 2x2 breakdown.
    pub(super) vram_top: Vec<(&'static str, f64, [u8; 3])>,
    pub(super) vram_budget_mark: f32,
    pub(super) ram_gb: f64,
    pub(super) pipelines_total: u64,
    pub(super) pipelines_waiting: u64,
    pub(super) height: u32,
}

use super::canvas::{Canvas, Face};
use super::progress::{BORDER, CARD_BOT, CARD_TOP, PEACH, PINK, TRACK_BG, WHITE};

// Shared Studio Obsidian-Plum F9 accent tokens (complementing `progress.rs`).
pub(super) const GRAPH_BG: [u8; 3] = [10, 6, 15];
pub(super) const TILE_BG: [u8; 3] = [20, 10, 28];
pub(super) const MINT: [u8; 3] = [138, 236, 184];
#[allow(dead_code)]
pub(super) const MINT_HI: [u8; 3] = [182, 248, 214];
#[allow(dead_code)]
pub(super) const AMBER: [u8; 3] = [255, 198, 108];
pub(super) const BAR_NORMAL: [u8; 3] = [226, 214, 238];

pub(super) fn panel_bg_alpha() -> f32 {
    (0.80 + 0.16 * super::super::panels::opacity()).clamp(0.74, 0.96)
}

pub(super) fn draw_card_shell(
    c: &mut Canvas,
    fw: f32,
    fh: f32,
    radius: f32,
    one: f32,
    accent_h: f32,
    bg_alpha: f32,
) {
    c.fill_rounded_rect_grad_y(0.0, 0.0, fw, fh, radius, CARD_TOP, CARD_BOT, bg_alpha);
    c.stroke_rounded_rect(0.0, 0.0, fw, fh, radius, one, BORDER, 0.16);
    c.fill_top_accent_clipped(0.0, 0.0, fw, fh, radius, accent_h, PINK, PEACH, 0.98);
}

pub(super) fn draw_vsep(c: &mut Canvas, x: f32, mid_y: f32, h: f32, w: f32, alpha: f32) {
    c.fill_rect(x, mid_y - h * 0.5, x + w, mid_y + h * 0.5, BORDER, alpha);
}

pub(super) fn measure_badge(face: Face, size: f32, weight: i32, pad_x: f32, text: &str) -> f32 {
    let (_, ink_w, total_w) = Canvas::measure_ink(face, size, weight, text);
    let visible_w = if ink_w > 0.0 { ink_w } else { total_w };
    visible_w + pad_x * 2.0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_badge(
    c: &mut Canvas,
    x: f32,
    mid_y: f32,
    h: f32,
    pad_x: f32,
    r: f32,
    stroke_w: f32,
    bg: [u8; 3],
    bg_a: f32,
    border: [u8; 3],
    border_a: f32,
    face: Face,
    size: f32,
    weight: i32,
    fg: [u8; 3],
    fg_a: f32,
    text: &str,
) -> f32 {
    let (min_x, ink_w, total_w) = Canvas::measure_ink(face, size, weight, text);
    let visible_w = if ink_w > 0.0 { ink_w } else { total_w };
    let pill_w = visible_w + pad_x * 2.0;
    let y0 = mid_y - h * 0.5;
    c.fill_rounded_rect(x, y0, x + pill_w, y0 + h, r, bg, bg_a);
    c.stroke_rounded_rect(x, y0, x + pill_w, y0 + h, r, stroke_w, border, border_a);
    c.text_clean(x + pad_x - min_x, mid_y, face, size, weight, fg, fg_a, text);
    pill_w
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_text_ink(
    c: &mut Canvas,
    x: f32,
    mid_y: f32,
    face: Face,
    size: f32,
    weight: i32,
    color: [u8; 3],
    alpha: f32,
    text: &str,
) -> f32 {
    let (min_x, ink_w, total_w) = Canvas::measure_ink(face, size, weight, text);
    let visible_w = if ink_w > 0.0 { ink_w } else { total_w };
    c.text_clean(x - min_x, mid_y, face, size, weight, color, alpha, text);
    visible_w
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_text_right(
    c: &mut Canvas,
    right_x: f32,
    mid_y: f32,
    face: Face,
    size: f32,
    weight: i32,
    color: [u8; 3],
    alpha: f32,
    text: &str,
) -> f32 {
    let (min_x, ink_w, total_w) = Canvas::measure_ink(face, size, weight, text);
    let visible_w = if ink_w > 0.0 { ink_w } else { total_w };
    c.text_clean(right_x - visible_w - min_x, mid_y, face, size, weight, color, alpha, text);
    visible_w
}

pub(super) fn draw_capsule_track(c: &mut Canvas, x0: f32, y0: f32, x1: f32, y1: f32, one: f32) {
    let r = ((y1 - y0) * 0.5).max(1.0);
    c.fill_rounded_rect(x0, y0, x1, y1, r, TRACK_BG, 0.96);
    c.stroke_rounded_rect(x0, y0, x1, y1, r, one, BORDER, 0.12);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_capsule_fill_tip(
    c: &mut Canvas,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    one: f32,
    frac: f32,
    left: [u8; 3],
    right: [u8; 3],
    alpha: f32,
) {
    let fx0 = x0 + one;
    let fy0 = y0 + one;
    let ix1 = x1 - one;
    let fy1 = y1 - one;
    if ix1 <= fx0 || fy1 <= fy0 {
        return;
    }
    let fill_w = (ix1 - fx0) * frac.clamp(0.0, 1.0);
    if fill_w < 1.0 {
        return;
    }
    let fx1 = (fx0 + fill_w).min(ix1);
    let inner_r = ((fy1 - fy0) * 0.5).max(1.0);
    c.fill_rect_grad_x_clipped(fx0, fy0, fx1, fy1, fx0, fy0, ix1, fy1, inner_r, left, right, alpha);
    let tip_r = ((y1 - y0) * 0.34).max(1.4);
    if fill_w >= tip_r * 1.6 && ix1 - tip_r >= fx0 + tip_r {
        let tip_x = (fx1 - tip_r).clamp(fx0 + tip_r, ix1 - tip_r);
        c.disc(tip_x, (y0 + y1) * 0.5, tip_r, WHITE, 0.96);
    }
}

pub(super) fn truncate_to_width(face: Face, size: f32, weight: i32, text: &str, max_w: f32) -> String {
    if max_w <= 0.0 || text.is_empty() {
        return String::new();
    }
    if Canvas::measure(face, size, weight, text).0 <= max_w {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    for len in (1..chars.len()).rev() {
        let mut candidate: String = chars[..len].iter().collect();
        candidate.push('…');
        if Canvas::measure(face, size, weight, &candidate).0 <= max_w {
            return candidate;
        }
    }
    "…".to_owned()
}

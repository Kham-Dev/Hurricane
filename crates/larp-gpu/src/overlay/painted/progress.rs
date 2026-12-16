//! Studio Obsidian-Plum startup shader pipeline progress card matching `F9` (`medium.rs`)
//! and `F10` (`look.rs`), with curved glass body, coral-pink accent cap, procedural swirl
//! emblem, tabular speed/elapsed/ETA telemetry, and SDF capsule progress bar.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use super::canvas::{Canvas, Face};

pub(super) const CARD_TOP: [u8; 3] = [26, 13, 34];
pub(super) const CARD_BOT: [u8; 3] = [14, 8, 20];
pub(super) const PILL_BG: [u8; 3] = [44, 22, 58];
pub(super) const BORDER: [u8; 3] = [255, 255, 255];
pub(super) const PINK: [u8; 3] = [253, 116, 175];
pub(super) const PEACH: [u8; 3] = [255, 178, 212];
pub(super) const WHITE: [u8; 3] = [252, 252, 255];
pub(super) const LILAC: [u8; 3] = [212, 184, 222];
pub(super) const DIM: [u8; 3] = [148, 126, 160];
pub(super) const TRACK_BG: [u8; 3] = [38, 22, 50];

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);

/// Telemetry snapshot passed from `pipeline::make`'s background progress thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Telemetry {
    pub loading_cache: bool,
    pub elapsed_secs: u64,
    pub rate_per_sec: Option<u32>,
    pub eta_secs: Option<u64>,
}

/// EMA-smoothed throughput and remaining-time estimator for the progress card.
#[derive(Debug, Default)]
pub(crate) struct RateTracker {
    started_at: Option<Instant>,
    last_at: Option<Instant>,
    last_made: u64,
    loading_cache: Option<bool>,
    ema_rate: Option<f64>,
}

impl RateTracker {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn sample_at(
        &mut self,
        made: u64,
        of: u64,
        loading_cache: bool,
        now: Instant,
    ) -> Telemetry {
        if self.started_at.is_none()
            || made < self.last_made
            || self.loading_cache != Some(loading_cache)
        {
            self.started_at = Some(now);
            self.last_at = Some(now);
            self.last_made = made;
            self.loading_cache = Some(loading_cache);
            self.ema_rate = None;
        } else if let Some(prev_at) = self.last_at {
            let dt = now.saturating_duration_since(prev_at).as_secs_f64();
            if dt >= 0.2 {
                let dm = made.saturating_sub(self.last_made) as f64;
                let inst_rate = dm / dt;
                match self.ema_rate {
                    None if dm > 0.0 => self.ema_rate = Some(inst_rate),
                    Some(prev_ema) => {
                        const ALPHA: f64 = 0.25;
                        self.ema_rate = Some(ALPHA * inst_rate + (1.0 - ALPHA) * prev_ema);
                    }
                    None => {}
                }
                self.last_at = Some(now);
                self.last_made = made;
            }
        }

        let elapsed_secs = self
            .started_at
            .map_or(0, |s| now.saturating_duration_since(s).as_secs());
        let active_rate = self.ema_rate.filter(|&r| elapsed_secs >= 3 && r >= 0.5);
        let rate_per_sec = active_rate.map(|r| r.round().min(f64::from(u32::MAX)) as u32);
        let eta_secs = active_rate
            .filter(|_| !loading_cache && made < of)
            .map(|r| ((of - made) as f64 / r).round().min(359_999.0) as u64);

        Telemetry {
            loading_cache,
            elapsed_secs,
            rate_per_sec,
            eta_secs,
        }
    }
}

/// Formats a count with ASCII comma grouping (e.g. `64208` -> `"64,208"`).
pub(super) fn format_grouped(mut n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let mut parts = Vec::new();
    while n >= 1000 {
        parts.push(format!("{:03}", n % 1000));
        n /= 1000;
    }
    parts.push(n.to_string());
    parts.reverse();
    parts.join(",")
}

/// Formats elapsed/remaining seconds as `MM:SS` (or `H:MM:SS` past one hour).
fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Splits a build tag like `"Hurricane-v89"` into `("HURRICANE", Some("v89"))`.
pub(super) fn parse_brand_version(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("dev") {
        return ("HURRICANE".to_owned(), None);
    }
    if let Some((base, ver)) = trimmed.split_once('-') {
        let base = base.trim();
        let ver = ver.trim();
        let brand = if base.is_empty() {
            "HURRICANE".to_owned()
        } else {
            base.to_ascii_uppercase()
        };
        let version = (!ver.is_empty() && !ver.eq_ignore_ascii_case("dev")).then(|| ver.to_owned());
        (brand, version)
    } else {
        (trimmed.to_ascii_uppercase(), None)
    }
}

pub(super) fn brand_and_version() -> (String, Option<String>) {
    parse_brand_version(crate::host::build_name())
}

/// Draws a procedural 5-petal Hurricane swirl emblem centered at `(cx, cy)`.
pub(super) fn draw_swirl_icon(c: &mut Canvas, cx: f32, cy: f32, r: f32) {
    c.disc(cx, cy, r * 1.05, PILL_BG, 0.92);
    for petal in 0..5 {
        let base_a = petal as f32 * std::f32::consts::TAU / 5.0 - 0.35;
        for step in 0..7 {
            let t = step as f32 / 6.0;
            let ang = base_a + t * 1.12;
            let rad = r * (0.22 + 0.72 * t);
            let px = cx + ang.cos() * rad;
            let py = cy + ang.sin() * rad;
            let dot_r = r * (0.25 - 0.14 * t).max(0.09);
            let col = [
                (f32::from(PEACH[0]) + (f32::from(PINK[0]) - f32::from(PEACH[0])) * t).round() as u8,
                (f32::from(PEACH[1]) + (f32::from(PINK[1]) - f32::from(PEACH[1])) * t).round() as u8,
                (f32::from(PEACH[2]) + (f32::from(PINK[2]) - f32::from(PEACH[2])) * t).round() as u8,
            ];
            c.disc(px, py, dot_r, col, 0.96);
        }
    }
    c.disc(cx, cy, r * 0.21, WHITE, 0.98);
}

/// Paints the Studio Obsidian-Plum pipeline progress card for an output `out_w` x `out_h`.
pub(crate) fn paint(
    title: &str,
    made: u64,
    of: u64,
    stats: Telemetry,
    out_w: u32,
    out_h: u32,
) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if out_w < 320 || out_h < 200 {
        return None;
    }
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: Hurricane obsidian-plum pipeline progress card active");
    }
    let k = (out_w as f32 / 1920.0).min(out_h as f32 / 1080.0).clamp(0.55, 2.25);
    let cjk = larp_core::i18n::language().starts_with("zh")
        || title.chars().any(|c| larp_core::i18n::char_width(c) > 1);
    let title_text = if cjk {
        title.to_owned()
    } else {
        title.to_uppercase()
    };
    let (brand, version) = brand_and_version();
    let count_text = format!("{} / {}", format_grouped(made), format_grouped(of));
    let speed_text = stats.rate_per_sec.map(|r| format!("  ·  {}/s", format_grouped(u64::from(r))));
    let elapsed_text = format!("ELAPSED {}", format_duration(stats.elapsed_secs));
    let eta_text = stats.eta_secs.map(|s| format!("  ·  ETA ~{}", format_duration(s)));
    let pct = if of == 0 {
        100u32
    } else {
        ((made.min(of) * 100) / of) as u32
    };
    let pct_text = format!("{pct}%");

    let head_face = if cjk { Face::Cjk } else { Face::Names };
    let brand_size = 18.0 * k;
    let ver_size = 12.5 * k;
    let title_size = 17.5 * k;
    let pct_size = 22.0 * k;
    let foot_size = 14.5 * k;

    let (brand_w, _) = Canvas::measure(Face::Names, brand_size, 700, &brand);
    let ver_w = version.as_deref().map_or(0.0, |v| {
        Canvas::measure(Face::Names, ver_size, 700, v).0 + 14.0 * k
    });
    let (title_w, _) = Canvas::measure(head_face, title_size, 600, &title_text);
    let (pct_w, _) = Canvas::measure(Face::Names, pct_size, 700, &pct_text);
    let (count_w, _) = Canvas::measure(Face::Ui, foot_size, 600, &count_text);
    let speed_w = speed_text
        .as_deref()
        .map_or(0.0, |s| Canvas::measure(Face::Ui, foot_size, 600, s).0);
    let (elapsed_w, _) = Canvas::measure(Face::Ui, foot_size, 600, &elapsed_text);
    let eta_w = eta_text
        .as_deref()
        .map_or(0.0, |s| Canvas::measure(Face::Ui, foot_size, 600, s).0);

    let pad_l = 22.0 * k;
    let pad_r = 22.0 * k;
    let icon_r = 9.5 * k;
    let icon_room = icon_r * 2.0 + 10.0 * k;
    let pill_gap = if version.is_some() { 8.0 * k } else { 0.0 };
    let sep_gap = 12.0 * k;
    let mid_gap = 34.0 * k;

    let top_row_w = icon_room + brand_w + pill_gap + ver_w + sep_gap * 2.0 + 1.5 * k + title_w + mid_gap + pct_w;
    let bot_row_w = count_w + speed_w + 32.0 * k + elapsed_w + eta_w;
    let min_w = 620.0 * k;
    let max_w = (out_w as f32 - 48.0 * k).max(320.0);
    let card_w = (pad_l + top_row_w.max(bot_row_w) + pad_r)
        .max(min_w)
        .min(max_w);
    let card_h = 98.0 * k;

    let w = card_w.ceil() as u32;
    let h = card_h.ceil() as u32;
    let mut c = Canvas::new(w, h);
    c.k = k;

    let (fw, fh) = (w as f32, h as f32);
    let one = (1.0 * k).max(1.0);
    let radius = (10.0 * k).clamp(4.0, 20.0);
    let accent_h = (3.0 * k).max(2.0);

    // Translucent obsidian-plum glass card with 3px coral-pink top accent cap.
    c.fill_rounded_rect_grad_y(0.0, 0.0, fw, fh, radius, CARD_TOP, CARD_BOT, 0.94);
    c.stroke_rounded_rect(0.0, 0.0, fw, fh, radius, one, BORDER, 0.16);
    c.fill_top_accent_clipped(0.0, 0.0, fw, fh, radius, accent_h, PINK, PEACH, 0.98);

    // Row 1: Swirl emblem + HURRICANE [v89] | PHASE ..................... 71%
    let row1_mid = 30.0 * k;
    let mut x = pad_l;
    draw_swirl_icon(&mut c, x + icon_r, row1_mid, icon_r);
    x += icon_room;
    let drawn_brand = c.text_clean(x, row1_mid, Face::Names, brand_size, 700, WHITE, 1.0, &brand);
    x += drawn_brand;

    if let Some(ref ver) = version {
        x += 8.0 * k;
        let (vw, _) = Canvas::measure(Face::Names, ver_size, 700, ver);
        let pill_w = vw + 14.0 * k;
        let pill_h = 19.0 * k;
        let py0 = row1_mid - pill_h * 0.5;
        let pr = (4.5 * k).max(2.0);
        c.fill_rounded_rect(x, py0, x + pill_w, py0 + pill_h, pr, PILL_BG, 0.96);
        c.stroke_rounded_rect(x, py0, x + pill_w, py0 + pill_h, pr, one, PINK, 0.48);
        c.text_clean(x + (pill_w - vw) * 0.5, row1_mid, Face::Names, ver_size, 700, PEACH, 0.98, ver);
        x += pill_w;
    }

    x += sep_gap;
    let sep_h = 14.0 * k;
    c.fill_rect(
        x,
        row1_mid - sep_h * 0.5,
        x + (1.2 * k).max(1.0),
        row1_mid + sep_h * 0.5,
        BORDER,
        0.24,
    );
    x += (1.2 * k).max(1.0) + sep_gap;

    let pct_x = fw - pad_r - pct_w;
    c.text_clean(pct_x, row1_mid, Face::Names, pct_size, 700, WHITE, 1.0, &pct_text);
    if x + title_w + 12.0 * k <= pct_x {
        c.text_clean(x, row1_mid, head_face, title_size, 600, LILAC, 0.98, &title_text);
    }

    // Row 2: Rounded capsule progress track + Coral-Pink -> Peach-Pink gradient fill.
    let bar_x0 = pad_l;
    let bar_x1 = fw - pad_r;
    let bar_y0 = 51.0 * k;
    let bar_h = (10.0 * k).max(6.0);
    let bar_y1 = bar_y0 + bar_h;
    let bar_r = bar_h * 0.5;
    c.fill_rounded_rect(bar_x0, bar_y0, bar_x1, bar_y1, bar_r, TRACK_BG, 0.96);
    c.stroke_rounded_rect(bar_x0, bar_y0, bar_x1, bar_y1, bar_r, one, BORDER, 0.12);

    let frac = if of == 0 {
        1.0f32
    } else {
        (made.min(of) as f32 / of as f32).clamp(0.0, 1.0)
    };
    let inner_w = (bar_x1 - bar_x0 - 2.0 * one).max(0.0);
    let fill_w = inner_w * frac;
    if fill_w >= 1.0 {
        let fx0 = bar_x0 + one;
        let fy0 = bar_y0 + one;
        let fy1 = bar_y1 - one;
        let fx1 = fx0 + fill_w;
        let inner_r = ((fy1 - fy0) * 0.5).max(1.0);
        c.fill_rounded_rect_grad_x(fx0, fy0, fx1, fy1, inner_r, PINK, PEACH, 0.98);
        let tip_r = (bar_h * 0.34).max(1.5);
        let tip_x = (fx1 - tip_r).clamp(fx0 + tip_r, (bar_x1 - one - tip_r).max(fx0 + tip_r));
        c.disc(tip_x, (bar_y0 + bar_y1) * 0.5, tip_r, WHITE, 0.96);
    }

    // Row 3: Telemetry footer (tabular Segoe UI semibold digits: counts, rate, elapsed, ETA).
    let row3_mid = 80.0 * k;
    let mut lx = pad_l;
    lx += c.text_clean(lx, row3_mid, Face::Ui, foot_size, 600, LILAC, 0.98, &count_text);
    let narrow = fw < 420.0 * k;
    if !narrow && let Some(ref sp) = speed_text {
        lx += c.text_clean(lx, row3_mid, Face::Ui, foot_size, 600, DIM, 0.95, sp);
    }

    let right_full_w = elapsed_w + if narrow { 0.0 } else { eta_w };
    let right_x_full = fw - pad_r - right_full_w;
    if right_x_full >= lx + 18.0 * k {
        let rx = c.text_clean(right_x_full, row3_mid, Face::Ui, foot_size, 600, DIM, 0.95, &elapsed_text);
        if !narrow && let Some(ref eta) = eta_text {
            c.text_clean(right_x_full + rx, row3_mid, Face::Ui, foot_size, 600, LILAC, 0.98, eta);
        }
    } else if fw - pad_r - elapsed_w >= lx + 14.0 * k {
        c.text_clean(fw - pad_r - elapsed_w, row3_mid, Face::Ui, foot_size, 600, DIM, 0.95, &elapsed_text);
    }

    Some((w, h, super::straight(&c.px)))
}

/// Builds an overlay [`crate::overlay::Painter`] for the startup pipeline progress card.
pub(crate) fn painter(
    title: String,
    made: u64,
    of: u64,
    stats: Telemetry,
) -> crate::overlay::Painter {
    Arc::new(move |w, h| paint(&title, made, of, stats, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn format_grouped_inserts_commas() {
        assert_eq!(format_grouped(0), "0");
        assert_eq!(format_grouped(999), "999");
        assert_eq!(format_grouped(1000), "1,000");
        assert_eq!(format_grouped(64208), "64,208");
        assert_eq!(format_grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn format_duration_handles_minutes_and_hours() {
        assert_eq!(format_duration(0), "00:00");
        assert_eq!(format_duration(9), "00:09");
        assert_eq!(format_duration(75), "01:15");
        assert_eq!(format_duration(3661), "1:01:01");
    }

    #[test]
    fn parse_brand_version_splits_tag_and_omits_dev() {
        assert_eq!(parse_brand_version("Hurricane-v89"), ("HURRICANE".into(), Some("v89".into())));
        assert_eq!(parse_brand_version("dev"), ("HURRICANE".into(), None));
        assert_eq!(parse_brand_version(""), ("HURRICANE".into(), None));
        assert_eq!(parse_brand_version("Hurricane"), ("HURRICANE".into(), None));
    }

    #[test]
    fn rate_tracker_waits_3s_smooths_ema_and_suppresses_cache_eta() {
        let mut t = RateTracker::new();
        let t0 = Instant::now();
        let s0 = t.sample_at(0, 1000, false, t0);
        assert_eq!(s0.elapsed_secs, 0);
        assert_eq!(s0.rate_per_sec, None);
        assert_eq!(s0.eta_secs, None);

        // At +2 s (< 3 s), rate & ETA remain hidden even with progress.
        let s1 = t.sample_at(200, 1000, false, t0 + Duration::from_secs(2));
        assert_eq!(s1.elapsed_secs, 2);
        assert_eq!(s1.rate_per_sec, None);
        assert_eq!(s1.eta_secs, None);

        // At +4 s, EMA is populated (100/s initial at t=2s, then (200/2)=100/s) -> rate & ETA appear.
        let s2 = t.sample_at(400, 1000, false, t0 + Duration::from_secs(4));
        assert_eq!(s2.elapsed_secs, 4);
        assert_eq!(s2.rate_per_sec, Some(100));
        assert_eq!(s2.eta_secs, Some(6));

        // Switching to loading_cache resets elapsed/EMA and suppresses ETA even after 4 s.
        let c0 = t.sample_at(400, 1000, true, t0 + Duration::from_secs(5));
        assert_eq!(c0.elapsed_secs, 0);
        assert_eq!(c0.eta_secs, None);
        let c1 = t.sample_at(800, 1000, true, t0 + Duration::from_secs(9));
        assert_eq!(c1.elapsed_secs, 4);
        assert_eq!(c1.rate_per_sec, Some(100));
        assert_eq!(c1.eta_secs, None);
    }

    #[test]
    fn progress_card_paints_nonempty_translucent_card() {
        let sample = Telemetry {
            loading_cache: false,
            elapsed_secs: 42,
            rate_per_sec: Some(340),
            eta_secs: Some(75),
        };
        let (w, h, px) = paint("Compiling shaders", 64_208, 89_644, sample, 2560, 1440)
            .expect("progress card should paint");
        assert!(w >= 580 && w < 2560, "unexpected width {w}");
        assert!(h >= 85 && h < 300, "unexpected height {h}");
        assert_eq!(px.len(), (w * h) as usize);
        assert!(px.iter().any(|p| p[3] > 180 && p[3] <= 245));
        // Rounded top-left corner at (0, 0) must be transparent/near-transparent.
        let corner = px[0];
        assert!(corner[3] < 80, "expected rounded top-left corner, got {corner:?}");
        // 3 px coral-pink top accent bar at top center must be vivid pink/peach.
        let top_mid = px[(w + w / 2) as usize];
        assert!(
            top_mid[0] > 200 && top_mid[2] > 120 && top_mid[3] > 200,
            "expected coral-pink top accent bar, got {top_mid:?}"
        );

        let (nw, nh, npx) = paint("Compiling shaders", 100, 1000, sample, 800, 1080)
            .expect("narrow portrait progress card should paint");
        assert!(nw < 800 && nh < 300, "narrow aspect card must fit width: {nw}x{nh}");
        assert_eq!(npx.len(), (nw * nh) as usize);

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);
            for (fname, sw, sh) in [
                ("progress_1080p.ppm", 1920u32, 1080u32),
                ("progress_720p.ppm", 1280u32, 720u32),
                ("progress_narrow_800x1080.ppm", 800u32, 1080u32),
            ] {
                let (cw, ch, cpx) = paint("Compiling shaders", 64_208, 89_644, sample, sw, sh).unwrap();
                let mut out = vec![[14u8, 12, 20]; (sw * sh) as usize];
                for y in 0..sh {
                    for x in 0..sw {
                        let t = y as f32 / sh as f32;
                        out[(y * sw + x) as usize] = [
                            (18.0 + 18.0 * (1.0 - t)) as u8,
                            (14.0 + 12.0 * (1.0 - t)) as u8,
                            (26.0 + 22.0 * (1.0 - t)) as u8,
                        ];
                    }
                }
                let x0 = (sw - cw) / 2;
                let y0 = (26 * sh).div_ceil(1080).min(sh.saturating_sub(ch));
                for y in 0..ch {
                    for x in 0..cw {
                        let [r, g, b, a] = cpx[(y * cw + x) as usize];
                        let d = &mut out[((y0 + y) * sw + x0 + x) as usize];
                        let mix = |bg: u8, fg: u8| {
                            ((u32::from(fg) * u32::from(a) + u32::from(bg) * (255 - u32::from(a))) / 255) as u8
                        };
                        *d = [mix(d[0], r), mix(d[1], g), mix(d[2], b)];
                    }
                }
                let mut ppm = format!("P6\n{sw} {sh}\n255\n").into_bytes();
                for p in out {
                    ppm.extend_from_slice(&p);
                }
                std::fs::write(dir.join(fname), ppm).expect("write progress preview");
            }
        }
    }
}

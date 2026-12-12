//! Dusk-plum startup pipeline progress card: translucent dusk-plum
//! card with crisp condensed typography, tabular counts, percentage, and
//! coral-pink slider progress bar blended over the frame via `overlay::blend`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::canvas::{Canvas, Face};

const CARD_TOP: [u8; 3] = [84, 42, 94];
const CARD_BOT: [u8; 3] = [56, 26, 68];
const BORDER: [u8; 3] = [255, 255, 255];
const PINK: [u8; 3] = [253, 116, 175];
const WHITE: [u8; 3] = [255, 255, 255];
const LILAC: [u8; 3] = [220, 182, 224];
const TRACK_BG: [u8; 3] = [38, 16, 48];
const FILL_LEFT: [u8; 3] = [253, 116, 175];
const FILL_RIGHT: [u8; 3] = [255, 178, 212];

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);

/// Formats a count with ASCII comma grouping (e.g. `64208` -> `"64,208"`).
fn format_grouped(mut n: u64) -> String {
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

/// Short uppercase brand tag shown at the left of the progress card.
fn brand_tag() -> String {
    let raw = crate::host::build_name();
    if raw == "dev" || raw.is_empty() {
        return "HURRICANE".to_owned();
    }
    let base = raw.split('-').next().unwrap_or(raw).trim();
    if base.is_empty() {
        "HURRICANE".to_owned()
    } else {
        base.to_ascii_uppercase()
    }
}

/// Paints the dusk-plum pipeline progress card for an output `out_w` x `out_h`.
pub(crate) fn paint(
    title: &str,
    made: u64,
    of: u64,
    out_w: u32,
    out_h: u32,
) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if out_w < 320 || out_h < 200 {
        return None;
    }
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: Hurricane pipeline progress card active");
    }
    let k = (out_h as f32 / 1080.0).clamp(0.65, 2.25);
    let cjk = larp_core::i18n::language().starts_with("zh")
        || title.chars().any(|c| larp_core::i18n::char_width(c) > 1);
    let title_text = if cjk {
        title.to_owned()
    } else {
        title.to_uppercase()
    };
    let brand = brand_tag();
    let count_text = format!("{} / {}", format_grouped(made), format_grouped(of));
    let pct = if of == 0 {
        100u32
    } else {
        ((made.min(of) * 100) / of) as u32
    };
    let pct_text = format!("{pct}%");

    let head_face = if cjk { Face::Cjk } else { Face::Names };
    let brand_size = 18.0 * k;
    let title_size = 20.0 * k;
    let count_size = 16.0 * k;
    let pct_size = 20.0 * k;

    let (brand_w, _) = Canvas::measure(Face::Names, brand_size, 700, &brand);
    let (title_w, _) = Canvas::measure(head_face, title_size, 600, &title_text);
    let (count_w, _) = Canvas::measure(Face::Ui, count_size, 600, &count_text);
    let (pct_w, _) = Canvas::measure(Face::Names, pct_size, 700, &pct_text);

    let pad_l = 22.0 * k;
    let pad_r = 20.0 * k;
    let sep_gap = 12.0 * k;
    let mid_gap = 34.0 * k;
    let right_gap = 12.0 * k;

    let left_w = brand_w + sep_gap * 2.0 + 1.5 * k + title_w;
    let right_w = count_w + right_gap + pct_w;
    let min_w = 570.0 * k;
    let max_w = (out_w as f32 - 48.0 * k).max(280.0);
    let card_w = (pad_l + left_w + mid_gap + right_w + pad_r)
        .max(min_w)
        .min(max_w);
    let card_h = 74.0 * k;

    let w = card_w.ceil() as u32;
    let h = card_h.ceil() as u32;
    let mut c = Canvas::new(w, h);
    c.k = k;

    let (fw, fh) = (w as f32, h as f32);
    let one = (1.0 * k).max(1.0);
    let accent_w = (4.0 * k).max(2.0);

    // Translucent dusk-plum body matching the Hurricane Settings screen.
    c.fill_rect_grad_y(0.0, 0.0, fw, fh, CARD_TOP, CARD_BOT, 0.88);
    // Subtle crisp white rim + soft top sheen.
    c.stroke_rect(0.0, 0.0, fw, fh, one, BORDER, 0.22);
    c.fill_rect(accent_w, one, fw - one, one + (1.0 * k).max(1.0), BORDER, 0.07);
    // Signature coral-pink vertical accent bar on the left edge.
    c.fill_rect(0.0, 0.0, accent_w, fh, PINK, 0.96);

    // Row 1: HURRICANE | LOADING CACHED PIPELINES .......... 64,208 / 89,644  71%
    let text_mid = 27.0 * k;
    let mut x = pad_l;
    let drawn_brand = c.text_clean(x, text_mid, Face::Names, brand_size, 700, PINK, 1.0, &brand);
    x += drawn_brand + sep_gap;
    let sep_h = 15.0 * k;
    c.fill_rect(
        x,
        text_mid - sep_h * 0.5,
        x + (1.2 * k).max(1.0),
        text_mid + sep_h * 0.5,
        BORDER,
        0.30,
    );
    x += (1.2 * k).max(1.0) + sep_gap;
    c.text_clean(x, text_mid, head_face, title_size, 600, WHITE, 1.0, &title_text);

    let pct_x = fw - pad_r - pct_w;
    c.text_clean(pct_x, text_mid, Face::Names, pct_size, 700, WHITE, 1.0, &pct_text);
    let count_x = pct_x - right_gap - count_w;
    if count_x > x + title_w + 8.0 * k {
        c.text_clean(count_x, text_mid + 1.4 * k, Face::Ui, count_size, 600, LILAC, 0.95, &count_text);
    }

    // Row 2: Coral-pink slider track + fill bar with crisp tip tick.
    let bar_x0 = pad_l;
    let bar_x1 = fw - pad_r;
    let bar_y0 = 48.0 * k;
    let bar_h = (8.0 * k).max(5.0);
    let bar_y1 = bar_y0 + bar_h;
    c.fill_rect(bar_x0, bar_y0, bar_x1, bar_y1, TRACK_BG, 0.92);
    c.stroke_rect(bar_x0, bar_y0, bar_x1, bar_y1, one, [22, 8, 28], 0.55);

    let frac = if of == 0 {
        1.0f32
    } else {
        (made.min(of) as f32 / of as f32).clamp(0.0, 1.0)
    };
    let inner_w = (bar_x1 - bar_x0 - 2.0 * one).max(0.0);
    let fill_w = inner_w * frac;
    if fill_w >= 1.0 {
        let fx0 = bar_x0 + one;
        let fx1 = fx0 + fill_w;
        c.fill_rect_grad_x(fx0, bar_y0 + one, fx1, bar_y1 - one, FILL_LEFT, FILL_RIGHT, 0.98);
        // Clean slider notch at the leading edge.
        let tick_w = (2.5 * k).max(2.0);
        let tx0 = (fx1 - tick_w * 0.5).clamp(bar_x0, (bar_x1 - tick_w).max(bar_x0));
        let tx1 = (fx1 + tick_w * 0.5).clamp((bar_x0 + tick_w).min(bar_x1), bar_x1);
        c.fill_rect(tx0, bar_y0 - 2.0 * k, tx1, bar_y1 + 2.0 * k, WHITE, 0.96);
    }

    Some((w, h, super::straight(&c.px)))
}

/// Builds an overlay [`crate::overlay::Painter`] for the startup pipeline progress card.
pub(crate) fn painter(title: String, made: u64, of: u64) -> crate::overlay::Painter {
    Arc::new(move |w, h| paint(&title, made, of, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_grouped_inserts_commas() {
        assert_eq!(format_grouped(0), "0");
        assert_eq!(format_grouped(999), "999");
        assert_eq!(format_grouped(1000), "1,000");
        assert_eq!(format_grouped(64208), "64,208");
        assert_eq!(format_grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn progress_card_paints_nonempty_translucent_card() {
        let (w, h, px) = paint("Loading cached pipelines", 64_208, 89_644, 2560, 1440)
            .expect("progress card should paint");
        assert!(w >= 500 && w < 2560, "unexpected width {w}");
        assert!(h >= 60 && h < 300, "unexpected height {h}");
        assert_eq!(px.len(), (w * h) as usize);
        assert!(px.iter().any(|p| p[3] > 180 && p[3] < 245));
        // Coral-pink left accent bar must appear on pixel column 0.
        let left_mid = px[((h / 2) * w) as usize];
        assert!(left_mid[0] > 200 && left_mid[2] > 120, "expected coral-pink left edge, got {left_mid:?}");

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);
            let (sw, sh) = (1920u32, 1080u32);
            let (cw, ch, cpx) = paint("Loading cached pipelines", 64_208, 89_644, sw, sh).unwrap();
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
            let y0 = (26 * sh).div_ceil(1080);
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
            std::fs::write(dir.join("progress_1080p.ppm"), ppm).expect("write progress preview");
        }
    }
}

//! Dusk-plum ESC Pause Menu dock button (`HURRICANE SETTINGS`):
//! translucent dusk-plum card with coral-pink accent bar and white-lilac
//! native hover highlight, positioned in the bottom-left safe area directly
//! below the native pause menu entries.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::canvas::{Canvas, Face};

const CARD_TOP: [u8; 3] = [0x1C, 0x11, 0x2B];
const CARD_BOT: [u8; 3] = [0x12, 0x0A, 0x1D];
const HOVER_LEFT: [u8; 3] = [0xF8, 0xF4, 0xFC];
const HOVER_RIGHT: [u8; 3] = [0xCF, 0x9C, 0xD2];
const HOVER_INK: [u8; 3] = [0x10, 0x06, 0x18];
const BORDER: [u8; 3] = [0x4C, 0x2C, 0x66];
const PINK: [u8; 3] = [0xEC, 0x4B, 0x99];
const WHITE: [u8; 3] = [0xF8, 0xF4, 0xFC];
const LILAC: [u8; 3] = [0xB3, 0xA1, 0xC7];
const BADGE_BG: [u8; 3] = [0x1E, 0x13, 0x2D];
const BADGE_HOVER_BG: [u8; 3] = [0x27, 0x16, 0x39];

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);

/// Deterministic screen rectangle `(x, y, w, h)` for the ESC pause menu dock
/// button inside an output/client surface of `out_w` x `out_h`.
/// Positioned directly below the native `Settings` entry inside the left
/// ESC pause sidebar (`x ≈ 1.65%..26.75%`, `y ≈ 62.5%` of the 16:9 safe area)
/// so hover and click alignment stay pixel-exact at 1080p, 1440p, 4K, and ultrawide.
pub(crate) fn rect(out_w: u32, out_h: u32) -> Option<(u32, u32, u32, u32)> {
    if out_w < 320 || out_h < 200 {
        return None;
    }
    let k = (out_h as f32 / 1080.0).clamp(0.65, 2.25);
    let safe_w = ((out_h as f32 * 16.0 / 9.0).round() as u32).min(out_w);
    let safe_x = (out_w - safe_w) / 2;
    let x = safe_x + ((safe_w as f32 * 0.0165).round() as u32);
    let w = ((safe_w as f32 * 0.251).round() as u32).min(out_w.saturating_sub(x + 12));
    let h = ((54.0 * k).round() as u32).clamp(28, out_h.saturating_sub(24));
    let y = ((out_h as f32 * 0.625).round() as u32).min(out_h.saturating_sub(h + 12));
    Some((x, y, w, h))
}

/// Whether client pixel `(px, py)` lies inside the pause dock button for a
/// window client area of `client_w` x `client_h`.
pub(crate) fn contains(px: i32, py: i32, client_w: u32, client_h: u32) -> bool {
    if px < 0 || py < 0 {
        return false;
    }
    let Some((x, y, w, h)) = rect(client_w, client_h) else {
        return false;
    };
    let (ux, uy) = (px as u32, py as u32);
    ux >= x && ux < x + w && uy >= y && uy < y + h
}

/// Paints the dusk-plum `HURRICANE SETTINGS` pause menu button.
pub(crate) fn paint(hovered: bool, pad: bool, out_w: u32, out_h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let (_, _, w, h) = rect(out_w, out_h)?;
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: ESC pause menu Hurricane Settings dock painted");
    }
    let k = (out_h as f32 / 1080.0).clamp(0.65, 2.25);
    let mut c = Canvas::new(w, h);
    c.k = k;

    let (fw, fh) = (w as f32, h as f32);
    let one = (1.0 * k).max(1.0);
    let accent_w = (4.0 * k).max(2.0);

    if hovered {
        c.fill_rect_grad_x(0.0, 0.0, fw, fh, HOVER_LEFT, HOVER_RIGHT, 0.97);
        c.stroke_rect(0.0, 0.0, fw, fh, one, WHITE, 0.85);
        c.fill_rect(0.0, 0.0, accent_w, fh, PINK, 1.0);
    } else {
        c.fill_rect_grad_y(0.0, 0.0, fw, fh, CARD_TOP, CARD_BOT, 0.94);
        c.stroke_rect(0.0, 0.0, fw, fh, one, BORDER, 0.88);
        c.fill_rect(accent_w, one, fw - one, one + (1.0 * k).max(1.0), WHITE, 0.06);
        c.fill_rect(0.0, 0.0, accent_w, fh, PINK, 0.98);
    }

    let label = "HURRICANE SETTINGS";
    let badge = if pad { "VIEW + MENU" } else { "CLICK · F10" };
    let label_size = 20.0 * k;
    let badge_size = 13.0 * k;
    let mid_y = fh * 0.5;
    let pad_l = 18.0 * k;
    let pad_r = 14.0 * k;

    let label_color = if hovered { HOVER_INK } else { WHITE };
    let drawn_label = c.text_clean(pad_l, mid_y, Face::Names, label_size, 700, label_color, 1.0, label);

    let (badge_w, _) = Canvas::measure(Face::Ui, badge_size, 700, badge);
    let pill_pad_x = 9.0 * k;
    let pill_w = badge_w + pill_pad_x * 2.0;
    let pill_h = 24.0 * k;
    let pill_x0 = fw - pad_r - pill_w;
    let pill_y0 = (fh - pill_h) * 0.5;
    if pill_x0 > pad_l + drawn_label + 10.0 * k {
        let (pill_bg, pill_alpha, badge_fg) = if hovered {
            (BADGE_HOVER_BG, 0.92, WHITE)
        } else {
            (BADGE_BG, 0.86, LILAC)
        };
        c.fill_rect(pill_x0, pill_y0, pill_x0 + pill_w, pill_y0 + pill_h, pill_bg, pill_alpha);
        c.stroke_rect(pill_x0, pill_y0, pill_x0 + pill_w, pill_y0 + pill_h, one, PINK, if hovered { 0.70 } else { 0.42 });
        c.text_clean(
            pill_x0 + pill_pad_x,
            mid_y + 0.5 * k,
            Face::Ui,
            badge_size,
            700,
            badge_fg,
            1.0,
            badge,
        );
    }

    Some((w, h, super::straight(&c.px)))
}

/// Builds an overlay [`crate::overlay::Painter`] for the ESC pause menu dock button.
pub(crate) fn painter(hovered: bool, pad: bool) -> crate::overlay::Painter {
    Arc::new(move |w, h| paint(hovered, pad, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_fits_common_resolutions_and_hit_tests() {
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (3440, 1440)] {
            let (rx, ry, rw, rh) = rect(w, h).expect("rect exists");
            assert!(rx + rw <= w, "{w}x{h}: right overflow");
            assert!(ry + rh <= h, "{w}x{h}: bottom overflow");
            assert!(contains(rx as i32 + 4, ry as i32 + 4, w, h));
            assert!(!contains(rx.saturating_sub(1) as i32, ry as i32 + 4, w, h));
            assert!(!contains((rx + rw) as i32, ry as i32 + 4, w, h));
        }
    }

    #[test]
    fn paint_renders_nonempty_buffer_for_both_states() {
        for hovered in [false, true] {
            let (w, h, px) = paint(hovered, false, 1920, 1080).expect("painted");
            assert!(w > 200 && h > 30);
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] > 200));
        }
    }
}

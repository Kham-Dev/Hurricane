//! Studio Obsidian-Plum compact 1-line F9 performance pill (`Size::Small`):
//! painted off the frame thread matching `progress.rs` and `medium.rs`.

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::panels::{self, Part};
use super::canvas::{Canvas, Face};
use super::paint::{
    MINT, Snapshot, draw_badge, draw_card_shell, draw_text_ink, draw_vsep, measure_badge,
    panel_bg_alpha,
};
use super::progress::{DIM, LILAC, PEACH, PILL_BG, PINK, WHITE, draw_swirl_icon, parse_brand_version};

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);

fn ink_w(face: Face, size: f32, weight: i32, text: &str) -> f32 {
    let (_, iw, tw) = Canvas::measure_ink(face, size, weight, text);
    if iw > 0.0 { iw } else { tw }
}

/// Paints the Studio Obsidian-Plum compact F9 performance capsule (`Size::Small`).
pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: Hurricane obsidian-plum F9 mini bar active (bg thread)");
    }
    paint_inner(
        s,
        height,
        panels::shows(Part::SmallDetail),
        crate::host::build_name(),
    )
}

fn paint_inner(s: &Snapshot, height: u32, show_detail: bool, build_raw: &str) -> Canvas {
    let k = (height as f32 / 1080.0).clamp(0.60, 2.25) * panels::scale().clamp(0.65, 1.6);
    let h = (40.0 * k).ceil() as u32;
    let fh = h as f32;
    let one = (1.0 * k).max(1.0);
    let pad_x = 14.0 * k;
    let sep_gap = 10.0 * k;
    let sep_w = (1.1 * k).max(1.0);
    let sep_h = 15.0 * k;
    let mid_y = fh * 0.5 + 1.0 * k;

    let trimmed = build_raw.trim();
    let has_brand = !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("dev");
    let (brand, version) = parse_brand_version(trimmed);
    let icon_r = 7.5 * k;
    let brand_size = 15.5 * k;
    let ver_size = 11.0 * k;
    let brand_w = if has_brand {
        ink_w(Face::Names, brand_size, 700, &brand)
    } else {
        0.0
    };
    let ver_badge_w = if has_brand {
        version
            .as_deref()
            .map_or(0.0, |v| measure_badge(Face::Names, ver_size, 700, 6.0 * k, v))
    } else {
        0.0
    };

    let fps_str = if s.fps > 0.05 { format!("{:.0}", s.fps) } else { "--".into() };
    let fps_size = 20.5 * k;
    let fps_lbl_size = 11.5 * k;
    let fps_w = ink_w(Face::Names, fps_size, 700, &fps_str);
    let fps_lbl_w = ink_w(Face::Names, fps_lbl_size, 600, "FPS");

    let fg_str = (s.generation.0 > 1).then(|| format!("FG {:.0}", s.screen_fps));
    let fg_size = 12.5 * k;
    let fg_badge_w = fg_str
        .as_deref()
        .map_or(0.0, |t| measure_badge(Face::Names, fg_size, 700, 6.5 * k, t));

    let ms_str = show_detail.then(|| {
        if s.frame_ms > 0.01 { format!("{:.1}", s.frame_ms) } else { "--".into() }
    });
    let val_size = 16.0 * k;
    let ms_lbl_size = 11.0 * k;
    let unit_size = 10.5 * k;
    let ms_w = ms_str.as_deref().map_or(0.0, |t| ink_w(Face::Names, val_size, 700, t));
    let ms_lbl_w = if show_detail { ink_w(Face::Ui, ms_lbl_size, 600, "ms") } else { 0.0 };

    let low_str = (show_detail && s.counted).then(|| format!("{:.0}", s.low1_fps));
    let low_lbl_w = if low_str.is_some() { ink_w(Face::Ui, unit_size, 600, "1%") } else { 0.0 };
    let low_w = low_str.as_deref().map_or(0.0, |t| ink_w(Face::Names, val_size, 700, t));

    let gpu_str = if show_detail {
        s.gpu_busy.map(|g| format!("{g:.0}%"))
    } else {
        None
    };
    let gpu_lbl_w = if gpu_str.is_some() { ink_w(Face::Ui, unit_size, 600, "GPU") } else { 0.0 };
    let gpu_w = gpu_str.as_deref().map_or(0.0, |t| ink_w(Face::Names, val_size, 700, t));

    let mut content_w = 0.0;
    if has_brand {
        content_w += icon_r * 2.0 + 7.0 * k + brand_w;
        if ver_badge_w > 0.0 {
            content_w += 6.0 * k + ver_badge_w;
        }
        content_w += sep_gap + sep_w + sep_gap;
    }
    content_w += fps_w + 4.0 * k + fps_lbl_w;
    if fg_badge_w > 0.0 {
        content_w += 8.0 * k + fg_badge_w;
    }
    if show_detail {
        content_w += sep_gap + sep_w + sep_gap + ms_w + 3.5 * k + ms_lbl_w;
        if low_str.is_some() {
            content_w += sep_gap + sep_w + sep_gap + low_lbl_w + 4.5 * k + low_w;
        }
        if gpu_str.is_some() {
            content_w += sep_gap + sep_w + sep_gap + gpu_lbl_w + 4.5 * k + gpu_w;
        }
    }

    let w = (pad_x + content_w + pad_x).ceil() as u32;
    let fw = w as f32;
    let mut c = Canvas::new(w, h);
    c.k = k;

    let radius = (9.5 * k).clamp(4.0, 18.0);
    let accent_h = (2.6 * k).max(2.0);
    draw_card_shell(&mut c, fw, fh, radius, one, accent_h, panel_bg_alpha());

    let mut x = pad_x;
    if has_brand {
        draw_swirl_icon(&mut c, x + icon_r, mid_y, icon_r);
        x += icon_r * 2.0 + 7.0 * k;
        x += draw_text_ink(&mut c, x, mid_y, Face::Names, brand_size, 700, WHITE, 1.0, &brand);
        if let Some(ref ver) = version {
            x += 6.0 * k;
            x += draw_badge(
                &mut c,
                x,
                mid_y,
                17.5 * k,
                6.0 * k,
                4.0 * k,
                one,
                PILL_BG,
                0.96,
                PINK,
                0.48,
                Face::Names,
                ver_size,
                700,
                PEACH,
                0.98,
                ver,
            );
        }
        x += sep_gap;
        draw_vsep(&mut c, x, mid_y, sep_h, sep_w, 0.18);
        x += sep_w + sep_gap;
    }

    x += draw_text_ink(&mut c, x, mid_y, Face::Names, fps_size, 700, WHITE, 1.0, &fps_str);
    x += 4.0 * k;
    x += draw_text_ink(&mut c, x, mid_y + 2.0 * k, Face::Names, fps_lbl_size, 600, LILAC, 0.94, "FPS");

    if let Some(ref fg) = fg_str {
        x += 8.0 * k;
        x += draw_badge(
            &mut c,
            x,
            mid_y,
            19.5 * k,
            6.5 * k,
            4.5 * k,
            one,
            PILL_BG,
            0.94,
            MINT,
            0.48,
            Face::Names,
            fg_size,
            700,
            MINT,
            0.98,
            fg,
        );
    }

    if let Some(ref ms) = ms_str {
        x += sep_gap;
        draw_vsep(&mut c, x, mid_y, sep_h, sep_w, 0.18);
        x += sep_w + sep_gap;
        x += draw_text_ink(&mut c, x, mid_y, Face::Names, val_size, 700, PEACH, 0.98, ms);
        x += 3.5 * k;
        x += draw_text_ink(&mut c, x, mid_y + 1.5 * k, Face::Ui, ms_lbl_size, 600, DIM, 0.94, "ms");

        if let Some(ref low) = low_str {
            x += sep_gap;
            draw_vsep(&mut c, x, mid_y, sep_h, sep_w, 0.18);
            x += sep_w + sep_gap;
            x += draw_text_ink(&mut c, x, mid_y + 1.0 * k, Face::Ui, unit_size, 600, DIM, 0.94, "1%");
            x += 4.5 * k;
            x += draw_text_ink(&mut c, x, mid_y, Face::Names, val_size, 700, WHITE, 0.98, low);
        }

        if let (Some(busy), Some(gpu_t)) = (s.gpu_busy, gpu_str.as_ref()) {
            x += sep_gap;
            draw_vsep(&mut c, x, mid_y, sep_h, sep_w, 0.18);
            x += sep_w + sep_gap;
            x += draw_text_ink(&mut c, x, mid_y + 1.0 * k, Face::Ui, unit_size, 600, DIM, 0.94, "GPU");
            x += 4.5 * k;
            let gpu_col = if busy >= 95.0 { PINK } else { MINT };
            draw_text_ink(&mut c, x, mid_y, Face::Names, val_size, 700, gpu_col, 0.98, gpu_t);
        }
    }

    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_bar_paints_rounded_obsidian_plum_capsule() {
        let full = Snapshot {
            fps: 60.2,
            frame_ms: 16.6,
            low1_fps: 55.4,
            generation: (2, false),
            screen_fps: 120.4,
            counted: true,
            gpu_busy: Some(91.0),
            height: 1080,
        };
        let c = paint_inner(&full, 1080, true, "Hurricane-v91");
        assert!(c.w >= 300 && c.w < 900, "unexpected small bar width {}", c.w);
        assert!(c.h >= 34 && c.h <= 52, "unexpected small bar height {}", c.h);
        let straight = super::super::straight(&c.px);
        assert_eq!(straight.len(), (c.w * c.h) as usize);
        assert!(straight[0][3] < 80, "expected rounded corner, got {:?}", straight[0]);
        let top_mid = straight[(c.w + c.w / 2) as usize];
        assert!(
            top_mid[0] > 200 && top_mid[2] > 120 && top_mid[3] > 200,
            "expected coral-pink top accent bar, got {:?}",
            top_mid
        );

        let minimal = Snapshot {
            fps: 0.0,
            frame_ms: 0.0,
            low1_fps: 0.0,
            generation: (0, false),
            screen_fps: 0.0,
            counted: false,
            gpu_busy: None,
            height: 1080,
        };
        let cm = paint_inner(&minimal, 1080, false, "Hurricane-v91");
        assert!(cm.w >= 140 && cm.w < c.w);

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);
            for (fname, canvas) in [
                ("f9_small_full_1080p.ppm", c),
                ("f9_small_minimal_1080p.ppm", cm),
            ] {
                let shown = super::super::straight(&canvas.px);
                let (cw, ch) = (canvas.w, canvas.h);
                let pad_b = 18u32;
                let (sw, sh) = (cw + pad_b * 2, ch + pad_b * 2);
                let mut out = vec![[38u8, 48, 66]; (sw * sh) as usize];
                for y in 0..sh {
                    for x in 0..sw {
                        let t = y as f32 / sh as f32;
                        out[(y * sw + x) as usize] = [
                            (38.0 + 42.0 * (1.0 - t)) as u8,
                            (48.0 + 38.0 * (1.0 - t)) as u8,
                            (64.0 + 44.0 * (1.0 - t)) as u8,
                        ];
                    }
                }
                for y in 0..ch {
                    for x in 0..cw {
                        let [r, g, b, a] = shown[(y * cw + x) as usize];
                        let d = &mut out[((pad_b + y) * sw + pad_b + x) as usize];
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
                std::fs::write(dir.join(fname), ppm).expect("write small bar preview");
            }
        }
    }
}

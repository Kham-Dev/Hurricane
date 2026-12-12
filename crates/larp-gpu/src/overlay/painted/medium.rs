//! Professional, compact, ultra-readable top-right telemetry card (2nd F9 press,
//! `Size::Medium`): painted on the background `larp-perf-panel` thread at 2 Hz so
//! zero DXGI queries, CPU counters, memory walks, or GDI text rasterization ever
//! touch the game's frame/present thread.

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::panels;
use super::canvas::{Canvas, Face};
use super::paint::MediumSnapshot;

const CARD_TOP: [u8; 3] = [26, 13, 34];
const CARD_BOT: [u8; 3] = [14, 8, 20];
const GRAPH_BG: [u8; 3] = [10, 6, 15];
const PILL_BG: [u8; 3] = [44, 22, 58];
const BORDER: [u8; 3] = [255, 255, 255];
const PINK: [u8; 3] = [253, 116, 175];
const WHITE: [u8; 3] = [252, 252, 255];
const LILAC: [u8; 3] = [212, 184, 222];
const DIM: [u8; 3] = [148, 126, 160];
const MINT: [u8; 3] = [138, 236, 184];
const AMBER: [u8; 3] = [255, 198, 108];
const TRACK: [u8; 3] = [38, 22, 50];
const BAR_NORMAL: [u8; 3] = [232, 224, 240];

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);

fn fmt_grouped(mut n: u64) -> String {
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

fn fmt_gb_compact(gb: f64) -> String {
    if gb >= 1.0 {
        format!("{gb:.1}G")
    } else {
        format!("{:.0}M", gb * 1024.0)
    }
}

/// Paints the compact top-right professional telemetry card (`~360 x 326` at 1080p).
pub(super) fn paint(s: &MediumSnapshot, out_h: u32) -> Canvas {
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: professional Vice F9 telemetry card active (GPU/CPU names + stats, bg thread)");
    }
    let k = (out_h as f32 / 1080.0).clamp(0.65, 2.25) * panels::scale().clamp(0.7, 1.5);
    let w = (364.0 * k).ceil() as u32;
    let h = (352.0 * k).ceil() as u32;
    let mut c = Canvas::new(w, h);
    c.k = k;

    let (fw, fh) = (w as f32, h as f32);
    let one = (1.0 * k).max(1.0);
    let pad = 14.0 * k;
    let inner_r = fw - pad;

    // Translucent dark obsidian-plum glass card with crisp rim + Vice coral-pink accent cap.
    let bg_alpha = (0.80 + 0.16 * panels::opacity()).clamp(0.74, 0.96);
    c.fill_rect_grad_y(0.0, 0.0, fw, fh, CARD_TOP, CARD_BOT, bg_alpha);
    c.stroke_rect(0.0, 0.0, fw, fh, one, BORDER, 0.20);
    c.fill_rect(0.0, 0.0, fw, (3.0 * k).max(2.0), PINK, 0.98);

    // -------------------------------------------------------- 1. Header Bar
    let r1_mid = 17.0 * k;
    let build = crate::host::build_name();
    let tag = if build == "dev" || build.is_empty() {
        "HURRICANE TELEMETRY".to_owned()
    } else {
        build.to_ascii_uppercase()
    };
    c.text_clean(pad, r1_mid, Face::Names, 14.0 * k, 700, PINK, 1.0, &tag);

    let mode_tag = if s.generation.0 > 1 {
        let gen_name = if s.generation.1 { "FSR-G" } else { "DLSS-G" };
        format!("{gen_name} {}X", s.generation.0)
    } else {
        "NATIVE".to_owned()
    };
    let (mw, _) = Canvas::measure(Face::Names, 12.0 * k, 700, &mode_tag);
    let pill_w = mw + 14.0 * k;
    let px0 = inner_r - pill_w;
    c.fill_rect(px0, r1_mid - 8.5 * k, inner_r, r1_mid + 8.5 * k, PILL_BG, 0.92);
    c.stroke_rect(px0, r1_mid - 8.5 * k, inner_r, r1_mid + 8.5 * k, one, PINK, 0.45);
    c.text_clean(px0 + (pill_w - mw) * 0.5, r1_mid, Face::Names, 12.0 * k, 700, WHITE, 0.98, &mode_tag);
    c.fill_rect(pad, 29.0 * k, inner_r, 29.0 * k + one, BORDER, 0.12);

    // ------------------------------------------------- 2. Hero FPS / FG / MS
    let r2_mid = 48.0 * k;
    let mut x = pad;
    let fps_str = if s.fps > 0.05 { format!("{:.0}", s.fps) } else { "--".into() };
    x += c.text_clean(x, r2_mid, Face::Names, 32.0 * k, 700, WHITE, 1.0, &fps_str);
    if s.generation.0 > 1 {
        x += 6.0 * k;
        let fg_str = format!("({:.0})", s.screen_fps);
        x += c.text_clean(x, r2_mid + 2.0 * k, Face::Names, 21.0 * k, 700, MINT, 0.98, &fg_str);
    }
    x += 5.0 * k;
    c.text_clean(x, r2_mid + 5.0 * k, Face::Names, 13.5 * k, 600, LILAC, 0.92, "FPS");

    let ms_str = if s.frame_ms > 0.01 { format!("{:.1} ms", s.frame_ms) } else { "-- ms".into() };
    let (ms_w, _) = Canvas::measure(Face::Names, 21.0 * k, 700, &ms_str);
    c.text_clean(inner_r - ms_w, r2_mid + 1.5 * k, Face::Names, 21.0 * k, 700, PINK, 0.98, &ms_str);

    // ----------------------------------------- 3. Frame-Time Bar Graph
    let gx0 = pad;
    let gx1 = inner_r;
    let gy0 = 69.0 * k;
    let gh = 42.0 * k;
    let gy1 = gy0 + gh;
    c.fill_rect(gx0, gy0, gx1, gy1, GRAPH_BG, 0.92);
    c.stroke_rect(gx0, gy0, gx1, gy1, one, BORDER, 0.12);

    let max_sample = s.history.iter().copied().fold(0.0f32, f32::max);
    let top_ms = max_sample.clamp(33.3, 66.7);
    for &ref_ms in &[16.67f32, 33.33f32] {
        if ref_ms < top_ms * 0.94 {
            let ry = gy1 - (ref_ms / top_ms) * (gh - 4.0 * k) - 2.0 * k;
            c.fill_rect(gx0 + one, ry, gx1 - one, ry + one, BORDER, 0.13);
        }
    }

    if !s.history.is_empty() {
        let mut sorted: Vec<f32> = s.history.clone();
        sorted.sort_by(f32::total_cmp);
        let median = sorted[sorted.len() / 2];
        let slot_w = (3.0 * k).max(2.0);
        let bar_w = (2.2 * k).max(1.0);
        let max_bars = (((gx1 - gx0 - 4.0 * k) / slot_w).floor() as usize).max(1);
        let shown = s.history.len().min(max_bars);
        let start = s.history.len() - shown;
        let base_y = gy1 - 2.0 * k;
        let max_h = (gh - 4.0 * k).max(4.0);
        let mut bx = gx1 - 2.0 * k - shown as f32 * slot_w;
        for &ms in &s.history[start..] {
            let bh = ((ms / top_ms) * max_h).clamp(1.5, max_h);
            let col = if ms > (median * 1.45).max(38.0) {
                PINK
            } else if ms <= 18.0 {
                MINT
            } else if ms >= 34.0 {
                AMBER
            } else {
                BAR_NORMAL
            };
            c.fill_rect(bx, base_y - bh, bx + bar_w, base_y, col, 0.95);
            bx += slot_w;
        }
    }

    for &(ref_ms, lbl) in &[(16.67f32, "16"), (33.33f32, "33")] {
        if ref_ms < top_ms * 0.94 {
            let ry = gy1 - (ref_ms / top_ms) * (gh - 4.0 * k) - 2.0 * k;
            let (lw, _) = Canvas::measure(Face::Ui, 9.5 * k, 600, lbl);
            let lx = gx0 + 4.0 * k;
            let ly = (ry - 5.5 * k).max(gy0 + 5.5 * k);
            c.fill_rect(lx - 2.0 * k, ly - 4.5 * k, lx + lw + 2.0 * k, ly + 4.5 * k, GRAPH_BG, 0.86);
            c.text_clean(lx, ly, Face::Ui, 9.5 * k, 600, DIM, 0.95, lbl);
        }
    }

    // ----------------------------------------- 4. Pacing Table (1% / 0.1% / Longest)
    let (low1_f, low1_m, low01_f, low01_m, max_f, max_m) = if let Some([one_ms, tenth_ms, max_ms]) = s.lows_ms {
        (
            format!("{:.0} fps", 1000.0 / one_ms.max(0.1)),
            format!("{one_ms:.1} ms"),
            format!("{:.0} fps", 1000.0 / tenth_ms.max(0.1)),
            format!("{tenth_ms:.1} ms"),
            format!("{:.0} fps", 1000.0 / max_ms.max(0.1)),
            if max_ms < 99.95 { format!("{max_ms:.1} ms") } else { format!("{max_ms:.0} ms") },
        )
    } else {
        ("-- fps".into(), "-- ms".into(), "-- fps".into(), "-- ms".into(), "-- fps".into(), "-- ms".into())
    };
    let fps_col_r = inner_r - 74.0 * k;
    let pacing_rows = [
        ("1% LOW", low1_f, low1_m, WHITE),
        ("0.1% LOW", low01_f, low01_m, WHITE),
        ("LONGEST", max_f, max_m, LILAC),
    ];
    let mut y = 123.0 * k;
    for (lbl, fps_t, ms_t, col) in pacing_rows {
        c.text_clean(pad, y, Face::Ui, 12.0 * k, 600, DIM, 0.96, lbl);
        let (fw_t, _) = Canvas::measure(Face::Names, 14.5 * k, 700, &fps_t);
        c.text_clean(fps_col_r - fw_t, y, Face::Names, 14.5 * k, 700, col, 0.98, &fps_t);
        let (mw_t, _) = Canvas::measure(Face::Names, 14.5 * k, 600, &ms_t);
        c.text_clean(inner_r - mw_t, y, Face::Names, 14.5 * k, 600, LILAC, 0.96, &ms_t);
        y += 17.5 * k;
    }

    c.fill_rect(pad, y - 4.0 * k, inner_r, y - 4.0 * k + one, BORDER, 0.12);
    y += 10.0 * k;

    // ----------------------------------------- 5. GPU Name + Load Bar + Copy MB/f
    let gpu_lbl_w = c.text_clean(pad, y, Face::Names, 13.0 * k, 700, PINK, 0.98, "GPU");
    let gpu_name = if s.gpu_name.is_empty() { "GPU" } else { s.gpu_name.as_str() };
    c.text_clean(pad + gpu_lbl_w + 6.0 * k, y, Face::Ui, 12.0 * k, 600, WHITE, 0.98, gpu_name);

    let gpu_stat = match (s.gpu_busy, s.copied_mb) {
        (Some(b), Some(mb)) => format!("{b:.0}% · {mb:.1} MB/f"),
        (Some(b), None) => format!("{b:.0}%"),
        _ => "--%".into(),
    };
    let (gsw, _) = Canvas::measure(Face::Names, 14.0 * k, 700, &gpu_stat);
    let gpu_col = if s.gpu_busy.is_some_and(|b| b >= 95.0) { PINK } else { MINT };
    c.text_clean(inner_r - gsw, y, Face::Names, 14.0 * k, 700, gpu_col, 0.98, &gpu_stat);

    let gbar_y = y + 11.0 * k;
    let bar_h = (4.5 * k).max(3.0);
    c.fill_rect(pad, gbar_y, inner_r, gbar_y + bar_h, TRACK, 0.96);
    if let Some(busy) = s.gpu_busy {
        let frac = (busy / 100.0).clamp(0.0, 1.0);
        c.fill_rect_grad_x(pad, gbar_y, pad + (inner_r - pad) * frac, gbar_y + bar_h, MINT, gpu_col, 0.95);
    }
    y += 26.5 * k;

    // ----------------------------------------- 6. CPU Name + Game / PC Load Bar
    let cpu_lbl_w = c.text_clean(pad, y, Face::Names, 13.0 * k, 700, PINK, 0.98, "CPU");
    let cpu_name = if s.cpu_name.is_empty() { "CPU" } else { s.cpu_name.as_str() };
    c.text_clean(pad + cpu_lbl_w + 6.0 * k, y, Face::Ui, 12.0 * k, 600, WHITE, 0.98, cpu_name);

    let cpu_stat = match (s.cpu_proc_pct, s.cpu_sys_pct) {
        (Some(p), Some(sys)) => format!("{p:.0}% · PC {sys:.0}%"),
        (Some(p), None) => format!("{p:.0}%"),
        _ => "--%".into(),
    };
    let (csw, _) = Canvas::measure(Face::Names, 14.0 * k, 700, &cpu_stat);
    let cpu_col = if s.cpu_sys_pct.is_some_and(|v| v >= 85.0) { AMBER } else { WHITE };
    c.text_clean(inner_r - csw, y, Face::Names, 14.0 * k, 700, cpu_col, 0.98, &cpu_stat);

    let cbar_y = y + 11.0 * k;
    c.fill_rect(pad, cbar_y, inner_r, cbar_y + bar_h, TRACK, 0.96);
    if let Some(sys) = s.cpu_sys_pct {
        let sfrac = (sys / 100.0).clamp(0.0, 1.0);
        c.fill_rect(pad, cbar_y, pad + (inner_r - pad) * sfrac, cbar_y + bar_h, LILAC, 0.42);
    }
    if let Some(proc_p) = s.cpu_proc_pct {
        let pfrac = (proc_p / 100.0).clamp(0.0, 1.0);
        c.fill_rect(pad, cbar_y, pad + (inner_r - pad) * pfrac, cbar_y + bar_h, PINK, 0.95);
    }
    y += 25.0 * k;

    c.fill_rect(pad, y - 4.0 * k, inner_r, y - 4.0 * k + one, BORDER, 0.12);
    y += 9.5 * k;

    // ----------------------------------------- 7. VRAM + Compact 2x2 Pool Legend
    c.text_clean(pad, y, Face::Names, 13.0 * k, 700, DIM, 0.96, "VRAM");
    let vram_txt = if s.vram_budget_gb > 0.05 {
        format!("{:.1} / {:.1} GB", s.vram_used_gb, s.vram_budget_gb)
    } else {
        "--".into()
    };
    let vram_col = if s.vram_budget_gb > 0.05 && s.vram_used_gb > s.vram_budget_gb { PINK } else { WHITE };
    let (vw, _) = Canvas::measure(Face::Names, 14.5 * k, 700, &vram_txt);
    c.text_clean(inner_r - vw, y, Face::Names, 14.5 * k, 700, vram_col, 0.98, &vram_txt);

    let vbar_y0 = y + 11.0 * k;
    let vbar_h = (5.5 * k).max(3.5);
    c.fill_rect(pad, vbar_y0, inner_r, vbar_y0 + vbar_h, TRACK, 0.96);
    let span = inner_r - pad;
    let mut vx = pad;
    for &(frac, col) in &s.vram_pools {
        let pw = (span * frac.clamp(0.0, 1.0)).min(inner_r - vx);
        if pw >= 0.8 {
            c.fill_rect(vx, vbar_y0, vx + pw, vbar_y0 + vbar_h, col, 0.96);
            vx += pw;
        }
    }
    if s.vram_budget_mark > 0.01 && s.vram_budget_mark < 0.995 {
        let mx = pad + span * s.vram_budget_mark;
        c.fill_rect(mx, vbar_y0 - 1.5 * k, mx + one, vbar_y0 + vbar_h + 1.5 * k, WHITE, 0.88);
    }

    // Compact 2x2 top-pool legend (readable without clutter!)
    let mut py = vbar_y0 + vbar_h + 10.5 * k;
    let half_w = (inner_r - pad - 10.0 * k) * 0.5;
    for (idx, &(lbl, gb_val, col)) in s.vram_top.iter().take(4).enumerate() {
        let col_i = idx % 2;
        let row_i = idx / 2;
        let lx = pad + col_i as f32 * (half_w + 10.0 * k);
        let ly = py + row_i as f32 * 14.5 * k;
        let sw = (6.0 * k).max(4.0);
        c.fill_rect(lx, ly - sw * 0.5, lx + sw, ly + sw * 0.5, col, 0.96);
        c.text_clean(lx + sw + 5.0 * k, ly, Face::Ui, 10.5 * k, 400, LILAC, 0.92, lbl);
        let gtxt = fmt_gb_compact(gb_val);
        let (gw, _) = Canvas::measure(Face::Names, 12.0 * k, 600, &gtxt);
        c.text_clean(lx + half_w - gw, ly, Face::Names, 12.0 * k, 600, WHITE, 0.95, &gtxt);
    }
    py += 31.5 * k;

    c.fill_rect(pad, py - 5.0 * k, inner_r, py - 5.0 * k + one, BORDER, 0.12);

    // ----------------------------------------- 8. RAM / Shared + Pipelines Footer
    let r_mem = py + 7.0 * k;
    let rw = c.text_clean(pad, r_mem, Face::Names, 12.5 * k, 700, DIM, 0.96, "RAM");
    let ram_txt = format!("{:.1} GB", s.ram_gb);
    c.text_clean(pad + rw + 5.0 * k, r_mem, Face::Names, 14.0 * k, 700, WHITE, 0.98, &ram_txt);

    let sh_txt = if s.shared_budget_gb > 0.05 {
        format!("{:.1} / {:.1} GB", s.shared_used_gb, s.shared_budget_gb)
    } else {
        "--".into()
    };
    let (shw, _) = Canvas::measure(Face::Names, 13.5 * k, 600, &sh_txt);
    let (shlw, _) = Canvas::measure(Face::Names, 12.0 * k, 700, "SHARED");
    c.text_clean(inner_r - shw, r_mem, Face::Names, 13.5 * k, 600, LILAC, 0.96, &sh_txt);
    c.text_clean(inner_r - shw - shlw - 5.0 * k, r_mem, Face::Names, 12.0 * k, 700, DIM, 0.96, "SHARED");

    let r_pso = r_mem + 18.0 * k;
    c.text_clean(pad, r_pso, Face::Names, 12.5 * k, 700, DIM, 0.96, "PIPELINES");
    let pso_txt = if s.pipelines_waiting > 0 {
        format!("{} (+{})", fmt_grouped(s.pipelines_total), s.pipelines_waiting)
    } else {
        fmt_grouped(s.pipelines_total)
    };
    let pso_col = if s.pipelines_waiting > 0 { PINK } else { MINT };
    let (pw, _) = Canvas::measure(Face::Names, 14.0 * k, 700, &pso_txt);
    c.text_clean(inner_r - pw, r_pso, Face::Names, 14.0 * k, 700, pso_col, 0.98, &pso_txt);

    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medium_telemetry_card_paints_compact_top_right_hud() {
        let mut hist = Vec::with_capacity(96);
        for i in 0..96 {
            let base = 22.0 + ((i as f32 * 0.35).sin() * 2.4);
            hist.push(if i == 34 || i == 71 { 39.5 } else { base });
        }
        let s = MediumSnapshot {
            fps: 44.2,
            frame_ms: 22.6,
            generation: (2, false),
            screen_fps: 88.4,
            lows_ms: Some([26.8, 30.2, 39.5]),
            history: hist,
            gpu_name: "RTX 4090".into(),
            gpu_busy: Some(91.0),
            copied_mb: Some(0.2),
            cpu_name: "Core i7-12700K".into(),
            cpu_proc_pct: Some(30.0),
            cpu_sys_pct: Some(42.0),
            vram_used_gb: 11.8,
            vram_budget_gb: 23.4,
            shared_used_gb: 0.8,
            shared_budget_gb: 15.5,
            vram_pools: vec![
                (0.24, [86, 156, 255]),
                (0.11, [255, 146, 72]),
                (0.06, [184, 124, 255]),
                (0.05, [253, 116, 175]),
            ],
            vram_top: vec![
                ("Streamed", 4.6, [86, 156, 255]),
                ("Textures", 2.3, [255, 146, 72]),
                ("Geometry", 1.5, [184, 124, 255]),
                ("Other / Driver", 3.4, [132, 114, 150]),
            ],
            vram_budget_mark: 0.99,
            ram_gb: 9.4,
            pipelines_total: 89_739,
            pipelines_waiting: 0,
            height: 1080,
        };
        let canvas = paint(&s, 1080);
        assert!(canvas.w >= 320 && canvas.w <= 420, "unexpected width {}", canvas.w);
        assert!(canvas.h >= 290 && canvas.h <= 380, "unexpected height {}", canvas.h);

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);
            let shown = super::super::straight(&canvas.px);
            let (cw, ch) = (canvas.w, canvas.h);
            let pad_b = 20u32;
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
            std::fs::write(dir.join("f9_telemetry_v71.ppm"), ppm).expect("write telemetry preview");
        }
    }
}

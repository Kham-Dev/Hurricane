//! Studio Obsidian-Plum top-right telemetry card (2nd F9 press, `Size::Medium`):
//! painted on the background `larp-perf-panel` thread at 2 Hz so zero DXGI queries,
//! CPU counters, memory walks, or GDI text rasterization ever touch the game's
//! frame/present thread.

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::panels;
use super::canvas::{Canvas, Face};
use super::paint::{
    AMBER, BAR_NORMAL, GRAPH_BG, MINT, MINT_HI, MediumSnapshot, TILE_BG, draw_badge,
    draw_capsule_fill_tip, draw_capsule_track, draw_card_shell, draw_text_ink, draw_text_right,
    measure_badge, panel_bg_alpha, truncate_to_width,
};
use super::progress::{
    BORDER, DIM, LILAC, PEACH, PILL_BG, PINK, WHITE, draw_swirl_icon, format_grouped,
    parse_brand_version,
};

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);

fn fmt_gb_compact(gb: f64) -> String {
    if gb >= 1.0 {
        format!("{gb:.1}G")
    } else {
        format!("{:.0}M", gb * 1024.0)
    }
}

fn ink_w(face: Face, size: f32, weight: i32, text: &str) -> f32 {
    let (_, iw, tw) = Canvas::measure_ink(face, size, weight, text);
    if iw > 0.0 { iw } else { tw }
}

fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * t).round() as u8,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * t).round() as u8,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * t).round() as u8,
    ]
}

/// Paints the Studio Obsidian-Plum top-right F9 telemetry card (`~384 x 394` at 1080p).
pub(super) fn paint(s: &MediumSnapshot, out_h: u32) -> Canvas {
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: Hurricane obsidian-plum F9 telemetry card active (GPU/CPU names + stats, bg thread)");
    }
    paint_with_brand(s, out_h, crate::host::build_name())
}

fn paint_with_brand(s: &MediumSnapshot, out_h: u32, build_raw: &str) -> Canvas {
    let k = (out_h as f32 / 1080.0).clamp(0.65, 2.25) * panels::scale().clamp(0.7, 1.5);
    let w = (384.0 * k).ceil() as u32;
    let h = (394.0 * k).ceil() as u32;
    let mut c = Canvas::new(w, h);
    c.k = k;

    let (fw, fh) = (w as f32, h as f32);
    let one = (1.0 * k).max(1.0);
    let pad = 15.0 * k;
    let inner_r = fw - pad;
    let radius = (10.0 * k).clamp(4.0, 20.0);
    let accent_h = (3.0 * k).max(2.0);

    draw_card_shell(&mut c, fw, fh, radius, one, accent_h, panel_bg_alpha());

    // -------------------------------------------------------- 1. Header Bar
    let r1_mid = 21.5 * k;
    let (mode_tag, mode_col, mode_rim) = if s.generation.0 > 1 {
        let gen_name = if s.generation.1 { "FSR-G" } else { "DLSS-G" };
        (format!("{gen_name} {}X", s.generation.0), MINT, MINT)
    } else {
        ("NATIVE".to_owned(), PEACH, PINK)
    };
    let mode_w = measure_badge(Face::Names, 11.5 * k, 700, 7.0 * k, &mode_tag);
    let mode_x0 = inner_r - mode_w;
    draw_badge(
        &mut c,
        mode_x0,
        r1_mid,
        19.0 * k,
        7.0 * k,
        4.5 * k,
        one,
        PILL_BG,
        0.95,
        mode_rim,
        0.48,
        Face::Names,
        11.5 * k,
        700,
        mode_col,
        0.98,
        &mode_tag,
    );

    let (brand, version) = parse_brand_version(build_raw);
    let icon_r = 8.0 * k;
    draw_swirl_icon(&mut c, pad + icon_r, r1_mid, icon_r);
    let mut hx = pad + icon_r * 2.0 + 7.5 * k;
    hx += draw_text_ink(&mut c, hx, r1_mid, Face::Names, 15.5 * k, 700, WHITE, 1.0, &brand);
    if let Some(ref ver) = version {
        let ver_w = measure_badge(Face::Names, 11.0 * k, 700, 6.0 * k, ver);
        if hx + 6.0 * k + ver_w + 8.0 * k <= mode_x0 {
            draw_badge(
                &mut c,
                hx + 6.0 * k,
                r1_mid,
                17.5 * k,
                6.0 * k,
                4.0 * k,
                one,
                PILL_BG,
                0.96,
                PINK,
                0.48,
                Face::Names,
                11.0 * k,
                700,
                PEACH,
                0.98,
                ver,
            );
        }
    }
    c.fill_rect(pad, 38.0 * k, inner_r, 38.0 * k + one, BORDER, 0.12);

    // ------------------------------------------------- 2. Hero FPS / FG / MS
    let r2_mid = 58.0 * k;
    let mut x = pad;
    let fps_str = if s.fps > 0.05 { format!("{:.0}", s.fps) } else { "--".into() };
    x += draw_text_ink(&mut c, x, r2_mid, Face::Names, 34.0 * k, 700, WHITE, 1.0, &fps_str);
    x += 4.5 * k;
    x += draw_text_ink(&mut c, x, r2_mid + 5.5 * k, Face::Names, 13.5 * k, 600, LILAC, 0.94, "FPS");
    if s.generation.0 > 1 {
        x += 9.0 * k;
        let fg_str = format!("FG {:.0}", s.screen_fps);
        draw_badge(
            &mut c,
            x,
            r2_mid + 2.0 * k,
            22.0 * k,
            7.5 * k,
            5.0 * k,
            one,
            PILL_BG,
            0.94,
            MINT,
            0.48,
            Face::Names,
            14.5 * k,
            700,
            MINT,
            0.98,
            &fg_str,
        );
    }

    let ms_num = if s.frame_ms > 0.01 { format!("{:.1}", s.frame_ms) } else { "--".into() };
    let ms_unit_w = draw_text_right(&mut c, inner_r, r2_mid + 5.0 * k, Face::Names, 13.0 * k, 600, DIM, 0.94, "ms");
    draw_text_right(
        &mut c,
        inner_r - ms_unit_w - 3.0 * k,
        r2_mid + 2.5 * k,
        Face::Names,
        22.5 * k,
        700,
        PEACH,
        0.98,
        &ms_num,
    );

    // ----------------------------------------- 3. Frame-Time Scope Well
    let gx0 = pad;
    let gx1 = inner_r;
    let gy0 = 78.0 * k;
    let gh = 48.0 * k;
    let gy1 = gy0 + gh;
    let graph_r = 6.5 * k;
    c.fill_rounded_rect(gx0, gy0, gx1, gy1, graph_r, GRAPH_BG, 0.94);
    c.stroke_rounded_rect(gx0, gy0, gx1, gy1, graph_r, one, BORDER, 0.14);

    let px0 = gx0 + 3.0 * k;
    let px1 = gx1 - 3.0 * k;
    let py0 = gy0 + 3.0 * k;
    let py1 = gy1 - 3.0 * k;
    let inner_graph_r = 4.0 * k;
    let max_h = (py1 - py0).max(4.0);

    let max_sample = s.history.iter().copied().fold(0.0f32, f32::max);
    let top_ms = max_sample.clamp(33.3, 66.7);
    let dash = (4.0 * k).max(2.0);
    let dash_gap = (4.0 * k).max(2.0);
    for &ref_ms in &[16.67f32, 33.33f32] {
        if ref_ms < top_ms * 0.94 {
            let ry = py1 - (ref_ms / top_ms) * max_h;
            let mut dx = px0;
            while dx < px1 {
                let x_end = (dx + dash).min(px1);
                c.fill_rect(dx, ry, x_end, ry + one, BORDER, 0.14);
                dx += dash + dash_gap;
            }
        }
    }

    if !s.history.is_empty() {
        const GRAPH_SLOTS: usize = 96;
        let mut sorted: Vec<f32> = s.history.clone();
        sorted.sort_by(f32::total_cmp);
        let median = sorted[sorted.len() / 2];
        let slot_w = (px1 - px0).max(1.0) / GRAPH_SLOTS as f32;
        let bar_w = (slot_w * 0.68).clamp(1.2, (slot_w - 0.5).max(1.2));
        let shown = s.history.len().min(GRAPH_SLOTS);
        let start = s.history.len() - shown;
        let mut bx = px1 - shown as f32 * slot_w;
        let cap_h = (1.5 * k).max(1.0);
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
            let bar_bot_col = blend_rgb(col, GRAPH_BG, 0.35);
            let by0 = py1 - bh;
            c.fill_rect_grad_y_clipped(
                bx,
                by0,
                bx + bar_w,
                py1,
                px0,
                py0,
                px1,
                py1,
                inner_graph_r,
                col,
                bar_bot_col,
                0.94,
            );
            c.fill_rect_grad_y_clipped(
                bx,
                by0,
                bx + bar_w,
                (by0 + cap_h).min(py1),
                px0,
                py0,
                px1,
                py1,
                inner_graph_r,
                col,
                col,
                1.0,
            );
            bx += slot_w;
        }
    }

    for &(ref_ms, lbl) in &[(16.67f32, "16"), (33.33f32, "33")] {
        if ref_ms < top_ms * 0.94 {
            let ry = py1 - (ref_ms / top_ms) * max_h;
            let ly = (ry - 6.0 * k).clamp(py0 + 6.0 * k, py1 - 6.0 * k);
            draw_badge(
                &mut c,
                px0 + 3.0 * k,
                ly,
                10.5 * k,
                3.0 * k,
                3.0 * k,
                one,
                GRAPH_BG,
                0.88,
                BORDER,
                0.12,
                Face::Ui,
                9.0 * k,
                600,
                DIM,
                0.95,
                lbl,
            );
        }
    }

    // ----------------------------------------- 4. Pacing Mini-KPI Tiles
    let pacing_vals = if let Some([one_ms, tenth_ms, max_ms]) = s.lows_ms {
        [
            ("1% LOW", format!("{:.0}", 1000.0 / one_ms.max(0.1)), format!("{one_ms:.1} ms"), WHITE),
            ("0.1% LOW", format!("{:.0}", 1000.0 / tenth_ms.max(0.1)), format!("{tenth_ms:.1} ms"), WHITE),
            (
                "LONGEST",
                format!("{:.0}", 1000.0 / max_ms.max(0.1)),
                if max_ms < 99.95 { format!("{max_ms:.1} ms") } else { format!("{max_ms:.0} ms") },
                LILAC,
            ),
        ]
    } else {
        [
            ("1% LOW", "--".into(), "-- ms".into(), WHITE),
            ("0.1% LOW", "--".into(), "-- ms".into(), WHITE),
            ("LONGEST", "--".into(), "-- ms".into(), LILAC),
        ]
    };

    let ty0 = 134.0 * k;
    let th = 42.0 * k;
    let tgap = 7.0 * k;
    let tw = (inner_r - pad - 2.0 * tgap) / 3.0;
    let tile_r = 6.0 * k;
    let tpad = 9.0 * k;
    for (idx, (lbl, fps_n, ms_t, col)) in pacing_vals.iter().enumerate() {
        let tx0 = pad + idx as f32 * (tw + tgap);
        let tx1 = tx0 + tw;
        c.fill_rounded_rect(tx0, ty0, tx1, ty0 + th, tile_r, TILE_BG, 0.92);
        c.stroke_rounded_rect(tx0, ty0, tx1, ty0 + th, tile_r, one, BORDER, 0.11);
        draw_text_ink(&mut c, tx0 + tpad, ty0 + 12.0 * k, Face::Ui, 9.5 * k, 700, DIM, 0.96, lbl);
        let vx = draw_text_ink(&mut c, tx0 + tpad, ty0 + 29.5 * k, Face::Names, 17.0 * k, 700, *col, 0.98, fps_n);
        draw_text_ink(&mut c, tx0 + tpad + vx + 2.5 * k, ty0 + 31.5 * k, Face::Names, 9.5 * k, 600, DIM, 0.92, "FPS");
        draw_text_right(&mut c, tx1 - tpad, ty0 + 31.0 * k, Face::Ui, 9.5 * k, 600, LILAC, 0.95, ms_t);
    }
    c.fill_rect(pad, 186.0 * k, inner_r, 186.0 * k + one, BORDER, 0.12);

    // ----------------------------------------- 5. GPU Name + Capsule Bar
    let gpu_y = 203.0 * k;
    let gpu_hot = s.gpu_busy.is_some_and(|b| b >= 95.0);
    let gpu_col = if gpu_hot { PINK } else { MINT };
    let gpu_pct = s.gpu_busy.map_or_else(|| "--%".to_owned(), |b| format!("{b:.0}%"));
    let gpu_copy = s.copied_mb.map(|mb| format!("· {mb:.1} MB/f"));
    let dot_gap = 3.5 * k;
    let copy_w = gpu_copy.as_deref().map_or(0.0, |t| dot_gap + ink_w(Face::Ui, 11.0 * k, 600, t));
    let pct_w = ink_w(Face::Names, 15.0 * k, 700, &gpu_pct);
    let right_w = pct_w + copy_w;
    if let Some(ref copy_txt) = gpu_copy {
        draw_text_right(&mut c, inner_r, gpu_y + 1.0 * k, Face::Ui, 11.0 * k, 600, DIM, 0.95, copy_txt);
    }
    draw_text_right(&mut c, inner_r - copy_w, gpu_y, Face::Names, 15.0 * k, 700, gpu_col, 0.98, &gpu_pct);

    let g_badge_w = draw_badge(
        &mut c,
        pad,
        gpu_y,
        16.0 * k,
        5.5 * k,
        3.5 * k,
        one,
        PILL_BG,
        0.95,
        PINK,
        0.42,
        Face::Names,
        10.0 * k,
        700,
        PEACH,
        0.98,
        "GPU",
    );
    let g_name_x = pad + g_badge_w + 7.0 * k;
    let g_name_max = (inner_r - right_w - 8.0 * k - g_name_x).max(0.0);
    let gpu_raw = if s.gpu_name.is_empty() { "GPU" } else { s.gpu_name.as_str() };
    let gpu_name = truncate_to_width(Face::Ui, 12.0 * k, 600, gpu_raw, g_name_max);
    c.text_clean(g_name_x, gpu_y, Face::Ui, 12.0 * k, 600, WHITE, 0.98, &gpu_name);

    let bar_h = (7.0 * k).max(4.0);
    let gbar_y = 216.0 * k;
    draw_capsule_track(&mut c, pad, gbar_y, inner_r, gbar_y + bar_h, one);
    if let Some(busy) = s.gpu_busy {
        let (gl, gr) = if gpu_hot { (PINK, PEACH) } else { (MINT, MINT_HI) };
        draw_capsule_fill_tip(&mut c, pad, gbar_y, inner_r, gbar_y + bar_h, one, busy / 100.0, gl, gr, 0.98);
    }

    // ----------------------------------------- 6. CPU Name + Capsule Bar
    let cpu_y = 241.0 * k;
    let cpu_col = if s.cpu_sys_pct.is_some_and(|v| v >= 85.0) { AMBER } else { WHITE };
    let cpu_pct = s.cpu_proc_pct.map_or_else(|| "--%".to_owned(), |p| format!("{p:.0}%"));
    let cpu_sys = s.cpu_sys_pct.map(|sys| format!("· PC {sys:.0}%"));
    let sys_w = cpu_sys.as_deref().map_or(0.0, |t| dot_gap + ink_w(Face::Ui, 11.0 * k, 600, t));
    let cpct_w = ink_w(Face::Names, 15.0 * k, 700, &cpu_pct);
    let cright_w = cpct_w + sys_w;
    if let Some(ref sys_txt) = cpu_sys {
        draw_text_right(&mut c, inner_r, cpu_y + 1.0 * k, Face::Ui, 11.0 * k, 600, DIM, 0.95, sys_txt);
    }
    draw_text_right(&mut c, inner_r - sys_w, cpu_y, Face::Names, 15.0 * k, 700, cpu_col, 0.98, &cpu_pct);

    let c_badge_w = draw_badge(
        &mut c,
        pad,
        cpu_y,
        16.0 * k,
        5.5 * k,
        3.5 * k,
        one,
        PILL_BG,
        0.95,
        PINK,
        0.42,
        Face::Names,
        10.0 * k,
        700,
        PEACH,
        0.98,
        "CPU",
    );
    let c_name_x = pad + c_badge_w + 7.0 * k;
    let c_name_max = (inner_r - cright_w - 8.0 * k - c_name_x).max(0.0);
    let cpu_raw = if s.cpu_name.is_empty() { "CPU" } else { s.cpu_name.as_str() };
    let cpu_name = truncate_to_width(Face::Ui, 12.0 * k, 600, cpu_raw, c_name_max);
    c.text_clean(c_name_x, cpu_y, Face::Ui, 12.0 * k, 600, WHITE, 0.98, &cpu_name);

    let cbar_y = 254.0 * k;
    draw_capsule_track(&mut c, pad, cbar_y, inner_r, cbar_y + bar_h, one);
    if let Some(sys) = s.cpu_sys_pct {
        let fx0 = pad + one;
        let fy0 = cbar_y + one;
        let ix1 = inner_r - one;
        let fy1 = cbar_y + bar_h - one;
        let ir = ((fy1 - fy0) * 0.5).max(1.0);
        let fw_s = (ix1 - fx0).max(0.0) * (sys / 100.0).clamp(0.0, 1.0);
        if fw_s >= 1.0 {
            c.fill_rect_grad_x_clipped(fx0, fy0, (fx0 + fw_s).min(ix1), fy1, fx0, fy0, ix1, fy1, ir, LILAC, LILAC, 0.36);
        }
    }
    if let Some(proc_p) = s.cpu_proc_pct {
        draw_capsule_fill_tip(&mut c, pad, cbar_y, inner_r, cbar_y + bar_h, one, proc_p / 100.0, PINK, PEACH, 0.98);
    }
    c.fill_rect(pad, 271.0 * k, inner_r, 271.0 * k + one, BORDER, 0.12);

    // ----------------------------------------- 7. VRAM + 2x2 Pool Legend
    let v_y = 285.5 * k;
    draw_text_ink(&mut c, pad, v_y, Face::Names, 12.5 * k, 700, LILAC, 0.96, "VRAM");
    if s.vram_budget_gb > 0.05 {
        let used_t = format!("{:.1}", s.vram_used_gb);
        let bud_t = format!(" / {:.1} GB", s.vram_budget_gb);
        let used_col = if s.vram_used_gb > s.vram_budget_gb { PINK } else { WHITE };
        let bw = draw_text_right(&mut c, inner_r, v_y + 0.5 * k, Face::Names, 12.5 * k, 600, DIM, 0.96, &bud_t);
        draw_text_right(&mut c, inner_r - bw - 3.5 * k, v_y, Face::Names, 15.0 * k, 700, used_col, 0.98, &used_t);
    } else {
        draw_text_right(&mut c, inner_r, v_y, Face::Names, 14.0 * k, 700, DIM, 0.96, "--");
    }

    let vbar_y0 = 297.5 * k;
    let vbar_h = (8.0 * k).max(5.0);
    draw_capsule_track(&mut c, pad, vbar_y0, inner_r, vbar_y0 + vbar_h, one);
    let ix0 = pad + one;
    let iy0 = vbar_y0 + one;
    let ix1 = inner_r - one;
    let iy1 = vbar_y0 + vbar_h - one;
    let inner_vr = ((iy1 - iy0) * 0.5).max(1.0);
    let span = (ix1 - ix0).max(0.0);
    let mut vx = ix0;
    for &(frac, col) in &s.vram_pools {
        let pw = (span * frac.clamp(0.0, 1.0)).min(ix1 - vx);
        if pw >= 0.8 {
            c.fill_rect_grad_x_clipped(vx, iy0, vx + pw, iy1, ix0, iy0, ix1, iy1, inner_vr, col, col, 0.96);
            vx += pw;
        }
    }
    if s.vram_budget_mark > 0.01 && s.vram_budget_mark < 0.995 {
        let mx = ix0 + span * s.vram_budget_mark;
        let tw = (1.5 * k).max(1.0);
        c.fill_rect(mx, vbar_y0 - 1.5 * k, mx + tw, vbar_y0 + vbar_h + 1.5 * k, WHITE, 0.90);
    }

    let py = 318.0 * k;
    let col_gap = 14.0 * k;
    let half_w = (inner_r - pad - col_gap) * 0.5;
    let dot_r = (3.2 * k).max(2.0);
    for (idx, &(lbl, gb_val, col)) in s.vram_top.iter().take(4).enumerate() {
        let col_i = idx % 2;
        let row_i = idx / 2;
        let lx = pad + col_i as f32 * (half_w + col_gap);
        let ly = py + row_i as f32 * 16.0 * k;
        c.disc(lx + dot_r, ly, dot_r, col, 0.96);
        c.text_clean(lx + dot_r * 2.0 + 6.0 * k, ly, Face::Ui, 10.5 * k, 600, LILAC, 0.94, lbl);
        let gtxt = fmt_gb_compact(gb_val);
        draw_text_right(&mut c, lx + half_w, ly, Face::Names, 12.0 * k, 600, WHITE, 0.96, &gtxt);
    }
    c.fill_rect(pad, 346.5 * k, inner_r, 346.5 * k + one, BORDER, 0.12);

    // ----------------------------------------- 8. RAM / Shared + Pipelines Footer
    let r_mem = 360.5 * k;
    let rw = draw_text_ink(&mut c, pad, r_mem, Face::Names, 12.0 * k, 700, DIM, 0.96, "RAM");
    let ram_txt = format!("{:.1} GB", s.ram_gb);
    draw_text_ink(&mut c, pad + rw + 6.0 * k, r_mem, Face::Names, 14.0 * k, 700, WHITE, 0.98, &ram_txt);

    let sh_txt = if s.shared_budget_gb > 0.05 {
        format!("{:.1} / {:.1} GB", s.shared_used_gb, s.shared_budget_gb)
    } else {
        "--".into()
    };
    let shw = draw_text_right(&mut c, inner_r, r_mem, Face::Names, 13.5 * k, 600, LILAC, 0.96, &sh_txt);
    draw_text_right(&mut c, inner_r - shw - 6.0 * k, r_mem, Face::Names, 11.5 * k, 700, DIM, 0.96, "SHARED");

    let r_pso = 379.5 * k;
    draw_text_ink(&mut c, pad, r_pso, Face::Names, 12.0 * k, 700, DIM, 0.96, "PIPELINES");
    let total_t = format_grouped(s.pipelines_total);
    if s.pipelines_waiting > 0 {
        let wait_t = format!("+{}", format_grouped(s.pipelines_waiting));
        let wait_w = measure_badge(Face::Names, 10.5 * k, 700, 5.0 * k, &wait_t);
        draw_badge(
            &mut c,
            inner_r - wait_w,
            r_pso,
            16.0 * k,
            5.0 * k,
            3.5 * k,
            one,
            PILL_BG,
            0.96,
            PINK,
            0.50,
            Face::Names,
            10.5 * k,
            700,
            PINK,
            0.98,
            &wait_t,
        );
        draw_text_right(&mut c, inner_r - wait_w - 6.0 * k, r_pso, Face::Names, 14.0 * k, 700, PEACH, 0.98, &total_t);
    } else {
        draw_text_right(&mut c, inner_r, r_pso, Face::Names, 14.0 * k, 700, MINT, 0.98, &total_t);
    }

    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_preview_ppm(dir: &std::path::Path, fname: &str, canvas: &Canvas) {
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
        std::fs::write(dir.join(fname), ppm).expect("write telemetry preview");
    }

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
            history: hist.clone(),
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
        let canvas = paint_with_brand(&s, 1080, "Hurricane-v91");
        assert!(canvas.w >= 340 && canvas.w <= 420, "unexpected width {}", canvas.w);
        assert!(canvas.h >= 360 && canvas.h <= 430, "unexpected height {}", canvas.h);
        let straight = super::super::straight(&canvas.px);
        assert_eq!(straight.len(), (canvas.w * canvas.h) as usize);
        assert!(straight[0][3] < 80, "expected rounded corner, got {:?}", straight[0]);
        let top_mid = straight[(canvas.w + canvas.w / 2) as usize];
        assert!(
            top_mid[0] > 200 && top_mid[2] > 120 && top_mid[3] > 200,
            "expected coral-pink top accent bar, got {:?}",
            top_mid
        );

        let stress = MediumSnapshot {
            fps: 10.0,
            frame_ms: 100.0,
            generation: (0, false),
            screen_fps: 10.0,
            lows_ms: None,
            history: hist,
            gpu_name: "Radeon 8060S Graphics".into(),
            gpu_busy: Some(98.0),
            copied_mb: Some(12.4),
            cpu_name: "Ryzen AI Max+ 395 w/ Radeon 8060S".into(),
            cpu_proc_pct: Some(54.0),
            cpu_sys_pct: Some(91.0),
            vram_used_gb: 24.6,
            vram_budget_gb: 23.4,
            shared_used_gb: 4.2,
            shared_budget_gb: 15.5,
            vram_pools: vec![
                (0.55, [86, 156, 255]),
                (0.25, [255, 146, 72]),
                (0.12, [184, 124, 255]),
                (0.08, [253, 116, 175]),
            ],
            vram_top: vec![
                ("Streamed", 13.5, [86, 156, 255]),
                ("Textures", 6.1, [255, 146, 72]),
                ("Geometry", 3.0, [184, 124, 255]),
                ("Other / Driver", 2.0, [132, 114, 150]),
            ],
            vram_budget_mark: 0.92,
            ram_gb: 31.2,
            pipelines_total: 89_739,
            pipelines_waiting: 124,
            height: 1080,
        };
        let stress_canvas = paint_with_brand(&stress, 1080, "Hurricane-v91-test1");
        assert_eq!((stress_canvas.w, stress_canvas.h), (canvas.w, canvas.h));

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);
            write_preview_ppm(dir, "f9_medium_v91.ppm", &canvas);
            write_preview_ppm(dir, "f9_medium_stress_v91.ppm", &stress_canvas);
        }
    }
}

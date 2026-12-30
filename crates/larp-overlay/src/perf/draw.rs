use super::layout::{
    Block, COLUMN_GAP, LABEL, Layout, MeterKind, PAD, POOL_GAP, POOL_LABEL_X, ROW, TITLE, VALUE, compact_gpu_percent,
    fg_badge_text, fg_compact_badge_text, fg_hero_pill_text, gb, pool_rows, short_version,
};
use super::{FrameGeneration, Lows, PerfView, Vram, graph};
use crate::text::{Face, TextStyle, baseline, fit, measure};
use crate::{Canvas, Picture, Point, Rect, Rgb, Theme, widgets};

impl Layout<'_> {
    pub fn draw(self, t: &Theme, scale: f32, opacity: u32) -> Picture {
        let is_compact = self.blocks.first().is_some_and(|(_, b)| matches!(b, Block::CompactBar(_)));
        let corner = if is_compact { 10.0 } else { 11.0 };
        let wide_meters = self.wide_meters;
        let mut canvas = Canvas::panel(self.size, scale, t.bg, opacity);
        for (r, block) in self.blocks {
            let y = r.center().y;
            match block {
                Block::CompactBar(view) => compact_bar(&mut canvas, t, r, view),
                Block::Header { version, fg } => full_header(&mut canvas, t, r, version, fg),
                Block::HeroRate { real_fps, fg, frame_ms, upscaler, render } => {
                    hero_rate(&mut canvas, t, r, real_fps, fg, frame_ms, upscaler, render);
                }
                Block::Hardware { gpu, cpu } => hardware_strip(&mut canvas, t, r, gpu, cpu),
                Block::Graph(view) => graph::draw(&mut canvas, t, r, view),
                Block::Lows(lows) => trio(&mut canvas, t, r, lows),
                Block::Limiter { heading, tip, urgent } => {
                    canvas.surface(r, 0.0, t.surface);
                    canvas.fill(Rect::new(r.x, r.y, r.width, 1.0), t.line);
                    let mut middle = r.y + 8.0 + ROW / 2.0;
                    for line in heading {
                        left(&mut canvas, PAD, middle, &line, TITLE, if urgent { t.warn } else { t.fg });
                        middle += ROW;
                    }
                    for line in tip {
                        left(&mut canvas, PAD, middle, &line, LABEL, t.muted);
                        middle += ROW;
                    }
                }
                Block::Meter { label, value, fraction, warn, kind } => {
                    let label_w = if wide_meters { 104.0 } else { 44.0 };
                    let val_w = 64.0;
                    let bar = Rect::new(r.x + label_w, y - 3.0, (r.width - label_w - val_w).max(24.0), 6.0);
                    if let Some(f) = fraction.filter(|f| f.is_finite()) {
                        let (c0, c1) = meter_stops(t, kind, warn);
                        widgets::meter_grad(&mut canvas, t, bar, f.clamp(0.0, 1.0), c0, c1);
                    }
                    left(&mut canvas, r.x, y, label, LABEL, t.muted);
                    let colour = if warn { t.warn } else { t.fg };
                    right(&mut canvas, r.right(), y, &fit(&value, VALUE, val_w - 4.0), VALUE, colour);
                }
                Block::Line { label, value, warn } => {
                    let end = left(&mut canvas, r.x, y, label, LABEL, t.muted);
                    let width = if label.is_empty() { r.width } else { r.right() - end - 10.0 };
                    let colour = if warn { t.warn } else { t.fg };
                    right(&mut canvas, r.right(), y, &fit(&value, VALUE, width), VALUE, colour);
                }
                Block::Memory(vram) => memory(&mut canvas, t, r, vram),
                Block::Divider => canvas.fill(r, t.line),
            }
        }
        // Signature glowing Rose -> Magenta -> Peach top hairline.
        let top_h = if is_compact { 2.0 } else { 2.5 };
        canvas.grad_x_stops(Rect::new(0.0, 0.0, self.size.width, top_h), t.sunset_stops());
        let border = if *t == Theme::HURRICANE { Rgb::hex(0x442766) } else { t.line_strong };
        canvas.outline(Rect::new(0.0, 0.0, self.size.width, self.size.height), corner, 1.0, border);
        canvas.finish(corner)
    }
}

fn meter_stops(t: &Theme, kind: MeterKind, warn: bool) -> (Rgb, Rgb) {
    if warn {
        return (t.warn, t.danger);
    }
    if *t == Theme::HURRICANE {
        match kind {
            MeterKind::Gpu => (Rgb::hex(0xff4d8d), Rgb::hex(0xff8ab8)),
            MeterKind::Cpu => (Rgb::hex(0xec4899), Rgb::hex(0xff9f68)),
            MeterKind::Ram => (Rgb::hex(0xc084fc), Rgb::hex(0xff4d8d)),
            MeterKind::Other => (Rgb::hex(0xff4d8d), Rgb::hex(0xff9f68)),
        }
    } else {
        (t.accent, widgets::accent_hi(t))
    }
}

pub(super) fn left(c: &mut Canvas, x: f32, y: f32, text: &str, style: TextStyle, colour: Rgb) -> f32 {
    x + c.text(Point::new(x, baseline(y, style)), text, style, colour)
}

pub(super) fn right(c: &mut Canvas, x: f32, y: f32, text: &str, style: TextStyle, colour: Rgb) -> f32 {
    let start = x - measure(text, style);
    left(c, start, y, text, style, colour);
    start
}

fn vsep(c: &mut Canvas, x: f32, mid_y: f32, colour: Rgb) {
    c.fill(Rect::new(x, mid_y - 7.5, 1.0, 15.0), colour);
}

fn compact_bar(c: &mut Canvas, t: &Theme, r: Rect, view: &PerfView) {
    const BRAND_STYLE: TextStyle = TextStyle::new(Face::Bold, 13.5);
    const FPS_NUM: TextStyle = TextStyle::new(Face::Bold, 19.0);
    const FPS_UNIT: TextStyle = TextStyle::new(Face::Bold, 10.5);
    const BADGE_STYLE: TextStyle = TextStyle::new(Face::Bold, 11.0);
    const STAT_VAL: TextStyle = TextStyle::new(Face::SemiBold, 13.0);
    const STAT_LBL: TextStyle = TextStyle::new(Face::Regular, 11.5);

    let mid = r.center().y + 1.0;
    let sep_col = if *t == Theme::HURRICANE { Rgb::hex(0x382154) } else { t.line_strong };
    let mut x = r.x + 13.0;
    widgets::logo(c, t, Point::new(x, mid - 9.0), 18.0);
    x += 25.0;
    x = left(c, x, mid, "Hurricane", BRAND_STYLE, t.fg);

    // REAL FPS FIRST (big bold white number + neon pink FPS unit).
    let fg = view.frame_generation.as_ref();
    let real_fps = view.fps.or_else(|| fg.map(|f| f.fps));
    if let Some(fps) = real_fps {
        vsep(c, x + 8.0, mid, sep_col);
        x += 17.0;
        let digits = format!("{:.0}", fps.clamp(0.0, 9999.0));
        x = left(c, x, mid, &digits, FPS_NUM, t.fg) + 4.0;
        x = left(c, x, mid + 2.0, "FPS", FPS_UNIT, t.pink_ink());
    }

    // FG output FPS on the side in a vibrant purple/pink pill!
    if let Some(fg) = fg {
        x += 9.0;
        let tag = fit(&fg_compact_badge_text(fg), BADGE_STYLE, 176.0);
        let tw = measure(&tag, BADGE_STYLE) + 16.0;
        let tr = Rect::new(x, mid - 9.5, tw, 19.0);
        let (pill_bg, pill_rim, pill_ink) = t.fg_purple_pill();
        widgets::pill(c, tr, pill_bg, pill_rim, pill_ink, &tag, BADGE_STYLE);
        x = tr.right();
    }

    if let Some(ms) = view.frame_ms.filter(|v| v.is_finite() && *v >= 0.0) {
        if x + 48.0 <= r.right() - 6.0 {
            vsep(c, x + 8.0, mid, sep_col);
            x += 17.0;
            let val = format!("{ms:.1}");
            x = left(c, x, mid, &val, STAT_VAL, t.fg) + 3.0;
            x = left(c, x, mid + 0.5, "ms", STAT_LBL, t.muted);
        }
    }

    if let Some(lows) = view.lows.filter(|l| l.one_percent_ms.is_finite() && l.one_percent_ms > 0.0) {
        let val = low(lows.one_percent_ms);
        if x + 42.0 <= r.right() - 4.0 {
            vsep(c, x + 8.0, mid, sep_col);
            x += 17.0;
            x = left(c, x, mid + 0.5, "1%", STAT_LBL, t.muted) + 4.0;
            x = left(c, x, mid, &val, STAT_VAL, t.fg);
        }
    }

    if let Some(gpu) = compact_gpu_percent(view) {
        let val = format!("{:.0}%", gpu.clamp(0.0, 100.0));
        let need = 17.0 + measure("GPU", STAT_LBL) + 4.0 + measure(&val, STAT_VAL);
        if x + need <= r.right() - 4.0 {
            vsep(c, x + 8.0, mid, sep_col);
            x += 17.0;
            x = left(c, x, mid + 0.5, "GPU", STAT_LBL, t.muted) + 4.0;
            left(c, x, mid, &val, STAT_VAL, t.fg);
        }
    }
}

fn full_header(c: &mut Canvas, t: &Theme, r: Rect, version: &str, fg: Option<&FrameGeneration>) {
    const BRAND_STYLE: TextStyle = TextStyle::new(Face::Bold, 15.0);
    const BADGE_STYLE: TextStyle = TextStyle::new(Face::Bold, 10.5);
    const VER_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 10.5);
    let mid = r.center().y;

    // Right badge: Emerald `DLSS FG 2X` / `FSR 4.0.2 FG 2X` when FG active, or Sky `DX12` / Plum `NATIVE` when off.
    let (mode_txt, mode_ink, mode_bg, mode_rim) = if let Some(fg) = fg {
        let txt = fit(&fg_badge_text(fg), BADGE_STYLE, 124.0);
        (txt, t.ok, t.aqua_bg(), t.line_strong.mix(t.ok, 0.50))
    } else if *t == Theme::HURRICANE {
        let is_dx12 = version.contains("DX12");
        if is_dx12 {
            ("DX12".to_owned(), Rgb::hex(0x38bdf8), t.bg.mix(Rgb::hex(0x38bdf8), 0.14), Rgb::hex(0x38bdf8).mix(t.line_strong, 0.52))
        } else {
            ("NATIVE".to_owned(), t.peach(), Rgb::hex(0x241438), Rgb::hex(0x3f2460))
        }
    } else {
        ("NATIVE".to_owned(), widgets::accent_hi(t), t.surface, t.line_strong)
    };
    let mw = measure(&mode_txt, BADGE_STYLE) + 14.0;
    let mr = Rect::new(r.right() - mw, mid - 9.5, mw, 19.0);
    widgets::pill(c, mr, mode_bg, mode_rim, mode_ink, &mode_txt, BADGE_STYLE);

    widgets::logo(c, t, Point::new(r.x, mid - 10.0), 20.0);
    let mut x = left(c, r.x + 26.0, mid, "Hurricane", BRAND_STYLE, t.fg);

    let ver = short_version(version);
    if !ver.is_empty() {
        let avail = (mr.x - x - 12.0).max(0.0);
        if avail >= 32.0 {
            x += 7.0;
            let ver_fit = fit(ver, VER_STYLE, (avail - 12.0).max(0.0));
            let vw = measure(&ver_fit, VER_STYLE) + 14.0;
            let vr = Rect::new(x, mid - 9.0, vw, 18.0);
            let ver_bg = if *t == Theme::HURRICANE { Rgb::hex(0x241438) } else { t.surface };
            let ver_rim = if *t == Theme::HURRICANE { Rgb::hex(0x3f2460) } else { t.line_strong };
            let ver_ink = if *t == Theme::HURRICANE { Rgb::hex(0xd6c4ec) } else { t.muted };
            widgets::pill(c, vr, ver_bg, ver_rim, ver_ink, &ver_fit, VER_STYLE);
        }
    }
}

fn hero_rate(
    c: &mut Canvas,
    t: &Theme,
    r: Rect,
    real_fps: f32,
    fg: Option<&FrameGeneration>,
    frame_ms: Option<f32>,
    upscaler: Option<&str>,
    render: Option<([u32; 2], [u32; 2])>,
) {
    let digits = |fps: f32| format!("{:.0}", fps.clamp(0.0, 9999.0));
    let mut num_style = TextStyle::new(Face::Bold, 35.0);
    let unit_style = TextStyle::new(Face::Bold, 11.5);
    let fg_pill_style = TextStyle::new(Face::Bold, 12.5);
    let ms_style = TextStyle::new(Face::Bold, 15.5);
    let up_style = TextStyle::new(Face::SemiBold, 10.5);
    let res_style = TextStyle::new(Face::Regular, 11.0);

    let right_x = r.right();
    let res_str = render.map(|([w, h], [ow, oh])| format!("{w}×{h} → {ow}×{oh}"));
    let ms_str = frame_ms
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|ms| format!("{ms:.1} ms"));
    let up_fit = upscaler.map(|u| fit(u, up_style, 74.0));
    let top_right_w = match (up_fit.as_deref(), ms_str.as_deref()) {
        (Some(u), Some(m)) => measure(u, up_style) + 7.0 + measure(m, ms_style),
        (Some(u), None) => measure(u, up_style),
        (None, Some(m)) => measure(m, ms_style),
        (None, None) => 0.0,
    };
    let right_col_w = res_str
        .as_deref()
        .map(|s| measure(s, res_style).min(144.0))
        .unwrap_or(0.0)
        .max(top_right_w.min(144.0));
    let left_avail = (r.width - right_col_w - if right_col_w > 0.0 { 10.0 } else { 0.0 }).max(84.0);

    let disp = digits(real_fps);
    let unit_w = measure("FPS", unit_style);
    let fg_tag = fg.map(fg_hero_pill_text);
    let fg_pill_w = fg_tag.as_deref().map_or(0.0, |s| measure(s, fg_pill_style) + 16.0);
    let fg_gap = if fg_tag.is_some() { 8.0 } else { 0.0 };

    // Shrink the real FPS digits slightly only if 4-digit FPS + FG pill would crowd the right column.
    let disp_w = measure(&disp, num_style);
    let needed = disp_w + 4.0 + unit_w + fg_gap + fg_pill_w;
    if needed > left_avail {
        let budget = (left_avail - 4.0 - unit_w - fg_gap - fg_pill_w).max(26.0);
        num_style.size = (num_style.size * (budget / disp_w)).clamp(20.0, 35.0);
    }

    let cy = r.center().y;
    let mut x = left(c, r.x, cy + 1.0, &disp, num_style, t.fg) + 4.0;
    x = left(c, x, cy + 7.5, "FPS", unit_style, t.muted);

    // Vibrant purple/pink FG FPS pill directly on the side of real FPS!
    if let Some(tag) = fg_tag {
        let px = x + fg_gap;
        let max_pw = (r.x + left_avail - px).max(0.0);
        if max_pw >= 34.0 {
            let fitted = fit(&tag, fg_pill_style, (max_pw - 12.0).max(0.0));
            let pw = (measure(&fitted, fg_pill_style) + 14.0).min(max_pw);
            let pr = Rect::new(px, cy - 11.0, pw, 22.0);
            let (pill_bg, pill_rim, pill_ink) = t.fg_purple_pill();
            widgets::pill(c, pr, pill_bg, pill_rim, pill_ink, &fitted, fg_pill_style);
        }
    }

    // Right column: active upscaler version + real frametime, and render -> output resolution below.
    let has_top = ms_str.is_some() || up_fit.is_some();
    let top_y = if res_str.is_some() { r.y + 13.0 } else { cy };
    let up_ink = if *t == Theme::HURRICANE { Rgb::hex(0x7dd3fc) } else { t.muted };
    match (up_fit.as_deref(), ms_str.as_deref()) {
        (Some(u), Some(ms_txt)) => {
            let ms_start = right(c, right_x, top_y, ms_txt, ms_style, t.fg);
            let avail = (ms_start - (r.right() - right_col_w) - 6.0).max(0.0);
            if avail >= 22.0 {
                let fitted_u = fit(u, up_style, avail);
                right(c, ms_start - 7.0, top_y + 1.5, &fitted_u, up_style, up_ink);
            }
        }
        (None, Some(ms_txt)) => {
            right(c, right_x, top_y, ms_txt, ms_style, t.fg);
        }
        (Some(u), None) => {
            right(c, right_x, top_y, u, up_style, up_ink);
        }
        (None, None) => {}
    }
    if let Some(res_txt) = res_str {
        let res_y = if has_top { r.bottom() - 10.0 } else { cy };
        let fitted = fit(&res_txt, res_style, right_col_w.max(60.0));
        right(c, right_x, res_y, &fitted, res_style, t.muted);
    }
}

fn compact_cpu_name(raw: &str) -> String {
    let mut s = raw.trim();
    for prefix in [
        "14th Gen Intel Core ",
        "13th Gen Intel Core ",
        "12th Gen Intel Core ",
        "11th Gen Intel Core ",
        "Intel Core ",
        "AMD ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    // Trim trailing " 8-Core" / " 16-Core" suffixes for tight HUD strips.
    if let Some(idx) = s.find("-Core") {
        if let Some(sp) = s[..idx].rfind(' ') {
            if s[sp + 1..idx].bytes().all(|b| b.is_ascii_digit()) {
                s = s[..sp].trim();
            }
        }
    }
    s.to_owned()
}

fn hardware_strip(c: &mut Canvas, t: &Theme, r: Rect, gpu: Option<&str>, cpu: Option<&str>) {
    let fill = if *t == Theme::HURRICANE { Rgb::hex(0x1c102c) } else { t.panel };
    let rim = if *t == Theme::HURRICANE { Rgb::hex(0x341f4f) } else { t.line };
    c.surface(r, 7.0, fill);
    c.outline(r, 7.0, 1.0, rim);

    let gpu_style = TextStyle::new(Face::SemiBold, 10.5);
    let cpu_style = TextStyle::new(Face::Regular, 10.5);
    let mid = r.center().y;
    let inner_l = r.x + 9.0;
    let inner_r = r.right() - 9.0;
    let inner_w = (inner_r - inner_l).max(0.0);

    match (gpu, cpu) {
        (Some(g), Some(cp)) => {
            let short_cpu = compact_cpu_name(cp);
            let cpu_max = (inner_w * 0.42).max(60.0);
            let cpu_fit = fit(&short_cpu, cpu_style, cpu_max);
            let cpu_x = right(c, inner_r, mid, &cpu_fit, cpu_style, t.muted);
            let gpu_max = (cpu_x - inner_l - 8.0).max(40.0);
            let gpu_fit = fit(g, gpu_style, gpu_max);
            left(c, inner_l, mid, &gpu_fit, gpu_style, t.fg);
        }
        (Some(g), None) => {
            left(c, inner_l, mid, &fit(g, gpu_style, inner_w), gpu_style, t.fg);
        }
        (None, Some(cp)) => {
            left(c, inner_l, mid, &fit(&compact_cpu_name(cp), gpu_style, inner_w), gpu_style, t.fg);
        }
        (None, None) => {}
    }
}

pub(super) fn low(ms: f32) -> String {
    if ms.is_finite() && ms > 0.0 {
        format!("{:.0}", (1000.0 / ms).min(9999.0))
    } else {
        "-".to_owned()
    }
}

fn trio(c: &mut Canvas, t: &Theme, r: Rect, lows: Lows) {
    let labels = ["1% low", "0.1% low", "Max frame"];
    let figures = [low(lows.one_percent_ms), low(lows.tenth_percent_ms), format!("{:.1} ms", lows.longest_ms)];
    let gap = 7.0;
    let col_w = (r.width - gap * 2.0) / 3.0;
    let val_style = TextStyle::new(Face::Bold, 13.0);
    let lbl_style = TextStyle::new(Face::Regular, 10.5);
    let fill = if *t == Theme::HURRICANE { Rgb::hex(0x1a0f29) } else { t.panel };
    let rim = if *t == Theme::HURRICANE { Rgb::hex(0x311d4a) } else { t.line };
    for i in 0..3 {
        let cell = Rect::new(r.x + i as f32 * (col_w + gap), r.y, col_w, r.height);
        c.surface(cell, 7.0, fill);
        c.outline(cell, 7.0, 1.0, rim);
        let lx = cell.x + 8.5;
        left(c, lx, cell.y + 11.5, &fit(labels[i], lbl_style, col_w - 13.0), lbl_style, t.muted);
        let val_col = if i == 2 { t.peach() } else { t.fg };
        left(c, lx, cell.bottom() - 12.0, &fit(&figures[i], val_style, col_w - 13.0), val_style, val_col);
    }
}

fn memory(c: &mut Canvas, t: &Theme, r: Rect, vram: &Vram) {
    let y = r.y + ROW / 2.0;
    left(c, r.x, y, "VRAM", LABEL, t.muted);
    let target = vram.target.filter(|&n| n > 0).unwrap_or(vram.budget);
    let of = if target > 0 { format!(" of {:.1} GB", gb(target)) } else { " GB".into() };
    let end = right(c, r.right(), y, &of, LABEL, t.muted);
    let colour = if target > 0 && vram.used > target { t.warn } else { t.fg };
    right(c, end, y, &format!("{:.1}", gb(vram.used)), VALUE, colour);

    let bar = Rect::new(r.x, r.y + ROW + 7.0, r.width, 8.0);
    widgets::vram_bar_smooth(c, t, bar, vram);
    let mut index = 0;
    let mut y = bar.bottom() + 8.0 + ROW / 2.0;
    for row in pool_rows(&vram.pools, r.width) {
        let column = if row.len() == 1 { r.width } else { (r.width - COLUMN_GAP) / 2.0 };
        let mut x = r.x;
        for pool in row {
            let colour = widgets::segment_colour(t, index, vram.pools.len());
            c.rounded(Rect::new(x, y - 4.0, 8.0, 8.0), 2.0, colour);
            let amount = fit(&format!("{:.1}", gb(pool.bytes)), VALUE, column * 0.5);
            let end = right(c, x + column, y, &amount, VALUE, t.fg);
            let label = fit(&pool.name, LABEL, end - x - POOL_LABEL_X - POOL_GAP);
            left(c, x + POOL_LABEL_X, y, &label, LABEL, t.muted);
            index += 1;
            x += column + COLUMN_GAP;
        }
        y += ROW + 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_digit_rate_keeps_the_side_column_inside_the_padding() {
        let theme = Theme::HURRICANE;
        let mut canvas = Canvas::new(crate::Size::new(344.0, 48.0), 1.0, theme.bg);
        let fg = FrameGeneration { backend: "DLSS".into(), ratio: 4.0, fps: 1248.0 };
        hero_rate(
            &mut canvas,
            &theme,
            Rect::new(PAD, 2.0, 344.0 - 2.0 * PAD, 44.0),
            312.0,
            Some(&fg),
            Some(3.2),
            Some("DLSS"),
            Some(([1280, 720], [1920, 1080])),
        );
        let picture = canvas.finish(0.0);
        for row in picture.pixels.chunks_exact(344) {
            assert!(row[331..].iter().all(|pixel| *pixel == theme.bg.0));
        }
    }

    #[test]
    fn generation_badge_snaps_near_whole_multipliers() {
        let badge_for = |backend: &str, ratio| fg_badge_text(&FrameGeneration { backend: backend.into(), ratio, fps: 124.0 });
        for ratio in [1.85, 2.0, 2.15] {
            assert_eq!(badge_for("DLSS", ratio), "DLSS FG 2X");
        }
        assert_eq!(badge_for("FSR", 3.0), "FSR FG 3X");
        assert_eq!(badge_for("DLSS", 3.99), "DLSS FG 4X");
        assert_eq!(badge_for("XeSS", 1.6), "XeSS FG 1.6X");
        assert_eq!(badge_for("", 2.0), "FG 2X");
    }
}

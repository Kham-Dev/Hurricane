use super::layout::{
    Block, COLUMN_GAP, LABEL, Layout, PAD, POOL_GAP, POOL_LABEL_X, ROW, TITLE, VALUE, compact_gpu_percent,
    fg_badge_text, fg_compact_badge_text, gb, pool_rows, short_version,
};
use super::{FrameGeneration, Lows, PerfView, Vram, graph};
use crate::text::{Face, TextStyle, baseline, fit, measure};
use crate::{Canvas, Picture, Point, Rect, Rgb, Theme, widgets};

impl Layout<'_> {
    pub fn draw(self, t: &Theme, scale: f32, opacity: u32) -> Picture {
        let is_compact = self.blocks.first().is_some_and(|(_, b)| matches!(b, Block::CompactBar(_)));
        let corner = if is_compact { 9.0 } else { 10.0 };
        let mut canvas = Canvas::panel(self.size, scale, t.bg, opacity);
        for (r, block) in self.blocks {
            let y = r.center().y;
            match block {
                Block::CompactBar(view) => compact_bar(&mut canvas, t, r, view),
                Block::Header { version, fg } => full_header(&mut canvas, t, r, version, fg),
                Block::HeroRate { displayed, real, frame_ms, render } => {
                    hero_rate(&mut canvas, t, r, displayed, real, frame_ms, render);
                }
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
                Block::Meter { label, value, fraction, warn } => {
                    let bar = Rect::new(r.x + 106.0, y - 2.5, r.width - 106.0 - 66.0, 5.0);
                    if let Some(f) = fraction.filter(|f| f.is_finite()) {
                        widgets::meter(&mut canvas, t, bar, f.clamp(0.0, 1.0), !warn);
                    }
                    left(&mut canvas, r.x, y, label, LABEL, t.muted);
                    let colour = if warn { t.warn } else { t.fg };
                    right(&mut canvas, r.right(), y, &fit(&value, VALUE, 60.0), VALUE, colour);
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
        canvas.grad_x(Rect::new(0.0, 0.0, self.size.width, 2.5), 0.0, t.accent, widgets::accent_hi(t));
        canvas.outline(Rect::new(0.0, 0.0, self.size.width, self.size.height), corner, 1.0, t.line);
        canvas.finish(corner)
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
    const BRAND_STYLE: TextStyle = TextStyle::new(Face::Bold, 14.0);
    const VER_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 11.0);
    const FPS_NUM: TextStyle = TextStyle::new(Face::Bold, 19.0);
    const FPS_UNIT: TextStyle = TextStyle::new(Face::SemiBold, 11.5);
    const BADGE_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 11.5);
    const STAT_VAL: TextStyle = TextStyle::new(Face::SemiBold, 13.5);
    const STAT_LBL: TextStyle = TextStyle::new(Face::Regular, 11.5);

    let mid = r.center().y + 1.0;
    let mut x = r.x + 12.0;
    widgets::logo(c, t, Point::new(x, mid - 9.0), 18.0);
    x += 25.0;
    x = left(c, x, mid, "Hurricane", BRAND_STYLE, t.fg);

    let ver = short_version(&view.version);
    if !ver.is_empty() {
        x += 7.0;
        let ver_fit = fit(ver, VER_STYLE, 124.0);
        let vw = measure(&ver_fit, VER_STYLE) + 12.0;
        let vr = Rect::new(x, mid - 9.0, vw, 18.0);
        widgets::pill(c, vr, t.surface, t.line_strong, widgets::accent_hi(t), &ver_fit, VER_STYLE);
        x = vr.right();
    }

    let fg = view.frame_generation.as_ref();
    let real_fps = view.fps.or_else(|| fg.map(|f| f.fps));
    if let Some(fps) = real_fps {
        vsep(c, x + 8.0, mid, t.line_strong);
        x += 17.0;
        let digits = format!("{:.0}", fps.clamp(0.0, 9999.0));
        x = left(c, x, mid, &digits, FPS_NUM, t.fg) + 4.0;
        x = left(c, x, mid + 1.0, "FPS", FPS_UNIT, t.muted);
    }

    if let Some(fg) = fg {
        x += 8.0;
        let tag = fit(&fg_compact_badge_text(fg), BADGE_STYLE, 176.0);
        let tw = measure(&tag, BADGE_STYLE) + 14.0;
        let tr = Rect::new(x, mid - 9.5, tw, 19.0);
        let mint_bg = t.bg.mix(t.ok, 0.14);
        let mint_rim = t.line_strong.mix(t.ok, 0.45);
        widgets::pill(c, tr, mint_bg, mint_rim, t.ok, &tag, BADGE_STYLE);
        x = tr.right();
    }

    if let Some(ms) = view.frame_ms.filter(|v| v.is_finite() && *v >= 0.0) {
        if x + 48.0 <= r.right() - 6.0 {
            vsep(c, x + 8.0, mid, t.line_strong);
            x += 17.0;
            let val = format!("{ms:.1}");
            x = left(c, x, mid, &val, STAT_VAL, t.fg) + 3.0;
            x = left(c, x, mid + 0.5, "ms", STAT_LBL, t.muted);
        }
    }

    if let Some(lows) = view.lows.filter(|l| l.one_percent_ms.is_finite() && l.one_percent_ms > 0.0) {
        let val = low(lows.one_percent_ms);
        if x + 42.0 <= r.right() - 4.0 {
            vsep(c, x + 8.0, mid, t.line_strong);
            x += 17.0;
            x = left(c, x, mid + 0.5, "1%", STAT_LBL, t.muted) + 4.0;
            x = left(c, x, mid, &val, STAT_VAL, t.fg);
        }
    }

    if let Some(gpu) = compact_gpu_percent(view) {
        let val = format!("{:.0}%", gpu.clamp(0.0, 100.0));
        let need = 17.0 + measure("GPU", STAT_LBL) + 4.0 + measure(&val, STAT_VAL);
        if x + need <= r.right() - 4.0 {
            vsep(c, x + 8.0, mid, t.line_strong);
            x += 17.0;
            x = left(c, x, mid + 0.5, "GPU", STAT_LBL, t.muted) + 4.0;
            left(c, x, mid, &val, STAT_VAL, t.fg);
        }
    }
}

fn full_header(c: &mut Canvas, t: &Theme, r: Rect, version: &str, fg: Option<&FrameGeneration>) {
    const BRAND_STYLE: TextStyle = TextStyle::new(Face::Bold, 15.0);
    const BADGE_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 11.0);
    let mid = r.center().y;

    // Right mode badge (`DLSS 3X` in Mint, or `NATIVE` in Peach)
    let (mode_txt, mode_ink, mode_bg, mode_rim) = if let Some(fg) = fg {
        let txt = fit(&fg_badge_text(fg), BADGE_STYLE, 108.0);
        (txt, t.ok, t.bg.mix(t.ok, 0.14), t.line_strong.mix(t.ok, 0.45))
    } else {
        ("NATIVE".to_owned(), widgets::accent_hi(t), t.surface, t.line_strong.mix(t.accent, 0.35))
    };
    let mw = measure(&mode_txt, BADGE_STYLE) + 14.0;
    let mr = Rect::new(r.right() - mw, mid - 9.5, mw, 19.0);
    widgets::pill(c, mr, mode_bg, mode_rim, mode_ink, &mode_txt, BADGE_STYLE);

    widgets::logo(c, t, Point::new(r.x, mid - 9.5), 19.0);
    let mut x = left(c, r.x + 26.0, mid, "Hurricane", BRAND_STYLE, t.fg);

    let ver = short_version(version);
    if !ver.is_empty() {
        let avail = (mr.x - x - 14.0).max(0.0);
        if avail >= 32.0 {
            x += 7.0;
            let ver_fit = fit(ver, BADGE_STYLE, (avail - 12.0).max(0.0));
            let vw = measure(&ver_fit, BADGE_STYLE) + 12.0;
            let vr = Rect::new(x, mid - 9.0, vw, 18.0);
            widgets::pill(c, vr, t.surface, t.line_strong, widgets::accent_hi(t), &ver_fit, BADGE_STYLE);
        }
    }
}

fn hero_rate(
    c: &mut Canvas,
    t: &Theme,
    r: Rect,
    displayed: f32,
    real: Option<f32>,
    frame_ms: Option<f32>,
    render: Option<([u32; 2], [u32; 2])>,
) {
    c.surface(r, 8.0, t.panel);
    c.outline(r, 8.0, 1.0, t.line);

    let digits = |fps: f32| format!("{:.0}", fps.clamp(0.0, 9999.0));
    let mut num_style = TextStyle::new(Face::Bold, 32.0);
    let unit_style = TextStyle::new(Face::SemiBold, 12.5);
    let pill_style = TextStyle::new(Face::SemiBold, 11.5);
    let ms_style = TextStyle::new(Face::Bold, 14.5);
    let res_style = TextStyle::new(Face::Regular, 11.5);

    let right_x = r.right() - 12.0;
    let right_col_w = if render.is_some() { 132.0 } else if frame_ms.is_some() { 70.0 } else { 0.0 };
    let left_avail = (r.width - 24.0 - right_col_w).max(80.0);

    let disp = digits(displayed);
    let unit_w = measure("FPS", unit_style);
    let disp_w = measure(&disp, num_style);
    if disp_w + 5.0 + unit_w > left_avail {
        num_style.size *= ((left_avail - 5.0 - unit_w).max(24.0) / disp_w).min(1.0);
    }

    let left_x = r.x + 12.0;
    let num_y = if real.is_some() { r.y + 21.0 } else { r.center().y };
    let after_num = left(c, left_x, num_y, &disp, num_style, t.fg) + 5.0;
    left(c, after_num, num_y + 4.0, "FPS", unit_style, t.muted);

    if let Some(real_fps) = real {
        let real_txt = format!("{} real FPS", digits(real_fps));
        let rw = (measure(&real_txt, pill_style) + 10.0).min(left_avail);
        let rr = Rect::new(left_x, r.bottom() - 19.5, rw, 15.5);
        widgets::pill(c, rr, t.surface, t.line_strong, t.muted, &real_txt, pill_style);
    }

    if let Some(ms) = frame_ms.filter(|v| v.is_finite() && *v >= 0.0) {
        let ms_y = if render.is_some() { r.y + 18.5 } else { r.center().y };
        right(c, right_x, ms_y, &format!("{ms:.1} ms"), ms_style, t.fg);
    }
    if let Some(([w, h], [ow, oh])) = render {
        let res_y = if frame_ms.is_some() { r.bottom() - 15.0 } else { r.center().y };
        let res_txt = fit(&format!("{w}×{h} → {ow}×{oh}"), res_style, right_col_w);
        right(c, right_x, res_y, &res_txt, res_style, t.muted);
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
    let gap = 6.0;
    let col_w = (r.width - gap * 2.0) / 3.0;
    let style = TextStyle::new(Face::Bold, 14.5);
    let lbl_style = TextStyle::new(Face::Regular, 11.5);
    for i in 0..3 {
        let cell = Rect::new(r.x + i as f32 * (col_w + gap), r.y, col_w, r.height);
        c.surface(cell, 6.0, t.panel);
        c.outline(cell, 6.0, 1.0, t.line);
        let lx = cell.x + 8.0;
        left(c, lx, cell.y + 11.0, &fit(labels[i], lbl_style, col_w - 12.0), lbl_style, t.muted);
        left(c, lx, cell.bottom() - 12.0, &fit(&figures[i], style, col_w - 12.0), style, t.fg);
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

    let bar = Rect::new(r.x, r.y + ROW + 6.0, r.width, 8.0);
    widgets::vram_bar(c, t, bar, vram);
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
        let mut canvas = Canvas::new(crate::Size::new(340.0, 56.0), 1.0, theme.bg);
        hero_rate(
            &mut canvas,
            &theme,
            Rect::new(PAD, 0.0, 340.0 - 2.0 * PAD, 54.0),
            1248.0,
            Some(312.0),
            Some(3.2),
            Some(([1280, 720], [1920, 1080])),
        );
        let picture = canvas.finish(0.0);
        for row in picture.pixels.chunks_exact(340) {
            assert!(row[327..].iter().all(|pixel| *pixel == theme.bg.0));
        }
    }

    #[test]
    fn generation_badge_snaps_near_whole_multipliers() {
        let badge_for = |backend: &str, ratio| fg_badge_text(&FrameGeneration { backend: backend.into(), ratio, fps: 124.0 });
        for ratio in [1.85, 2.0, 2.15] {
            assert_eq!(badge_for("DLSS", ratio), "DLSS 2X");
        }
        assert_eq!(badge_for("FSR", 3.0), "FSR 3X");
        assert_eq!(badge_for("DLSS", 3.99), "DLSS 4X");
        assert_eq!(badge_for("XeSS", 1.6), "XeSS 1.6X");
        assert_eq!(badge_for("", 2.0), "FG 2X");
    }
}

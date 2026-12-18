// Ported from the author's own panel (crates/darner-gpu/src/host/blend.rs, their Darner branch).
//! Our F3 panel as the user drew it: two translucent bars over the picture, Windows'
//! own fonts (Segoe UI, and a narrow Bahnschrift where asked for, smoothed), drawn into a premultiplied RGBA picture on the processor and
//! blended over the swap chain's buffer by a small pixel program (the panel of `hud.rs` used to
//! be copied over the picture, which cannot be translucent).

use std::cell::RefCell;

/// A premultiplied RGBA picture (bytes R, G, B, A).
pub(crate) struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
    /// The layout's scale factor for this painted card.
    pub k: f32,
}

/// A text's face: Verdana (plain), Segoe UI (modern UI), Bahnschrift condensed (headings/figures),
/// or Microsoft YaHei UI for CJK strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    #[default]
    Plain,
    Ui,
    Names,
    Cjk,
}

impl Face {
    /// The name Windows knows it by, and gives back.
    fn name(self) -> &'static str {
        match self {
            Face::Plain => "Verdana",
            Face::Ui => "Segoe UI",
            Face::Names => "Bahnschrift SemiBold Condensed",
            Face::Cjk => "Microsoft YaHei UI",
        }
    }
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; (w * h * 4) as usize],
            k: 1.0,
        }
    }

    /// `color` at `alpha` over what is there, at one pixel.
    pub(crate) fn put(&mut self, x: i32, y: i32, [r, g, b]: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let keep = 1.0 - a;
        let p = &mut self.px[i..i + 4];
        p[0] = (f32::from(r) * a + f32::from(p[0]) * keep).round() as u8;
        p[1] = (f32::from(g) * a + f32::from(p[1]) * keep).round() as u8;
        p[2] = (f32::from(b) * a + f32::from(p[2]) * keep).round() as u8;
        p[3] = (255.0 * a + f32::from(p[3]) * keep).round() as u8;
    }

    /// Filled rectangle with subpixel edge anti-aliasing, premultiplied over the canvas.
    pub fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3], alpha: f32) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            for x in ix0..ix1 {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                self.put(x, y, color, alpha * cx * cy);
            }
        }
    }

    /// Horizontal gradient rectangle with subpixel edge anti-aliasing.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rect_grad_x(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        left: [u8; 3],
        right: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let span = (x1 - x0).max(1.0);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for x in ix0..ix1 {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            let col = [
                (f32::from(left[0]) + (f32::from(right[0]) - f32::from(left[0])) * t).round() as u8,
                (f32::from(left[1]) + (f32::from(right[1]) - f32::from(left[1])) * t).round() as u8,
                (f32::from(left[2]) + (f32::from(right[2]) - f32::from(left[2])) * t).round() as u8,
            ];
            for y in iy0..iy1 {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                self.put(x, y, col, alpha * cx * cy);
            }
        }
    }

    /// Vertical gradient rectangle with subpixel edge anti-aliasing.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rect_grad_y(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        top: [u8; 3],
        bottom: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let span = (y1 - y0).max(1.0);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let t = ((y as f32 + 0.5 - y0) / span).clamp(0.0, 1.0);
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            let col = [
                (f32::from(top[0]) + (f32::from(bottom[0]) - f32::from(top[0])) * t).round() as u8,
                (f32::from(top[1]) + (f32::from(bottom[1]) - f32::from(top[1])) * t).round() as u8,
                (f32::from(top[2]) + (f32::from(bottom[2]) - f32::from(top[2])) * t).round() as u8,
            ];
            for x in ix0..ix1 {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                self.put(x, y, col, alpha * cx * cy);
            }
        }
    }

    /// Crisp rectangular stroke outline inside `[x0..x1, y0..y1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        let t = thickness.max(1.0);
        self.fill_rect(x0, y0, x1, y0 + t, color, alpha);
        self.fill_rect(x0, y1 - t, x1, y1, color, alpha);
        self.fill_rect(x0, y0 + t, x0 + t, y1 - t, color, alpha);
        self.fill_rect(x1 - t, y0 + t, x1, y1 - t, color, alpha);
    }

    /// Filled rounded rectangle with SDF anti-aliased edges.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let sd = rounded_rect_sdf(x as f32 + 0.5, py, x0, y0, x1, y1, r);
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(x, y, color, alpha * cov);
                }
            }
        }
    }

    /// Vertical gradient rounded rectangle with SDF anti-aliased edges.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_grad_y(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        top: [u8; 3],
        bottom: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let span = (y1 - y0).max(1.0);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let t = ((py - y0) / span).clamp(0.0, 1.0);
            let col = [
                (f32::from(top[0]) + (f32::from(bottom[0]) - f32::from(top[0])) * t).round() as u8,
                (f32::from(top[1]) + (f32::from(bottom[1]) - f32::from(top[1])) * t).round() as u8,
                (f32::from(top[2]) + (f32::from(bottom[2]) - f32::from(top[2])) * t).round() as u8,
            ];
            for x in ix0..ix1 {
                let sd = rounded_rect_sdf(x as f32 + 0.5, py, x0, y0, x1, y1, r);
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(x, y, col, alpha * cov);
                }
            }
        }
    }

    /// Horizontal gradient rounded rectangle with SDF anti-aliased edges.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_grad_x(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        left: [u8; 3],
        right: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let span = (x1 - x0).max(1.0);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let t = ((px - x0) / span).clamp(0.0, 1.0);
            let col = [
                (f32::from(left[0]) + (f32::from(right[0]) - f32::from(left[0])) * t).round() as u8,
                (f32::from(left[1]) + (f32::from(right[1]) - f32::from(left[1])) * t).round() as u8,
                (f32::from(left[2]) + (f32::from(right[2]) - f32::from(left[2])) * t).round() as u8,
            ];
            for y in iy0..iy1 {
                let sd = rounded_rect_sdf(px, y as f32 + 0.5, x0, y0, x1, y1, r);
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(x, y, col, alpha * cov);
                }
            }
        }
    }

    /// Crisp rounded rectangle outline inside `[x0..x1, y0..y1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        thickness: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let half = (thickness * 0.5).max(0.5);
        let inner_r = (r - half).max(0.0);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let sd = rounded_rect_sdf(
                    x as f32 + 0.5,
                    py,
                    x0 + half,
                    y0 + half,
                    x1 - half,
                    y1 - half,
                    inner_r,
                );
                let cov = (0.5 - (sd.abs() - half)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(x, y, color, alpha * cov);
                }
            }
        }
    }

    /// Anti-aliased continuous waveform line with gentle vertical area fill underneath,
    /// clipped to the rounded rectangle `[cx0..cx1, cy0..cy1]` with radius `cr`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_wave_clipped(
        &mut self,
        pts: &[(f32, f32)],
        cx0: f32,
        cy0: f32,
        cx1: f32,
        cy1: f32,
        cr: f32,
        line_w: f32,
        line_col: [u8; 3],
        line_a: f32,
        fill_col: [u8; 3],
        fill_a: f32,
    ) {
        if pts.len() < 2 || cx1 <= cx0 || cy1 <= cy0 {
            return;
        }
        let half_w = (line_w * 0.5).max(0.5);
        let ix0 = (pts[0].0.max(cx0).floor() as i32).max(0);
        let ix1 = (pts[pts.len() - 1].0.min(cx1).ceil() as i32).min(self.w as i32);
        let iy0 = (cy0.floor() as i32).max(0);
        let iy1 = (cy1.ceil() as i32).min(self.h as i32);
        let span_y = (cy1 - cy0).max(1.0);
        let mut seg = 0usize;
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            while seg + 2 < pts.len() && pts[seg + 1].0 < px {
                seg += 1;
            }
            let (ax, ay) = pts[seg];
            let (bx, by) = pts[seg + 1];
            let dx = bx - ax;
            let t = if dx.abs() > 1e-4 { ((px - ax) / dx).clamp(0.0, 1.0) } else { 0.0 };
            let wy = ay + (by - ay) * t;
            let seg_len = dx.hypot(by - ay).max(1e-4);
            let inv_slope = seg_len / dx.abs().max(1e-4);
            let fill_h = (cy1 - wy).max(1.0);
            for y in iy0..iy1 {
                let py = y as f32 + 0.5;
                let clip_cov = (0.5 - rounded_rect_sdf(px, py, cx0, cy0, cx1, cy1, cr)).clamp(0.0, 1.0);
                if clip_cov <= 0.0 {
                    continue;
                }
                if py >= wy && fill_a > 0.0 {
                    let depth = ((py - wy) / fill_h.max(span_y * 0.35)).clamp(0.0, 1.0);
                    let fa = fill_a * (1.0 - depth * 0.85) * clip_cov;
                    if fa > 0.002 {
                        self.put(x, y, fill_col, fa);
                    }
                }
                // Perpendicular distance to the active segment (plus adjacent join check).
                let dy = (py - wy).abs();
                let mut dist = dy / inv_slope;
                if seg > 0 {
                    let (px0, py0) = pts[seg - 1];
                    let vx = ax - px0;
                    let vy = ay - py0;
                    let l2 = vx * vx + vy * vy;
                    let proj = if l2 > 1e-4 { (((px - px0) * vx + (py - py0) * vy) / l2).clamp(0.0, 1.0) } else { 0.0 };
                    dist = dist.min((px - (px0 + proj * vx)).hypot(py - (py0 + proj * vy)));
                }
                if seg + 2 < pts.len() {
                    let (nx, ny) = pts[seg + 2];
                    let vx = nx - bx;
                    let vy = ny - by;
                    let l2 = vx * vx + vy * vy;
                    let proj = if l2 > 1e-4 { (((px - bx) * vx + (py - by) * vy) / l2).clamp(0.0, 1.0) } else { 0.0 };
                    dist = dist.min((px - (bx + proj * vx)).hypot(py - (by + proj * vy)));
                }
                let stroke_cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                if stroke_cov > 0.0 && line_a > 0.0 {
                    self.put(x, y, line_col, line_a * stroke_cov * clip_cov);
                }
            }
        }
    }

    /// Anti-aliased filled circle centered at `(cx, cy)`.
    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, color: [u8; 3], alpha: f32) {
        if alpha <= 0.0 || r <= 0.0 {
            return;
        }
        let ix0 = ((cx - r - 1.0).floor() as i32).max(0);
        let iy0 = ((cy - r - 1.0).floor() as i32).max(0);
        let ix1 = ((cx + r + 1.0).ceil() as i32).min(self.w as i32);
        let iy1 = ((cy + r + 1.0).ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let dy = (y as f32 + 0.5) - cy;
            for x in ix0..ix1 {
                let sd = ((x as f32 + 0.5) - cx).hypot(dy) - r;
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(x, y, color, alpha * cov);
                }
            }
        }
    }

    /// Paints a `bar_h` top accent strip masked cleanly inside the rounded card `[x0..x1, y0..y1, r]`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_top_accent_clipped(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        bar_h: f32,
        left: [u8; 3],
        right: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 || bar_h <= 0.0 {
            return;
        }
        let bar_y1 = (y0 + bar_h).min(y1);
        let span = (x1 - x0).max(1.0);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (bar_y1.ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let cy = (bar_y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            if cy <= 0.0 {
                continue;
            }
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let sd = rounded_rect_sdf(px, py, x0, y0, x1, y1, r);
                let cov = (0.5 - sd).clamp(0.0, 1.0) * cy;
                if cov > 0.0 {
                    let t = ((px - x0) / span).clamp(0.0, 1.0);
                    let col = [
                        (f32::from(left[0]) + (f32::from(right[0]) - f32::from(left[0])) * t).round() as u8,
                        (f32::from(left[1]) + (f32::from(right[1]) - f32::from(left[1])) * t).round() as u8,
                        (f32::from(left[2]) + (f32::from(right[2]) - f32::from(left[2])) * t).round() as u8,
                    ];
                    self.put(x, y, col, alpha * cov);
                }
            }
        }
    }

    /// Horizontal gradient rectangle masked inside `[cx0..cx1, cy0..cy1, cr]`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rect_grad_x_clipped(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cx0: f32,
        cy0: f32,
        cx1: f32,
        cy1: f32,
        cr: f32,
        left: [u8; 3],
        right: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 || cx1 <= cx0 || cy1 <= cy0 {
            return;
        }
        let span = (x1 - x0).max(1.0);
        let ix0 = (x0.max(cx0).floor() as i32).max(0);
        let iy0 = (y0.max(cy0).floor() as i32).max(0);
        let ix1 = (x1.min(cx1).ceil() as i32).min(self.w as i32);
        let iy1 = (y1.min(cy1).ceil() as i32).min(self.h as i32);
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            if cx <= 0.0 {
                continue;
            }
            let t = ((px - x0) / span).clamp(0.0, 1.0);
            let col = [
                (f32::from(left[0]) + (f32::from(right[0]) - f32::from(left[0])) * t).round() as u8,
                (f32::from(left[1]) + (f32::from(right[1]) - f32::from(left[1])) * t).round() as u8,
                (f32::from(left[2]) + (f32::from(right[2]) - f32::from(left[2])) * t).round() as u8,
            ];
            for y in iy0..iy1 {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                if cy <= 0.0 {
                    continue;
                }
                let sd = rounded_rect_sdf(px, y as f32 + 0.5, cx0, cy0, cx1, cy1, cr);
                let mask = (0.5 - sd).clamp(0.0, 1.0);
                let cov = cx * cy * mask;
                if cov > 0.0 {
                    self.put(x, y, col, alpha * cov);
                }
            }
        }
    }

    /// Vertical gradient rectangle masked inside `[cx0..cx1, cy0..cy1, cr]`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rect_grad_y_clipped(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cx0: f32,
        cy0: f32,
        cx1: f32,
        cy1: f32,
        cr: f32,
        top: [u8; 3],
        bottom: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 || x1 <= x0 || y1 <= y0 || cx1 <= cx0 || cy1 <= cy0 {
            return;
        }
        let span = (y1 - y0).max(1.0);
        let ix0 = (x0.max(cx0).floor() as i32).max(0);
        let iy0 = (y0.max(cy0).floor() as i32).max(0);
        let ix1 = (x1.min(cx1).ceil() as i32).min(self.w as i32);
        let iy1 = (y1.min(cy1).ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            if cy <= 0.0 {
                continue;
            }
            let t = ((py - y0) / span).clamp(0.0, 1.0);
            let col = [
                (f32::from(top[0]) + (f32::from(bottom[0]) - f32::from(top[0])) * t).round() as u8,
                (f32::from(top[1]) + (f32::from(bottom[1]) - f32::from(top[1])) * t).round() as u8,
                (f32::from(top[2]) + (f32::from(bottom[2]) - f32::from(top[2])) * t).round() as u8,
            ];
            for x in ix0..ix1 {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                if cx <= 0.0 {
                    continue;
                }
                let sd = rounded_rect_sdf(x as f32 + 0.5, py, cx0, cy0, cx1, cy1, cr);
                let mask = (0.5 - sd).clamp(0.0, 1.0);
                let cov = cx * cy * mask;
                if cov > 0.0 {
                    self.put(x, y, col, alpha * cov);
                }
            }
        }
    }

    /// Measures `text` rasterized with `face`, `size`, `weight`.
    pub fn measure(face: Face, size: f32, weight: i32, text: &str) -> (f32, f32) {
        GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(face);
            g.cached(size, weight, text)
                .map_or((0.0, 0.0), |f| (f.0 as f32, f.1 as f32))
        })
    }

    /// Measures `(min_x, ink_w, total_w)` from the non-zero alpha bounds of rasterized glyphs.
    pub fn measure_ink(face: Face, size: f32, weight: i32, text: &str) -> (f32, f32, f32) {
        GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(face);
            let Some(found) = g.cached(size, weight, text) else {
                return (0.0, 0.0, 0.0);
            };
            let (w, h, ref mask) = *found;
            if w == 0 || h == 0 {
                return (0.0, 0.0, 0.0);
            }
            let mut min_x = w;
            let mut max_x = 0u32;
            let mut any = false;
            for yy in 0..h {
                let row = (yy * w) as usize;
                for xx in 0..w {
                    if mask[row + xx as usize] > 0 {
                        min_x = min_x.min(xx);
                        max_x = max_x.max(xx);
                        any = true;
                    }
                }
            }
            if !any {
                (0.0, 0.0, w as f32)
            } else {
                (min_x as f32, (max_x - min_x + 1) as f32, w as f32)
            }
        })
    }

    /// Draws clean anti-aliased `text` (no outer drop-halo) vertically centered around `mid_y`.
    /// Returns the drawn width in pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn text_clean(
        &mut self,
        x: f32,
        mid_y: f32,
        face: Face,
        size: f32,
        weight: i32,
        color: [u8; 3],
        alpha: f32,
        text: &str,
    ) -> f32 {
        let Some(found) = GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(face);
            g.cached(size, weight, text)
        }) else {
            return 0.0;
        };
        let (w, h, mask) = (found.0, found.1, &found.2);
        let x0 = x.round() as i32;
        let lift = if face == Face::Names && narrow_here(Face::Names) {
            size * 0.04
        } else {
            0.0
        };
        let y0 = (mid_y - h as f32 * 0.5 + lift).round() as i32;
        for yy in 0..h {
            for xx in 0..w {
                let m = mask[(yy * w + xx) as usize];
                if m > 0 {
                    self.put(
                        x0 + xx as i32,
                        y0 + yy as i32,
                        color,
                        alpha * f32::from(m) / 255.0,
                    );
                }
            }
        }
        w as f32
    }
}

/// Signed distance from `(px, py)` to the rounded box `[x0..x1, y0..y1]` with corner radius `r`.
fn rounded_rect_sdf(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
    let (ix0, iy0, ix1, iy1) = (x0 + r, y0 + r, x1 - r, y1 - r);
    let qx = px.clamp(ix0, ix1);
    let qy = py.clamp(iy0, iy1);
    let dx = (px - qx).abs();
    let dy = (py - qy).abs();
    if dx > 0.0 || dy > 0.0 {
        dx.hypot(dy) - r
    } else {
        -(px - x0).min(x1 - px).min(py - y0).min(y1 - py)
    }
}

/// Whether this thread's GDI draws `face` in one of Bahnschrift's.
fn narrow_here(face: Face) -> bool {
    face != Face::Plain
        && GDI.with(|g| {
            g.borrow()
                .as_ref()
                .is_some_and(|g| g.found.get(&face) == Some(&true))
        })
}

fn is_digit(unit: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&unit)
}

/// Whether a text is laid out digit by digit: Segoe UI's semibold digits differ in width (its
/// regular and bold ones do not). (Not with a surrogate pair, which must not be split.)
fn tabular(weight: i32, wide: &[u16]) -> bool {
    weight == 600
        && wide.iter().any(|&u| is_digit(u))
        && !wide.iter().any(|u| (0xD800..0xE000).contains(u))
}

thread_local! {
    static GDI: RefCell<Option<Gdi>> = const { RefCell::new(None) };
}

/// A memory device context with a 32-bit picture to draw text into, and the fonts made so far.
struct Gdi {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bits: *mut u8,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    bw: u32,
    bh: u32,
    fonts: Vec<((Face, u32, i32), windows_sys::Win32::Graphics::Gdi::HFONT)>,
    /// The face of the texts now, and which of the narrow ones Windows has (each asked once).
    face: Face,
    found: std::collections::HashMap<Face, bool>,
    /// Texts drawn before (labels repeat every picture; numbers often do).
    cache: std::collections::HashMap<(Face, u32, i32, String), std::rc::Rc<(u32, u32, Vec<u8>)>>,
}

impl Drop for Gdi {
    /// The painting thread ends with its panel: what it made is given back.
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject};
        // SAFETY: our DC, deleted first so that nothing of ours is selected into a live one,
        // then the bitmap and the fonts we made; none is used after.
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            for &(_, font) in &self.fonts {
                DeleteObject(font);
            }
        }
    }
}

impl Gdi {
    fn new() -> Gdi {
        use windows_sys::Win32::Graphics::Gdi::*;
        let (bw, bh) = (4096u32, 512u32);
        // SAFETY: a memory DC and a DIB section of our own, selected into it for the run.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = bw as i32;
            bi.bmiHeader.biHeight = -(bh as i32);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            Gdi {
                dc,
                bits: bits.cast(),
                bitmap: bmp,
                bw,
                bh,
                fonts: Vec::new(),
                face: Face::Plain,
                found: std::collections::HashMap::new(),
                cache: std::collections::HashMap::new(),
            }
        }
    }

    /// The face for the texts from here on: `face` if Windows gives it (it gives another for a
    /// name it has not got, which is asked back), else Segoe UI.
    fn choose(&mut self, face: Face) {
        use windows_sys::Win32::Graphics::Gdi::GetTextFaceW;
        if face != Face::Plain && !self.found.contains_key(&face) {
            self.face = face;
            self.font(20.0, 400);
            let mut name = [0u16; 64];
            // SAFETY: our DC, with the font just selected; the buffer and its length.
            let n = unsafe { GetTextFaceW(self.dc, name.len() as i32, name.as_mut_ptr()) };
            let got = String::from_utf16_lossy(&name[..(n.max(0) as usize).min(name.len())]);
            self.found
                .insert(face, got.trim_end_matches('\0') == face.name());
        }
        let here = self.found.get(&face) == Some(&true);
        self.face = if here { face } else { Face::Plain };
    }

    fn font(&mut self, size: f32, weight: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        let key = (self.face, size.round() as u32, weight);
        let font = match self.fonts.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                let face: Vec<u16> = self.face.name().encode_utf16().chain([0]).collect();
                // SAFETY: a plain font creation; kept for the run.
                let f = unsafe {
                    CreateFontW(
                        -(key.1 as i32),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        u32::from(DEFAULT_CHARSET),
                        u32::from(OUT_TT_PRECIS),
                        u32::from(CLIP_DEFAULT_PRECIS),
                        u32::from(ANTIALIASED_QUALITY),
                        u32::from(VARIABLE_PITCH | FF_SWISS),
                        face.as_ptr(),
                    )
                };
                self.fonts.push((key, f));
                f
            }
        };
        // SAFETY: our DC and a font of ours.
        unsafe { SelectObject(self.dc, font) };
    }

    /// How many times as large a text of `size` is drawn before it is brought down: GDI fits
    /// small letters to the pixels, which opened holes in words ("Tem p"); drawn large and
    /// averaged down they keep their shapes. Less for a text too tall for the picture.
    fn times(&self, size: f32) -> u32 {
        (self.bh / (size.round().max(1.0) as u32 * 2)).clamp(1, 4)
    }

    /// Where each character of `wide` goes in the font selected when every digit takes the same
    /// room (a narrower one in its middle), and the whole width: a live figure
    /// keeps its size and place as it changes.
    fn places(&self, wide: &[u16]) -> (Vec<i32>, u32) {
        use windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W;
        let width = |unit: u16| {
            let mut sz = windows_sys::Win32::Foundation::SIZE::default();
            // SAFETY: our DC; one character.
            unsafe { GetTextExtentPoint32W(self.dc, &unit, 1, &mut sz) };
            sz.cx.max(0)
        };
        let cell = (u16::from(b'0')..=u16::from(b'9'))
            .map(width)
            .max()
            .unwrap_or(0);
        let mut x = 0;
        let places = wide
            .iter()
            .map(|&unit| {
                let own = width(unit);
                let room = if is_digit(unit) { cell } else { own };
                let at = x + (room - own) / 2;
                x += room;
                at
            })
            .collect();
        (places, x.max(0) as u32)
    }

    /// [`Gdi::draw`], kept: a text drawn before is not drawn again.
    fn cached(
        &mut self,
        size: f32,
        weight: i32,
        text: &str,
    ) -> Option<std::rc::Rc<(u32, u32, Vec<u8>)>> {
        let key = (
            self.face,
            (size * 4.0).round() as u32,
            weight,
            text.to_owned(),
        );
        if let Some(found) = self.cache.get(&key) {
            return Some(found.clone());
        }
        if self.cache.len() > 2000 {
            self.cache.clear();
        }
        let made = std::rc::Rc::new(self.draw(size, weight, text)?);
        self.cache.insert(key, made.clone());
        Some(made)
    }

    /// The text's coverage, one byte a pixel: (width, height, mask).
    fn draw(&mut self, size: f32, weight: i32, text: &str) -> Option<(u32, u32, Vec<u8>)> {
        use windows_sys::Win32::Graphics::Gdi::*;
        if self.dc.is_null() || self.bits.is_null() || text.is_empty() {
            return None;
        }
        let times = self.times(size);
        self.font(size.round() * times as f32, weight);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = windows_sys::Win32::Foundation::SIZE::default();
        // SAFETY: our DC, its DIB's memory (bw x bh x 4 bytes), the string and its length.
        unsafe {
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut sz);
            let places = (matches!(self.face, Face::Plain | Face::Ui) && tabular(weight, &wide))
                .then(|| self.places(&wide));
            if let Some((_, total)) = &places {
                sz.cx = *total as i32;
            }
            // The picture's size once brought down (a little room right and under for what
            // reaches past the text's own), and the large one that gives it.
            let (w, h) = (
                ((sz.cx.max(1) as u32).div_ceil(times) + 4).min(self.bw / times),
                ((sz.cy.max(1) as u32).div_ceil(times) + 2).min(self.bh / times),
            );
            let (lw, lh) = (w * times, h * times);
            for row in 0..lh {
                std::ptr::write_bytes(
                    self.bits.add((row * self.bw * 4) as usize),
                    0,
                    (lw * 4) as usize,
                );
            }
            if let Some((places, _)) = &places {
                for (unit, &at) in wide.iter().zip(places) {
                    TextOutW(self.dc, at, 0, unit, 1);
                }
            } else {
                TextOutW(self.dc, 0, 0, wide.as_ptr(), wide.len() as i32);
            }
            GdiFlush();
            let mut sum = vec![0u32; (w * h) as usize];
            for row in 0..lh {
                for col in 0..lw {
                    let p = self.bits.add(((row * self.bw + col) * 4) as usize);
                    let cover = (*p).max(*p.add(1)).max(*p.add(2));
                    sum[((row / times) * w + col / times) as usize] += u32::from(cover);
                }
            }
            // (Thin strokes averaged down look faint: lifted a little.)
            let whole = (times * times * 255) as f32;
            let mask = sum
                .iter()
                .map(|&v| ((v as f32 / whole).powf(0.8) * 255.0).round() as u8)
                .collect();
            Some((w, h, mask))
        }
    }
}

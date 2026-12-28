//! The pieces the panels share, each drawn into a rectangle it is given.

use crate::canvas::Canvas;
use crate::geometry::{Point, Rect};
use crate::text::{self, Face, TextStyle};
use crate::theme::{Rgb, Theme};
use crate::{KeyHint, Vram};

const CONTROL_RADIUS: f32 = 7.0;
const BORDER: f32 = 1.0;
const WHITE: Rgb = Rgb::hex(0xffffff);

fn centered(canvas: &mut Canvas, rect: Rect, label: &str, style: TextStyle, colour: Rgb) {
    // Allow for rounding when the view adds padding and we subtract it.
    let label = text::fit(label, style, rect.width + 0.001);
    let x = rect.center().x - text::measure(&label, style) / 2.0;
    let y = text::baseline(rect.center().y, style);
    canvas.text(Point::new(x, y), &label, style, colour);
}

/// Warm peach highlight for Hurricane's signature neon-pink → sunset-peach gradients.
pub fn accent_hi(theme: &Theme) -> Rgb {
    if *theme == Theme::HURRICANE {
        Rgb::hex(0xff9f68)
    } else {
        theme.accent.mix(WHITE, 0.38)
    }
}

/// Compact Hurricane Studio rounded pill badge (surface fill + hairline outline + upright text).
pub fn pill(
    canvas: &mut Canvas,
    rect: Rect,
    bg: Rgb,
    border: Rgb,
    ink: Rgb,
    label: &str,
    style: TextStyle,
) {
    let radius = (rect.height * 0.30).clamp(4.0, 7.0);
    canvas.rounded(rect, radius, bg);
    canvas.outline(rect, radius, BORDER, border);
    centered(canvas, rect.inset(5.0), label, style, ink);
}

/// The Hurricane 5-petal neon rose→peach cyclone swirl (no heavy box border — clean floating mark).
pub fn logo(canvas: &mut Canvas, theme: &Theme, at: Point, size: f32) {
    if !size.is_finite() || size <= 0.0 {
        return;
    }
    let center = Point::new(at.x + size * 0.5, at.y + size * 0.5);
    let r = size * 0.48;
    let c0 = if *theme == Theme::HURRICANE { Rgb::hex(0xff5fa2) } else { theme.accent.mix(WHITE, 0.28) };
    let c1 = theme.accent;
    let c2 = accent_hi(theme);
    for petal in 0..5 {
        let base_a = petal as f32 * std::f32::consts::TAU / 5.0 - 0.55;
        for step in 0..9 {
            let t = step as f32 / 8.0;
            let ang = base_a + t * 1.18;
            let rad = r * (0.24 + 0.68 * t);
            let px = center.x + ang.cos() * rad;
            let py = center.y + ang.sin() * rad;
            let dot_r = (r * (0.26 - 0.14 * t)).max(r * 0.085);
            let col = if t < 0.5 { c0.mix(c1, t * 2.0) } else { c1.mix(c2, (t - 0.5) * 2.0) };
            canvas.circle(Point::new(px, py), dot_r, col);
        }
    }
    // Crisp plum eye with bright rose ring matching the SVG emblem.
    let ring = if *theme == Theme::HURRICANE { Rgb::hex(0xff7ab3) } else { theme.accent.mix(WHITE, 0.35) };
    canvas.circle(center, r * 0.27, ring);
    canvas.circle(center, r * 0.17, theme.bg);
}

const CAP_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 12.0);
const CAP_HEIGHT: f32 = 20.0;
const CAP_MIN: f32 = 22.0;
const CAP_PADDING: f32 = 6.0;
const CAP_RADIUS: f32 = 4.5;
const ARROW_LENGTH: f32 = 10.0;
const ARROW_HEAD: f32 = 2.2;
const ARROW_STROKE: f32 = 1.2;
const CAP_LABEL_MAX: f32 = 120.0;
const HINT_STYLE: TextStyle = TextStyle::new(Face::Regular, 14.0);
const HINT_GAP: f32 = 4.0;
const ACTION_MAX: f32 = 240.0;

fn arrow(key: &str) -> Option<Point> {
    match key {
        "Up" | "↑" => Some(Point::new(0.0, -1.0)),
        "Down" | "↓" => Some(Point::new(0.0, 1.0)),
        "Left" | "←" => Some(Point::new(-1.0, 0.0)),
        "Right" | "→" => Some(Point::new(1.0, 0.0)),
        _ => None,
    }
}

fn cap_width(key: &str) -> f32 {
    if let Some(d) = arrow(key) {
        if d.x == 0.0 { CAP_MIN } else { CAP_STYLE.size + CAP_PADDING * 2.0 }
    } else {
        (text::measure(key, CAP_STYLE).min(CAP_LABEL_MAX) + CAP_PADDING * 2.0).max(CAP_MIN)
    }
}

/// A key cap, its left and middle at `at`; its width.
pub fn key_cap(canvas: &mut Canvas, theme: &Theme, at: Point, key: &str) -> f32 {
    let rect = Rect::new(at.x, at.y - CAP_HEIGHT / 2.0, cap_width(key), CAP_HEIGHT);
    canvas.rounded(rect, CAP_RADIUS, theme.surface);
    canvas.outline(rect, CAP_RADIUS, BORDER, theme.line_strong);
    if let Some(d) = arrow(key) {
        let c = rect.center();
        let p = |along: f32, across: f32| {
            Point::new(c.x + d.x * along - d.y * across, c.y + d.y * along + d.x * across)
        };
        let half = ARROW_LENGTH / 2.0;
        let tip = p(half, 0.0);
        let wing = |side| p(half - ARROW_HEAD, side);
        canvas.line(&[p(-half, 0.0), tip], ARROW_STROKE, theme.fg);
        canvas.line(&[wing(-ARROW_HEAD), tip, wing(ARROW_HEAD)], ARROW_STROKE, theme.fg);
    } else {
        centered(canvas, rect.inset(CAP_PADDING), key, CAP_STYLE, theme.fg);
    }
    rect.width
}

/// The caps of `hint` and what they do, from `at` (left, middle); the width.
pub fn key_hint(canvas: &mut Canvas, theme: &Theme, at: Point, hint: &KeyHint) -> f32 {
    let mut width = 0.0;
    for key in &hint.keys {
        width += key_cap(canvas, theme, Point::new(at.x + width, at.y), key) + HINT_GAP;
    }
    let action = text::fit(&hint.action, HINT_STYLE, ACTION_MAX);
    let baseline = Point::new(at.x + width, text::baseline(at.y, HINT_STYLE));
    width + canvas.text(baseline, &action, HINT_STYLE, theme.muted)
}

/// The width [`key_hint`] takes.
pub fn key_hint_width(hint: &KeyHint) -> f32 {
    let caps: f32 = hint.keys.iter().map(|key| cap_width(key) + HINT_GAP).sum();
    caps + text::measure(&text::fit(&hint.action, HINT_STYLE, ACTION_MAX), HINT_STYLE)
}

const SLAB_RADIUS: f32 = 5.0;
const SLAB_HIGHLIGHT: f32 = 0.24;

/// A leaning accent slab, the mark of what is chosen.
pub fn accent_slab(canvas: &mut Canvas, theme: &Theme, rect: Rect) {
    canvas.slab(rect, SLAB_RADIUS, theme.accent.mix(WHITE, SLAB_HIGHLIGHT), theme.accent);
}

const STEP_ARROW: f32 = 34.0;
const STEP_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 15.0);
const CHEVRON_SCALE: f32 = 14.0 / 16.0;
const PIP_WIDTH: f32 = 12.0;
const PIP_HEIGHT: f32 = 3.0;
const PIP_GAP: f32 = 3.0;
const PIP_BOTTOM: f32 = 5.0;
const PIP_LIMIT: usize = 7;

/// The parts of a stepper, shared by drawing and hit testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StepperParts {
    pub previous: Rect,
    pub value: Rect,
    pub next: Rect,
}

pub fn stepper_parts(rect: Rect) -> StepperParts {
    let width = rect.width.max(0.0);
    let side = STEP_ARROW.min(width / 2.0);
    let value = Rect::new(rect.x + side, rect.y, width - side * 2.0, rect.height);
    StepperParts {
        previous: Rect::new(rect.x, rect.y, side, rect.height),
        value,
        next: Rect::new(value.right(), rect.y, side, rect.height),
    }
}

/// What a stepper shows. `pips` is the chosen index and the count; up to
/// seven choices get a mark each.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stepper<'a> {
    pub value: &'a str,
    pub pips: (usize, usize),
    pub previous: bool,
    pub next: bool,
    /// The arrow under the pointer: -1, 1 or neither.
    pub hover: i8,
    /// Drawn on the selected row.
    pub selected: bool,
}

pub fn stepper(canvas: &mut Canvas, theme: &Theme, rect: Rect, stepper: &Stepper) {
    let parts = stepper_parts(rect);
    let bg = if stepper.selected { theme.rail().mix(theme.panel, 0.45) } else { theme.panel };
    let border = if stepper.selected { theme.accent } else { theme.line };
    canvas.rounded(rect, CONTROL_RADIUS, bg);
    canvas.outline(rect, CONTROL_RADIUS, BORDER, border);
    for (part, enabled, direction) in [(parts.previous, stepper.previous, -1), (parts.next, stepper.next, 1)] {
        let colour = if !enabled {
            bg.mix(theme.muted, 0.28)
        } else if stepper.hover == direction {
            canvas.rounded(part, CONTROL_RADIUS, theme.hover);
            theme.fg
        } else if stepper.selected {
            theme.peach()
        } else {
            theme.muted
        };
        let c = part.center();
        let dx = CHEVRON_SCALE * f32::from(direction);
        let dy = CHEVRON_SCALE * 5.0;
        let points = [
            Point::new(c.x - 2.0 * dx, c.y - dy),
            Point::new(c.x + 3.0 * dx, c.y),
            Point::new(c.x - 2.0 * dx, c.y + dy),
        ];
        canvas.clipped(part, |canvas| canvas.line(&points, 2.0 * CHEVRON_SCALE, colour));
    }

    let (index, count) = stepper.pips;
    let pips = (1..=PIP_LIMIT).contains(&count);
    let mut label = parts.value;
    // The two line boxes are 27 and 33 units high in the 34-unit control.
    label.height = (label.height - if pips { 7.0 } else { 1.0 }).max(0.0);
    let value_ink = if stepper.selected { theme.peach() } else { theme.fg };
    centered(canvas, label, stepper.value, STEP_STYLE, value_ink);
    if pips {
        let pitch = PIP_WIDTH + PIP_GAP;
        let start = rect.center().x - (count as f32 * pitch - PIP_GAP) / 2.0;
        let y = rect.bottom() - PIP_BOTTOM - PIP_HEIGHT;
        canvas.clipped(parts.value, |canvas| {
            for i in 0..count {
                let pip = Rect::new(start + i as f32 * pitch, y, PIP_WIDTH, PIP_HEIGHT);
                if i == index {
                    canvas.grad_x(pip, PIP_HEIGHT / 2.0, theme.accent, accent_hi(theme));
                } else {
                    canvas.rounded(pip, PIP_HEIGHT / 2.0, theme.line_strong);
                }
            }
        });
    }
}

const SWITCH_INSET: f32 = 3.0;

pub fn switch(canvas: &mut Canvas, theme: &Theme, rect: Rect, on: bool) {
    let end = rect.height.min(rect.width).max(0.0) / 2.0;
    let x = if on { rect.right() - end } else { rect.x + end };
    if on {
        canvas.grad_x(rect, end, theme.accent, theme.pink_ink());
    } else {
        canvas.rounded(rect, end, theme.surface);
        canvas.outline(rect, end, BORDER, theme.line_strong);
    }
    let knob = Point::new(x, rect.center().y);
    canvas.circle(knob, (end - SWITCH_INSET).max(0.0), if on { WHITE } else { theme.muted });
}

const THUMB_RADIUS: f32 = 8.5;
const TRACK_HEIGHT: f32 = 5.0;

fn unit(fraction: f32) -> f32 {
    fraction.max(0.0).min(1.0)
}

fn slider_travel(rect: Rect) -> (f32, f32) {
    let width = rect.width.max(0.0);
    let radius = THUMB_RADIUS.min(width / 2.0);
    (rect.x + radius, width - radius * 2.0)
}

/// A slider's track in `rect`, its knob at `fraction` (0 to 1).
pub fn slider(canvas: &mut Canvas, theme: &Theme, rect: Rect, fraction: f32) {
    let (start, travel) = slider_travel(rect);
    let middle = rect.center().y;
    let x = start + travel * unit(fraction);
    let height = TRACK_HEIGHT.min(rect.height.max(0.0));
    let track = Rect::new(rect.x, middle - height / 2.0, rect.width, height);
    canvas.rounded(track, height / 2.0, theme.surface);
    canvas.outline(track, height / 2.0, BORDER, theme.line_strong);
    let filled = Rect { width: x - rect.x, ..track };
    canvas.grad_x(filled, height / 2.0, theme.accent, accent_hi(theme));
    canvas.circle(Point::new(x, middle), THUMB_RADIUS.min(rect.width.min(rect.height).max(0.0) / 2.0), theme.fg);
}

/// The fraction a pointer at `x` means on the slider in `rect`.
pub fn slider_fraction(rect: Rect, x: f32) -> f32 {
    let (start, travel) = slider_travel(rect);
    if travel > 0.0 { unit((x - start) / travel) } else { 0.0 }
}

/// How a button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonLook {
    Plain,
    /// A key binding: a button with a line around it.
    Key,
    /// Waiting for a key.
    Listening,
}

pub(crate) const BUTTON_STYLE: TextStyle = TextStyle::new(Face::SemiBold, 15.5);
pub(crate) const BUTTON_PADDING: f32 = 14.0;
const KEY_PADDING: f32 = 12.0;

pub fn button(
    canvas: &mut Canvas, theme: &Theme, rect: Rect, label: &str, look: ButtonLook, hover: bool, selected: bool,
) {
    let colour = if look == ButtonLook::Listening {
        canvas.grad_x(rect, CONTROL_RADIUS, theme.accent, theme.accent_deep());
        WHITE
    } else {
        let bg = if hover { theme.hover } else if selected { theme.rail().mix(theme.panel, 0.5) } else { theme.surface };
        canvas.rounded(rect, CONTROL_RADIUS, bg);
        let rim = if selected { theme.accent } else if look == ButtonLook::Key || hover { theme.line_strong } else { theme.line };
        canvas.outline(rect, CONTROL_RADIUS, BORDER, rim);
        if selected { theme.peach() } else { theme.fg }
    };
    let padding = if look == ButtonLook::Plain { BUTTON_PADDING } else { KEY_PADDING };
    let inner = Rect::new(rect.x + padding, rect.y, (rect.width - padding * 2.0).max(0.0), rect.height);
    centered(canvas, inner, label, BUTTON_STYLE, colour);
}

/// A smooth rounded pill meter filled to `fraction` with custom horizontal gradient stops.
pub fn meter_grad(canvas: &mut Canvas, theme: &Theme, rect: Rect, fraction: f32, left: Rgb, right: Rgb) {
    let radius = (rect.height * 0.5).max(2.0);
    let track = if *theme == Theme::HURRICANE { Rgb::hex(0x26163b) } else { theme.surface };
    canvas.rounded(rect, radius, track);
    let fill_w = rect.width * unit(fraction);
    if fill_w > 0.5 {
        let filled = Rect { width: fill_w.max(rect.height.min(rect.width)), ..rect };
        canvas.clipped(Rect { width: fill_w, ..rect }, |canvas| {
            canvas.grad_x(filled, radius, left, right);
        });
    }
}

/// A thin bar filled to `fraction`.
pub fn meter(canvas: &mut Canvas, theme: &Theme, rect: Rect, fraction: f32, accent: bool) {
    if accent {
        meter_grad(canvas, theme, rect, fraction, theme.accent, accent_hi(theme));
    } else {
        meter_grad(canvas, theme, rect, fraction, theme.warn, theme.danger);
    }
}

const SEGMENT_RADIUS: f32 = 3.0;
const SEGMENT_GAP: f32 = 1.0;
const MARK_WIDTH: f32 = 3.0;
const MARK_EXTRA: f32 = 3.0;
const MARK_GAP: f32 = 2.0;
const MARK_RADIUS: f32 = 2.0;

/// Smooth rounded Vice-Rose → Sunset-Peach pill VRAM bar (with emerald budget marker) when
/// no detailed pool breakdown is present and usage is within budget; otherwise delegates to
/// [`vram_bar`] for per-pool segments or over-budget warning coloring.
pub fn vram_bar_smooth(canvas: &mut Canvas, theme: &Theme, rect: Rect, vram: &Vram) {
    if !(rect.width >= MARK_WIDTH && rect.height > 0.0) {
        return;
    }
    let limit = vram.target.filter(|&n| n > 0).unwrap_or(vram.budget);
    let warning = limit > 0 && vram.used > limit;
    if !vram.pools.is_empty() || warning {
        vram_bar(canvas, theme, rect, vram);
        return;
    }
    let scale = u128::from(vram.budget.max(vram.used)).max(1);
    let frac = (u128::from(vram.used).min(scale) as f32 / scale as f32).clamp(0.0, 1.0);
    let radius = (rect.height * 0.5).max(3.0);
    let track = if *theme == Theme::HURRICANE { Rgb::hex(0x26163b) } else { theme.surface };
    canvas.rounded(rect, radius, track);
    let fill_w = rect.width * frac;
    if fill_w > 0.5 {
        let [s0, _s1, s2] = theme.sunset_stops();
        canvas.clipped(Rect::new(rect.x, rect.y, fill_w, rect.height), |canvas| {
            canvas.grad_x(rect, radius, s0, s2);
        });
    }
    if limit > 0 {
        let mark_frac = if vram.target.is_some_and(|t| t > 0) {
            (u128::from(limit).min(scale) as f32 / scale as f32).clamp(0.0, 1.0)
        } else {
            0.88
        };
        let mx = (rect.x + rect.width * mark_frac).min(rect.right() - 2.0);
        canvas.rounded(Rect::new(mx, rect.y - 1.5, 2.0, rect.height + 3.0), 1.0, theme.ok);
    }
}

/// The card's memory: its pools as segments from bright to dim, and a mark
/// at the target.
pub fn vram_bar(canvas: &mut Canvas, theme: &Theme, rect: Rect, vram: &Vram) {
    if !(rect.width >= MARK_WIDTH && rect.height > 0.0) {
        return;
    }
    // The pools and the driver's figure can come from different samples.
    let total: u128 = vram.pools.iter().map(|pool| u128::from(pool.bytes)).sum();
    let scale = total.max(u128::from(vram.budget.max(vram.used))).max(1);
    let position = |bytes: u128| rect.x + rect.width * (bytes.min(scale) as f32 / scale as f32);
    let limit = vram.target.filter(|&n| n > 0).unwrap_or(vram.budget);
    let warning = limit > 0 && vram.used > limit;
    let mark = position(u128::from(limit)).min(rect.right() - MARK_WIDTH);

    // Leave the marker's ring unpainted so it matches the panel under the bar.
    let paint = |canvas: &mut Canvas, left: f32, right: f32, colour| {
        if right <= left {
            return;
        }
        let span = Rect::new(left, rect.y, right - left, rect.height);
        canvas.clipped(span, |canvas| canvas.rounded(rect, SEGMENT_RADIUS, colour));
    };
    let span = |canvas: &mut Canvas, left: f32, right: f32, colour| {
        if limit > 0 {
            paint(canvas, left, right.min(mark - MARK_GAP), colour);
            paint(canvas, left.max(mark + MARK_WIDTH + MARK_GAP), right, colour);
        } else {
            paint(canvas, left, right, colour);
        }
    };

    let mut bytes = 0;
    let mut x = rect.x;
    for (i, pool) in vram.pools.iter().enumerate() {
        bytes += u128::from(pool.bytes);
        let end = position(bytes);
        let colour = if warning { theme.warn } else { segment_colour(theme, i, vram.pools.len()) };
        span(canvas, x, end - SEGMENT_GAP, colour);
        span(canvas, x.max(end - SEGMENT_GAP), end, theme.bg);
        x = end;
    }
    // The driver may report usage even when no pool breakdown is available.
    let used = position(u128::from(vram.used));
    span(canvas, x, used, if warning { theme.warn } else { theme.fg });
    span(canvas, x.max(used), rect.right(), theme.line_strong);
    if limit > 0 {
        let marker = Rect::new(mark, rect.y - MARK_EXTRA, MARK_WIDTH, rect.height + 2.0 * MARK_EXTRA);
        canvas.rounded(marker, MARK_RADIUS, theme.accent);
    }
}

/// The colour of segment `index` of `count`, for a legend beside the bar.
pub fn segment_colour(theme: &Theme, index: usize, count: usize) -> Rgb {
    const SHADES: [f32; 6] = [1.0, 0.78, 0.60, 0.46, 0.35, 0.26];
    let i = index.min(count.saturating_sub(1)).min(SHADES.len() - 1);
    theme.bg.mix(theme.fg, SHADES[i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Pool, Size};

    #[test]
    fn stepper_parts_tile_the_control_even_when_narrow() {
        for width in [0.0, 25.0, 68.0, 232.0] {
            let rect = Rect::new(7.5, 20.0, width, 34.0);
            let parts = stepper_parts(rect);
            let regions = [parts.previous, parts.value, parts.next];
            assert_eq!(parts.previous.x, rect.x);
            assert_eq!(parts.previous.right(), parts.value.x);
            assert_eq!(parts.value.right(), parts.next.x);
            assert_eq!(parts.next.right(), rect.right());
            for region in regions {
                assert_eq!((region.y, region.height), (rect.y, rect.height));
                assert!(region.width >= 0.0);
            }
        }
    }

    #[test]
    fn slider_tracks_the_thumb_and_clamps_during_drag() {
        let rect = Rect::new(10.5, 10.0, 164.0, 24.0);
        let (start, travel) = slider_travel(rect);
        for fraction in [0.0, 0.25, 0.5, 0.73, 1.0] {
            let x = start + travel * fraction;
            assert!((slider_fraction(rect, x) - fraction).abs() < 1e-6);
        }
        assert_eq!(slider_fraction(rect, -100.0), 0.0);
        assert_eq!(slider_fraction(rect, 500.0), 1.0);
        assert_eq!(slider_fraction(rect, f32::NAN), 0.0);
        assert_eq!(slider_fraction(Rect::default(), 10.0), 0.0);
    }

    #[test]
    fn vram_fits_all_pools_even_when_the_sum_exceeds_the_counter_range() {
        let theme = Theme::EMBER;
        let mut canvas = Canvas::new(Size::new(120.0, 20.0), 1.0, theme.panel);
        let bar = Rect::new(10.0, 6.0, 100.0, 8.0);
        let pool = Pool { name: String::new(), bytes: u64::MAX };
        let vram = Vram { budget: u64::MAX, pools: vec![pool; 2], ..Vram::default() };
        vram_bar(&mut canvas, &theme, bar, &vram);
        let picture = canvas.finish(0.0);
        for row in picture.pixels.chunks_exact(120) {
            assert!(row[..10].iter().chain(&row[110..]).all(|&pixel| pixel == theme.panel.0));
        }
        let middle = &picture.pixels[10 * 120..];
        assert_eq!(middle[20], theme.fg.0);
        assert_eq!(middle[58], theme.panel.0);
        assert_eq!(middle[60], theme.accent.0);
        assert_eq!(middle[90], segment_colour(&theme, 1, 2).0);
    }

    #[test]
    fn over_target_usage_without_pools_keeps_the_marker_and_gap() {
        let theme = Theme::EMBER;
        let mut canvas = Canvas::new(Size::new(100.0, 16.0), 1.0, theme.bg);
        let vram = Vram { budget: 100, target: Some(50), used: 80, pools: vec![] };
        vram_bar(&mut canvas, &theme, Rect::new(0.0, 4.0, 100.0, 8.0), &vram);
        let picture = canvas.finish(0.0);
        let row = &picture.pixels[8 * 100..];
        assert_eq!(row[30], theme.warn.0);
        assert_eq!(row[49], theme.bg.0);
        assert_eq!(row[51], theme.accent.0);
        assert_eq!(row[54], theme.bg.0);
        assert_eq!(row[79], theme.warn.0);
        assert_eq!(row[80], theme.line_strong.0);
    }
}

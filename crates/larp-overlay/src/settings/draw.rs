use super::layout::*;
use super::{Control, Row, Setting, SettingsView, Target, SIZE};
use crate::text::{baseline, fit, measure, Face, TextStyle};
use crate::widgets::{self, ButtonLook, Stepper};
use crate::{Canvas, Picture, Point, Rect, Rgb, Theme, Vram};

#[derive(Clone, Copy)]
struct Frame {
    ox: f32,
    oy: f32,
    vp_w: f32,
    vp_h: f32,
}

impl Frame {
    fn rect(self, r: Rect) -> Rect {
        Rect::new(self.ox + r.x, self.oy + r.y, r.width, r.height)
    }

    fn pt(self, p: Point) -> Point {
        Point::new(self.ox + p.x, self.oy + p.y)
    }

    fn x(self, x: f32) -> f32 {
        self.ox + x
    }

    fn y(self, y: f32) -> f32 {
        self.oy + y
    }
}

pub(super) fn panel_in_viewport(
    view: &SettingsView,
    theme: &Theme,
    scale: f32,
    opacity: u32,
    viewport: (u32, u32),
    origin: (u32, u32),
) -> Picture {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let mut canvas = Canvas::fullscreen_backdrop(viewport, scale, theme.bg, theme.accent, opacity);
    let f = Frame {
        ox: origin.0 as f32 / scale,
        oy: origin.1 as f32 / scale,
        vp_w: viewport.0 as f32 / scale,
        vp_h: viewport.1 as f32 / scale,
    };
    header(&mut canvas, theme, view, f);
    left_card(&mut canvas, theme, view, f);
    if let Some(memory) = &view.vram {
        vram(&mut canvas, theme, memory, f);
    }
    if view.info != Default::default() {
        info(&mut canvas, theme, view, f);
    }
    footer(&mut canvas, theme, view, f);
    canvas.finish(0.0)
}

fn text(c: &mut Canvas, x: f32, y: f32, s: &str, style: TextStyle, colour: Rgb) -> f32 {
    c.text(Point::new(x, baseline(y, style)), s, style, colour)
}

fn centred(c: &mut Canvas, rect: Rect, s: &str, style: TextStyle, colour: Rgb) {
    let s = fit(s, style, rect.width);
    text(c, rect.center().x - measure(&s, style) / 2.0, rect.center().y, &s, style, colour);
}

fn header(c: &mut Canvas, t: &Theme, view: &SettingsView, f: Frame) {
    // Full-bleed dark-plum studio header band across the entire viewport width.
    let bar_bg = t.bg.mix(Rgb::hex(0x000000), 0.28);
    let brand_bottom = f.y(BRAND_HEIGHT);
    c.surface(Rect::new(0.0, 0.0, f.vp_w, brand_bottom), 0.0, bar_bg);
    // Signature 2.6px Vice-rose pink -> peach gradient top edge across full screen.
    c.grad_x(Rect::new(0.0, 0.0, f.vp_w, 2.6), 0.0, t.accent, widgets::accent_hi(t));
    c.fill(Rect::new(0.0, brand_bottom - 1.0, f.vp_w, 1.0), t.line);

    let logo = f.rect(LOGO);
    let y = logo.center().y;
    widgets::logo(c, t, Point::new(logo.x, logo.y), logo.width);
    let brand_style = TextStyle::new(Face::Bold, 20.5);
    let mut x = logo.right() + 12.0;
    x += text(c, x, y, "HURRICANE", brand_style, t.fg);
    // Signature Vice-rose vertical bar separating HURRICANE | VICE.
    x += 9.0;
    c.rounded(Rect::new(x, y - 9.0, 2.2, 18.0), 1.0, t.accent);
    x += 11.0;
    x += text(c, x, y, "VICE", brand_style, t.fg);

    let short = view.version.strip_prefix("Hurricane-").unwrap_or(&view.version);
    if !short.is_empty() {
        x += 12.0;
        let ver_style = TextStyle::new(Face::SemiBold, 12.5);
        let ver_w = (measure(short, ver_style) + 16.0).min(120.0);
        let ver_rect = Rect::new(x, y - 11.0, ver_w, 22.0);
        widgets::pill(c, ver_rect, t.surface, t.line_strong, widgets::accent_hi(t), short, ver_style);
        x = ver_rect.right();
    }
    x += 14.0;
    c.fill(Rect::new(x, y - 8.0, 1.0, 16.0), t.line_strong);
    x += 13.0;
    text(c, x, y, "Settings", TextStyle::new(Face::SemiBold, 15.5), t.muted);

    // Right side: Close [Esc] + crisp live FPS pill.
    let close = f.rect(CLOSE);
    let hover = view.hover == Some(Target::Close);
    if hover {
        c.rounded(close, 7.0, t.surface);
        c.outline(close, 7.0, 1.0, t.line_strong);
    } else {
        c.surface(close, 7.0, t.panel);
        c.outline(close, 7.0, 1.0, t.line);
    }
    let close_style = TextStyle::new(Face::SemiBold, 14.5);
    let cy = close.center().y;
    let cx = close.x + 12.0;
    let cw = text(c, cx, cy, "Close", close_style, if hover { t.fg } else { t.muted });
    widgets::key_cap(c, t, Point::new(cx + cw + 8.0, cy), "Esc");

    if let Some(fps) = view.fps.filter(|v| v.is_finite() && *v >= 0.0) {
        let num_style = TextStyle::new(Face::Bold, 15.0);
        let unit_style = TextStyle::new(Face::SemiBold, 12.0);
        let digits = format!("{fps:.0}");
        let pw = 11.0 + 7.0 + 7.0 + measure(&digits, num_style) + 4.0 + measure("FPS", unit_style) + 12.0;
        let pr = Rect::new(close.x - 14.0 - pw, y - 13.0, pw, 26.0);
        c.rounded(pr, 7.0, t.panel);
        c.outline(pr, 7.0, 1.0, t.line_strong);
        c.circle(Point::new(pr.x + 12.0, pr.center().y), 3.2, t.ok);
        let nx = pr.x + 22.0;
        let nw = text(c, nx, pr.center().y, &digits, num_style, t.fg);
        text(c, nx + nw + 4.0, pr.center().y + 0.5, "FPS", unit_style, t.muted);
    }

    // Full-bleed horizontal studio tab strip (upright clean pills + pink -> peach underline).
    let tab_bar = Rect::new(0.0, brand_bottom, f.vp_w, TAB_BAR.height);
    c.surface(tab_bar, 0.0, t.bg.mix(Rgb::hex(0x000000), 0.14));
    c.fill(Rect::new(0.0, tab_bar.bottom() - 1.0, f.vp_w, 1.0), t.line);
    for (i, raw_rect) in tabs(view) {
        let rect = f.rect(raw_rect);
        let active = i == view.tab;
        let hovered = !active && view.hover == Some(Target::Tab(i));
        let colour = if active {
            let tab_bg = t.surface.mix(t.accent, 0.16);
            c.rounded(rect, 7.0, tab_bg);
            c.outline(rect, 7.0, 1.0, t.line_strong);
            c.clipped(rect, |c| {
                c.grad_x(
                    Rect::new(rect.x, rect.bottom() - 2.8, rect.width, 2.8),
                    0.0,
                    t.accent,
                    widgets::accent_hi(t),
                );
            });
            t.fg
        } else if hovered {
            c.rounded(rect, 7.0, t.panel);
            c.outline(rect, 7.0, 1.0, t.line);
            t.fg
        } else {
            t.muted
        };
        centred(c, rect.inset(6.0), &view.tabs[i], TAB, colour);
    }
}

fn left_card(c: &mut Canvas, t: &Theme, view: &SettingsView, f: Frame) {
    let card_rect = f.rect(LEFT_CARD);
    card(c, t, card_rect);
    lead(c, t, view, f);
    list(c, t, view, f);
}

fn lead(c: &mut Canvas, t: &Theme, view: &SettingsView, f: Frame) {
    let lead = f.rect(LEAD);
    c.fill(rule(lead.x + 18.0, lead.bottom() - 1.0, lead.right() - 18.0), t.line);
    let middle = lead.center().y;
    let left_x = lead.x + 24.0;
    if let Some(limit) = &view.limiter {
        let mut detail = String::new();
        for s in [&limit.figure, &limit.tip].into_iter().flatten().filter(|s| !s.is_empty()) {
            if !detail.is_empty() {
                detail.push(' ');
            }
            detail.push_str(s);
            if !s.ends_with(['.', '!', '?']) {
                detail.push('.');
            }
        }
        let head_style = TextStyle::new(Face::Bold, 15.0);
        let head_col = if limit.urgent { t.warn } else { t.fg };
        let dot_col = if limit.urgent { t.warn } else { t.accent };
        c.circle(Point::new(left_x + 3.5, middle), 3.4, dot_col);
        let hx = left_x + 15.0;
        let hw = text(c, hx, middle, &fit(&limit.headline, head_style, lead.width * 0.42), head_style, head_col);
        if !detail.is_empty() {
            let dx = hx + hw + 14.0;
            let avail = (lead.right() - 24.0 - dx).max(0.0);
            text(c, dx, middle, &fit(&detail, NOTE, avail), NOTE, t.muted);
        }
    } else {
        let tab_name = view.tabs.get(view.tab).map(String::as_str).unwrap_or("Settings");
        text(c, left_x, middle, tab_name, TextStyle::new(Face::Bold, 16.0), t.fg);
    }
}

fn list(c: &mut Canvas, t: &Theme, view: &SettingsView, f: Frame) {
    let list = List::new(view);
    let clip = f.rect(LIST);
    c.clipped(clip, |c| {
        for (i, raw_rect, line) in list.visible_rows() {
            let rect = f.rect(raw_rect);
            match &view.rows[i] {
                Row::Heading { title, major, .. } => {
                    let style = if *major { TITLE } else { GROUP_TITLE };
                    let y = rect.y + line.title_middle;
                    if y + NOTE_HEIGHT / 2.0 > clip.bottom() {
                        break;
                    }
                    let lx = f.x(LABEL_X);
                    let right = rect.right() - (LABEL_X - raw_rect.x);
                    if *major {
                        c.fill(rule(lx, rect.y, right), t.line);
                    }
                    let heading_col = if *major { t.fg } else { widgets::accent_hi(t).mix(t.fg, 0.30) };
                    text(c, lx, y, &fit(title, style, right - lx), style, heading_col);
                    let mut ny = rect.y + line.note_top;
                    for note in &line.notes {
                        text(c, lx, ny + NOTE_HEIGHT / 2.0, note, NOTE, t.muted);
                        ny += NOTE_HEIGHT;
                    }
                }
                Row::Setting(setting) => row(c, t, view, i, raw_rect, setting, f),
            }
        }
    });
    if let Some(thumb) = list.thumb() {
        let hover = matches!(view.hover, Some(Target::Scrollbar(_)));
        c.rounded(f.rect(thumb), 2.0, if hover { t.muted } else { t.line_strong });
    }
}

fn row(c: &mut Canvas, t: &Theme, view: &SettingsView, i: usize, raw_rect: Rect, setting: &Setting, f: Frame) {
    let rect = f.rect(raw_rect);
    let selected = view.selected == i;
    if selected {
        // Signature Hurricane Studio selected row: soft rose-plum horizontal gradient,
        // subtle rose rim, and left Vice-rose accent indicator bar.
        let sel_left = t.surface.mix(t.accent, 0.22);
        let sel_right = t.surface.mix(t.panel, 0.25);
        let sel_rim = t.line_strong.mix(t.accent, 0.45);
        c.grad_x_surface(rect, 8.0, sel_left, sel_right);
        c.outline(rect, 8.0, 1.0, sel_rim);
        c.rounded(Rect::new(rect.x + 3.0, rect.y + 8.0, 3.0, rect.height - 16.0), 1.5, t.accent);
    }
    let raw_y = raw_rect.center().y;
    let raw_control = control_rect(&setting.control, raw_y);
    let label = label(setting, raw_control);
    let y = f.y(raw_y);
    let control = f.rect(raw_control);
    let label_style = if selected { TextStyle::new(Face::SemiBold, LABEL.size) } else { LABEL };
    text(c, f.x(LABEL_X), y, &label.text, label_style, if selected { t.fg } else { t.fg.mix(t.muted, 0.14) });
    if let (Some(tag), Some(raw_bounds)) = (&setting.tag, label.tag) {
        let bounds = f.rect(raw_bounds);
        let (bg, line, ink) = if tag.warn {
            (t.bg.mix(t.warn, 0.14), t.warn, t.warn)
        } else {
            (t.surface, t.line_strong, t.muted)
        };
        c.rounded(bounds, 5.0, bg);
        c.outline(bounds, 5.0, 1.0, line);
        centred(c, bounds.inset(4.0), &tag.text, TAG, ink);
    }
    if let Some(dot) = label.dot {
        c.circle(f.pt(dot), DOT_RADIUS, t.accent);
    }

    let hover = view.hover;
    let pressed = hover == Some(Target::Press(i));
    match &setting.control {
        Control::Stepper { value, index, count } => {
            let hover = match hover {
                Some(Target::Previous(n)) if n == i => -1,
                Some(Target::Next(n)) if n == i => 1,
                _ => 0,
            };
            let stepper = Stepper {
                value, pips: (*index, *count), previous: *index > 0, next: *index < count.saturating_sub(1),
                hover, selected,
            };
            widgets::stepper(c, t, control, &stepper);
        }
        Control::Switch(on) => {
            if hover == Some(Target::Switch(i)) {
                c.rounded(highlight(control), 16.0, t.hover);
            }
            widgets::switch(c, t, control, *on);
        }
        Control::Slider { value, fraction } => {
            if matches!(hover, Some(Target::Slider(n, _)) if n == i) {
                c.rounded(highlight(control), 7.0, t.hover);
            }
            widgets::slider(c, t, control, *fraction);
            let bounds = f.rect(slider_value(raw_control));
            let s = fit(value, VALUE, bounds.width);
            text(c, bounds.right() - measure(&s, VALUE), y, &s, VALUE, t.fg);
        }
        Control::Key { text, listening } => {
            let look = if *listening { ButtonLook::Listening } else { ButtonLook::Key };
            widgets::button(c, t, control, text, look, pressed, selected);
        }
        Control::Button(text) => widgets::button(c, t, control, text, ButtonLook::Plain, pressed, selected),
        Control::Fixed(value) => centred(c, control, value, VALUE, t.muted),
    }
}

fn card(c: &mut Canvas, t: &Theme, rect: Rect) {
    c.surface(rect, 12.0, t.panel);
    c.outline(rect, 12.0, 1.0, t.line);
}

fn vram_suffix(target: Option<u64>, budget: u64) -> String {
    let (limit, label) = match target {
        Some(n) if n > 0 => (n, "target"),
        _ if budget > 0 => (budget, "budget"),
        _ => return " GiB".into(),
    };
    format!(" / {:.1} GiB {label}", limit as f64 / 1_073_741_824.0)
}

#[test]
fn vram_label_distinguishes_target_from_budget_and_fits_the_card() {
    let gib = 1u64 << 30;
    assert_eq!(vram_suffix(Some(12 * gib), 16 * gib), " / 12.0 GiB target");
    assert_eq!(vram_suffix(None, 16 * gib), " / 16.0 GiB budget");
    assert_eq!(vram_suffix(Some(0), 16 * gib), " / 16.0 GiB budget");
    assert_eq!(vram_suffix(Some(0), 0), " GiB");
    let bold = TextStyle::new(Face::Bold, BODY.size);
    for target in [None, Some(128 * gib)] {
        let suffix = vram_suffix(target, 128 * gib);
        let width = measure("VRAM used", bold) + measure("128.0", bold) + measure(&suffix, BODY);
        assert!(width + 8.0 <= BAR.width, "VRAM row needs {width} pixels");
    }
}

fn vram(c: &mut Canvas, t: &Theme, memory: &Vram, f: Frame) {
    let vram_rect = f.rect(VRAM);
    let bar = f.rect(BAR);
    card(c, t, vram_rect);
    let y = vram_rect.y + 28.0;
    let bold = TextStyle::new(Face::Bold, BODY.size);
    text(c, bar.x, y, "VRAM used", bold, t.fg);
    let gb = |bytes: u64| bytes as f64 / 1_073_741_824.0;
    let suffix = vram_suffix(memory.target, memory.budget);
    let x = bar.right() - measure(&suffix, BODY);
    let used = format!("{:.1}", gb(memory.used));
    text(c, x - measure(&used, bold), y, &used, bold, t.fg);
    text(c, x, y, &suffix, BODY, t.muted);
    widgets::vram_bar(c, t, bar, memory);
}

fn info(c: &mut Canvas, t: &Theme, view: &SettingsView, f: Frame) {
    let layout = InfoCard::new(view);
    let card_rect = f.rect(layout.rect);
    card(c, t, card_rect);
    let x = card_rect.x + INSET;
    let mut y = f.y(layout.title_y) + TITLE_HEIGHT / 2.0;
    for title in &layout.title {
        text(c, x, y, title, TITLE, t.fg);
        y += TITLE_HEIGHT;
    }
    // Signature Vice-rose hairline accent rule below the inspector title.
    c.grad_x(Rect::new(x, f.y(layout.rule_y), INNER, 1.5), 0.75, t.accent, t.line);

    if let Some(raw_box) = layout.notice_box {
        let nb = f.rect(raw_box);
        let warn_bg = t.bg.mix(t.warn, 0.12);
        let warn_rim = t.line_strong.mix(t.warn, 0.55);
        c.rounded(nb, 8.0, warn_bg);
        c.outline(nb, 8.0, 1.0, warn_rim);
        let mut ny = f.y(layout.notice_y) + NOTE_HEIGHT / 2.0;
        for line in &layout.notice {
            text(c, nb.x + NOTICE_PAD_X, ny, line, BODY, t.warn);
            ny += NOTE_HEIGHT;
        }
    }

    let mut ay = f.y(layout.about_y) + NOTE_HEIGHT / 2.0;
    for line in &layout.about {
        text(c, x, ay, line, BODY, t.muted);
        ay += NOTE_HEIGHT;
    }

    if layout.fact_count > 0 {
        c.fill(rule(x, f.y(layout.facts_y) - 8.0, x + INNER), t.line);
    }
    let mut fy = f.y(layout.facts_y) + NOTE_HEIGHT / 2.0;
    for (label, value) in view.info.facts.iter().take(layout.fact_count) {
        let label = fit(label, BODY, INNER * 0.48);
        let width = text(c, x, fy, &label, BODY, t.muted);
        let style = TextStyle::new(Face::SemiBold, BODY.size);
        let value = fit(value, style, INNER - width - 16.0);
        text(c, x + INNER - measure(&value, style), fy, &value, style, t.fg);
        fy += FACT_HEIGHT;
    }

    if let Some(raw_reset) = layout.reset {
        let reset = f.rect(raw_reset);
        widgets::button(c, t, reset, RESET, ButtonLook::Plain, view.hover == Some(Target::Reset), false);
    }
}

fn footer(c: &mut Canvas, t: &Theme, view: &SettingsView, f: Frame) {
    let foot_top = f.y(FOOT.y);
    let foot_bar = Rect::new(0.0, foot_top, f.vp_w, (f.vp_h - foot_top).max(FOOT.height));
    c.surface(foot_bar, 0.0, t.bg.mix(Rgb::hex(0x000000), 0.28));
    c.fill(Rect::new(0.0, foot_top, f.vp_w, 1.0), t.line);
    let style = TextStyle::new(Face::SemiBold, 14.0);
    let y = foot_top + FOOT.height / 2.0;
    let left_edge = f.x(EDGE);
    c.circle(Point::new(left_edge + 3.5, y), 3.2, t.ok);
    let short = view.version.strip_prefix("Hurricane-").unwrap_or(&view.version);
    let label = if short.is_empty() {
        "HURRICANE | VICE".to_owned()
    } else {
        format!("HURRICANE | VICE · {short}")
    };
    let version = fit(&label, style, 280.0);
    let left = left_edge + 14.0 + text(c, left_edge + 14.0, y, &version, style, t.muted) + 22.0;
    let mut x = f.x(SIZE.width - EDGE);
    for hint in view.hints.iter().rev() {
        let start = x - widgets::key_hint_width(hint);
        if start < left {
            break;
        }
        widgets::key_hint(c, t, Point::new(start, y), hint);
        x = start - 18.0;
    }
    if let Some(status) = &view.status {
        let s = fit(&status.text, style, (x - left - 10.0).max(0.0));
        text(c, left, y, &s, style, if status.problem { t.danger } else { t.fg });
    }
}

//! Coordinates are in `1600×900` full-screen studio design units. List rows
//! stay in content coordinates until `visible_rows` translates them for both
//! drawing and pointer input.

use super::{Control, Info, Row, Setting, SettingsView, Target, SIZE};
use crate::text::{fit, measure, wrap, Face, TextStyle};
use crate::{widgets, Point, Rect};

pub(super) const EDGE: f32 = 36.0;
pub(super) const BRAND_HEIGHT: f32 = 60.0;
pub(super) const TAB_BAR: Rect = Rect::new(0.0, BRAND_HEIGHT, SIZE.width, 52.0);
const FOOT_HEIGHT: f32 = 48.0;
pub(super) const FOOT: Rect = Rect::new(0.0, SIZE.height - FOOT_HEIGHT, SIZE.width, FOOT_HEIGHT);

const MARK: f32 = 30.0;
pub(super) const LOGO: Rect = Rect::new(EDGE, (BRAND_HEIGHT - MARK) / 2.0 + 1.0, MARK, MARK);
const CLOSE_WIDTH: f32 = 106.0;
const CLOSE_HEIGHT: f32 = 34.0;
const TAB_HEIGHT: f32 = 36.0;
pub(super) const CLOSE: Rect =
    Rect::new(SIZE.width - EDGE - CLOSE_WIDTH, (BRAND_HEIGHT - CLOSE_HEIGHT) / 2.0 + 1.0, CLOSE_WIDTH, CLOSE_HEIGHT);

pub(super) const TAB: TextStyle = TextStyle::new(Face::SemiBold, 15.5);
pub(super) const TITLE: TextStyle = TextStyle::new(Face::Heading, 19.5);
pub(super) const GROUP_TITLE: TextStyle = TextStyle::new(Face::Bold, 15.5);
pub(super) const NOTE: TextStyle = TextStyle::new(Face::Regular, 14.0);
pub(super) const VALUE: TextStyle = TextStyle::new(Face::SemiBold, 15.0);
pub(super) const BODY: TextStyle = TextStyle::new(Face::Regular, 15.0);
pub(super) const RESET: &str = "Reset to default";

pub(super) fn tabs(view: &SettingsView) -> impl Iterator<Item = (usize, Rect)> + '_ {
    const GAP: f32 = 8.0;
    let mut x = EDGE;
    let y = TAB_BAR.y + (TAB_BAR.height - TAB_HEIGHT) / 2.0;
    let right_limit = SIZE.width - EDGE;
    view.tabs.iter().enumerate().map(move |(i, name)| {
        let available = (right_limit - x) / (view.tabs.len() - i) as f32 - GAP;
        let width = (measure(name, TAB) + 34.0).min(available.max(0.0));
        let rect = Rect::new(x, y, width, TAB_HEIGHT);
        x = rect.right() + GAP;
        (i, rect)
    })
}

const BODY_TOP: f32 = 132.0;
const BODY_BOTTOM: f32 = FOOT.y - 18.0;
const BODY_HEIGHT: f32 = BODY_BOTTOM - BODY_TOP;
const COLUMN_GAP: f32 = 24.0;

pub(super) const CARD_WIDTH: f32 = 516.0;
pub(super) const SIDE: f32 = SIZE.width - EDGE - CARD_WIDTH;

/// Left glass studio card containing the limiter strip and scrollable rows.
pub(super) const LEFT_CARD: Rect = Rect::new(EDGE, BODY_TOP, SIDE - COLUMN_GAP - EDGE, BODY_HEIGHT);
pub(super) const LEAD: Rect = Rect::new(LEFT_CARD.x, LEFT_CARD.y, LEFT_CARD.width, 46.0);

pub(super) const VRAM: Rect = Rect::new(SIDE, BODY_TOP, CARD_WIDTH, 84.0);
pub(super) const INSET: f32 = 24.0;
pub(super) const INNER: f32 = CARD_WIDTH - 2.0 * INSET;
pub(super) const BAR: Rect = Rect::new(SIDE + INSET, VRAM.y + 52.0, INNER, 10.0);

const LIST_PAD_X: f32 = 14.0;
const LIST_TOP: f32 = LEAD.y + LEAD.height;
pub(super) const LIST: Rect = Rect::new(
    LEFT_CARD.x + LIST_PAD_X,
    LIST_TOP,
    LEFT_CARD.width - LIST_PAD_X - 20.0,
    (LEFT_CARD.y + LEFT_CARD.height) - LIST_TOP - 8.0,
);
const ROW_WIDTH: f32 = LIST.width - 6.0;
const RIGHT: f32 = LIST.x + ROW_WIDTH - 12.0;
const VALUE_RIGHT: f32 = RIGHT - 8.0;
const VALUE_GAP: f32 = 14.0;
const ROW_HEIGHT: f32 = 48.0;
const BUTTON_HEIGHT: f32 = 36.0;
const CONTROL_WIDTH: f32 = 276.0;
pub(super) const LABEL_X: f32 = LIST.x + 16.0;
pub(super) const NOTE_HEIGHT: f32 = 22.0;
pub(super) const TRACK: Rect = Rect::new(LIST.x + ROW_WIDTH + 4.0, LIST.y + 4.0, 12.0, LIST.height - 8.0);

pub(super) struct List {
    rows: Vec<Line>,
    pub most: f32,
    pub scroll: f32,
}

pub(super) struct Line {
    rect: Rect,
    reveal_from: usize,
    pub notes: Vec<String>,
    pub title_middle: f32,
    pub note_top: f32,
}

impl List {
    pub fn new(view: &SettingsView) -> Self {
        let mut top = 12.0;
        let mut rows = Vec::with_capacity(view.rows.len());
        let mut reveal_from = 0;
        let note_wrap_w = (ROW_WIDTH - 36.0).max(320.0);
        for (index, row) in view.rows.iter().enumerate() {
            // A section heading and its first group can be consecutive.
            if index > 0 && matches!(view.rows[index - 1], Row::Setting(_)) {
                reveal_from = index;
            }
            let mut notes = Vec::new();
            let (mut title_middle, mut note_top) = (0.0, 0.0);
            let height = match row {
                Row::Setting(_) => ROW_HEIGHT,
                Row::Heading { major, note, .. } => {
                    let gap = if *major { 26.0 } else if index == 0 { 2.0 } else { 18.0 };
                    top += gap;
                    let (offset, title_height, after) = if *major { (20.0, 26.0, 4.0) } else { (0.0, 22.0, 4.0) };
                    title_middle = offset + title_height / 2.0;
                    note_top = offset + title_height + after;
                    let mut height = note_top;
                    if let Some(note) = note {
                        notes = wrap(note, NOTE, note_wrap_w, 8);
                        height += notes.len() as f32 * NOTE_HEIGHT + 8.0;
                    }
                    height
                }
            };
            let rect = Rect::new(LIST.x, top, ROW_WIDTH, height);
            rows.push(Line { rect, reveal_from, notes, title_middle, note_top });
            top = rect.bottom();
        }
        let most = (top + 16.0 - LIST.height).max(0.0);
        Self { rows, most, scroll: view.scroll.clamp(0.0, most) }
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = (usize, Rect, &Line)> {
        self.rows.iter().enumerate()
            .skip_while(|(_, line)| line.rect.bottom() <= self.scroll)
            .take_while(|(_, line)| line.rect.y < self.scroll + LIST.height)
            .map(|(i, line)| (i, Rect { y: LIST.y + line.rect.y - self.scroll, ..line.rect }, line))
    }

    pub fn scroll_to(&self, index: usize) -> f32 {
        let Some(line) = self.rows.get(index) else { return self.scroll };
        if line.reveal_from == 0 {
            return 0.0;
        }
        let top = self.rows[line.reveal_from].rect.y - 40.0;
        let bottom = line.rect.bottom() + 20.0 - LIST.height;
        self.scroll.min(top).max(bottom).clamp(0.0, self.most)
    }

    pub fn thumb(&self) -> Option<Rect> {
        if self.most <= 0.0 {
            return None;
        }
        let height = (TRACK.height * LIST.height / (LIST.height + self.most)).max(28.0);
        let y = TRACK.y + self.scroll / self.most * (TRACK.height - height);
        Some(Rect::new(TRACK.center().x - 2.0, y, 4.0, height))
    }

    pub fn scroll_at(&self, at: Point) -> f32 {
        let Some(thumb) = self.thumb() else { return 0.0 };
        let first = TRACK.y + thumb.height / 2.0;
        let last = TRACK.bottom() - thumb.height / 2.0;
        let fraction = (at.y - first) / (last - first);
        fraction.clamp(0.0, 1.0) * self.most
    }
}

pub(super) fn control_rect(control: &Control, middle: f32) -> Rect {
    let place = |x: f32, width, height| Rect::new(x - width, middle - height / 2.0, width, height);
    match control {
        Control::Switch(_) => place(VALUE_RIGHT, 48.0, 26.0),
        // Reserve the widest readout so the track stays put during a drag.
        Control::Slider { .. } => place(VALUE_RIGHT - measure("4000 nits", VALUE).ceil() - VALUE_GAP, 204.0, 24.0),
        Control::Key { text, .. } => {
            place(RIGHT, (measure(text, widgets::BUTTON_STYLE) + 28.0).clamp(132.0, CONTROL_WIDTH), BUTTON_HEIGHT)
        }
        Control::Button(text) => place(RIGHT, button_width(text, CONTROL_WIDTH), BUTTON_HEIGHT),
        _ => place(RIGHT, CONTROL_WIDTH, BUTTON_HEIGHT),
    }
}

/// Measures with the exact style and horizontal padding [`widgets::button`] uses,
/// so labels like `"Reset to default"` never clip with an ellipsis.
pub(super) fn button_width(text: &str, max_width: f32) -> f32 {
    (measure(text, widgets::BUTTON_STYLE).ceil() + widgets::BUTTON_PADDING * 2.0 + 6.0).min(max_width)
}

pub(super) fn slider_value(track: Rect) -> Rect {
    let x = track.right() + VALUE_GAP;
    Rect::new(x, track.y, VALUE_RIGHT - x, track.height)
}

pub(super) const TAG: TextStyle = TextStyle::new(Face::SemiBold, 12.5);
pub(super) const LABEL: TextStyle = TextStyle::new(Face::Regular, 16.0);

pub(super) struct Label {
    pub text: String,
    pub tag: Option<Rect>,
    pub dot: Option<Point>,
}

pub(super) fn label(setting: &Setting, control: Rect) -> Label {
    const TAG_GAP: f32 = 10.0;
    const DOT_GAP: f32 = 9.0;
    let tag_width = setting.tag.as_ref().map(|s| (measure(&s.text, TAG) + 16.0).min(170.0));
    let extra = tag_width.map_or(0.0, |w| w + TAG_GAP)
        + if setting.changed { DOT_GAP + 2.0 * DOT_RADIUS } else { 0.0 };
    let text = fit(&setting.label, LABEL, control.x - LABEL_X - 18.0 - extra);
    let x = LABEL_X + measure(&text, LABEL);
    let y = control.center().y;
    let tag = tag_width.map(|w| Rect::new(x + TAG_GAP, y - 10.5, w, 21.0));
    let dot = setting.changed.then(|| Point::new(tag.map_or(x, |r| r.right()) + DOT_GAP + DOT_RADIUS, y));
    Label { text, tag, dot }
}

pub(super) const DOT_RADIUS: f32 = 3.5;

pub(super) fn rule(x: f32, y: f32, right: f32) -> Rect {
    Rect::new(x, y, right - x, 1.0)
}

pub(super) fn highlight(rect: Rect) -> Rect {
    Rect::new(rect.x - 3.0, rect.y - 3.0, rect.width + 6.0, rect.height + 6.0)
}

pub(super) fn target(view: &SettingsView, at: Point) -> Option<Target> {
    if CLOSE.contains(at) {
        return Some(Target::Close);
    }
    if TAB_BAR.contains(at) {
        return tabs(view).find(|(_, rect)| rect.contains(at)).map(|(i, _)| Target::Tab(i));
    }
    if at.x >= SIDE && view.info.reset && InfoCard::new(view).reset.is_some_and(|r| r.contains(at)) {
        return Some(Target::Reset);
    }
    if !LIST.contains(at) && !TRACK.contains(at) {
        return None;
    }
    let list = List::new(view);
    if TRACK.contains(at) && list.most > 0.0 {
        return Some(Target::Scrollbar(list.scroll_at(at)));
    }
    let (i, row, _) = list.visible_rows().find(|(_, rect, _)| rect.contains(at))?;
    let Row::Setting(setting) = &view.rows[i] else { return None };
    let rect = control_rect(&setting.control, row.center().y);
    if rect.contains(at) {
        match setting.control {
            Control::Stepper { index, count, .. } => {
                let parts = widgets::stepper_parts(rect);
                if index > 0 && parts.previous.contains(at) {
                    return Some(Target::Previous(i));
                }
                if index < count.saturating_sub(1) && parts.next.contains(at) {
                    return Some(Target::Next(i));
                }
            }
            Control::Switch(_) => return Some(Target::Switch(i)),
            Control::Slider { .. } => return Some(Target::Slider(i, widgets::slider_fraction(rect, at.x))),
            Control::Key { .. } | Control::Button(_) => return Some(Target::Press(i)),
            Control::Fixed(_) => {}
        }
    }
    Some(Target::Row(i))
}

pub(super) const TITLE_HEIGHT: f32 = 26.0;
pub(super) const FACT_HEIGHT: f32 = 26.0;
pub(super) const NOTICE_PAD_X: f32 = 12.0;
pub(super) const NOTICE_PAD_Y: f32 = 10.0;

pub(super) struct InfoCard {
    pub rect: Rect,
    pub title: Vec<String>,
    pub notice_box: Option<Rect>,
    pub notice: Vec<String>,
    pub about: Vec<String>,
    pub title_y: f32,
    pub rule_y: f32,
    pub notice_y: f32,
    pub about_y: f32,
    pub facts_y: f32,
    pub fact_count: usize,
    pub reset: Option<Rect>,
}

impl InfoCard {
    pub fn new(view: &SettingsView) -> Self {
        const BOTTOM: f32 = 22.0;
        const BEFORE_FACTS: f32 = 16.0;
        const AFTER_NOTICE: f32 = 12.0;
        const FACT_MARGINS: f32 = BEFORE_FACTS + 14.0 - (FACT_HEIGHT - NOTE_HEIGHT);
        let Info { title, notice, about, facts, reset } = &view.info;
        let y = if view.vram.is_some() { VRAM.bottom() + 16.0 } else { VRAM.y };
        let title = wrap(title, TITLE, INNER, 2);
        let title_y = y + 20.0;
        let rule_y = title_y + title.len() as f32 * TITLE_HEIGHT + 8.0;
        let notice_top = rule_y + 14.0;
        let reset_height = if *reset { BUTTON_HEIGHT + 4.0 } else { 0.0 };
        let available = BODY_BOTTOM - BOTTOM - reset_height - notice_top;
        // Reserve space for facts and reset before wrapping the description.
        let fact_count = facts.len().min(((available - FACT_MARGINS - NOTE_HEIGHT) / FACT_HEIGHT).max(0.0) as usize);
        let facts_height = if fact_count > 0 { FACT_MARGINS + fact_count as f32 * FACT_HEIGHT } else { 0.0 };
        let notice_inner_w = (INNER - NOTICE_PAD_X * 2.0).max(120.0);
        let max_notice_lines = ((available - facts_height - NOTICE_PAD_Y * 2.0) / NOTE_HEIGHT).max(0.0) as usize;
        let notice = wrap(notice.as_deref().unwrap_or_default(), BODY, notice_inner_w, max_notice_lines);
        let (notice_box, notice_y, after_notice_y) = if notice.is_empty() {
            (None, notice_top, notice_top)
        } else {
            let box_h = notice.len() as f32 * NOTE_HEIGHT + NOTICE_PAD_Y * 2.0;
            let rect = Rect::new(SIDE + INSET, notice_top, INNER, box_h);
            (Some(rect), notice_top + NOTICE_PAD_Y, rect.bottom())
        };
        let (about_y, about) = if notice.is_empty() {
            let lines = ((available - facts_height) / NOTE_HEIGHT).max(0.0) as usize;
            (notice_top, wrap(about, BODY, INNER, lines.min(10)))
        } else {
            let lines = ((available - facts_height - (after_notice_y - notice_top) - AFTER_NOTICE) / NOTE_HEIGHT)
                .max(0.0) as usize;
            let whole = wrap(about, BODY, INNER, lines + 1);
            if whole.is_empty() || whole.len() > lines {
                (after_notice_y, Vec::new())
            } else {
                (after_notice_y + AFTER_NOTICE, whole)
            }
        };
        let end = about_y + about.len() as f32 * NOTE_HEIGHT;
        let facts_y = end + BEFORE_FACTS;
        let reset_top = end + facts_height + 4.0;
        let reset = reset.then(|| Rect::new(SIDE + INSET, reset_top, button_width(RESET, INNER), BUTTON_HEIGHT));
        let min_h = (end + facts_height + reset_height + BOTTOM - y).max(200.0);
        let max_h = (BODY_BOTTOM - y).max(min_h);
        let rect = Rect::new(SIDE, y, CARD_WIDTH, min_h.min(max_h));
        Self { rect, title, notice_box, notice, about, title_y, rule_y, notice_y, about_y, facts_y, fact_count, reset }
    }
}

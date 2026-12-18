//! Native-styled GTA VI pause-menu `Exit Game` row and bottom confirmation
//! banner, matching the game's own pause sidebar and save/load prompts.
//!
//! Rendered directly through Hurricane's D3D12 overlay (no extra transparent
//! layered `HWND`), so it works with Hardware Independent Flip, DLSS FG,
//! AMD FSR FG, XeSS FG, HDR10, and ultrawide outputs.
//!
//! Layout, icon, confirmation banner styling, and localized strings adapted
//! from `HexAbyss/vice-patch` (MIT, Copyright (c) 2026 Fernando F.).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::canvas::{Canvas, Face};

// Measured from GTA VI's 1080p pause-menu sidebar (rows 64 px high, ~73.8 px
// pitch, Exit Game as the 7th row directly under Settings).
const ROW_X: f32 = 32.0;
const ROW_Y: f32 = 648.0;
const ROW_W: f32 = 492.0;
const ROW_H: f32 = 64.0;

// Full-width bottom confirmation banner (same geometry as GTA VI's save/load
// dialogs in 1080p units).
const BANNER_Y: f32 = 757.0;
const PROMPT_CY: f32 = 1031.0 - BANNER_Y;
const PROMPT_RIGHT_PAD: f32 = 49.0;
const PROMPT_GAP: f32 = 26.0;

const INK_LIGHT: [u8; 3] = [0xF5, 0xF5, 0xF8];
const INK_DARK: [u8; 3] = [0x1C, 0x1C, 0x26];
const BAR_LEFT: [u8; 3] = [0xFA, 0xFA, 0xFC];
const BAR_RIGHT: [u8; 3] = [0x66, 0x64, 0x70];
const BAR_BORDER: [u8; 3] = [0xCD, 0xCD, 0xD7];

const BANNER_BG: [u8; 3] = [0x1F, 0x1F, 0x2D];
const BANNER_TOP_LINE: [u8; 3] = [0x4E, 0x46, 0x60];
const BANNER_RULE_PINK: [u8; 3] = [0xF0, 0x6E, 0xA0];
const BANNER_BODY: [u8; 3] = [0xEC, 0xEC, 0xF2];
const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];
const HOVER_TINT: [u8; 3] = [0xF0, 0x6E, 0xA0];

static LOGGED_FIRST_PAINT: AtomicBool = AtomicBool::new(false);
static LOGGED_FIRST_CONFIRM: AtomicBool = AtomicBool::new(false);

/// Prompt glyph style shown in the bottom-right corner of the confirmation banner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum PromptStyle {
    #[default]
    Keys = 0,
    Xbox = 1,
    PlayStation = 2,
}

/// Hit-test target inside the bottom `EXIT GAME?` confirmation banner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ConfirmHit {
    #[default]
    None = 0,
    Exit = 1,
    Cancel = 2,
}

#[derive(Clone, Copy)]
struct Strings {
    prefix: &'static str,
    row: &'static str,
    title: &'static str,
    body: &'static str,
    yes: &'static str,
    no: &'static str,
    cjk: bool,
}

// Specific `zh` variants come first because matching is prefix-based.
const LOCALES: &[Strings] = &[
    Strings {
        prefix: "en",
        row: "Exit Game",
        title: "EXIT GAME?",
        body: "Any progress you haven't saved will be lost.",
        yes: "YES",
        no: "NO",
        cjk: false,
    },
    Strings {
        prefix: "zh-TW",
        row: "離開遊戲",
        title: "離開遊戲？",
        body: "未儲存的進度將會遺失。",
        yes: "是",
        no: "否",
        cjk: true,
    },
    Strings {
        prefix: "zh-Hant",
        row: "離開遊戲",
        title: "離開遊戲？",
        body: "未儲存的進度將會遺失。",
        yes: "是",
        no: "否",
        cjk: true,
    },
    Strings {
        prefix: "zh-HK",
        row: "離開遊戲",
        title: "離開遊戲？",
        body: "未儲存的進度將會遺失。",
        yes: "是",
        no: "否",
        cjk: true,
    },
    Strings {
        prefix: "zh",
        row: "退出游戏",
        title: "退出游戏？",
        body: "未保存的进度将会丢失。",
        yes: "是",
        no: "否",
        cjk: true,
    },
    Strings {
        prefix: "pt",
        row: "Sair do jogo",
        title: "SAIR DO JOGO?",
        body: "Qualquer progresso não salvo será perdido.",
        yes: "SIM",
        no: "NÃO",
        cjk: false,
    },
    Strings {
        prefix: "es",
        row: "Salir del juego",
        title: "¿SALIR DEL JUEGO?",
        body: "Se perderá el progreso que no hayas guardado.",
        yes: "SÍ",
        no: "NO",
        cjk: false,
    },
    Strings {
        prefix: "fr",
        row: "Quitter le jeu",
        title: "QUITTER LE JEU ?",
        body: "Toute progression non sauvegardée sera perdue.",
        yes: "OUI",
        no: "NON",
        cjk: false,
    },
    Strings {
        prefix: "de",
        row: "Spiel beenden",
        title: "SPIEL BEENDEN?",
        body: "Nicht gespeicherter Fortschritt geht verloren.",
        yes: "JA",
        no: "NEIN",
        cjk: false,
    },
    Strings {
        prefix: "it",
        row: "Esci dal gioco",
        title: "USCIRE DAL GIOCO?",
        body: "I progressi non salvati andranno persi.",
        yes: "SÌ",
        no: "NO",
        cjk: false,
    },
    Strings {
        prefix: "pl",
        row: "Wyjdź z gry",
        title: "WYJŚĆ Z GRY?",
        body: "Niezapisany postęp zostanie utracony.",
        yes: "TAK",
        no: "NIE",
        cjk: false,
    },
    Strings {
        prefix: "ru",
        row: "Выйти из игры",
        title: "ВЫЙТИ ИЗ ИГРЫ?",
        body: "Несохранённый прогресс будет потерян.",
        yes: "ДА",
        no: "НЕТ",
        cjk: false,
    },
    Strings {
        prefix: "tr",
        row: "Oyundan çık",
        title: "OYUNDAN ÇIKILSIN MI?",
        body: "Kaydedilmemiş ilerleme kaybolacak.",
        yes: "EVET",
        no: "HAYIR",
        cjk: false,
    },
    Strings {
        prefix: "ja",
        row: "ゲームを終了",
        title: "ゲームを終了しますか？",
        body: "保存していない進行状況は失われます。",
        yes: "はい",
        no: "いいえ",
        cjk: true,
    },
    Strings {
        prefix: "ko",
        row: "게임 종료",
        title: "게임을 종료하시겠습니까?",
        body: "저장하지 않은 진행 상황은 사라집니다.",
        yes: "예",
        no: "아니요",
        cjk: true,
    },
];

/// Resolves a BCP-47 locale tag to a compact table index (`0` = English).
pub(crate) fn locale_index(tag: &str) -> u8 {
    let trimmed = tag.trim();
    for (i, entry) in LOCALES.iter().enumerate() {
        if i == 0 {
            continue;
        }
        let n = entry.prefix.len();
        if trimmed.len() >= n && trimmed.as_bytes()[..n].eq_ignore_ascii_case(entry.prefix.as_bytes()) {
            return i as u8;
        }
    }
    0
}

fn strings(locale: u8) -> &'static Strings {
    LOCALES.get(usize::from(locale)).unwrap_or(&LOCALES[0])
}

/// Anti-aliased line segment with round caps and stroke `thickness`.
fn stroke_segment(c: &mut Canvas, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, color: [u8; 3], alpha: f32) {
    let r = (thickness * 0.5).max(0.5);
    let pad = r + 1.2;
    let min_x = (x0.min(x1) - pad).floor().max(0.0) as i32;
    let max_x = (x0.max(x1) + pad).ceil().min(c.w as f32 - 1.0) as i32;
    let min_y = (y0.min(y1) - pad).floor().max(0.0) as i32;
    let max_y = (y0.max(y1) + pad).ceil().min(c.h as f32 - 1.0) as i32;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len2 = dx * dx + dy * dy;
    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let t = if len2 > 1e-6 {
                (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let cx = x0 + dx * t;
            let cy = y0 + dy * t;
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                c.put(x, y, color, alpha * cov);
            }
        }
    }
}

/// Anti-aliased polyline sharing round joins without double-darkening overlap.
fn stroke_polyline_max(c: &mut Canvas, pts: &[(f32, f32)], thickness: f32, color: [u8; 3]) {
    if pts.len() < 2 {
        return;
    }
    let r = (thickness * 0.5).max(0.5);
    let pad = r + 1.2;
    let (mut min_x, mut min_y) = (f32::MAX, f32::MAX);
    let (mut max_x, mut max_y) = (f32::MIN, f32::MIN);
    for &(x, y) in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let ix0 = (min_x - pad).floor().max(0.0) as i32;
    let ix1 = (max_x + pad).ceil().min(c.w as f32 - 1.0) as i32;
    let iy0 = (min_y - pad).floor().max(0.0) as i32;
    let iy1 = (max_y + pad).ceil().min(c.h as f32 - 1.0) as i32;
    for y in iy0..=iy1 {
        let py = y as f32 + 0.5;
        for x in ix0..=ix1 {
            let px = x as f32 + 0.5;
            let mut best = f32::MAX;
            for seg in pts.windows(2) {
                let (x0, y0) = seg[0];
                let (x1, y1) = seg[1];
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len2 = dx * dx + dy * dy;
                let t = if len2 > 1e-6 {
                    (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let d2 = (px - (x0 + dx * t)).powi(2) + (py - (y0 + dy * t)).powi(2);
                best = best.min(d2);
            }
            let cov = (r + 0.5 - best.sqrt()).clamp(0.0, 1.0);
            if cov > 0.0 {
                c.put(x, y, color, cov);
            }
        }
    }
}

/// Anti-aliased hollow ring (PlayStation Circle glyph).
fn stroke_ring(c: &mut Canvas, cx: f32, cy: f32, radius: f32, thickness: f32, color: [u8; 3]) {
    let half = (thickness * 0.5).max(0.5);
    let outer = radius + half + 1.2;
    let ix0 = (cx - outer).floor().max(0.0) as i32;
    let ix1 = (cx + outer).ceil().min(c.w as f32 - 1.0) as i32;
    let iy0 = (cy - outer).floor().max(0.0) as i32;
    let iy1 = (cy + outer).ceil().min(c.h as f32 - 1.0) as i32;
    for y in iy0..=iy1 {
        let py = y as f32 + 0.5;
        for x in ix0..=ix1 {
            let px = x as f32 + 0.5;
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            let cov = (half + 0.5 - (dist - radius).abs()).clamp(0.0, 1.0);
            if cov > 0.0 {
                c.put(x, y, color, cov);
            }
        }
    }
}

/// Horizontal alpha-fading rectangle (GTA VI pink rule under banner headings).
fn fill_rect_fade_x(c: &mut Canvas, x0: f32, y0: f32, w: f32, h: f32, color: [u8; 3]) {
    let ix0 = x0.floor().max(0.0) as i32;
    let ix1 = (x0 + w).ceil().min(c.w as f32) as i32;
    let iy0 = y0.floor().max(0.0) as i32;
    let iy1 = (y0 + h).ceil().min(c.h as f32) as i32;
    let inv_w = 1.0 / w.max(1.0);
    for x in ix0..ix1 {
        let t = ((x as f32 + 0.5 - x0) * inv_w).clamp(0.0, 1.0);
        let a = 1.0 - t;
        for y in iy0..iy1 {
            c.put(x, y, color, a);
        }
    }
}

/// Draws the exit-door-with-arrow icon (`vice-patch` 24 px mark inside a 64 px row).
fn draw_exit_icon(c: &mut Canvas, s: f32, color: [u8; 3]) {
    let thick = (2.1 * s).max(1.4);
    let bracket = [(29.0 * s, 20.5 * s), (20.0 * s, 20.5 * s), (20.0 * s, 43.5 * s), (29.0 * s, 43.5 * s)];
    let shaft = [(26.0 * s, 32.0 * s), (44.0 * s, 32.0 * s)];
    let head = [(38.5 * s, 26.5 * s), (44.0 * s, 32.0 * s), (38.5 * s, 37.5 * s)];
    stroke_polyline_max(c, &bracket, thick, color);
    stroke_polyline_max(c, &shaft, thick, color);
    stroke_polyline_max(c, &head, thick, color);
}

/// Draws GTA VI's slanted white-to-grey selection bar across the full row canvas.
fn draw_selection_bar(c: &mut Canvas, s: f32) {
    let fw = c.w as f32;
    let fh = c.h as f32;
    let inv_w = 1.0 / fw.max(1.0);
    let inv_h = 1.0 / fh.max(1.0);
    for y in 0..c.h as i32 {
        let v = (y as f32 + 0.5) * inv_h;
        let slant = (v - 0.5) * 0.10;
        for x in 0..c.w as i32 {
            let u = (x as f32 + 0.5) * inv_w;
            let t = u + slant;
            let mix = ((t - 0.47) / (0.98 - 0.47)).clamp(0.0, 1.0);
            let r = (f32::from(BAR_LEFT[0]) * (1.0 - mix) + f32::from(BAR_RIGHT[0]) * mix).round() as u8;
            let g = (f32::from(BAR_LEFT[1]) * (1.0 - mix) + f32::from(BAR_RIGHT[1]) * mix).round() as u8;
            let b = (f32::from(BAR_LEFT[2]) * (1.0 - mix) + f32::from(BAR_RIGHT[2]) * mix).round() as u8;
            let a = 1.0 - mix * 0.06;
            c.put(x, y, [r, g, b], a);
        }
    }
    let one = s.max(1.0);
    c.stroke_rect(0.0, 0.0, fw, fh, one, BAR_BORDER, 0.65);
}

/// Screen rectangle `(x, y, w, h)` for the `Exit Game` row (7th entry, directly
/// below `Settings` in GTA VI's pause sidebar, scaled by `out_h / 1080`).
pub(crate) fn rect(out_w: u32, out_h: u32) -> Option<(u32, u32, u32, u32)> {
    if out_w < 320 || out_h < 200 {
        return None;
    }
    let s = out_h as f32 / 1080.0;
    let x = (ROW_X * s).round() as u32;
    let y = (ROW_Y * s).round() as u32;
    let w = (ROW_W * s).round().max(1.0) as u32;
    let h = (ROW_H * s).round().max(1.0) as u32;
    if x + w > out_w || y + h > out_h {
        return None;
    }
    Some((x, y, w, h))
}

/// Whether client pixel `(px, py)` lies inside the `Exit Game` row.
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

/// Paints the `Exit Game` row: fully transparent when unselected, GTA VI's
/// slanted white-to-grey highlight bar when selected or hovered.
pub(crate) fn paint(selected: bool, locale: u8, out_w: u32, out_h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let (_, _, w, h) = rect(out_w, out_h)?;
    if !LOGGED_FIRST_PAINT.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: native pause menu Exit Game row painted");
    }
    let s = out_h as f32 / 1080.0;
    let mut c = Canvas::new(w, h);
    c.k = s;

    if selected {
        draw_selection_bar(&mut c, s);
    }

    let ink = if selected { INK_DARK } else { INK_LIGHT };
    draw_exit_icon(&mut c, s, ink);

    let text = strings(locale);
    let face = if text.cjk { Face::Cjk } else { Face::Ui };
    c.text_clean(59.0 * s, h as f32 * 0.5, face, 25.0 * s, 400, ink, 1.0, text.row);

    Some((w, h, super::straight(&c.px)))
}

/// Full-width bottom rectangle `(x, y, w, h)` for the `EXIT GAME?` confirmation banner.
pub(crate) fn confirm_rect(out_w: u32, out_h: u32) -> Option<(u32, u32, u32, u32)> {
    if out_w < 360 || out_h < 220 {
        return None;
    }
    let s = out_h as f32 / 1080.0;
    let y = (BANNER_Y * s).round().min((out_h - 1) as f32) as u32;
    let h = out_h.saturating_sub(y);
    if h == 0 {
        return None;
    }
    Some((0, y, out_w, h))
}

#[derive(Clone, Copy)]
struct PromptBox {
    label_x: f32,
    glyph_x: f32,
    glyph_w: f32,
    hit: [f32; 4],
    left: f32,
}

fn measure_prompt(right: f32, cy: f32, s: f32, label: &str, yes: bool, style: PromptStyle, cjk: bool) -> PromptBox {
    let glyph_w = match style {
        PromptStyle::Xbox | PromptStyle::PlayStation => 29.0 * s,
        PromptStyle::Keys => {
            let key = if yes { "Enter" } else { "Esc" };
            let (kw, _) = Canvas::measure(Face::Ui, 17.0 * s, 700, key);
            (kw + 18.0 * s).max(32.0 * s)
        }
    };
    let face = if cjk { Face::Cjk } else { Face::Names };
    let (tw, _) = Canvas::measure(face, 27.0 * s, 400, label);
    let glyph_x = right - glyph_w;
    let label_x = glyph_x - 10.0 * s - tw;
    let hit = [label_x - 14.0 * s, cy - 26.0 * s, right + 14.0 * s, cy + 26.0 * s];
    PromptBox { label_x, glyph_x, glyph_w, hit, left: label_x }
}

fn prompt_boxes(w: u32, s: f32, style: PromptStyle, text: &Strings) -> (PromptBox, PromptBox) {
    let cy = PROMPT_CY * s;
    let right = w as f32 - PROMPT_RIGHT_PAD * s;
    let no = measure_prompt(right, cy, s, text.no, false, style, text.cjk);
    let yes = measure_prompt(no.left - PROMPT_GAP * s, cy, s, text.yes, true, style, text.cjk);
    (yes, no)
}

fn draw_prompt(c: &mut Canvas, b: PromptBox, cy: f32, s: f32, label: &str, yes: bool, style: PromptStyle, cjk: bool, hovered: bool) {
    let fg = if hovered { HOVER_TINT } else { WHITE };
    let face = if cjk { Face::Cjk } else { Face::Names };
    c.text_clean(b.label_x, cy, face, 27.0 * s, 400, fg, 1.0, label);
    match style {
        PromptStyle::Xbox | PromptStyle::PlayStation => {
            let r = b.glyph_w * 0.5;
            let mx = b.glyph_x + r;
            c.disc(mx, cy, r, fg, 1.0);
            let sym_r = 6.5 * s;
            let thick = (2.8 * s).max(1.8);
            if style == PromptStyle::Xbox {
                let letter = if yes { "A" } else { "B" };
                let (lw, _) = Canvas::measure(Face::Ui, 19.0 * s, 700, letter);
                c.text_clean(mx - lw * 0.5, cy, Face::Ui, 19.0 * s, 700, BANNER_BG, 1.0, letter);
            } else if yes {
                stroke_segment(c, mx - sym_r, cy - sym_r, mx + sym_r, cy + sym_r, thick, BANNER_BG, 1.0);
                stroke_segment(c, mx - sym_r, cy + sym_r, mx + sym_r, cy - sym_r, thick, BANNER_BG, 1.0);
            } else {
                stroke_ring(c, mx, cy, sym_r + 0.5 * s, thick, BANNER_BG);
            }
        }
        PromptStyle::Keys => {
            let kh = 30.0 * s;
            let ky = cy - kh * 0.5;
            let rad = 6.0 * s;
            let thick = (2.0 * s).max(1.4);
            c.stroke_rounded_rect(b.glyph_x, ky, b.glyph_x + b.glyph_w, ky + kh, rad, thick, fg, 1.0);
            let key = if yes { "Enter" } else { "Esc" };
            let (kw, _) = Canvas::measure(Face::Ui, 17.0 * s, 700, key);
            c.text_clean(b.glyph_x + (b.glyph_w - kw) * 0.5, cy, Face::Ui, 17.0 * s, 700, fg, 1.0, key);
        }
    }
}

/// Hit-tests client pixel `(px, py)` against the bottom confirmation banner's `YES` / `NO` prompts.
pub(crate) fn confirm_hit(px: i32, py: i32, client_w: u32, client_h: u32, style: PromptStyle, locale: u8) -> ConfirmHit {
    if px < 0 || py < 0 {
        return ConfirmHit::None;
    }
    let Some((rx, ry, w, h)) = confirm_rect(client_w, client_h) else {
        return ConfirmHit::None;
    };
    let lx = px as f32 - rx as f32;
    let ly = py as f32 - ry as f32;
    if lx < 0.0 || ly < 0.0 || lx >= w as f32 || ly >= h as f32 {
        return ConfirmHit::None;
    }
    let s = client_h as f32 / 1080.0;
    let (yes, no) = prompt_boxes(w, s, style, strings(locale));
    let inside = |r: [f32; 4]| lx >= r[0] && lx <= r[2] && ly >= r[1] && ly <= r[3];
    if inside(yes.hit) {
        ConfirmHit::Exit
    } else if inside(no.hit) {
        ConfirmHit::Cancel
    } else {
        ConfirmHit::None
    }
}

/// Paints the full-width GTA VI-style bottom confirmation banner (`Place::PauseConfirm`).
pub(crate) fn paint_confirm(
    style: PromptStyle,
    hover: ConfirmHit,
    locale: u8,
    out_w: u32,
    out_h: u32,
) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let (_, _, w, h) = confirm_rect(out_w, out_h)?;
    if !LOGGED_FIRST_CONFIRM.swap(true, Ordering::Relaxed) {
        tracing::info!("overlay: native pause menu Exit Game banner painted");
    }
    let s = out_h as f32 / 1080.0;
    let mut c = Canvas::new(w, h);
    c.k = s;

    let (fw, fh) = (w as f32, h as f32);
    c.fill_rect(0.0, 0.0, fw, fh, BANNER_BG, 0.99);
    c.fill_rect(0.0, 0.0, fw, s.max(1.0), BANNER_TOP_LINE, 1.0);

    let text = strings(locale);
    let head_face = if text.cjk { Face::Cjk } else { Face::Names };
    let body_face = if text.cjk { Face::Cjk } else { Face::Ui };

    c.text_clean(67.0 * s, 101.0 * s, head_face, 52.0 * s, 400, WHITE, 1.0, text.title);
    fill_rect_fade_x(&mut c, 66.0 * s, 144.0 * s, (654.0 * s).min(fw - 80.0 * s), (2.0 * s).max(2.0), BANNER_RULE_PINK);
    c.text_clean(67.0 * s, 188.0 * s, body_face, 27.0 * s, 400, BANNER_BODY, 1.0, text.body);

    let cy = PROMPT_CY * s;
    let (yes, no) = prompt_boxes(w, s, style, text);
    draw_prompt(&mut c, yes, cy, s, text.yes, true, style, text.cjk, hover == ConfirmHit::Exit);
    draw_prompt(&mut c, no, cy, s, text.no, false, style, text.cjk, hover == ConfirmHit::Cancel);

    Some((w, h, super::straight(&c.px)))
}

/// Builds an overlay [`crate::overlay::Painter`] for the `Exit Game` row.
pub(crate) fn painter(selected: bool, locale: u8) -> crate::overlay::Painter {
    Arc::new(move |w, h| paint(selected, locale, w, h))
}

/// Builds an overlay [`crate::overlay::Painter`] for the bottom confirmation banner.
pub(crate) fn confirm_painter(style: PromptStyle, hover: ConfirmHit, locale: u8) -> crate::overlay::Painter {
    Arc::new(move |w, h| paint_confirm(style, hover, locale, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_rect_fits_common_resolutions_and_hit_tests() {
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (3440, 1440)] {
            let (rx, ry, rw, rh) = rect(w, h).expect("row rect");
            assert!(rx + rw <= w, "{w}x{h}: right overflow");
            assert!(ry + rh <= h, "{w}x{h}: bottom overflow");
            assert!(contains(rx as i32 + 4, ry as i32 + 4, w, h));
            assert!(!contains(rx.saturating_sub(1) as i32, ry as i32 + 4, w, h));
            assert!(!contains((rx + rw) as i32, ry as i32 + 4, w, h));
        }
    }

    #[test]
    fn unselected_row_is_transparent_and_selected_is_opaque_bar() {
        let (_, _, plain) = paint(false, 0, 1920, 1080).expect("plain row");
        assert_eq!(plain[0][3], 0, "top-left corner must stay transparent when unselected");
        assert!(plain.iter().any(|p| p[3] > 200), "icon/text must draw");

        let (rw, _, lit) = paint(true, 0, 1920, 1080).expect("selected row");
        let left_px = lit[32 * rw as usize + 4];
        let right_px = lit[32 * rw as usize + (rw as usize - 6)];
        assert!(left_px[0] > 235 && left_px[3] > 240, "left edge should be bright white");
        assert!(right_px[0] < 130 && right_px[3] > 220, "right edge should fade to dark grey");
    }

    #[test]
    fn confirm_banner_hit_tests_yes_and_no_for_all_styles() {
        for style in [PromptStyle::Keys, PromptStyle::Xbox, PromptStyle::PlayStation] {
            let (rx, ry, rw, rh) = confirm_rect(2560, 1440).expect("banner rect");
            assert_eq!((rx, rw), (0, 2560));
            assert_eq!(ry + rh, 1440);
            assert_eq!(confirm_hit(10, ry as i32 + 10, 2560, 1440, style, 0), ConfirmHit::None);
            let s = 1440.0 / 1080.0;
            let (yes, no) = prompt_boxes(rw, s, style, strings(0));
            let yx = ((yes.hit[0] + yes.hit[2]) * 0.5) as i32;
            let yy = ry as i32 + ((yes.hit[1] + yes.hit[3]) * 0.5) as i32;
            let nx = ((no.hit[0] + no.hit[2]) * 0.5) as i32;
            let ny = ry as i32 + ((no.hit[1] + no.hit[3]) * 0.5) as i32;
            assert_eq!(confirm_hit(yx, yy, 2560, 1440, style, 0), ConfirmHit::Exit);
            assert_eq!(confirm_hit(nx, ny, 2560, 1440, style, 0), ConfirmHit::Cancel);
        }
    }

    #[test]
    fn locale_resolution_prefers_specific_chinese_tags() {
        assert_eq!(strings(locale_index("en-US")).row, "Exit Game");
        assert_eq!(strings(locale_index("de-DE")).row, "Spiel beenden");
        assert_eq!(strings(locale_index("fr-FR")).yes, "OUI");
        assert_eq!(strings(locale_index("zh-TW")).row, "離開遊戲");
        assert_eq!(strings(locale_index("zh-CN")).row, "退出游戏");
        assert_eq!(strings(locale_index("unknown")).row, "Exit Game");
    }
}

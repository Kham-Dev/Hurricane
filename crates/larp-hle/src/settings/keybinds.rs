//! Interactive F10 Key Bindings UI (`List`, `Keyboard` with ANSI/ISO + Numpad + Mouse,
//! and `Pad`), pointer hit-testing, Live Key Inspector, and conflict resolution modal.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::modules::gameinput::mouse::{self, BindScope, BindSlot};

use super::look::{
    AMBER, AMBER_BG, AMBER_HI, BG_TL, BODY_FACE, BODY_TEXT, BORDER_HOVER, BORDER_SUBTLE, CARD_BOT, CONTEXTS, Canvas,
    DIM, Geo, HEAD_FACE, KEYCAP_BG, LILAC, LIVE_BG, LIVE_MINT, MODAL_BG, MODAL_FOOT, PEACH, PILL_BG, PINK,
    PINK_LIGHT, RECESS_BG, ROW_OPT_ACTIVE, ROW_SEL_L, ROW_SEL_R, Rgb, SLOTS, TRACK_BG, WHITE,
    action, action_words, boxed, draw_pad_at, slot_controls, t, upper,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ViewMode {
    #[default]
    List,
    Keyboard,
    Pad,
}

#[derive(Clone, Debug)]
pub(super) struct ConflictPrompt {
    pub(super) control_key: &'static str,
    pub(super) control_label: String,
    pub(super) slot: BindSlot,
    pub(super) vk: u8,
    pub(super) conflicts: Vec<(&'static str, BindSlot, String)>,
    pub(super) selected: usize,
}

#[derive(Default)]
pub(super) struct KeybindsState {
    pub(super) mode: ViewMode,
    pub(super) ps_glyphs: bool,
    pub(super) iso: bool,
    /// `None` = auto-show Numpad in `Aircraft` (`ctx == 4`); `Some(v)` = explicit toggle.
    pub(super) numpad: Option<bool>,
    pub(super) focused_row: Option<usize>,
    pub(super) focused_slot: BindSlot,
    pub(super) scroll: usize,
    pub(super) selected_vk: Option<u8>,
    pub(super) live_vk: Option<u8>,
    pub(super) hover: Option<HitTarget>,
    pub(super) conflict: Option<ConflictPrompt>,
}

impl KeybindsState {
    pub(super) fn numpad_visible(&self, ctx: usize) -> bool {
        self.numpad.unwrap_or(ctx == 4)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HitTarget {
    Tab(usize),
    PrevTab,
    NextTab,
    LeftRow(usize),
    RowSlider { row: usize, x0_q: u16, x1_q: u16 },
    OptionPick(usize),
    Mode(ViewMode),
    ToggleGlyphs,
    ToggleIso,
    ToggleNumpad,
    ListCell { row: usize, slot: BindSlot },
    RowToggle(usize),
    Keycap(u8),
    PadSlot(usize),
    ToggleHoldMode,
    AnalogStep(i8),
    ClearSlot(BindSlot),
    ResetRow,
    UnbindKey(u8),
    AssignKey,
    RebindCancel,
    ResetYes,
    ResetNo,
    ConflictChoice(usize),
    ModalBackdrop,
}

#[derive(Clone, Debug)]
pub(super) struct BindRow {
    pub(super) action_label: String,
    pub(super) control_key: &'static str,
    pub(super) scope: BindScope,
    pub(super) controller_slot: usize,
    pub(super) controller_glyph: String,
    pub(super) pair: [Option<u8>; 2],
    pub(super) inherited_hint: Option<String>,
    pub(super) toggleable: bool,
    pub(super) toggle_on: bool,
    pub(super) analog_pct: Option<u8>,
}

#[derive(Clone, Debug)]
pub(super) struct KeyCtxSummary {
    pub(super) ctx_name: String,
    pub(super) action_name: String,
    pub(super) glyph: String,
}

#[derive(Clone, Debug)]
pub(super) struct PanelView {
    pub(super) ctx: usize,
    pub(super) ctx_title: String,
    pub(super) subtitle: String,
    pub(super) mode: ViewMode,
    pub(super) ps_glyphs: bool,
    pub(super) iso: bool,
    pub(super) numpad: bool,
    pub(super) numpad_auto: bool,
    pub(super) truekeys_file: Option<String>,
    pub(super) rows: Vec<BindRow>,
    pub(super) focused_row: Option<usize>,
    pub(super) focused_slot: BindSlot,
    pub(super) scroll: usize,
    pub(super) pad_slots: Vec<(String, String, String, Vec<&'static str>)>,
    pub(super) pad_at: Option<usize>,
    pub(super) selected_vk: Option<u8>,
    pub(super) live_vk: Option<u8>,
    pub(super) hover: Option<HitTarget>,
    pub(super) inspector_across: Vec<(u8, Vec<KeyCtxSummary>)>,
    pub(super) conflict: Option<ConflictPrompt>,
}

static HIT_MAP: Mutex<Vec<([f32; 4], HitTarget)>> = Mutex::new(Vec::new());

pub(super) fn commit_hit_map(rects: Vec<([f32; 4], HitTarget)>) {
    *HIT_MAP.lock().unwrap_or_else(|e| e.into_inner()) = rects;
}

pub(super) fn clear_hit_map() {
    HIT_MAP.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

pub(super) fn client_to_ref_with_layout(
    px: i32,
    py: i32,
    cw: u32,
    ch: u32,
    layout: Option<larp_gpu::overlay::MiddleLayout>,
) -> Option<(f32, f32)> {
    if cw < 64 || ch < 36 {
        return None;
    }
    if let Some(l) = layout
        && l.buf_w > 0
        && l.buf_h > 0
        && l.paint_w > 0
        && l.paint_h > 0
        && l.drawn_w > 0
        && l.drawn_h > 0
    {
        let bx = (px as f32 + 0.5) * (l.buf_w as f32 / cw as f32);
        let by = (py as f32 + 0.5) * (l.buf_h as f32 / ch as f32);
        let ux = (bx - l.left as f32) * (l.paint_w as f32 / l.drawn_w as f32);
        let uy = (by - l.top as f32) * (l.paint_h as f32 / l.drawn_h as f32);
        let k = (l.paint_w as f32 / 1920.0).min(l.paint_h as f32 / 1080.0);
        if k <= 0.0 {
            return None;
        }
        let ox = (l.paint_w as f32 - 1920.0 * k) * 0.5;
        let oy = (l.paint_h as f32 - 1080.0 * k) * 0.5;
        return Some(((ux - ox) / k, (uy - oy) / k));
    }
    let w = cw as f32;
    let h = ch as f32;
    let k = (w / 1920.0).min(h / 1080.0);
    if k <= 0.0 {
        return None;
    }
    let ox = (w - 1920.0 * k) / 2.0;
    let oy = (h - 1080.0 * k) / 2.0;
    Some(((px as f32 + 0.5 - ox) / k, (py as f32 + 0.5 - oy) / k))
}

pub(super) fn ref_coords(px: i32, py: i32, cw: u32, ch: u32) -> Option<(f32, f32)> {
    client_to_ref_with_layout(px, py, cw, ch, larp_gpu::overlay::middle_layout())
}

pub(super) fn hit_test_in(
    rects: &[([f32; 4], HitTarget)],
    px: i32,
    py: i32,
    cw: u32,
    ch: u32,
) -> Option<HitTarget> {
    let (rx, ry) = ref_coords(px, py, cw, ch)?;
    rects
        .iter()
        .rev()
        .find(|([x0, y0, x1, y1], _)| rx >= *x0 && rx <= *x1 && ry >= *y0 && ry <= *y1)
        .map(|(_, target)| *target)
}

pub(super) fn hit_test(px: i32, py: i32, cw: u32, ch: u32) -> Option<HitTarget> {
    let guard = HIT_MAP.lock().unwrap_or_else(|e| e.into_inner());
    hit_test_in(&guard, px, py, cw, ch)
}

pub(super) fn is_rebind_cancel_hit(px: i32, py: i32, cw: u32, ch: u32) -> bool {
    hit_test(px, py, cw, ch) == Some(HitTarget::RebindCancel)
}

pub(super) fn slot_glyph(slot: usize, ps: bool) -> &'static str {
    if ps {
        return SLOTS.get(slot).map_or("", |s| s.0);
    }
    match slot {
        0 => "VIEW",
        1 => "LB",
        2 => "LT",
        3 => "D↑",
        4 => "D←",
        5 => "D↓",
        6 => "D→",
        7 => "LS",
        8 => "L",
        9 => "MENU",
        10 => "RB",
        11 => "RT",
        12 => "Y",
        13 => "X",
        14 => "B",
        15 => "A",
        16 => "RS",
        17 => "R",
        _ => "",
    }
}

fn format_pair_preview(pair: [Option<u8>; 2]) -> String {
    match pair {
        [Some(a), Some(b)] => format!("{}, {}", mouse::vk_short_label(a), mouse::vk_short_label(b)),
        [Some(a), None] | [None, Some(a)] => mouse::vk_short_label(a),
        [None, None] => "—".to_owned(),
    }
}

fn friendly_control_label(control_key: &str, base_action: &str) -> String {
    match control_key {
        "move_up" => "Move forward".to_owned(),
        "move_down" => "Move backward".to_owned(),
        "move_left" => "Move left".to_owned(),
        "move_right" => "Move right".to_owned(),
        "veh_gas" => "Accelerate (gas)".to_owned(),
        "veh_brake" => "Brake / reverse".to_owned(),
        "veh_lean_fwd" => "Bike / boat lean forward".to_owned(),
        "veh_lean_back" => "Bike / boat lean back".to_owned(),
        "horn" => "Horn / siren".to_owned(),
        "radio_wheel" => "Radio / vehicle menu".to_owned(),
        "headlights" => "Headlights".to_owned(),
        "handbrake" => "Handbrake".to_owned(),
        "walk" => "Walk (slow pace)".to_owned(),
        "focus" => "Focus / special".to_owned(),
        "left_stick_drag" => "Puzzle left-stick drag".to_owned(),
        "right_stick_drag" => "Puzzle right-stick drag".to_owned(),
        "right_stick_mouse" => "Mouse analog right stick".to_owned(),
        "flight_throttle_up" => "Throttle up".to_owned(),
        "flight_throttle_down" => "Throttle down / brake".to_owned(),
        "flight_pitch_down" => "Pitch nose down".to_owned(),
        "flight_pitch_up" => "Pitch nose up".to_owned(),
        "flight_roll_left" => "Roll left".to_owned(),
        "flight_roll_right" => "Roll right".to_owned(),
        "flight_yaw_left" => "Yaw left".to_owned(),
        "flight_yaw_right" => "Yaw right".to_owned(),
        "flight_fire" => "Fire aircraft weapons".to_owned(),
        "flight_gear" => "Landing gear".to_owned(),
        _ if !base_action.is_empty() => base_action.to_owned(),
        _ => control_key.replace('_', " "),
    }
}

fn format_inherited_hint(
    control_key: &str,
    pair: [Option<u8>; 2],
    resolve_binds: &dyn Fn(&str) -> [Option<u8>; 2],
) -> Option<String> {
    if pair[0].is_some() || pair[1].is_some() {
        if matches!(control_key, "aim_key") && !pair.iter().flatten().any(|&v| matches!(v, 1..=6)) {
            return Some("+RMB (mouse fallback)".to_owned());
        }
        if matches!(control_key, "shoot_key") && !pair.iter().flatten().any(|&v| matches!(v, 1..=6)) {
            return Some("+LMB (mouse fallback)".to_owned());
        }
        return None;
    }
    match control_key {
        "veh_gas" => Some(format!("Inherits {}", format_pair_preview(resolve_binds("move_up")))),
        "veh_brake" => Some(format!("Inherits {}", format_pair_preview(resolve_binds("move_down")))),
        "veh_lean_fwd" => Some("Bikes/boats: SHIFT (cars: unbound)".to_owned()),
        "veh_lean_back" => Some("Bikes/boats: CTRL (cars: unbound)".to_owned()),
        _ => None,
    }
}

pub(super) fn build_rows_with(
    scheme: usize,
    ctx: usize,
    driving: bool,
    flying: bool,
    ps_glyphs: bool,
    resolve_binds: &dyn Fn(&str) -> [Option<u8>; 2],
    resolve_toggle: &dyn Fn(&str) -> bool,
    resolve_analog: &dyn Fn(&str) -> Option<u8>,
) -> Vec<BindRow> {
    let mut rows = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();

    let push_row = |rows: &mut Vec<BindRow>,
                    seen: &mut Vec<&'static str>,
                    action_id: &'static str,
                    control_key: &'static str,
                    slot: usize,
                    label_override: Option<&str>| {
        if seen.contains(&control_key) {
            return;
        }
        seen.push(control_key);
        let pair = resolve_binds(control_key);
        let base_word = if action_id.is_empty() {
            String::new()
        } else {
            let key = format!("look.keys.act.{action_id}");
            let w = t(&key);
            if w.starts_with("look.keys.") { action_id.replace('_', " ") } else { w.to_owned() }
        };
        let label = label_override
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| friendly_control_label(control_key, &base_word));
        rows.push(BindRow {
            action_label: label,
            control_key,
            scope: mouse::control_scope(control_key),
            controller_slot: slot,
            controller_glyph: slot_glyph(slot, ps_glyphs).to_owned(),
            pair,
            inherited_hint: format_inherited_hint(control_key, pair, resolve_binds),
            toggleable: mouse::is_toggleable(control_key),
            toggle_on: resolve_toggle(control_key),
            analog_pct: resolve_analog(control_key),
        });
    };

    // Order matches intuitive gameplay priority across left and right halves of the controller.
    let order = [8usize, 15, 7, 13, 14, 12, 2, 11, 1, 10, 3, 4, 5, 6, 16, 0, 9];
    for &slot in &order {
        let act = action(scheme, ctx, slot);
        if act.is_empty() {
            continue;
        }
        if matches!(ctx, 3 | 5) {
            match slot {
                2 => {
                    push_row(&mut rows, &mut seen, act, if driving { "veh_brake" } else { "aim_key" }, slot, None);
                    continue;
                }
                11 => {
                    push_row(&mut rows, &mut seen, act, if driving { "veh_gas" } else { "shoot_key" }, slot, None);
                    continue;
                }
                8 if driving => {
                    push_row(&mut rows, &mut seen, act, "move_left", slot, Some("Steer left"));
                    push_row(&mut rows, &mut seen, act, "move_right", slot, Some("Steer right"));
                    continue;
                }
                7 if driving => {
                    push_row(&mut rows, &mut seen, act, "horn", slot, None);
                    continue;
                }
                15 if driving => {
                    push_row(&mut rows, &mut seen, act, "handbrake", slot, None);
                    continue;
                }
                4 => {
                    push_row(&mut rows, &mut seen, act, "radio_wheel", slot, None);
                    continue;
                }
                13 | 14 if act == "lights" => {
                    push_row(&mut rows, &mut seen, act, "headlights", slot, None);
                    continue;
                }
                _ => {}
            }
        }
        if ctx == 4 {
            match slot {
                2 => {
                    push_row(&mut rows, &mut seen, act, if flying { "flight_throttle_down" } else { "aim_key" }, slot, None);
                    continue;
                }
                11 => {
                    push_row(&mut rows, &mut seen, act, if flying { "flight_throttle_up" } else { "shoot_key" }, slot, None);
                    continue;
                }
                7 => {
                    push_row(&mut rows, &mut seen, act, if flying { "flight_gear" } else { "crouch" }, slot, None);
                    continue;
                }
                8 if flying => {
                    push_row(&mut rows, &mut seen, act, "flight_pitch_down", slot, None);
                    push_row(&mut rows, &mut seen, act, "flight_pitch_up", slot, None);
                    push_row(&mut rows, &mut seen, act, "flight_roll_left", slot, None);
                    push_row(&mut rows, &mut seen, act, "flight_roll_right", slot, None);
                    continue;
                }
                10 => {
                    push_row(&mut rows, &mut seen, act, if flying { "flight_fire" } else { "cover" }, slot, None);
                    continue;
                }
                13 => {
                    push_row(&mut rows, &mut seen, act, if flying { "flight_yaw_left" } else { "jump" }, slot, None);
                    continue;
                }
                14 => {
                    push_row(&mut rows, &mut seen, act, if flying { "flight_yaw_right" } else { "reload" }, slot, None);
                    continue;
                }
                _ => {}
            }
        }
        let ctrls = slot_controls(ctx, slot, driving, flying);
        if ctrls.len() == 4 && ctrls[0] == "move_up" {
            for (&k, lbl) in ctrls
                .iter()
                .zip(["Move forward", "Move left", "Move backward", "Move right"])
            {
                push_row(&mut rows, &mut seen, act, k, slot, Some(lbl));
            }
        } else {
            for &k in &ctrls {
                push_row(&mut rows, &mut seen, act, k, slot, None);
            }
        }
    }

    // Extras surfaced by scenario so PC players can bind every dedicated key cleanly.
    if ctx == 0 {
        push_row(&mut rows, &mut seen, "", "walk", 8, None);
        push_row(&mut rows, &mut seen, "", "focus", 16, None);
        push_row(&mut rows, &mut seen, "", "left_stick_drag", 8, None);
        push_row(&mut rows, &mut seen, "", "right_stick_drag", 17, None);
        push_row(&mut rows, &mut seen, "", "right_stick_mouse", 17, None);
    } else if matches!(ctx, 3 | 5) {
        push_row(&mut rows, &mut seen, "steer_lean", "veh_lean_fwd", 8, None);
        push_row(&mut rows, &mut seen, "steer_lean", "veh_lean_back", 8, None);
        push_row(&mut rows, &mut seen, "horn", "horn", 7, None);
        push_row(&mut rows, &mut seen, "handbrake", "handbrake", 15, None);
        push_row(&mut rows, &mut seen, "radio", "radio_wheel", 4, None);
        push_row(&mut rows, &mut seen, "lights", "headlights", if scheme == 0 { 14 } else { 13 }, None);
        if ctx == 3 {
            push_row(&mut rows, &mut seen, "", "left_stick_drag", 8, None);
            push_row(&mut rows, &mut seen, "", "right_stick_drag", 17, None);
            push_row(&mut rows, &mut seen, "", "right_stick_mouse", 17, None);
        }
    } else if ctx == 4 {
        for (k, sl) in [
            ("flight_throttle_up", 11usize),
            ("flight_throttle_down", 2),
            ("flight_pitch_down", 8),
            ("flight_pitch_up", 8),
            ("flight_roll_left", 8),
            ("flight_roll_right", 8),
            ("flight_yaw_left", 13),
            ("flight_yaw_right", 14),
            ("flight_fire", 10),
            ("flight_gear", 7),
        ] {
            push_row(&mut rows, &mut seen, "", k, sl, None);
        }
    }

    rows
}

pub(super) fn build_rows(
    scheme: usize,
    ctx: usize,
    driving: bool,
    flying: bool,
    ps_glyphs: bool,
) -> Vec<BindRow> {
    build_rows_with(
        scheme,
        ctx,
        driving,
        flying,
        ps_glyphs,
        &mouse::control_binds,
        &mouse::toggle_enabled,
        &mouse::analog_pct,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_panel_view(
    kb: &KeybindsState,
    scheme: usize,
    ctx: usize,
    pad_at: Option<usize>,
    chinese: bool,
    resolve_binds: &dyn Fn(&str) -> [Option<u8>; 2],
    resolve_toggle: &dyn Fn(&str) -> bool,
    resolve_analog: &dyn Fn(&str) -> Option<u8>,
    truekeys_file: Option<String>,
    driving: bool,
    flying: bool,
) -> PanelView {
    let ctx_clamped = ctx.min(CONTEXTS.len() - 1);
    let rows = build_rows_with(
        scheme,
        ctx_clamped,
        driving || matches!(ctx_clamped, 3 | 5),
        flying || ctx_clamped == 4,
        kb.ps_glyphs,
        resolve_binds,
        resolve_toggle,
        resolve_analog,
    );
    let max_scroll = rows.len().saturating_sub(LIST_VISIBLE);
    let focused_row = kb.focused_row.map(|r| r.min(rows.len().saturating_sub(1)));
    let scroll = kb.scroll.min(max_scroll);

    let pad_slots = (0..18)
        .map(|slot| {
            let act_id = action(scheme, ctx_clamped, slot);
            let act = action_words(act_id);
            let ctrls = slot_controls(ctx_clamped, slot, driving, flying);
            let key_txt = match ctrls[..] {
                [] => upper(t("look.section.mouse"), chinese),
                [k] => {
                    let pair = resolve_binds(k);
                    let txt = format_pair_preview(pair);
                    if txt == "—" && matches!(ctx_clamped, 3 | 5) && driving {
                        match k {
                            "veh_gas" | "move_up" => format_pair_preview(resolve_binds("move_up")),
                            "veh_brake" | "move_down" => format_pair_preview(resolve_binds("move_down")),
                            _ => txt,
                        }
                    } else {
                        txt
                    }
                }
                ref ks => ks
                    .iter()
                    .map(|k| {
                        resolve_binds(k)[0]
                            .map(mouse::vk_short_label)
                            .unwrap_or_else(|| "—".to_owned())
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            };
            let glyph = slot_glyph(slot, kb.ps_glyphs).to_owned();
            (act, key_txt, glyph, ctrls)
        })
        .collect();

    // Build cross-context lookup for the active/hovered/selected VK in Keyboard view.
    let active_vk = kb.live_vk.or(kb.selected_vk);
    let mut inspector_across = Vec::new();
    if let Some(vk) = active_vk {
        let mut summaries = Vec::new();
        let norm = mouse::normalize_key_vk(vk);
        for c_idx in 0..CONTEXTS.len() {
            let c_rows = build_rows_with(
                scheme,
                c_idx,
                driving || matches!(c_idx, 3 | 5),
                flying || c_idx == 4,
                kb.ps_glyphs,
                resolve_binds,
                resolve_toggle,
                resolve_analog,
            );
            for r in &c_rows {
                let matched = r.pair[0] == Some(norm)
                    || r.pair[1] == Some(norm)
                    || (norm == 0x02 && r.control_key == "aim_key" && !r.pair.iter().flatten().any(|&v| matches!(v, 1..=6)))
                    || (norm == 0x01 && r.control_key == "shoot_key" && !r.pair.iter().flatten().any(|&v| matches!(v, 1..=6)));
                if matched {
                    summaries.push(KeyCtxSummary {
                        ctx_name: t(CONTEXTS[c_idx]).to_owned(),
                        action_name: r.action_label.clone(),
                        glyph: r.controller_glyph.clone(),
                    });
                }
            }
        }
        inspector_across.push((norm, summaries));
    }

    let subtitle = match ctx_clamped {
        3 | 5 if !driving => "PC keyboard driving off — editing vehicle overrides".to_owned(),
        3 | 5 => "Driving & boat controls · Shift/Ctrl lean or custom overrides".to_owned(),
        4 if !flying => "Bind any aircraft control to activate pilot-seat keys".to_owned(),
        4 => "Pilot-seat aircraft controls · Numpad auto-shown in Keyboard view".to_owned(),
        _ => "Click any key cell to rebind live (saves to controls.ini)".to_owned(),
    };

    PanelView {
        ctx: ctx_clamped,
        ctx_title: upper(t(CONTEXTS[ctx_clamped]), chinese),
        subtitle,
        mode: kb.mode,
        ps_glyphs: kb.ps_glyphs,
        iso: kb.iso,
        numpad: kb.numpad_visible(ctx_clamped),
        numpad_auto: kb.numpad.is_none(),
        truekeys_file,
        rows,
        focused_row,
        focused_slot: kb.focused_slot,
        scroll,
        pad_slots,
        pad_at,
        selected_vk: kb.selected_vk,
        live_vk: kb.live_vk,
        hover: kb.hover,
        inspector_across,
        conflict: kb.conflict.clone(),
    }
}

pub(super) const LIST_VISIBLE: usize = 14;

#[derive(Clone, Copy)]
struct KeySpec {
    vk: u8,
    label: &'static str,
    w: f32,
    h: f32,
}

fn keyboard_rows(iso: bool) -> [Vec<(f32, KeySpec)>; 6] {
    // Function row: total 15.0u wide (gaps 0.666u each between ESC / F1-4 / F5-8 / F9-12).
    let row_fn = vec![
        (0.0, KeySpec { vk: 0x1B, label: "ESC", w: 1.0, h: 1.0 }),
        (1.666, KeySpec { vk: 0x70, label: "F1", w: 1.0, h: 1.0 }),
        (2.666, KeySpec { vk: 0x71, label: "F2", w: 1.0, h: 1.0 }),
        (3.666, KeySpec { vk: 0x72, label: "F3", w: 1.0, h: 1.0 }),
        (4.666, KeySpec { vk: 0x73, label: "F4", w: 1.0, h: 1.0 }),
        (6.333, KeySpec { vk: 0x74, label: "F5", w: 1.0, h: 1.0 }),
        (7.333, KeySpec { vk: 0x75, label: "F6", w: 1.0, h: 1.0 }),
        (8.333, KeySpec { vk: 0x76, label: "F7", w: 1.0, h: 1.0 }),
        (9.333, KeySpec { vk: 0x77, label: "F8", w: 1.0, h: 1.0 }),
        (11.0, KeySpec { vk: 0x78, label: "F9", w: 1.0, h: 1.0 }),
        (12.0, KeySpec { vk: 0x79, label: "F10", w: 1.0, h: 1.0 }),
        (13.0, KeySpec { vk: 0x7A, label: "F11", w: 1.0, h: 1.0 }),
        (14.0, KeySpec { vk: 0x7B, label: "F12", w: 1.0, h: 1.0 }),
    ];

    let row_1 = vec![
        (0.0, KeySpec { vk: 0xC0, label: "`", w: 1.0, h: 1.0 }),
        (1.0, KeySpec { vk: b'1', label: "1", w: 1.0, h: 1.0 }),
        (2.0, KeySpec { vk: b'2', label: "2", w: 1.0, h: 1.0 }),
        (3.0, KeySpec { vk: b'3', label: "3", w: 1.0, h: 1.0 }),
        (4.0, KeySpec { vk: b'4', label: "4", w: 1.0, h: 1.0 }),
        (5.0, KeySpec { vk: b'5', label: "5", w: 1.0, h: 1.0 }),
        (6.0, KeySpec { vk: b'6', label: "6", w: 1.0, h: 1.0 }),
        (7.0, KeySpec { vk: b'7', label: "7", w: 1.0, h: 1.0 }),
        (8.0, KeySpec { vk: b'8', label: "8", w: 1.0, h: 1.0 }),
        (9.0, KeySpec { vk: b'9', label: "9", w: 1.0, h: 1.0 }),
        (10.0, KeySpec { vk: b'0', label: "0", w: 1.0, h: 1.0 }),
        (11.0, KeySpec { vk: 0xBD, label: "-", w: 1.0, h: 1.0 }),
        (12.0, KeySpec { vk: 0xBB, label: "=", w: 1.0, h: 1.0 }),
        (13.0, KeySpec { vk: 0x08, label: "BKSP", w: 2.0, h: 1.0 }),
    ];

    let mut row_2 = vec![
        (0.0, KeySpec { vk: 0x09, label: "TAB", w: 1.5, h: 1.0 }),
        (1.5, KeySpec { vk: b'Q', label: "Q", w: 1.0, h: 1.0 }),
        (2.5, KeySpec { vk: b'W', label: "W", w: 1.0, h: 1.0 }),
        (3.5, KeySpec { vk: b'E', label: "E", w: 1.0, h: 1.0 }),
        (4.5, KeySpec { vk: b'R', label: "R", w: 1.0, h: 1.0 }),
        (5.5, KeySpec { vk: b'T', label: "T", w: 1.0, h: 1.0 }),
        (6.5, KeySpec { vk: b'Y', label: "Y", w: 1.0, h: 1.0 }),
        (7.5, KeySpec { vk: b'U', label: "U", w: 1.0, h: 1.0 }),
        (8.5, KeySpec { vk: b'I', label: "I", w: 1.0, h: 1.0 }),
        (9.5, KeySpec { vk: b'O', label: "O", w: 1.0, h: 1.0 }),
        (10.5, KeySpec { vk: b'P', label: "P", w: 1.0, h: 1.0 }),
        (11.5, KeySpec { vk: 0xDB, label: "[", w: 1.0, h: 1.0 }),
        (12.5, KeySpec { vk: 0xDD, label: "]", w: 1.0, h: 1.0 }),
    ];
    if iso {
        // Tall ISO Enter spans row 2 & row 3 on the right edge (`13.5..15.0` x `1.0`, plus lower stem).
        row_2.push((13.5, KeySpec { vk: 0x0D, label: "ENTER", w: 1.5, h: 1.0 }));
    } else {
        row_2.push((13.5, KeySpec { vk: 0xDC, label: "\\", w: 1.5, h: 1.0 }));
    }

    let mut row_3 = vec![
        (0.0, KeySpec { vk: 0x14, label: "CAPS", w: 1.75, h: 1.0 }),
        (1.75, KeySpec { vk: b'A', label: "A", w: 1.0, h: 1.0 }),
        (2.75, KeySpec { vk: b'S', label: "S", w: 1.0, h: 1.0 }),
        (3.75, KeySpec { vk: b'D', label: "D", w: 1.0, h: 1.0 }),
        (4.75, KeySpec { vk: b'F', label: "F", w: 1.0, h: 1.0 }),
        (5.75, KeySpec { vk: b'G', label: "G", w: 1.0, h: 1.0 }),
        (6.75, KeySpec { vk: b'H', label: "H", w: 1.0, h: 1.0 }),
        (7.75, KeySpec { vk: b'J', label: "J", w: 1.0, h: 1.0 }),
        (8.75, KeySpec { vk: b'K', label: "K", w: 1.0, h: 1.0 }),
        (9.75, KeySpec { vk: b'L', label: "L", w: 1.0, h: 1.0 }),
        (10.75, KeySpec { vk: 0xBA, label: ";", w: 1.0, h: 1.0 }),
        (11.75, KeySpec { vk: 0xDE, label: "'", w: 1.0, h: 1.0 }),
    ];
    if iso {
        row_3.push((12.75, KeySpec { vk: 0xDC, label: "#", w: 1.0, h: 1.0 }));
        row_3.push((13.75, KeySpec { vk: 0x0D, label: "ENT", w: 1.25, h: 1.0 }));
    } else {
        row_3.push((12.75, KeySpec { vk: 0x0D, label: "ENTER", w: 2.25, h: 1.0 }));
    }

    let mut row_4 = if iso {
        vec![
            (0.0, KeySpec { vk: 0x10, label: "LSHF", w: 1.25, h: 1.0 }),
            (1.25, KeySpec { vk: 0xE2, label: "\\|", w: 1.0, h: 1.0 }),
        ]
    } else {
        vec![(0.0, KeySpec { vk: 0x10, label: "SHIFT", w: 2.25, h: 1.0 })]
    };
    let z_base = 2.25;
    for (i, (vk, lbl)) in [
        (b'Z', "Z"),
        (b'X', "X"),
        (b'C', "C"),
        (b'V', "V"),
        (b'B', "B"),
        (b'N', "N"),
        (b'M', "M"),
        (0xBC, ","),
        (0xBE, "."),
        (0xBF, "/"),
    ]
    .into_iter()
    .enumerate()
    {
        row_4.push((z_base + i as f32, KeySpec { vk, label: lbl, w: 1.0, h: 1.0 }));
    }
    row_4.push((12.25, KeySpec { vk: 0x10, label: "RSHF", w: 2.75, h: 1.0 }));

    let row_5 = vec![
        (0.0, KeySpec { vk: 0x11, label: "CTRL", w: 1.25, h: 1.0 }),
        (1.25, KeySpec { vk: 0, label: "SYS", w: 1.25, h: 1.0 }),
        (2.5, KeySpec { vk: 0x12, label: "ALT", w: 1.25, h: 1.0 }),
        (3.75, KeySpec { vk: 0x20, label: "SPACE", w: 6.25, h: 1.0 }),
        (10.0, KeySpec { vk: 0x12, label: "RALT", w: 1.25, h: 1.0 }),
        (11.25, KeySpec { vk: 0, label: "FN", w: 1.25, h: 1.0 }),
        (12.5, KeySpec { vk: 0, label: "OPT", w: 1.25, h: 1.0 }),
        (13.75, KeySpec { vk: 0x11, label: "RCTL", w: 1.25, h: 1.0 }),
    ];

    [row_fn, row_1, row_2, row_3, row_4, row_5]
}

fn nav_keys() -> Vec<(f32, f32, KeySpec)> {
    // `(x_offset_from_nav, row_0..5, KeySpec)` — row_0 is 0.0, row_1..5 are 1.3..5.3
    let r = [0.0f32, 1.25, 2.25, 3.25, 4.25, 5.25];
    vec![
        (0.0, r[0], KeySpec { vk: 0, label: "PRT", w: 1.0, h: 1.0 }),
        (1.0, r[0], KeySpec { vk: 0, label: "SCR", w: 1.0, h: 1.0 }),
        (2.0, r[0], KeySpec { vk: 0x13, label: "PAU", w: 1.0, h: 1.0 }),
        (0.0, r[1], KeySpec { vk: 0x2D, label: "INS", w: 1.0, h: 1.0 }),
        (1.0, r[1], KeySpec { vk: 0x24, label: "HOM", w: 1.0, h: 1.0 }),
        (2.0, r[1], KeySpec { vk: 0x21, label: "PGU", w: 1.0, h: 1.0 }),
        (0.0, r[2], KeySpec { vk: 0x2E, label: "DEL", w: 1.0, h: 1.0 }),
        (1.0, r[2], KeySpec { vk: 0x23, label: "END", w: 1.0, h: 1.0 }),
        (2.0, r[2], KeySpec { vk: 0x22, label: "PGD", w: 1.0, h: 1.0 }),
        (1.0, r[4], KeySpec { vk: 0x26, label: "↑", w: 1.0, h: 1.0 }),
        (0.0, r[5], KeySpec { vk: 0x25, label: "←", w: 1.0, h: 1.0 }),
        (1.0, r[5], KeySpec { vk: 0x28, label: "↓", w: 1.0, h: 1.0 }),
        (2.0, r[5], KeySpec { vk: 0x27, label: "→", w: 1.0, h: 1.0 }),
    ]
}

fn numpad_keys() -> Vec<(f32, f32, KeySpec)> {
    let r = [1.25f32, 2.25, 3.25, 4.25, 5.25];
    vec![
        (0.0, r[0], KeySpec { vk: 0, label: "NLK", w: 1.0, h: 1.0 }),
        (1.0, r[0], KeySpec { vk: 0x6F, label: "N/", w: 1.0, h: 1.0 }),
        (2.0, r[0], KeySpec { vk: 0x6A, label: "N*", w: 1.0, h: 1.0 }),
        (3.0, r[0], KeySpec { vk: 0x6D, label: "N-", w: 1.0, h: 1.0 }),
        (0.0, r[1], KeySpec { vk: 0x67, label: "N7", w: 1.0, h: 1.0 }),
        (1.0, r[1], KeySpec { vk: 0x68, label: "N8", w: 1.0, h: 1.0 }),
        (2.0, r[1], KeySpec { vk: 0x69, label: "N9", w: 1.0, h: 1.0 }),
        (3.0, r[1], KeySpec { vk: 0x6B, label: "N+", w: 1.0, h: 2.0 }),
        (0.0, r[2], KeySpec { vk: 0x64, label: "N4", w: 1.0, h: 1.0 }),
        (1.0, r[2], KeySpec { vk: 0x65, label: "N5", w: 1.0, h: 1.0 }),
        (2.0, r[2], KeySpec { vk: 0x66, label: "N6", w: 1.0, h: 1.0 }),
        (0.0, r[3], KeySpec { vk: 0x61, label: "N1", w: 1.0, h: 1.0 }),
        (1.0, r[3], KeySpec { vk: 0x62, label: "N2", w: 1.0, h: 1.0 }),
        (2.0, r[3], KeySpec { vk: 0x63, label: "N3", w: 1.0, h: 1.0 }),
        (3.0, r[3], KeySpec { vk: 0x0D, label: "ENT", w: 1.0, h: 2.0 }),
        (0.0, r[4], KeySpec { vk: 0x60, label: "N0", w: 2.0, h: 1.0 }),
        (2.0, r[4], KeySpec { vk: 0x6E, label: "N.", w: 1.0, h: 1.0 }),
    ]
}

#[cfg(test)]
pub(super) fn all_keyboard_vks(iso: bool, include_numpad: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for row in keyboard_rows(iso) {
        for (_, k) in row {
            if k.vk != 0 {
                out.push(k.vk);
            }
        }
    }
    for (_, _, k) in nav_keys() {
        if k.vk != 0 {
            out.push(k.vk);
        }
    }
    if include_numpad {
        for (_, _, k) in numpad_keys() {
            if k.vk != 0 {
                out.push(k.vk);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_btn(
    c: &mut Canvas,
    geo: Geo,
    hits: &mut Vec<([f32; 4], HitTarget)>,
    x1_ref: f32,
    ymid_ref: f32,
    text: &str,
    active: bool,
    hovered: bool,
    accent: Rgb,
    target: HitTarget,
) -> f32 {
    let f = (HEAD_FACE, geo.px(14.5), 700);
    let tw = c.width(text, f);
    let pad = geo.s(12.0);
    let w_px = (tw + pad * 2.0).max(geo.s(46.0));
    let w_ref = w_px / geo.k;
    let h_ref = 28.0;
    let x0_ref = x1_ref - w_ref;
    let y0_ref = ymid_ref - h_ref * 0.5;
    let y1_ref = ymid_ref + h_ref * 0.5;

    let (x0, y0, x1, y1) = (geo.x(x0_ref), geo.y(y0_ref), geo.x(x1_ref), geo.y(y1_ref));
    let bg = if active {
        ROW_SEL_L
    } else if hovered {
        ROW_OPT_ACTIVE
    } else {
        PILL_BG
    };
    let border = if active || hovered { accent } else { WHITE };
    let border_a = if active { 0.90 } else if hovered { 0.68 } else { 0.16 };
    c.rounded_rect(x0, y0, x1, y1, geo.s(5.5), bg, 0.96, true);
    c.rounded_outline(x0, y0, x1, y1, geo.s(5.5), geo.s(1.2).max(1.0), border, border_a);
    let ink = if active { WHITE } else { LILAC };
    c.text(x0 + (w_px - tw) * 0.5, geo.y(ymid_ref), text, f, ink);
    hits.push(([x0_ref, y0_ref, x1_ref, y1_ref], target));
    x0_ref
}

pub(super) fn paint_keys_panel(
    c: &mut Canvas,
    geo: Geo,
    p: &PanelView,
    hits: &mut Vec<([f32; 4], HitTarget)>,
) {
    static PANEL_HB: AtomicBool = AtomicBool::new(false);
    if !PANEL_HB.swap(true, Ordering::Relaxed) {
        tracing::info!(
            mode = ?p.mode,
            ctx = p.ctx,
            rows = p.rows.len(),
            "settings: F10 Key Bindings panel active"
        );
    }

    let cap_geo = Geo { text: 1.0, ..geo };
    let ui_geo = Geo { text: geo.text.min(1.12), ..geo };
    let line_t = geo.s(1.2).max(1.0);
    let (px0, px1) = (584.0f32, 1860.0f32);

    // ------------------------------------------------- Header bar (title + warnings + pills)
    let hdr_mid = 192.0f32;
    let mut right = px1;

    if p.mode == ViewMode::Keyboard {
        let num_lbl = if p.numpad_auto {
            if p.numpad { "NUMPAD: AUTO ON" } else { "NUMPAD: AUTO OFF" }
        } else if p.numpad {
            "NUMPAD: ON"
        } else {
            "NUMPAD: OFF"
        };
        right = draw_pill_btn(
            c,
            cap_geo,
            hits,
            right,
            hdr_mid,
            num_lbl,
            p.numpad,
            p.hover == Some(HitTarget::ToggleNumpad),
            PINK,
            HitTarget::ToggleNumpad,
        ) - 8.0;

        let iso_lbl = if p.iso { "LAYOUT: ISO" } else { "LAYOUT: ANSI" };
        right = draw_pill_btn(
            c,
            cap_geo,
            hits,
            right,
            hdr_mid,
            iso_lbl,
            p.iso,
            p.hover == Some(HitTarget::ToggleIso),
            PINK,
            HitTarget::ToggleIso,
        ) - 8.0;
    }

    let glyph_lbl = if p.ps_glyphs { "GLYPHS: PS" } else { "GLYPHS: XBOX" };
    right = draw_pill_btn(
        c,
        cap_geo,
        hits,
        right,
        hdr_mid,
        glyph_lbl,
        p.ps_glyphs,
        p.hover == Some(HitTarget::ToggleGlyphs),
        LILAC,
        HitTarget::ToggleGlyphs,
    ) - 10.0;

    for (lbl, mode) in [
        ("PAD", ViewMode::Pad),
        ("KEYBOARD", ViewMode::Keyboard),
        ("LIST", ViewMode::List),
    ] {
        right = draw_pill_btn(
            c,
            cap_geo,
            hits,
            right,
            hdr_mid,
            lbl,
            p.mode == mode,
            p.hover == Some(HitTarget::Mode(mode)),
            PINK,
            HitTarget::Mode(mode),
        ) - 6.0;
    }

    if let Some(ref tk_file) = p.truekeys_file {
        let badge_f = (HEAD_FACE, cap_geo.px(13.5), 700);
        let msg = if tk_file.ends_with(".ini") {
            "TRUEKEYS LIVE (truekeys.ini)".to_owned()
        } else {
            format!("TRUEKEYS ({tk_file})")
        };
        let bw = c.width(&msg, badge_f) + geo.s(18.0);
        let bx1 = right - 8.0;
        let bx0 = bx1 - bw / geo.k;
        if bx0 > px0 + 280.0 {
            c.rounded_rect(
                geo.x(bx0),
                geo.y(hdr_mid - 13.0),
                geo.x(bx1),
                geo.y(hdr_mid + 13.0),
                geo.s(4.5),
                AMBER_BG,
                0.96,
                true,
            );
            c.rounded_outline(
                geo.x(bx0),
                geo.y(hdr_mid - 13.0),
                geo.x(bx1),
                geo.y(hdr_mid + 13.0),
                geo.s(4.5),
                line_t,
                AMBER,
                0.70,
            );
            c.text(geo.x(bx0) + geo.s(9.0), geo.y(hdr_mid), &msg, badge_f, AMBER);
            right = bx0 - 10.0;
        }
    }

    let title_f = (HEAD_FACE, ui_geo.px(27.0), 700);
    let title_room = geo.s((right - px0 - 14.0).max(160.0));
    let fitted_title = c.fitted(&p.ctx_title, title_f, title_room);
    c.text(geo.x(px0), geo.y(184.0), &fitted_title, title_f, WHITE);
    let sub_f = (BODY_FACE, ui_geo.px(14.5), 400);
    let fitted_sub = c.fitted(&p.subtitle, sub_f, title_room);
    c.text(geo.x(px0), geo.y(208.0), &fitted_sub, sub_f, DIM);

    c.fade_rect_x(
        geo.x(px0),
        geo.y(224.0),
        geo.x(px1),
        geo.y(224.0) + geo.s(1.6).max(1.0),
        PINK,
        PEACH,
        0.80,
        0.0,
        false,
    );

    match p.mode {
        ViewMode::List => paint_list_view(c, cap_geo, ui_geo, p, hits, line_t),
        ViewMode::Keyboard => paint_keyboard_view(c, cap_geo, ui_geo, p, hits, line_t),
        ViewMode::Pad => paint_pad_view(c, cap_geo, ui_geo, p, hits, line_t),
    }
}

fn paint_list_view(
    c: &mut Canvas,
    geo: Geo,
    ui_geo: Geo,
    p: &PanelView,
    hits: &mut Vec<([f32; 4], HitTarget)>,
    line_t: f32,
) {
    let (px0, px1) = (584.0f32, 1860.0f32);
    let col_hdr_f = (HEAD_FACE, geo.px(14.5), 700);
    let row_f = (BODY_FACE, geo.px(17.5), 400);
    let row_bf = (BODY_FACE, geo.px(17.5), 600);
    let hint_f = (BODY_FACE, geo.px(13.5), 400);
    let cap_f = (HEAD_FACE, geo.px(15.0), 700);
    let tag_f = (HEAD_FACE, geo.px(13.5), 700);

    // Table column header bar (`y = 234..266`)
    c.rounded_rect(
        geo.x(px0),
        geo.y(234.0),
        geo.x(px1 - 12.0),
        geo.y(266.0),
        geo.s(6.0),
        RECESS_BG,
        0.92,
        true,
    );
    c.rounded_outline(
        geo.x(px0),
        geo.y(234.0),
        geo.x(px1 - 12.0),
        geo.y(266.0),
        geo.s(6.0),
        line_t,
        WHITE,
        0.08,
    );
    let hy = geo.y(250.0);
    c.text(geo.x(598.0), hy, "ACTION", col_hdr_f, LILAC);
    c.text(geo.x(1152.0), hy, "CONTROLLER", col_hdr_f, LILAC);
    c.text(geo.x(1312.0), hy, "PRIMARY", col_hdr_f, LILAC);
    c.text(geo.x(1542.0), hy, "SECONDARY", col_hdr_f, LILAC);
    c.text(geo.x(1766.0), hy, "INPUT", col_hdr_f, LILAC);

    // 14 scrollable rows (`y = 274..834`, 40px height)
    let row_y0 = 274.0f32;
    let row_h = 40.0f32;
    let end = (p.scroll + LIST_VISIBLE).min(p.rows.len());

    for idx in p.scroll..end {
        let row = &p.rows[idx];
        let r0 = row_y0 + (idx - p.scroll) as f32 * row_h;
        let r1 = r0 + row_h - 2.0;
        let rmid = geo.y((r0 + r1) * 0.5);
        let selected = p.focused_row == Some(idx);

        if selected {
            let rr = geo.s(6.0);
            let (rx0, ry0, rx1, ry1) = (geo.x(px0), geo.y(r0), geo.x(px1 - 12.0), geo.y(r1));
            c.rounded_rect_grad_x(rx0, ry0, rx1, ry1, rr, ROW_SEL_L, ROW_SEL_R, 0.96, true);
            c.rounded_outline(rx0, ry0, rx1, ry1, rr, line_t, PINK, 0.56);
            c.fill_grad_y_clipped(
                rx0,
                ry0,
                geo.x(px0 + 4.0),
                ry1,
                (rx0, ry0, rx1, ry1, rr),
                PINK,
                PEACH,
                1.0,
                true,
            );
        } else if (idx & 1) == 1 {
            c.rounded_rect(geo.x(px0), geo.y(r0), geo.x(px1 - 12.0), geo.y(r1), geo.s(4.0), ROW_OPT_ACTIVE, 0.30, true);
        } else {
            c.rect(geo.x(px0), geo.y(r1), geo.x(px1 - 12.0), geo.y(r1) + line_t, WHITE, 0.05, false);
        }

        // Column 1: Action label (+ muted inherited hint when unbound override)
        let f_lbl = if selected { row_bf } else { row_f };
        let lbl_col = if selected { WHITE } else { BODY_TEXT };
        let max_w = geo.s(520.0);
        let fitted_lbl = c.fitted(&row.action_label, f_lbl, max_w);
        c.text(geo.x(598.0), rmid, &fitted_lbl, f_lbl, lbl_col);
        if let Some(ref inh) = row.inherited_hint {
            let lw = c.width(&fitted_lbl, f_lbl);
            let avail = geo.s(1126.0 - 598.0) - lw - geo.s(14.0);
            if avail > geo.s(64.0) {
                let inh_fit = c.fitted(inh, hint_f, avail);
                c.text(geo.x(598.0) + lw + geo.s(10.0), rmid, &inh_fit, hint_f, DIM);
            }
        }

        // Column 2: Controller glyph pill (`1136..1296`)
        let g = &row.controller_glyph;
        let gw = c.width(g, cap_f);
        let g_box_w = (gw + geo.s(18.0)).max(geo.s(38.0));
        let g_cx = geo.x(1204.0);
        c.rounded_rect(
            g_cx - g_box_w * 0.5,
            rmid - geo.s(12.5),
            g_cx + g_box_w * 0.5,
            rmid + geo.s(12.5),
            geo.s(4.0),
            if boxed(SLOTS[row.controller_slot].0) { WHITE } else { PILL_BG },
            0.94,
            true,
        );
        if !boxed(SLOTS[row.controller_slot].0) {
            c.rounded_outline(
                g_cx - g_box_w * 0.5,
                rmid - geo.s(12.5),
                g_cx + g_box_w * 0.5,
                rmid + geo.s(12.5),
                geo.s(4.0),
                line_t,
                WHITE,
                0.45,
            );
        }
        c.text(
            g_cx - gw * 0.5,
            rmid,
            g,
            cap_f,
            if boxed(SLOTS[row.controller_slot].0) { BG_TL } else { WHITE },
        );

        // Columns 3 & 4: Primary & Secondary keycap cells
        for (slot, x0_c, x1_c, vk_opt) in [
            (BindSlot::Primary, 1310.0f32, 1524.0f32, row.pair[0]),
            (BindSlot::Secondary, 1538.0f32, 1752.0f32, row.pair[1]),
        ] {
            let cell_active = selected && p.focused_slot == slot;
            let cell_hover = p.hover == Some(HitTarget::ListCell { row: idx, slot });
            let bg = if cell_active {
                ROW_SEL_L
            } else if cell_hover {
                ROW_OPT_ACTIVE
            } else {
                KEYCAP_BG
            };
            let border = if cell_active || cell_hover {
                PINK
            } else if vk_opt.is_some() {
                WHITE
            } else {
                DIM
            };
            let border_a = if cell_active {
                0.96
            } else if cell_hover {
                0.76
            } else if vk_opt.is_some() {
                0.24
            } else {
                0.14
            };
            c.rounded_rect(
                geo.x(x0_c),
                geo.y(r0 + 3.0),
                geo.x(x1_c),
                geo.y(r1 - 3.0),
                geo.s(4.5),
                bg,
                0.94,
                true,
            );
            c.rounded_outline(
                geo.x(x0_c),
                geo.y(r0 + 3.0),
                geo.x(x1_c),
                geo.y(r1 - 3.0),
                geo.s(4.5),
                line_t,
                border,
                border_a,
            );
            let txt = match vk_opt {
                Some(vk) => {
                    let short = mouse::vk_short_label(vk);
                    let full = mouse::vk_name(vk);
                    if short.eq_ignore_ascii_case(&full) {
                        short
                    } else {
                        format!("{short} · {full}")
                    }
                }
                None => "—  Unbound".to_owned(),
            };
            let fitted_key = c.fitted(&txt, cap_f, geo.s(x1_c - x0_c - 18.0));
            let kw = c.width(&fitted_key, cap_f);
            let cx_mid = geo.x((x0_c + x1_c) * 0.5);
            c.text(
                cx_mid - kw * 0.5,
                rmid,
                &fitted_key,
                cap_f,
                if vk_opt.is_some() { WHITE } else { DIM },
            );
            hits.push(([x0_c, r0, x1_c, r1], HitTarget::ListCell { row: idx, slot }));
        }

        // Column 5: Hold / Toggle pill (`1760..1846`)
        let (tx0, tx1) = (1760.0f32, 1846.0f32);
        if row.toggleable {
            let hov = p.hover == Some(HitTarget::RowToggle(idx));
            let (bg, col) = if row.toggle_on {
                (LIVE_BG, LIVE_MINT)
            } else {
                (PILL_BG, LILAC)
            };
            c.rounded_rect(
                geo.x(tx0),
                geo.y(r0 + 4.0),
                geo.x(tx1),
                geo.y(r1 - 4.0),
                geo.s(4.0),
                bg,
                0.95,
                true,
            );
            c.rounded_outline(
                geo.x(tx0),
                geo.y(r0 + 4.0),
                geo.x(tx1),
                geo.y(r1 - 4.0),
                geo.s(4.0),
                line_t,
                col,
                if hov { 0.85 } else { 0.35 },
            );
            let word = if row.toggle_on { "TOGGLE" } else { "HOLD" };
            let ww = c.width(word, tag_f);
            c.text(geo.x((tx0 + tx1) * 0.5) - ww * 0.5, rmid, word, tag_f, col);
            hits.push(([tx0, r0, tx1, r1], HitTarget::RowToggle(idx)));
        } else {
            let ww = c.width("—", tag_f);
            c.text(geo.x((tx0 + tx1) * 0.5) - ww * 0.5, rmid, "—", tag_f, DIM);
        }
    }

    // Slim capsule scrollbar when rows > LIST_VISIBLE
    if p.rows.len() > LIST_VISIBLE {
        let total_h = LIST_VISIBLE as f32 * row_h;
        let bx0 = geo.x(px1 - 7.0);
        let bx1 = geo.x(px1 - 2.0);
        let sb_r = (bx1 - bx0) * 0.5;
        c.rounded_rect(bx0, geo.y(row_y0), bx1, geo.y(row_y0 + total_h), sb_r, TRACK_BG, 0.90, true);
        let shown_frac = (LIST_VISIBLE as f32 / p.rows.len() as f32).clamp(0.12, 1.0);
        let thumb_h = total_h * shown_frac;
        let max_s = (p.rows.len() - LIST_VISIBLE).max(1) as f32;
        let t0 = row_y0 + (total_h - thumb_h) * (p.scroll as f32 / max_s);
        c.rounded_rect(bx0, geo.y(t0), bx1, geo.y(t0 + thumb_h), sb_r, PINK, 0.78, true);
    }

    // Bottom Inspector Strip (`y = 844..958`)
    let (iy0, iy1) = (844.0f32, 958.0f32);
    c.rounded_rect(geo.x(px0), geo.y(iy0), geo.x(px1), geo.y(iy1), geo.s(4.5), RECESS_BG, 0.95, true);
    c.rounded_outline(geo.x(px0), geo.y(iy0), geo.x(px1), geo.y(iy1), geo.s(4.5), line_t, BORDER_SUBTLE, 1.0);

    let sel_idx = p.focused_row.unwrap_or(0).min(p.rows.len().saturating_sub(1));
    if let Some(sel) = p.rows.get(sel_idx) {
        let scope_name = match sel.scope {
            BindScope::Global => "On foot / Global",
            BindScope::Driving => "Land vehicle & boat",
            BindScope::Flying => "Aircraft pilot",
        };
        let meta_title = format!(
            "{}   ·   {}   ·   controls.ini: {} ({})",
            sel.action_label.to_uppercase(),
            sel.controller_glyph,
            sel.control_key,
            scope_name
        );
        let it_f = (HEAD_FACE, ui_geo.px(18.0), 700);
        let fit_it = c.fitted(&meta_title, it_f, geo.s(1240.0));
        c.text(geo.x(px0 + 18.0), geo.y(866.0), &fit_it, it_f, WHITE);

        let desc = if let Some(ref tk) = p.truekeys_file {
            if tk.ends_with(".ini") {
                "Native PC Controls (TrueKeys) active — edit bin\\truekeys\\truekeys.ini to rebind live (reloads in ~1s); switch to Pad Emulation in Launcher for F10 binds."
            } else {
                "Warning: external truekeys mod detected — native hooks may override matching keys at runtime."
            }
        } else if let Some(ref inh) = sel.inherited_hint {
            inh.as_str()
        } else {
            "Left-click Primary/Secondary to rebind · Right-click cell to clear · Wheel to scroll list."
        };
        let desc_col = if p.truekeys_file.is_some() { AMBER } else { LILAC };
        let df = (BODY_FACE, ui_geo.px(15.5), 400);
        let fit_desc = c.fitted(desc, df, geo.s(1240.0));
        c.text(geo.x(px0 + 18.0), geo.y(894.0), &fit_desc, df, desc_col);

        // Action strip (`y = 932`): Rebind/Reset pills
        let amid = 932.0f32;
        let mut ax = px1 - 16.0;
        ax = draw_pill_btn(
            c,
            geo,
            hits,
            ax,
            amid,
            "RESET ROW",
            false,
            p.hover == Some(HitTarget::ResetRow),
            AMBER,
            HitTarget::ResetRow,
        ) - 8.0;
        ax = draw_pill_btn(
            c,
            geo,
            hits,
            ax,
            amid,
            "CLEAR SEC",
            false,
            p.hover == Some(HitTarget::ClearSlot(BindSlot::Secondary)),
            LILAC,
            HitTarget::ClearSlot(BindSlot::Secondary),
        ) - 8.0;
        ax = draw_pill_btn(
            c,
            geo,
            hits,
            ax,
            amid,
            "CLEAR PRI",
            false,
            p.hover == Some(HitTarget::ClearSlot(BindSlot::Primary)),
            LILAC,
            HitTarget::ClearSlot(BindSlot::Primary),
        ) - 8.0;
        ax = draw_pill_btn(
            c,
            geo,
            hits,
            ax,
            amid,
            if p.focused_slot == BindSlot::Secondary { "REBIND SEC" } else { "REBIND PRI" },
            true,
            p.hover == Some(HitTarget::AssignKey),
            PINK,
            HitTarget::AssignKey,
        ) - 10.0;

        if sel.toggleable {
            ax = draw_pill_btn(
                c,
                geo,
                hits,
                ax,
                amid,
                if sel.toggle_on { "MODE: TOGGLE" } else { "MODE: HOLD" },
                sel.toggle_on,
                p.hover == Some(HitTarget::ToggleHoldMode),
                LIVE_MINT,
                HitTarget::ToggleHoldMode,
            ) - 10.0;
        }
        if let Some(pct) = sel.analog_pct {
            ax = draw_pill_btn(
                c,
                geo,
                hits,
                ax,
                amid,
                "+10%",
                false,
                p.hover == Some(HitTarget::AnalogStep(1)),
                PINK,
                HitTarget::AnalogStep(1),
            ) - 6.0;
            let val_s = format!("PRESS: {pct}%");
            let vf = (HEAD_FACE, geo.px(14.5), 700);
            let vw = c.width(&val_s, vf) / geo.k;
            c.text(geo.x(ax - vw), geo.y(amid), &val_s, vf, PINK_LIGHT);
            ax = ax - vw - 6.0;
            let _ = draw_pill_btn(
                c,
                geo,
                hits,
                ax,
                amid,
                "-10%",
                false,
                p.hover == Some(HitTarget::AnalogStep(-1)),
                PINK,
                HitTarget::AnalogStep(-1),
            );
        }
    }
}

fn paint_keyboard_view(
    c: &mut Canvas,
    geo: Geo,
    ui_geo: Geo,
    p: &PanelView,
    hits: &mut Vec<([f32; 4], HitTarget)>,
    line_t: f32,
) {
    let (kx0, kx1) = (584.0f32, 1476.0f32);
    let total_units = if p.numpad { 22.70 } else { 18.35 };
    let u_ref = ((kx1 - kx0) / total_units).min(46.0);
    let key_gap = 3.0f32;
    let ky0 = 238.0f32;

    let norm_selected = p.selected_vk.map(mouse::normalize_key_vk);
    let norm_live = p.live_vk.map(mouse::normalize_key_vk);

    let find_bindings = |vk: u8| -> Vec<(usize, &BindRow, BindSlot)> {
        let n = mouse::normalize_key_vk(vk);
        p.rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                if r.pair[0] == Some(n) {
                    Some((i, r, BindSlot::Primary))
                } else if r.pair[1] == Some(n) {
                    Some((i, r, BindSlot::Secondary))
                } else {
                    None
                }
            })
            .collect()
    };

    let draw_key = |c: &mut Canvas,
                    hits: &mut Vec<([f32; 4], HitTarget)>,
                    rx: f32,
                    ry: f32,
                    w_u: f32,
                    h_u: f32,
                    vk: u8,
                    lbl: &str| {
        let x0 = rx + key_gap * 0.5;
        let y0 = ry + key_gap * 0.5;
        let x1 = rx + w_u * u_ref - key_gap * 0.5;
        let y1 = ry + h_u * u_ref - key_gap * 0.5;
        let norm = mouse::normalize_key_vk(vk);
        let binds = if vk == 0 { Vec::new() } else { find_bindings(vk) };
        let is_live = vk != 0 && norm_live == Some(norm);
        let is_sel = vk != 0 && norm_selected == Some(norm);
        let is_hov = vk != 0 && p.hover == Some(HitTarget::Keycap(vk));

        let (bg, border, ba) = if is_live || is_sel {
            (ROW_SEL_L, PINK, 0.98)
        } else if binds.len() > 1 {
            (AMBER_BG, AMBER, 0.85)
        } else if !binds.is_empty() {
            if binds[0].2 == BindSlot::Primary {
                (KEYCAP_BG, PINK, 0.72)
            } else {
                (PILL_BG, LILAC, 0.60)
            }
        } else if is_hov {
            (ROW_OPT_ACTIVE, WHITE, 0.45)
        } else {
            (RECESS_BG, WHITE, if vk == 0 { 0.06 } else { 0.16 })
        };

        c.rounded_rect(geo.x(x0), geo.y(y0), geo.x(x1), geo.y(y1), geo.s(4.0), bg, 0.95, true);
        c.rounded_outline(
            geo.x(x0),
            geo.y(y0),
            geo.x(x1),
            geo.y(y1),
            geo.s(4.0),
            if is_sel || is_live { geo.s(1.8).max(1.2) } else { line_t },
            border,
            ba,
        );

        let lbl_f = (HEAD_FACE, geo.px_min(if u_ref < 42.0 { 11.5 } else { 13.0 }, 7.0), 700);
        let l_ink = if vk == 0 {
            DIM
        } else if is_sel || is_live || !binds.is_empty() {
            WHITE
        } else {
            LILAC
        };
        c.text(geo.x(x0 + 4.0), geo.y(y0 + 9.0), lbl, lbl_f, l_ink);
        let key_lbl_w = c.width(lbl, lbl_f);

        if let Some((_, first, _)) = binds.first() {
            let badge_f = (HEAD_FACE, geo.px_min(if u_ref < 42.0 { 9.5 } else { 11.0 }, 6.0), 700);
            let badge_col = if binds.len() > 1 { AMBER } else { PINK_LIGHT };
            let badge_str = match first.controller_glyph.as_str() {
                "MENU" => "≡",
                "VIEW" => "⧉",
                other => other,
            };
            let max_badge_w = geo.s(x1 - x0 - 10.0) - key_lbl_w - geo.s(3.0);
            if max_badge_w >= geo.s(10.0) {
                let g_fit = c.fitted(badge_str, badge_f, max_badge_w);
                if !g_fit.is_empty() {
                    c.text_right(geo.x(x1 - 4.0), geo.y(y0 + 9.0), &g_fit, badge_f, badge_col);
                }
            }

            if y1 - y0 >= 28.0 {
                let af = (BODY_FACE, geo.px_min(if u_ref < 42.0 { 10.5 } else { 11.5 }, 6.0), 600);
                let act_fit = c.fitted(&first.action_label, af, geo.s((x1 - x0 - 8.0).max(12.0)));
                c.text(geo.x(x0 + 4.0), geo.y(y1 - 9.0), &act_fit, af, BODY_TEXT);
            }
        }

        if vk != 0 {
            hits.push(([x0, y0, x1, y1], HitTarget::Keycap(vk)));
        }
    };

    // Main keyboard block (`0..15.0u`)
    let rows = keyboard_rows(p.iso);
    let row_y_offsets = [0.0f32, 1.25, 2.25, 3.25, 4.25, 5.25];
    for (r_idx, row) in rows.iter().enumerate() {
        let ry = ky0 + row_y_offsets[r_idx] * u_ref;
        for &(x_u, spec) in row {
            draw_key(c, hits, kx0 + x_u * u_ref, ry, spec.w, spec.h, spec.vk, spec.label);
        }
    }

    // Navigation cluster (`15.35u..18.35u`)
    let nav_x0 = kx0 + 15.35 * u_ref;
    for (x_u, y_u, spec) in nav_keys() {
        draw_key(c, hits, nav_x0 + x_u * u_ref, ky0 + y_u * u_ref, spec.w, spec.h, spec.vk, spec.label);
    }

    // Optional Numpad cluster (`18.70u..22.70u`)
    if p.numpad {
        let num_x0 = kx0 + 18.70 * u_ref;
        for (x_u, y_u, spec) in numpad_keys() {
            draw_key(c, hits, num_x0 + x_u * u_ref, ky0 + y_u * u_ref, spec.w, spec.h, spec.vk, spec.label);
        }
    }

    // Bottom Left Area (`y = 532..960`): 5-Button Mouse + Live Probe / Quick Summary
    let kbd_bot = ky0 + 6.30 * u_ref;
    let m_y0 = (kbd_bot + 14.0).max(526.0);
    let m_y1 = 808.0f32;
    c.rounded_rect(geo.x(kx0), geo.y(m_y0), geo.x(924.0), geo.y(m_y1), geo.s(4.5), RECESS_BG, 0.94, true);
    c.rounded_outline(geo.x(kx0), geo.y(m_y0), geo.x(924.0), geo.y(m_y1), geo.s(4.5), line_t, BORDER_SUBTLE, 1.0);
    c.text(
        geo.x(kx0 + 14.0),
        geo.y(m_y0 + 16.0),
        "5-BUTTON MOUSE + WHEEL",
        (HEAD_FACE, geo.px(14.5), 700),
        LILAC,
    );

    let mouse_btns = [
        (0x06u8, "M5", 600.0f32, m_y0 + 68.0, 68.0f32, 54.0f32),
        (0x05u8, "M4", 600.0f32, m_y0 + 130.0, 68.0f32, 54.0f32),
        (0x01u8, "LMB", 678.0f32, m_y0 + 42.0, 92.0f32, 114.0f32),
        (mouse::VK_WHEEL_UP, "WHL↑", 776.0f32, m_y0 + 42.0, 42.0f32, 36.0f32),
        (0x04u8, "MMB", 776.0f32, m_y0 + 82.0, 42.0f32, 36.0f32),
        (mouse::VK_WHEEL_DOWN, "WHL↓", 776.0f32, m_y0 + 122.0, 42.0f32, 36.0f32),
        (0x02u8, "RMB", 824.0f32, m_y0 + 42.0, 88.0f32, 114.0f32),
    ];
    for (vk, disp, bx0, by0, bw, bh) in mouse_btns {
        let binds = find_bindings(vk);
        let is_sel = norm_selected == Some(vk);
        let is_hov = p.hover == Some(HitTarget::Keycap(vk));
        let (bg, brd, ba) = if is_sel {
            (ROW_SEL_L, PINK, 0.98)
        } else if !binds.is_empty() || (p.ctx <= 1 && matches!(vk, 0x01 | 0x02)) {
            (KEYCAP_BG, PINK, 0.65)
        } else if is_hov {
            (ROW_OPT_ACTIVE, WHITE, 0.45)
        } else {
            (PILL_BG, WHITE, 0.16)
        };
        c.rounded_rect(geo.x(bx0), geo.y(by0), geo.x(bx0 + bw), geo.y(by0 + bh), geo.s(5.0), bg, 0.96, true);
        c.rounded_outline(geo.x(bx0), geo.y(by0), geo.x(bx0 + bw), geo.y(by0 + bh), geo.s(5.0), line_t, brd, ba);
        let bf = (HEAD_FACE, geo.px(13.5), 700);
        c.text(geo.x(bx0 + 7.0), geo.y(by0 + 13.0), disp, bf, WHITE);
        let sub = if let Some((_, r, _)) = binds.first() {
            r.action_label.clone()
        } else if vk == 0x01 && !matches!(p.ctx, 3 | 5 | 4) {
            "Shoot / Attack".to_owned()
        } else if vk == 0x02 && !matches!(p.ctx, 3 | 5 | 4) {
            "Aim / Lock".to_owned()
        } else {
            "—".to_owned()
        };
        let sf = (BODY_FACE, geo.px(11.5), 400);
        let sub_fit = c.fitted(&sub, sf, geo.s(bw - 12.0));
        c.text(geo.x(bx0 + 7.0), geo.y(by0 + bh - 12.0), &sub_fit, sf, if sub == "—" { DIM } else { LILAC });
        hits.push(([bx0, by0, bx0 + bw, by0 + bh], HitTarget::Keycap(vk)));
    }

    // Live Physical Key Probe Card (`x = 940..1476, y = m_y0..m_y1`)
    c.rounded_rect(geo.x(940.0), geo.y(m_y0), geo.x(kx1), geo.y(m_y1), geo.s(4.5), RECESS_BG, 0.95, true);
    c.rounded_outline(geo.x(940.0), geo.y(m_y0), geo.x(kx1), geo.y(m_y1), geo.s(4.5), line_t, BORDER_SUBTLE, 1.0);
    let live_hdr = if let Some(vk) = p.live_vk {
        format!("LIVE KEY PRESSED: {} ({})", mouse::vk_short_label(vk), mouse::vk_name(vk))
    } else {
        "LIVE PHYSICAL KEY INSPECTOR — PRESS ANY KEY".to_owned()
    };
    let live_hdr_f = (HEAD_FACE, ui_geo.px(16.0), 700);
    let live_hdr_fit = c.fitted(&live_hdr, live_hdr_f, geo.s(kx1 - 974.0));
    c.text(
        geo.x(958.0),
        geo.y(m_y0 + 22.0),
        &live_hdr_fit,
        live_hdr_f,
        if p.live_vk.is_some() { PINK_LIGHT } else { WHITE },
    );

    let active_vk = p.live_vk.or(p.selected_vk);
    if let Some(vk) = active_vk {
        let binds = find_bindings(vk);
        let info_f = (BODY_FACE, ui_geo.px(16.0), 400);
        let info_room = geo.s(kx1 - 974.0);
        if binds.is_empty() {
            let unb = format!("{} is unbound in {}.", mouse::vk_name(vk), p.ctx_title);
            let unb_fit = c.fitted(&unb, info_f, info_room);
            c.text(geo.x(958.0), geo.y(m_y0 + 58.0), &unb_fit, info_f, LILAC);
            let sub_f = (BODY_FACE, ui_geo.px(14.5), 400);
            let sub_fit = c.fitted(
                "Switch to LIST view or select a row there first, then click BIND TO ACTION.",
                sub_f,
                info_room,
            );
            c.text(geo.x(958.0), geo.y(m_y0 + 88.0), &sub_fit, sub_f, DIM);
        } else {
            let mut line_y = m_y0 + 56.0;
            for &(_, r, bslot) in binds.iter().take(4) {
                let s = format!(
                    "[{}]  {}  ({})",
                    r.controller_glyph,
                    r.action_label,
                    if bslot == BindSlot::Primary { "Primary" } else { "Secondary" }
                );
                let sf = c.fitted(&s, info_f, info_room);
                c.text(geo.x(958.0), geo.y(line_y), &sf, info_f, BODY_TEXT);
                line_y += 28.0;
            }
        }
    } else {
        let h_f = (BODY_FACE, ui_geo.px(15.5), 400);
        let h_room = geo.s(kx1 - 974.0);
        let h1 = c.fitted("Click any key on the keyboard or press a physical key to inspect what", h_f, h_room);
        let h2 = c.fitted("controller button(s) it triggers across On foot, Vehicles, and Aircraft.", h_f, h_room);
        c.text(geo.x(958.0), geo.y(m_y0 + 62.0), &h1, h_f, LILAC);
        c.text(geo.x(958.0), geo.y(m_y0 + 88.0), &h2, h_f, LILAC);
    }

    // Legend strip (`y = 820..958`)
    c.rounded_rect(geo.x(kx0), geo.y(820.0), geo.x(kx1), geo.y(958.0), geo.s(4.5), RECESS_BG, 0.94, true);
    c.rounded_outline(geo.x(kx0), geo.y(820.0), geo.x(kx1), geo.y(958.0), geo.s(4.5), line_t, BORDER_SUBTLE, 1.0);
    let lg_f = (HEAD_FACE, ui_geo.px(14.5), 700);
    c.text(geo.x(kx0 + 16.0), geo.y(846.0), "COLOR KEY", lg_f, LILAC);
    let swatches = [
        (KEYCAP_BG, PINK, "Bound Primary"),
        (PILL_BG, LILAC, "Bound Secondary"),
        (AMBER_BG, AMBER, "Shared / Multiple"),
        (ROW_SEL_L, PINK, "Selected / Live"),
        (RECESS_BG, DIM, "Unbound"),
    ];
    let mut sx = kx0 + 16.0;
    for (fill, edge, lbl) in swatches {
        c.rounded_rect(geo.x(sx), geo.y(872.0), geo.x(sx + 18.0), geo.y(890.0), geo.s(3.0), fill, 0.96, true);
        c.rounded_outline(geo.x(sx), geo.y(872.0), geo.x(sx + 18.0), geo.y(890.0), geo.s(3.0), line_t, edge, 0.90);
        let sf = (BODY_FACE, geo.px(14.5), 400);
        c.text(geo.x(sx + 26.0), geo.y(881.0), lbl, sf, BODY_TEXT);
        sx += 36.0 + c.width(lbl, sf) / geo.k + 16.0;
    }
    let lhint_f = (BODY_FACE, ui_geo.px(14.5), 400);
    let lhint_fit = c.fitted(
        "Click any keycap or mouse button to inspect · Click REBIND or UNBIND in the Inspector at right.",
        lhint_f,
        geo.s(kx1 - kx0 - 32.0),
    );
    c.text(geo.x(kx0 + 16.0), geo.y(928.0), &lhint_fit, lhint_f, DIM);

    // ------------------------------------------------- Right-Hand Key Inspector (`1492..1860`)
    let (ix0, ix1) = (1492.0f32, 1860.0f32);
    c.rounded_rect(geo.x(ix0), geo.y(238.0), geo.x(ix1), geo.y(958.0), geo.s(4.5), RECESS_BG, 0.95, true);
    c.rounded_outline(geo.x(ix0), geo.y(238.0), geo.x(ix1), geo.y(958.0), geo.s(4.5), line_t, BORDER_SUBTLE, 1.0);

    let ins_hdr_f = (HEAD_FACE, ui_geo.px(19.0), 700);
    if let Some(vk) = active_vk {
        let short = mouse::vk_short_label(vk);
        let full = mouse::vk_name(vk).to_uppercase();
        let cap_txt = if short.eq_ignore_ascii_case(&full) {
            short
        } else {
            format!("{short}  ·  {full}")
        };
        let fit_cap = c.fitted(&cap_txt, ins_hdr_f, geo.s(ix1 - ix0 - 32.0));
        c.text(geo.x(ix0 + 16.0), geo.y(262.0), &fit_cap, ins_hdr_f, WHITE);

        let binds = find_bindings(vk);
        let highlighted_slots: Vec<usize> = binds.iter().map(|(_, r, _)| r.controller_slot).collect();
        draw_pad_at(c, geo.x((ix0 + ix1) * 0.5), geo.y(368.0), geo.s(0.40), 0.40, &highlighted_slots);

        let mut ay = 468.0f32;
        if let Some((_, r, _)) = binds.first() {
            let act_line = format!("[{}]  {}", r.controller_glyph, r.action_label);
            let af = (BODY_FACE, ui_geo.px(16.0), 600);
            let fit_a = c.fitted(&act_line, af, geo.s(ix1 - ix0 - 32.0));
            c.text(geo.x(ix0 + 16.0), geo.y(ay), &fit_a, af, PINK_LIGHT);
            ay += 28.0;

            let mut bx = ix1 - 16.0;
            bx = draw_pill_btn(
                c,
                geo,
                hits,
                bx,
                ay + 8.0,
                "UNBIND",
                false,
                p.hover == Some(HitTarget::UnbindKey(vk)),
                AMBER,
                HitTarget::UnbindKey(vk),
            ) - 8.0;
            let _ = draw_pill_btn(
                c,
                geo,
                hits,
                bx,
                ay + 8.0,
                "REBIND",
                true,
                p.hover == Some(HitTarget::AssignKey),
                PINK,
                HitTarget::AssignKey,
            );
            ay += 32.0;
        } else {
            let u_f = (BODY_FACE, ui_geo.px(15.0), 400);
            let u_fit = c.fitted("Unbound in this context", u_f, geo.s(ix1 - ix0 - 32.0));
            c.text(geo.x(ix0 + 16.0), geo.y(ay), &u_fit, u_f, DIM);
            ay += 28.0;
            if p.focused_row.is_some() {
                let _ = draw_pill_btn(
                    c,
                    geo,
                    hits,
                    ix1 - 16.0,
                    ay + 8.0,
                    "BIND TO SELECTED ROW",
                    true,
                    p.hover == Some(HitTarget::AssignKey),
                    PINK,
                    HitTarget::AssignKey,
                );
                ay += 32.0;
            }
        }

        // Cross-context breakdown
        c.rect(geo.x(ix0 + 14.0), geo.y(ay + 6.0), geo.x(ix1 - 14.0), geo.y(ay + 6.0) + line_t, WHITE, 0.10, false);
        ay += 24.0;
        let sc_hdr_f = (HEAD_FACE, geo.px(13.5), 700);
        let sc_hdr_fit = c.fitted("WHAT THIS KEY DOES ACROSS SCENARIOS", sc_hdr_f, geo.s(ix1 - ix0 - 32.0));
        c.text(geo.x(ix0 + 16.0), geo.y(ay), &sc_hdr_fit, sc_hdr_f, LILAC);
        ay += 24.0;

        let empty: Vec<KeyCtxSummary> = Vec::new();
        let entries = p
            .inspector_across
            .iter()
            .find(|(k, _)| *k == mouse::normalize_key_vk(vk))
            .map_or(&empty, |(_, v)| v);
        let cf = (BODY_FACE, geo.px(13.5), 400);
        if entries.is_empty() {
            let none_fit = c.fitted("Not mapped in any scenario.", cf, geo.s(ix1 - ix0 - 32.0));
            c.text(geo.x(ix0 + 16.0), geo.y(ay), &none_fit, cf, DIM);
        } else {
            for item in entries {
                if ay > 936.0 {
                    break;
                }
                let line = format!("{}  ·  [{}] {}", item.ctx_name, item.glyph, item.action_name);
                let fit = c.fitted(&line, cf, geo.s(ix1 - ix0 - 32.0));
                c.text(geo.x(ix0 + 16.0), geo.y(ay), &fit, cf, BODY_TEXT);
                ay += 23.0;
            }
        }
    } else {
        c.text(geo.x(ix0 + 16.0), geo.y(262.0), "KEY INSPECTOR", ins_hdr_f, WHITE);
        draw_pad_at(c, geo.x((ix0 + ix1) * 0.5), geo.y(368.0), geo.s(0.40), 0.40, &[]);
        let sel_f = (BODY_FACE, ui_geo.px(15.0), 400);
        let sel_fit = c.fitted("Select any keycap or mouse button.", sel_f, geo.s(ix1 - ix0 - 32.0));
        c.text(geo.x(ix0 + 16.0), geo.y(476.0), &sel_fit, sel_f, LILAC);
    }
}

fn paint_pad_view(
    c: &mut Canvas,
    geo: Geo,
    ui_geo: Geo,
    p: &PanelView,
    hits: &mut Vec<([f32; 4], HitTarget)>,
    line_t: f32,
) {
    let cx = geo.x(1222.0);
    let active: Vec<usize> = p.pad_at.into_iter().collect();
    draw_pad_at(c, cx, geo.y(572.0), geo.s(0.64), 0.64, &active);

    let label = (BODY_FACE, ui_geo.px(18.5), 400);
    let small = (HEAD_FACE, geo.px(15.5), 700);
    let cap = |c: &mut Canvas, x: f32, y: f32, text: &str, on: bool| {
        let fit = (geo.s(92.0) / c.width(text, small).max(1.0)).min(1.0);
        let kf = (HEAD_FACE, geo.px(15.5 * fit), 700);
        let kw = c.width(text, kf);
        let (bw, bh) = ((kw + geo.s(14.0)).max(geo.s(30.0)), geo.s(26.0));
        let x0 = x - bw / 2.0;
        let y0 = y - bh / 2.0;
        c.rounded_rect(x0, y0, x0 + bw, y0 + bh, geo.s(4.5), if on { ROW_SEL_L } else { KEYCAP_BG }, 0.96, true);
        c.rounded_outline(x0, y0, x0 + bw, y0 + bh, geo.s(4.5), geo.s(1.5).max(1.0), PINK, if on { 1.0 } else { 0.65 });
        c.text(x0 + (bw - kw) / 2.0, y, text, kf, WHITE);
    };

    for col in 0..2 {
        let mut y = 276.0;
        for i in col * 9..col * 9 + 9 {
            let Some((act, key, glyph, _)) = p.pad_slots.get(i) else { continue };
            if act.is_empty() {
                continue;
            }
            let on = p.pad_at == Some(i) || p.hover == Some(HitTarget::PadSlot(i));
            let (mid, ink) = (geo.y(y), if on { PINK_LIGHT } else { BODY_TEXT });
            let mx = geo.x(if col == 0 { 885.0 } else { 1559.0 });
            cap(c, geo.x(if col == 0 { 958.0 } else { 1486.0 }), mid, key, on);

            let ring = !boxed(SLOTS[i].0);
            if ring {
                c.ring(mx, mid, geo.s(15.0), geo.s(1.5), if on { PINK } else { WHITE });
            } else {
                c.rounded_rect(
                    mx - geo.s(19.0),
                    mid - geo.s(12.5),
                    mx + geo.s(19.0),
                    mid + geo.s(12.5),
                    geo.s(4.0),
                    if on { PINK } else { WHITE },
                    1.0,
                    true,
                );
            }
            let nw = c.width(glyph, small);
            c.text(mx - nw / 2.0, mid, glyph, small, if ring { WHITE } else { BG_TL });
            let (x, room) = if col == 0 { (858.0, 276.0) } else { (1586.0, 276.0) };
            c.two_lines(geo.x(x), mid, geo.s(room), act, label, ink, col == 0);

            let (hx0, hx1) = if col == 0 { (582.0, 1012.0) } else { (1432.0, 1862.0) };
            hits.push(([hx0, y - 24.0, hx1, y + 24.0], HitTarget::PadSlot(i)));
            y += 69.0;
        }
    }

    c.rect(geo.x(580.0), geo.y(922.0), geo.x(1864.0), geo.y(922.0) + line_t, WHITE, 0.09, false);
    let hint = if p.pad_at.is_some() {
        "Arrows Pick Button · Enter Rebind Key · Space Reset Slot · Click Slot to Rebind"
    } else {
        "Click any slot or press Enter to live-rebind PC keys (saves to controls.ini)"
    };
    let hf = (BODY_FACE, ui_geo.px(16.0), 400);
    let hint_fit = c.fitted(hint, hf, geo.s(1260.0));
    let hw = c.width(&hint_fit, hf);
    c.text(cx - hw / 2.0, geo.y(946.0), &hint_fit, hf, DIM);
}

pub(super) fn paint_conflict_modal(
    c: &mut Canvas,
    geo: Geo,
    w: u32,
    h: u32,
    prompt: &ConflictPrompt,
    hover: Option<HitTarget>,
    hits: &mut Vec<([f32; 4], HitTarget)>,
) {
    let cap_geo = Geo { text: 1.0, ..geo };
    let ui_geo = Geo { text: geo.text.min(1.12), ..geo };
    let line_t = geo.s(1.2).max(1.0);
    c.rect(0.0, 0.0, w as f32, h as f32, (0x0A, 0x04, 0x10), 0.82, true);
    hits.push(([-1e6, -1e6, 1e6, 1e6], HitTarget::ModalBackdrop));

    let (mx0, my0, mx1, my1) = (520.0f32, 338.0f32, 1400.0f32, 742.0f32);
    let mr = geo.s(4.5);
    let (gx0, gy0, gx1, gy1) = (geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my1));
    c.rounded_rect(gx0 + geo.s(8.0), gy0 + geo.s(10.0), gx1 + geo.s(8.0), gy1 + geo.s(10.0), geo.s(5.0), (5, 1, 10), 0.62, true);
    c.rounded_rect_grad_y(gx0, gy0, gx1, gy1, mr, MODAL_BG, CARD_BOT, 0.98, true);

    let title_f = (HEAD_FACE, ui_geo.px(30.0), 700);
    let key_label = mouse::vk_name(prompt.vk);
    let title = format!("KEY CONFLICT: {}", key_label.to_uppercase());
    let title_fit = c.fitted(&title, title_f, geo.s(mx1 - mx0 - 64.0));
    c.text(geo.x(mx0 + 32.0), geo.y(my0 + 44.0), &title_fit, title_f, AMBER);
    c.fade_rect_x(
        geo.x(mx0 + 32.0),
        geo.y(my0 + 72.0),
        geo.x(mx1 - 32.0),
        geo.y(my0 + 72.0) + geo.s(1.6).max(1.0),
        AMBER,
        AMBER_HI,
        0.78,
        0.0,
        false,
    );

    let body_f = (BODY_FACE, ui_geo.px(19.0), 400);
    let target_slot = if prompt.slot == BindSlot::Primary { "Primary" } else { "Secondary" };
    let msg = format!(
        "{key_label} is being assigned to {} ({target_slot}), but is already bound to:",
        prompt.control_label
    );
    let mut ty = my0 + 102.0;
    for l in c.wrap(&msg, body_f, geo.s(mx1 - mx0 - 64.0)) {
        c.text(geo.x(mx0 + 32.0), geo.y(ty), &l, body_f, BODY_TEXT);
        ty += 28.0;
    }

    let list_f = (HEAD_FACE, ui_geo.px(18.0), 700);
    for (_, bslot, label) in prompt.conflicts.iter().take(4) {
        let s = if *bslot == BindSlot::Primary { "Primary" } else { "Secondary" };
        let line_fit = c.fitted(&format!("•  {label} ({s})"), list_f, geo.s(mx1 - mx0 - 96.0));
        c.text(geo.x(mx0 + 48.0), geo.y(ty + 6.0), &line_fit, list_f, PINK_LIGHT);
        ty += 26.0;
    }

    let mf_top = my1 - 80.0;
    c.fill_grad_y_clipped(gx0, geo.y(mf_top), gx1, gy1, (gx0, gy0, gx1, gy1, mr), MODAL_FOOT, MODAL_FOOT, 0.98, true);
    c.rect(geo.x(mx0 + 1.0), geo.y(mf_top), geo.x(mx1 - 1.0), geo.y(mf_top) + line_t, BORDER_SUBTLE, 1.0, true);
    c.rounded_outline(gx0, gy0, gx1, gy1, mr, line_t, BORDER_HOVER, 1.0);
    c.fill_top_accent_clipped(gx0, gy0, gx1, gy1, mr, geo.s(2.8).max(2.0), AMBER, AMBER_HI, 1.0);

    let choices = ["SWAP KEYS", "REPLACE", "KEEP BOTH", "CANCEL"];
    let btn_w = 190.0f32;
    let gap = 16.0f32;
    let total_w = choices.len() as f32 * btn_w + (choices.len() - 1) as f32 * gap;
    let mut bx = (mx0 + mx1 - total_w) * 0.5;
    let bf = (HEAD_FACE, cap_geo.px(17.5), 700);
    for (idx, word) in choices.iter().enumerate() {
        let active = prompt.selected == idx || hover == Some(HitTarget::ConflictChoice(idx));
        let by0 = mf_top + 18.0;
        let by1 = my1 - 18.0;
        c.rounded_rect(
            geo.x(bx),
            geo.y(by0),
            geo.x(bx + btn_w),
            geo.y(by1),
            geo.s(6.0),
            if active { ROW_SEL_L } else { PILL_BG },
            0.98,
            true,
        );
        c.rounded_outline(
            geo.x(bx),
            geo.y(by0),
            geo.x(bx + btn_w),
            geo.y(by1),
            geo.s(6.0),
            line_t,
            if active { PINK } else { WHITE },
            if active { 0.95 } else { 0.20 },
        );
        let word_fit = c.fitted(word, bf, geo.s(btn_w - 16.0));
        let ww = c.width(&word_fit, bf);
        c.text(
            geo.x(bx + btn_w * 0.5) - ww * 0.5,
            geo.y((by0 + by1) * 0.5),
            &word_fit,
            bf,
            if active { WHITE } else { LILAC },
        );
        hits.push(([bx, by0, bx + btn_w, by1], HitTarget::ConflictChoice(idx)));
        bx += btn_w + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_binds(key: &str) -> [Option<u8>; 2] {
        match key {
            "sprint" => [Some(0x10), Some(0x0D)],
            "jump" => [Some(0x20), None],
            "reload" => [Some(b'R'), Some(0x08)],
            "enter_vehicle" => [Some(b'F'), None],
            "aim_key" => [Some(b'Z'), None],
            "shoot_key" => [Some(b'X'), None],
            "weapon_wheel" => [Some(0x09), None],
            "cover" => [Some(b'Q'), None],
            "crouch" => [Some(0x11), None],
            "look_behind" => [Some(b'C'), None],
            "move_up" => [Some(b'W'), None],
            "move_down" => [Some(b'S'), None],
            "move_left" => [Some(b'A'), None],
            "move_right" => [Some(b'D'), None],
            "handbrake" => [Some(0x20), None],
            "dpad_up" => [Some(0x26), None],
            "dpad_left" => [Some(0x25), None],
            "dpad_down" => [Some(0x28), None],
            "dpad_right" => [Some(b'E'), Some(0x27)],
            "view" => [Some(b'V'), None],
            "menu" => [Some(0x1B), None],
            "focus" => [Some(0x14), None],
            "right_stick_mouse" => [Some(0x12), None],
            "flight_throttle_up" => [Some(b'W'), None],
            "flight_throttle_down" => [Some(b'S'), None],
            "flight_pitch_down" => [Some(0x68), None],
            "flight_pitch_up" => [Some(0x65), None],
            "flight_roll_left" => [Some(0x64), None],
            "flight_roll_right" => [Some(0x66), None],
            "flight_yaw_left" => [Some(0x67), Some(b'A')],
            "flight_yaw_right" => [Some(0x69), Some(b'D')],
            "flight_fire" => [Some(0x20), Some(0x60)],
            "flight_gear" => [Some(b'G'), None],
            _ => [None, None],
        }
    }

    #[test]
    fn build_rows_covers_all_scenarios_and_driving_flight_overrides() {
        for ctx in 0..CONTEXTS.len() {
            let rows = build_rows_with(
                1,
                ctx,
                matches!(ctx, 3 | 5),
                ctx == 4,
                false,
                &mock_binds,
                &|k| k == "aim_key",
                &|k| (k == "aim_key").then_some(70),
            );
            assert!(!rows.is_empty(), "ctx {ctx} produced zero rows");
            for r in &rows {
                assert!(
                    mouse::CONTROLS.iter().any(|m| m.key == r.control_key),
                    "unknown control_key {} in ctx {ctx}",
                    r.control_key
                );
            }
        }

        let foot = build_rows_with(1, 0, false, false, false, &mock_binds, &|_| false, &|_| None);
        assert!(foot.iter().any(|r| r.control_key == "move_up"));
        assert!(foot.iter().any(|r| r.control_key == "walk"));

        let land = build_rows_with(1, 3, true, false, false, &mock_binds, &|_| false, &|_| None);
        assert!(land.iter().any(|r| r.control_key == "veh_gas"));
        assert!(land.iter().any(|r| r.control_key == "veh_brake"));
        assert!(land.iter().any(|r| r.control_key == "veh_lean_fwd"));
        assert!(land.iter().any(|r| r.control_key == "handbrake"));

        let air = build_rows_with(1, 4, false, true, false, &mock_binds, &|_| false, &|_| None);
        assert!(air.iter().any(|r| r.control_key == "flight_throttle_up"));
        assert!(air.iter().any(|r| r.control_key == "flight_pitch_down"));
        assert!(air.iter().any(|r| r.control_key == "flight_gear"));
    }

    #[test]
    fn iso_layout_adds_oem102_and_numpad_auto_triggers_on_aircraft() {
        assert!(!all_keyboard_vks(false, false).contains(&0xE2));
        assert!(all_keyboard_vks(true, false).contains(&0xE2));
        assert!(all_keyboard_vks(false, true).contains(&0x68));

        let mut kb = KeybindsState::default();
        assert!(!kb.numpad_visible(0));
        assert!(kb.numpad_visible(4));
        kb.numpad = Some(false);
        assert!(!kb.numpad_visible(4));
    }

    #[test]
    fn hit_test_scales_across_resolutions_and_prefers_topmost_modal() {
        let rects = vec![
            ([500.0, 300.0, 900.0, 500.0], HitTarget::LeftRow(2)),
            ([0.0, 0.0, 1920.0, 1080.0], HitTarget::ModalBackdrop),
            ([600.0, 400.0, 800.0, 480.0], HitTarget::ConflictChoice(0)),
        ];
        // 1920x1080
        assert_eq!(hit_test_in(&rects, 700, 440, 1920, 1080), Some(HitTarget::ConflictChoice(0)));
        // 1280x720 (k = 2/3) -> (700*2/3, 440*2/3) = (467, 293)
        assert_eq!(hit_test_in(&rects, 467, 293, 1280, 720), Some(HitTarget::ConflictChoice(0)));
        // Letterboxed 2560x1080 (k = 1.0, ox = 320, oy = 0) -> (700 + 320, 440) = (1020, 440)
        assert_eq!(hit_test_in(&rects, 1020, 440, 2560, 1080), Some(HitTarget::ConflictChoice(0)));
        // Outside conflict button hits ModalBackdrop, not underlying row
        assert_eq!(hit_test_in(&rects, 850, 350, 1920, 1080), Some(HitTarget::ModalBackdrop));
        assert_eq!(hit_test_in(&[], 700, 440, 1920, 1080), None);
    }

    #[test]
    fn client_to_ref_with_layout_handles_stretched_squeezed_and_ultrawide_aspects() {
        use larp_gpu::overlay::MiddleLayout;
        let approx = |a: Option<(f32, f32)>, ex: f32, ey: f32| {
            let (rx, ry) = a.expect("coords");
            assert!((rx - ex).abs() < 1.5 && (ry - ey).abs() < 1.5, "got ({rx}, {ry}), expected ({ex}, {ey})");
        };

        // 1280x720 direct (k = 2/3): client (640, 360) -> ref (960, 540)
        approx(client_to_ref_with_layout(640, 360, 1280, 720, None), 960.0, 540.0);
        // 1920x1080 direct: client (960, 540) -> ref (960, 540)
        approx(client_to_ref_with_layout(960, 540, 1920, 1080, None), 960.0, 540.0);
        // 2560x1600 (16:10 letterboxed vertically): k = 2560/1920 = 4/3, oy = (1600 - 1440)/2 = 80
        approx(client_to_ref_with_layout(0, 80, 2560, 1600, None), 0.0, 0.0);
        approx(client_to_ref_with_layout(2559, 1519, 2560, 1600, None), 1920.0, 1080.0);
        // 3440x1440 DXGI-stretched 16:9 buffer (buf=2560x1440): client center -> ref center, wing -> negative/beyond 1920
        let stretched_21_9 = Some(MiddleLayout {
            buf_w: 2560, buf_h: 1440, paint_w: 2560, paint_h: 1440,
            left: 0, top: 0, drawn_w: 2560, drawn_h: 1440,
        });
        approx(client_to_ref_with_layout(1720, 720, 3440, 1440, stretched_21_9), 960.0, 540.0);
        approx(client_to_ref_with_layout(0, 720, 3440, 1440, stretched_21_9), 0.0, 540.0);
        // Native 3440x1440 (21:9): k = 1440/1080 = 4/3, ox = (3440 - 2560)/2 = 440
        let native_21_9 = Some(MiddleLayout {
            buf_w: 3440, buf_h: 1440, paint_w: 3440, paint_h: 1440,
            left: 0, top: 0, drawn_w: 3440, drawn_h: 1440,
        });
        approx(client_to_ref_with_layout(440, 0, 3440, 1440, native_21_9), 0.0, 0.0);
        // 5120x1440 (32:9) + 3840x2160 (4K)
        approx(client_to_ref_with_layout(1280, 0, 5120, 1440, None), 0.0, 0.0);
        approx(client_to_ref_with_layout(1920, 1080, 3840, 2160, None), 960.0, 540.0);
        // Squeezed overlay (`drawn_w = 1440` inside `paint_w = 1920`, padded `left = 240`):
        let squeezed = Some(MiddleLayout {
            buf_w: 1920, buf_h: 1080, paint_w: 1920, paint_h: 1080,
            left: 240, top: 0, drawn_w: 1440, drawn_h: 1080,
        });
        approx(client_to_ref_with_layout(960, 540, 1920, 1080, squeezed), 960.0, 540.0);
        approx(client_to_ref_with_layout(240, 0, 1920, 1080, squeezed), 0.0, 0.0);
    }

    #[test]
    fn render_panel_previews_when_env_set() {
        let mut kb = KeybindsState {
            focused_row: Some(0),
            ..Default::default()
        };
        let list_panel = build_panel_view(
            &kb,
            1,
            0,
            None,
            false,
            &mock_binds,
            &|k| k == "sprint",
            &|k| (k == "aim_key").then_some(80),
            None,
            true,
            true,
        );
        let mut c = Canvas::new(1920, 1080, false).expect("canvas");
        let geo = Geo { k: 1.0, ox: 0.0, oy: 0.0, text: 1.0 };
        let mut hits = Vec::new();
        paint_keys_panel(&mut c, geo, &list_panel, &mut hits);
        assert!(hits.iter().any(|(_, t)| *t == HitTarget::Mode(ViewMode::List)));

        kb.mode = ViewMode::Keyboard;
        kb.iso = true;
        kb.selected_vk = Some(b'W');
        let kbd_iso = build_panel_view(
            &kb,
            1,
            0,
            None,
            false,
            &mock_binds,
            &|_| false,
            &|_| None,
            None,
            true,
            true,
        );
        let mut hits2 = Vec::new();
        paint_keys_panel(&mut c, geo, &kbd_iso, &mut hits2);
        assert!(hits2.iter().any(|(_, t)| *t == HitTarget::Keycap(0xE2)));
        assert!(hits2.iter().any(|(_, t)| *t == HitTarget::Keycap(mouse::VK_WHEEL_UP)));

        let kbd_air = build_panel_view(
            &kb,
            1,
            4,
            None,
            false,
            &mock_binds,
            &|_| false,
            &|_| None,
            Some("truekeys.asi".to_owned()),
            true,
            true,
        );
        let mut hits3 = Vec::new();
        paint_keys_panel(&mut c, geo, &kbd_air, &mut hits3);
        assert!(hits3.iter().any(|(_, t)| *t == HitTarget::Keycap(0x68)));

        let dir_str = std::env::var("LARP_UI_PREVIEW_DIR").unwrap_or_default();
        if !dir_str.is_empty() {
            let dir = std::path::Path::new(&dir_str);
            let _ = std::fs::create_dir_all(dir);
            let write_ppm = |name: &str, panel: &PanelView, pw: u32, ph: u32, text: f32| {
                use super::super::look::{self, Control, Line};
                let mut view = look::tests::sample(false);
                view.text = text;
                view.tabs = vec![
                    "DISPLAY".into(),
                    "CONTROLS".into(),
                    "KEY BINDINGS".into(),
                    "HUD & STATS".into(),
                    "MEMORY".into(),
                    "UPSCALING".into(),
                    "FRAMES".into(),
                    "QUALITY".into(),
                    "SHADOWS".into(),
                    "TEXTURES".into(),
                    "WATER & VOLUMETRICS".into(),
                ];
                view.tab = 2;
                view.lines = vec![
                    Line::Heading("CONTROL SCHEME".into()),
                    Line::Row {
                        label: "PC preset".into(),
                        value: "Classic PC".into(),
                        values: vec!["Classic PC".into(), "Modern PC".into()],
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    },
                    Line::Row {
                        label: "Unarmed LMB melee".into(),
                        value: "On".into(),
                        values: vec!["Off".into(), "On".into()],
                        control: Control::Switch(true),
                        dim: false,
                        pending: false,
                    },
                    Line::Row {
                        label: String::new(),
                        value: "Default".into(),
                        values: vec!["Default".into(), "Classic".into(), "Left-handed".into()],
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    },
                    Line::Heading("CATEGORIES".into()),
                ];
                let cat_names = [
                    "On foot",
                    "Aiming",
                    "Melee",
                    "Land vehicles and boats",
                    "Aircraft",
                    "Bicycles",
                    "Swimming",
                    "Parachute",
                ];
                for (i, cname) in cat_names.iter().enumerate() {
                    if i == panel.ctx {
                        view.picked = view.lines.len();
                    }
                    view.lines.push(Line::Row {
                        label: (*cname).into(),
                        value: String::new(),
                        values: Vec::new(),
                        control: Control::Radio(i == panel.ctx),
                        dim: false,
                        pending: false,
                    });
                }
                view.lines.push(Line::Row {
                    label: "Restore all defaults".into(),
                    value: String::new(),
                    values: Vec::new(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                });
                view.keys = None;
                view.keybinds = Some(panel.clone());
                let (w, h, rgba) = look::paint(&view, pw, ph).expect("full F10 paint");
                let mut out = Vec::with_capacity(32 + rgba.len() * 3);
                use std::io::Write;
                let _ = write!(&mut out, "P6\n{w} {h}\n255\n");
                for (idx, p) in rgba.iter().enumerate() {
                    let y = (idx as u32 / w) as f32 / h as f32;
                    let x = (idx as u32 % w) as f32 / w as f32;
                    let bg = [
                        (180.0 * (1.0 - y) + 42.0 * x) as u8,
                        (92.0 * (1.0 - y) + 52.0 * x) as u8,
                        (130.0 * (1.0 - y) + 78.0 * x) as u8,
                    ];
                    let a = u32::from(p[3]);
                    let mix = |b: u8, f: u8| ((u32::from(f) * a + u32::from(b) * (255 - a)) / 255) as u8;
                    out.push(mix(bg[0], p[0]));
                    out.push(mix(bg[1], p[1]));
                    out.push(mix(bg[2], p[2]));
                }
                let _ = std::fs::write(dir.join(name), out);
            };
            let mut kbd_conflict = kbd_iso.clone();
            kbd_conflict.conflict = Some(ConflictPrompt {
                control_key: "jump",
                control_label: "Jump / Melee (X)".into(),
                slot: BindSlot::Primary,
                vk: b'F',
                conflicts: vec![("enter_vehicle", BindSlot::Primary, "Interact / Enter Vehicle (Y)".into())],
                selected: 0,
            });
            write_ppm("keybinds_list_1080p.ppm", &list_panel, 1920, 1080, 1.0);
            write_ppm("keybinds_list_720p.ppm", &list_panel, 1280, 720, 1.0);
            write_ppm("keybinds_list_1080p_xlarge.ppm", &list_panel, 1920, 1080, 1.4);
            write_ppm("keybinds_kbd_iso_1080p.ppm", &kbd_iso, 1920, 1080, 1.0);
            write_ppm("keybinds_kbd_1080p_xlarge.ppm", &kbd_iso, 1920, 1080, 1.4);
            write_ppm("keybinds_kbd_21_9_3440x1440.ppm", &kbd_iso, 3440, 1440, 1.0);
            write_ppm("keybinds_kbd_air_1080p.ppm", &kbd_air, 1920, 1080, 1.0);
            write_ppm("keybinds_conflict_1080p.ppm", &kbd_conflict, 1920, 1080, 1.0);
        }
    }
}

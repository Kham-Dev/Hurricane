//! The settings menu's new look, as Darner's F1 menu draws it: the whole
//! picture in a plum gradient, the tabs along the top, the rows of the tab
//! on the left and what the row picked does on the right. The rows, their
//! values and what changing them does are the menu's (`super::menu`); this
//! file says which tab and section a row is in and how it all looks.
//!
//! Painted on the processor with GDI (Bahnschrift and Verdana) into a
//! picture the size of the output only when something changes, and blended
//! over the game by each pixel's alpha (`larp_gpu::overlay`): the
//! background 20% see-through, the text and the controls solid. The layout
//! is that of a 1920 x 1080 reference, scaled and kept in a 16:9 area in
//! the middle. M switches to the classic panel; if the picture cannot be
//! painted the classic panel is shown instead.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use larp_game::settings::{Page, When};

use crate::modules::gameinput::mouse;

use super::State;
use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, UP};

/// Where the cursor is in the new look.
#[derive(Default)]
pub(super) struct Place {
    tab: usize,
    /// Per tab: the row picked (an index into the tab's rows).
    row: Vec<usize>,
    /// Asking whether to reset the tab's options to their defaults.
    ask_reset: bool,
    /// Choosing a value of the row from its list (Enter opened it): the
    /// value the cursor is on.
    pub(super) choosing: Option<usize>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pub(super) pad: bool,
    /// In the keys tab, moving among the pad's slots: the one picked.
    keys_at: Option<usize>,
    /// The keys tab's layout shown, an index into [`SCHEMES`] (not saved).
    keys_scheme: usize,
}

/// A row of a tab: an option (an index into the state's) or the menu's style.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    Opt(usize),
    Style,
    Console,
    See,
    /// The size of the new look's text.
    Text,
    /// NVIDIA's shader heap.
    Heap,
    /// One of `super::extra::STARTS`.
    Start(usize),
    /// Writes every F10 setting to a shareable `.ini` (`super::share`).
    Export,
    /// Reads such a file, chosen in a dialog, and applies it.
    Import,
    /// Starts the game again (two presses).
    Restart,
    /// Keyboard driving (takes effect at once).
    KeyboardDriving,
    /// Progressive smooth keyboard vehicle steering (takes effect at once).
    SmoothSteering,
    /// Pilot-seat mouse flying (pitch/roll with mouse; takes effect at once).
    FlightMouse,
    /// The keys tab's pad layout: Default, Classic or Left-handed.
    Scheme,
    /// The keys tab's preview of one of [`CONTEXTS`].
    Context(usize),
}

/// The keys tab's pad layouts.
const SCHEMES: [&str; 3] = ["look.keys.scheme.default", "look.keys.scheme.classic", "look.keys.scheme.left"];

/// The keys tab's previews.
const CONTEXTS: [&str; 8] = [
    "look.keys.ctx.foot",
    "look.keys.ctx.aim",
    "look.keys.ctx.melee",
    "look.keys.ctx.land",
    "look.keys.ctx.air",
    "look.keys.ctx.bike",
    "look.keys.ctx.swim",
    "look.keys.ctx.chute",
];

/// The pad's slots, left column then right: mark, `controls.ini` key, place and size in [`PAD_PATH`].
const SLOTS: [(&str, &str, (f32, f32), (f32, f32)); 18] = [
    ("⧉", "view", (249.0, 212.0), (16.0, 0.0)),
    ("L1", "weapon_wheel", (125.0, 84.0), (90.0, 12.0)),
    ("L2", "aim_key", (118.0, 54.0), (60.0, 24.0)),
    ("↑", "dpad_up", (217.0, 281.0), (26.0, 26.0)),
    ("←", "dpad_left", (191.0, 307.0), (26.0, 26.0)),
    ("↓", "dpad_down", (217.0, 333.0), (26.0, 26.0)),
    ("→", "dpad_right", (243.0, 307.0), (26.0, 26.0)),
    ("L3", "crouch", (142.0, 211.0), (49.0, 0.0)),
    ("L", "move", (142.0, 211.0), (49.0, 0.0)),
    ("≡", "menu", (332.0, 212.0), (16.0, 0.0)),
    ("R1", "cover", (455.0, 84.0), (90.0, 12.0)),
    ("R2", "shoot_key", (462.0, 54.0), (60.0, 24.0)),
    ("△", "enter_vehicle", (438.0, 174.0), (25.0, 0.0)),
    ("□", "jump", (400.0, 212.0), (25.0, 0.0)),
    ("○", "reload", (479.0, 212.0), (25.0, 0.0)),
    ("✕", "sprint", (438.0, 252.0), (25.0, 0.0)),
    ("R3", "look_behind", (365.0, 301.0), (49.0, 0.0)),
    ("R", "", (365.0, 301.0), (49.0, 0.0)),
];

/// What each slot does in each preview, in the Default layout ("": nothing).
#[rustfmt::skip]
const ACTIONS: [[&str; 18]; 8] = [
    [
        "map", "holster", "aim_interact", "phone", "radio", "objective", "detonate", "sprint", "move",
        "pause", "cover", "shoot", "interact", "melee", "crouch", "jump_climb", "look_behind", "look",
    ],
    [
        "map", "holster", "aim_interact", "zoom_in", "swap_shoulder", "zoom_out", "detonate", "sprint", "move",
        "pause", "cover", "shoot", "quick_swap", "melee", "crouch", "", "throw_zoom", "look",
    ],
    [
        "map", "", "lock_on", "", "", "", "", "", "move",
        "pause", "", "grapple", "", "punch", "", "block", "", "look",
    ],
    [
        "map", "holster", "brake", "phone", "signal_left", "objective", "signal_right", "horn", "steer",
        "pause", "shoot", "accelerate", "exit", "melee", "lights", "handbrake", "look_behind", "look",
    ],
    [
        "map", "holster", "descend", "phone", "radio", "objective", "partner", "landing_gear", "pitch_roll",
        "pause", "shoot", "ascend", "exit", "yaw_left", "yaw_right", "", "look_behind", "look",
    ],
    [
        "map", "holster", "brake", "phone", "", "objective", "partner", "bell", "steer_lean",
        "pause", "shoot", "pedal", "dismount", "melee", "jump", "sprint_bike", "look_behind", "look",
    ],
    [
        "map", "holster", "aim_strafe", "", "radio", "objective", "partner", "swim_fast", "move",
        "pause", "dive", "shoot", "", "melee", "", "ascend", "look_behind", "look",
    ],
    [
        "map", "holster", "left_brake", "phone", "radio", "objective", "partner", "", "steer",
        "pause", "shoot", "right_brake", "cut_chute", "", "", "open_chute", "look_behind", "look",
    ],
];

/// The Classic layout's changes to the Default one: preview, slot, action.
#[rustfmt::skip]
const CLASSIC: [(usize, usize, &str); 23] = [
    (0, 7, "crouch"), (0, 13, "jump_climb"), (0, 14, "melee"), (0, 15, "sprint"), (1, 7, "crouch"),
    (1, 13, "jump_climb"), (1, 14, "melee"), (1, 15, "sprint"), (2, 13, "block"), (2, 14, "punch"),
    (2, 15, ""), (3, 13, "lights"), (3, 14, "melee"), (5, 2, "rear_brake"), (5, 11, "front_brake"),
    (5, 13, "jump"), (5, 14, "melee"), (5, 15, "pedal_sprint"), (6, 7, ""), (6, 13, "ascend"),
    (6, 14, "melee"), (6, 15, "swim_fast"), (6, 12, ""),
];

fn action(scheme: usize, ctx: usize, slot: usize) -> &'static str {
    let slot = match (scheme, slot) {
        (2, 1 | 2 | 7 | 8) => slot + 9,
        (2, 10 | 11 | 16 | 17) => slot - 9,
        _ => slot,
    };
    let classic = CLASSIC.iter().find(|c| scheme == 1 && c.0 == ctx && c.1 == slot);
    classic.map_or(ACTIONS[ctx][slot], |c| c.2)
}

fn boxed(mark: &str) -> bool {
    matches!(mark, "L1" | "L2" | "R1" | "R2")
}

/// The `controls.ini` keys that work `slot` in preview `ctx`: at the wheel and in the pilot's seat some differ.
fn slot_controls(ctx: usize, slot: usize, driving: bool, flying: bool) -> Vec<&'static str> {
    let bound = |key| mouse::format_binding(key) != "(unbound)";
    let one = match (ctx, slot) {
        (3 | 5, 2) if driving => "move_down",
        (3 | 5, 4) if driving && bound("radio_wheel") => "radio_wheel",
        (3 | 5, 7) if driving => "horn",
        (3 | 5, 8) if driving => return vec!["move_left", "move_right"],
        (3 | 5, 11) if driving => "move_up",
        (3 | 5, 13) if driving && bound("headlights") => "headlights",
        (3 | 5, 15) if driving => "handbrake",
        (4, 2) if flying => "flight_throttle_down",
        (4, 7) if flying => "flight_gear",
        (4, 8) if flying => return vec!["flight_pitch_down", "flight_roll_left", "flight_pitch_up", "flight_roll_right"],
        (4, 10) if flying => "flight_fire",
        (4, 11) if flying => "flight_throttle_up",
        (4, 13) if flying => "flight_yaw_left",
        (4, 14) if flying => "flight_yaw_right",
        _ => match SLOTS[slot].1 {
            "" => return Vec::new(),
            "move" => return vec!["move_up", "move_left", "move_down", "move_right"],
            key => key,
        },
    };
    vec![one]
}

fn controls_now(ctx: usize, slot: usize) -> Vec<&'static str> {
    slot_controls(ctx, slot, mouse::keyboard_driving_wanted(), mouse::flight_keys_wanted())
}

fn slot_key(ctx: usize, slot: usize) -> String {
    match controls_now(ctx, slot)[..] {
        [] => t("look.section.mouse").to_uppercase(),
        [key] => match mouse::format_binding(key).to_uppercase() {
            none if none == "(UNBOUND)" => "—".into(),
            lean if matches!(ctx, 3 | 5) && mouse::keyboard_driving_wanted() && matches!(&*lean, "SHIFT" | "CTRL") => "—".into(),
            text => text,
        },
        ref keys => {
            let first = |k: &&str| mouse::format_binding(k).split(',').next().unwrap_or_default().to_uppercase();
            let arrow = |k: String| match &*k { "UP" => "↑".into(), "LEFT" => "←".into(), "DOWN" => "↓".into(), "RIGHT" => "→".into(), _ => k };
            keys.iter().map(first).map(arrow).collect::<Vec<_>>().join(" ")
        }
    }
}

fn scheme(s: &State) -> usize {
    s.menu.look.keys_scheme
}

fn action_words(id: &str) -> String {
    if id.is_empty() { String::new() } else { t(&format!("look.keys.act.{id}")).to_uppercase() }
}

fn next_slot(scheme: usize, ctx: usize, from: usize, step: isize) -> usize {
    let col = from / 9 * 9;
    (1..9).map(|k| col + (from - col + 9).wrapping_add_signed(step * k) % 9).find(|&i| !action(scheme, ctx, i).is_empty()).unwrap_or(from)
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
}

/// The tested options' places: tab, then its sections and their keys. A
/// key that is not an option is passed over; `*style` is the menu's style.
const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    (
        "look.tab.display",
        &[
            ("look.section.output", &["*console", "+display_mode", "resolution", "sync_interval"]),
            ("look.section.image", &["gamma", "exposure"]),
            ("look.section.hdr", &["hdr", "hdr_paper_white", "hdr_peak_nits"]),
            ("look.section.effects", &["vignette", "film_grain", "lens_flares", "depth_of_field"]),
            ("look.section.fov", &["fov_third_on_foot", "fov_third_vehicle", "fov_first_on_foot", "fov_first_vehicle"]),
            ("look.section.language", &["language"]),
            ("look.section.weather", &["weather_fix"]),
            ("look.section.output", &["+stretch"]),
            ("look.section.menu", &["*style", "*see", "*text", "*export", "*import", "*restart"]),
        ],
    ),
    (
        "look.tab.controls",
        &[
            ("look.section.mouse", &["+sensitivity", "+invert_y", "+wheel_invert"]),
            ("look.section.camera", &["first_person", "+vehicle_auto_center"]),
            ("look.section.vehicle", &["*keyboard_driving", "*smooth_steering", "*flight_mouse"]),
            ("look.section.pad", &["+controls", "+prompts", "+ds_triggers", "+ds_trigger_strength", "+ds_lightbar", "+ds_haptics", "+haptics_gain"]),
        ],
    ),
    (
        "look.tab.hud",
        &[
            ("look.section.indicators", &["+advisor"]),
            (
                "look.section.panels",
                &["+panel_shown", "+perf_overlay", "+panel_corner", "+panel_scale", "+panel_opacity", "+panel_color"],
            ),
            ("look.section.panel_small", &["+panel_small_detail"]),
        ],
    ),
    (
        "look.tab.memory",
        &[("look.section.memory", &["+stream_budget", "+card_budget", "*heap", "nvapi_cvv"])],
    ),
    (
        "look.tab.upscaling",
        &[
            (
                "look.section.upscaler",
                &["upscaler", "scaling_mode", "upscaler_mode", "upscaler_sharpening", "ray_reconstruction"],
            ),
            ("look.section.detail", &["taa", "texture_detail", "+graphics_preset"]),
        ],
    ),
    (
        "look.tab.frames",
        &[
            ("look.section.generation", &["frame_rate", "frame_generation", "frame_generator", "+fg_backend"]),
            ("look.section.compat", &["+mfg_unlocker"]),
            ("look.section.latency", &["reflex"]),
            ("look.section.blur", &["motion_blur", "motion_blur_limit", "motion_blur_scale"]),
        ],
    ),
];

/// The untested options' tabs, by their keys.
const UNTESTED_TABS: [&str; 4] = ["look.tab.quality", "look.tab.shadows", "look.tab.textures", "look.tab.water"];

fn untested_tab(key: &str) -> usize {
    if key.contains("shadow") || key.starts_with("rt_") {
        1
    } else if key.starts_with("water") || key.starts_with("volumetrics") {
        3
    } else if key.starts_with("tex_")
        || key.contains("lod")
        || key.contains("texture")
        || key.contains("mip")
        || key.contains("cull")
        || key.contains("decoration")
        || key == "object_detail_distance"
    {
        2
    } else {
        0
    }
}

/// The tabs with the options there are, every option in one of them.
fn tabs(s: &State) -> Vec<Tab> {
    tabs_for_vendor(s, menu::current_vendor())
}

fn tabs_for_vendor(s: &State, vendor: larp_gpu::HostVendor) -> Vec<Tab> {
    let find = |key: &str| s.opts.iter().position(|o| o.def.key == key);
    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            if !menu::key_visible_for_vendor(vendor, k) {
                                // Mark hidden option as placed so it does not leak into "Other".
                                if let Some(o) = find(k) {
                                    placed[o] = true;
                                }
                                return None;
                            }
                            if k == "*style" {
                                return Some(Item::Style);
                            }
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if k == "*heap" {
                                return Some(Item::Heap);
                            }
                            if k == "*restart" {
                                return Some(Item::Restart);
                            }
                            if k == "*export" {
                                return Some(Item::Export);
                            }
                            if k == "*import" {
                                return Some(Item::Import);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if k == "*smooth_steering" {
                                return Some(Item::SmoothSteering);
                            }
                            if k == "*flight_mouse" {
                                return Some(Item::FlightMouse);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;
                            placed[o] = true;
                            Some(Item::Opt(o))
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    let previews = (0..CONTEXTS.len()).map(Item::Context).collect();
    let keys_tab = vec![
        Section { title: "look.section.keys_scheme", items: vec![Item::Scheme] },
        Section { title: "look.section.keys_preview", items: previews },
    ];
    tabs.insert(2, Tab { name: "look.tab.keys", sections: keys_tab });
    // Tested options this layout does not name: under "Other" in the first tab.
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| {
            !placed[o]
                && s.opts[o].def.page == Page::Picture
                && menu::key_visible_for_vendor(vendor, s.opts[o].def.key)
        })
        .map(Item::Opt)
        .collect();
    tabs[0].sections.push(Section { title: "look.section.other", items: other });
    let mut untested: Vec<Vec<Item>> = vec![Vec::new(); UNTESTED_TABS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        if opt.def.page == Page::Untested {
            untested[untested_tab(opt.def.key)].push(Item::Opt(o));
        }
    }
    for (name, items) in UNTESTED_TABS.iter().zip(untested) {
        tabs.push(Tab { name, sections: vec![Section { title: "look.section.untested", items }] });
    }
    for t in &mut tabs {
        t.sections.retain(|s| !s.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    tabs
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    larp_core::i18n::text(key)
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
/// How many values a row has and the index of the one it has, in the order
/// the help lists them; none for a row whose value is not chosen here.
fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    match *item {
        Item::Opt(o) if s.opts[o].env.is_none() => {
            let picks = menu::visible_picks_for_vendor(menu::current_vendor(), s.opts[o].def);
            let now = picks.iter().position(|&p| p == s.opts[o].wanted).unwrap_or(0);
            Some((picks.len(), now))
        }
        Item::Style => Some((2, usize::from(menu::classic(s)))),
        Item::Text => Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0))),
        Item::Heap => {
            let now = super::extra::asked().or(super::extra::heap().flatten());
            Some((super::extra::HEAPS.len(), super::extra::HEAPS.iter().position(|&mb| Some(mb) == now).unwrap_or(0)))
        }
        Item::Start(i) if !super::extra::fixed(i) => Some((super::extra::STARTS[i].values.len(), super::extra::current(s, i))),
        Item::See => Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0))),
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        Item::SmoothSteering => Some((2, usize::from(mouse::smooth_steering_wanted()))),
        Item::FlightMouse => Some((2, usize::from(mouse::flight_mouse_wanted()))),
        _ => None,
    }
}

/// The row given its value `to`, an index as [`values_of`] counts.
fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Opt(o) => {
            let picks = menu::visible_picks_for_vendor(menu::current_vendor(), s.opts[o].def);
            let chosen = picks.get(to).copied().flatten();
            if s.opts[o].wanted != chosen {
                menu::change(s, o, chosen);
            }
        }
        Item::Style => {
            if (to == 1) != menu::classic(s) {
                menu::switch_style(s);
            }
        }
        Item::Text => menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0)),
        Item::Heap => {
            let mb = super::extra::HEAPS[to];
            let now = super::extra::asked().or(super::extra::heap().flatten());
            if Some(mb) != now && !super::extra::set_heap(mb) {
                s.menu.note = Some(t("look.heap.refused").to_owned());
            }
        }
        Item::Start(i) => {
            if super::extra::current(s, i) != to {
                super::extra::set(s, i, to);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::SmoothSteering => menu::set_smooth_steering(s, to != 0),
        Item::FlightMouse => menu::set_flight_mouse(s, to != 0),
        Item::Restart | Item::Export | Item::Import | Item::Scheme | Item::Context(_) => {}
    }
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
pub(super) fn act_on(s: &mut State, act: u32) {
    let tabs = tabs(s);
    let n = tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
    s.menu.note = None;
    // Reset the tab? Yes or no, nothing else.
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            for item in &list {
                if let Item::Opt(o) = *item
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
            }
            if list.contains(&Item::Scheme) {
                s.menu.look.keys_scheme = 0;
                s.menu.note = mouse::reset_defaults().err();
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }
    // Choosing from the row's list: up and down move, Enter takes, back leaves.
    if let Some(k) = s.menu.look.choosing {
        let Some((n, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        if act & UP != 0 {
            s.menu.look.choosing = Some((k + n - 1) % n);
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some((k + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.look.choosing = None;
            set_to(s, list[at], k);
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }
    if let (Some(k), Some(&Item::Context(ctx))) = (s.menu.look.keys_at, list.get(at))
        && act & (PREV_PAGE | NEXT_PAGE) == 0
    {
        let sc = scheme(s);
        if act & (UP | DOWN) != 0 {
            s.menu.look.keys_at = Some(next_slot(sc, ctx, k, if act & UP != 0 { -1 } else { 1 }));
        } else if act & (LEFT | RIGHT) != 0 {
            let other = (k + 9) % 18;
            s.menu.look.keys_at = Some(if action(sc, ctx, other).is_empty() { next_slot(sc, ctx, other, 1) } else { other });
        } else if act & CONFIRM != 0 {
            // A slot with several controls asks for one key after another.
            let mut asked = controls_now(ctx, k).into_iter().filter_map(|key| mouse::CONTROLS.iter().position(|m| m.key == key));
            if let Some(first) = asked.next() {
                s.menu.rebind_next = asked.collect();
                menu::start_rebind(s, first);
            }
        } else if act & RESET != 0 {
            s.menu.note = controls_now(ctx, k).iter().filter_map(|key| mouse::reset_control(key).err()).next();
        } else if act & RESET_ALL != 0 {
            s.menu.look.ask_reset = true;
        } else if act & BACK != 0 {
            s.menu.look.keys_at = None;
        }
        return;
    }
    s.menu.look.keys_at = None;
    if act & UP != 0 {
        s.menu.look.row[tab] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.look.row[tab] = (at + 1) % list.len();
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((n, now)) = list.get(at).and_then(|i| values_of(s, i))
        && n > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        match list.get(at) {
            Some(&Item::Context(ctx)) => {
                if act & CONFIRM != 0 {
                    s.menu.look.keys_at = Some(next_slot(scheme(s), ctx, 8, 1));
                }
            }
            Some(Item::Scheme) => {
                let to = if act & RESET != 0 { 0 } else { (scheme(s) + if back { 2 } else { 1 }) % 3 };
                s.menu.look.keys_scheme = to;
            }
            Some(Item::Export) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::export(s));
                }
            }
            Some(Item::Import) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::start_import(s));
                }
            }
            Some(Item::Restart) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.restart.again").to_owned());
                    } else if !super::extra::restart() {
                        s.menu.note = Some(t("look.restart.failed").to_owned());
                    }
                }
            }
            Some(Item::Style) => {
                if act & RESET == 0 || menu::classic(s) {
                    menu::switch_style(s);
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0);
                let n = TEXTS.len();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0));
            }
            Some(Item::Heap) => {
                if act & RESET == 0 {
                    let now = super::extra::asked().or(super::extra::heap().flatten());
                    let to = match now {
                        Some(1024) if !back => 2048,
                        Some(2048) if back => 1024,
                        Some(mb @ (1024 | 2048)) => mb,
                        _ => if back { 2048 } else { 1024 },
                    };
                    if Some(to) != now && !super::extra::set_heap(to) {
                        s.menu.note = Some(t("look.heap.refused").to_owned());
                    }
                }
            }
            Some(&Item::Start(i)) if super::extra::STARTS[i].key == "graphics_preset" => {
                if act & CONFIRM != 0 {
                    super::extra::toggle_performance_preset(s);
                } else if act & RIGHT != 0 {
                    super::extra::apply_performance_preset(s);
                } else if act & (RESET | LEFT) != 0 {
                    super::extra::restore_performance_preset(s);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                s.menu.note = Some(t("look.start.fixed").to_owned());
            }
            Some(&Item::Start(i)) => {
                let n = super::extra::STARTS[i].values.len();
                let now = super::extra::current(s, i);
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                super::extra::set(s, i, to);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 1 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(Item::SmoothSteering) => {
                let now = usize::from(mouse::smooth_steering_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_smooth_steering(s, to != 0);
                }
            }
            Some(Item::FlightMouse) => {
                let now = usize::from(mouse::flight_mouse_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_flight_mouse(s, to != 0);
                }
            }
            Some(&Item::Opt(o)) => match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
                Some(var) => s.menu.note = Some(larp_core::i18n::format("menu.note.fixed_by_env", &[&var])),
                None if act & RESET != 0 => menu::change(s, o, None),
                None => {
                    let picks = menu::visible_picks_for_vendor(menu::current_vendor(), s.opts[o].def);
                    let count = picks.len().max(1);
                    let now = picks.iter().position(|&p| p == s.opts[o].wanted).unwrap_or(0);
                    let next = if back { (now + count - 1) % count } else { (now + 1) % count };
                    menu::change(s, o, picks[next]);
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        menu::close(s);
    }
}

/// A row's control at the right of the list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    /// Off or on, as a switch.
    Switch(bool),
    /// A stepped numeric value shown as a coral-pink horizontal slider (`0.0..=1.0`).
    Slider(f32),
    /// One of a list: the value, its place ("2 / 5") and both arrows.
    Choice,
    /// A round mark, filled when on: the keys tab's preview shown.
    Radio(bool),
}

fn slider_fraction(index: usize, count: usize) -> f32 {
    if count <= 1 {
        1.0
    } else {
        (index.min(count - 1) as f32 / (count - 1) as f32).clamp(0.0, 1.0)
    }
}

/// Parses a leading numeric value from a display choice such as `"1"`, `"0.25"`,
/// `"+8 dB"`, `"50%"`, `"-1.5"`, or `"75°"`.
fn parse_slider_number(text: &str) -> Option<f32> {
    let trimmed = text.trim();
    let mut end = 0;
    let mut seen_digit = false;
    let mut seen_dot = false;
    for (i, ch) in trimmed.char_indices() {
        if i == 0 && (ch == '+' || ch == '-') {
            end = i + ch.len_utf8();
        } else if ch.is_ascii_digit() {
            seen_digit = true;
            end = i + ch.len_utf8();
        } else if ch == '.' && !seen_dot {
            seen_dot = true;
            end = i + ch.len_utf8();
        } else {
            break;
        }
    }
    if !seen_digit {
        return None;
    }
    trimmed[..end].parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Computes a visually accurate slider fraction (`0.0..=1.0`) even when the
/// underlying option array puts its default value first (e.g. `sensitivity`:
/// `["1", "0.25", "0.5", "0.75", "1.25", "1.5", "2", "3"]`).
fn numeric_slider_fraction<S: AsRef<str>>(values: &[S], at: usize) -> f32 {
    if values.len() <= 1 {
        return 1.0;
    }
    let idx = at.min(values.len() - 1);
    let mut min_v = f32::INFINITY;
    let mut max_v = f32::NEG_INFINITY;
    let mut cur_v = None;
    let mut numeric_count = 0usize;
    for (i, s) in values.iter().enumerate() {
        if let Some(v) = parse_slider_number(s.as_ref()) {
            numeric_count += 1;
            min_v = min_v.min(v);
            max_v = max_v.max(v);
            if i == idx {
                cur_v = Some(v);
            }
        }
    }
    if numeric_count >= 2
        && let Some(cur) = cur_v
        && (max_v - min_v).abs() > 1e-5
    {
        return ((cur - min_v) / (max_v - min_v)).clamp(0.0, 1.0);
    }
    slider_fraction(idx, values.len())
}

fn is_slider_key(key: &str) -> bool {
    matches!(
        key,
        "gamma"
            | "exposure"
            | "upscaler_sharpening"
            | "hdr_paper_white"
            | "hdr_peak_nits"
            | "motion_blur_limit"
            | "motion_blur_scale"
            | "fov_third_on_foot"
            | "fov_third_vehicle"
            | "fov_first_on_foot"
            | "fov_first_vehicle"
            | "sensitivity"
            | "panel_scale"
            | "panel_opacity"
            | "haptics_gain"
    )
}

/// A line of the list as it is laid out.
#[derive(Clone)]
enum Line {
    Heading(String),
    Row { label: String, value: String, values: Vec<String>, control: Control, dim: bool, pending: bool },
}

/// A note inside the right-hand inspector callout box.
#[derive(Clone, Debug)]
enum NoteKind {
    /// Immediate / live-applied effect (calm green).
    Live,
    /// Restart-required, environment-locked, or advisory notice (warm gold).
    Warn,
    /// Plain informational context (clean light text).
    Info,
}

/// What the picture shows, read from the state under its lock, so that the
/// painting (at the present) needs nothing of it.
#[derive(Clone)]
struct View {
    chinese: bool,
    brand: String,
    title: String,
    build_tag: String,
    tabs: Vec<String>,
    tab: usize,
    lines: Vec<Line>,
    picked: usize,
    help_title: String,
    help_text: String,
    options: Vec<(String, bool)>,
    /// The option the cursor is on while a value is chosen from the list.
    pub(super) choosing: Option<usize>,
    /// The keys tab's pad, drawn in place of the help inspector.
    keys: Option<Keys>,
    notes: Vec<(NoteKind, String)>,
    foot_note: Option<String>,
    pad: bool,
    ask_reset: bool,
    /// The window waiting for a key: its title, what for, and how to leave.
    ask_key: Option<[String; 3]>,
    see: u8,
    /// The text's own scale (letters and button prompts, not the layout).
    text: f32,
    /// True when the active tab holds experimental engine-level settings.
    experimental: bool,
    words: Words,
}

/// The keys tab's pad: the preview's name, each slot's action and key, the slot picked.
#[derive(Clone)]
struct Keys {
    title: String,
    slots: Vec<(String, String)>,
    at: Option<usize>,
}

/// The look's own words in the language shown.
#[derive(Clone)]
struct Words {
    options: String,
    buttons: [(String, char); 5],
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese { text.to_owned() } else { text.to_uppercase() }
}

/// The sizes of the new look's text: kept value, message key, scale (as Darner's).
const TEXTS: [(&str, &str, f32); 4] =
    [("small", "look.text.small", 1.0), ("medium", "look.text.medium", 1.12), ("large", "look.text.large", 1.25), ("xlarge", "look.text.xlarge", 1.4)];

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[0])
}

/// The text size kept in the menu's file, by its name (`small` when none).
pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

/// The names of the text sizes, the default first.
pub(super) fn text_names() -> Vec<&'static str> {
    TEXTS.iter().map(|t| t.0).collect()
}

fn heap_name(mb: Option<u32>) -> String {
    match mb {
        Some(mb) => format!("{mb} MiB"),
        None => format!("512 MiB ({})", t("look.heap.driver_default")),
    }
}

fn console_name(series_s: bool) -> &'static str {
    if series_s { "Xbox Series S" } else { "Xbox Series X" }
}

fn view(s: &State) -> View {
    let chinese = larp_core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let style_words = [t("look.menu_style.new").to_owned(), t("look.menu_style.classic").to_owned()];
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut pending_any = false;
    for section in &tabs[tab].sections {
        lines.push(Line::Heading(upper(t(section.title), chinese)));
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            lines.push(match *item {
                Item::Scheme => {
                    let values: Vec<String> = SCHEMES.iter().map(|&n| t(n).to_owned()).collect();
                    Line::Row {
                        label: String::new(),
                        value: values[scheme(s)].clone(),
                        values,
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    }
                }
                Item::Context(c) => Line::Row {
                    label: t(CONTEXTS[c]).to_owned(),
                    value: String::new(),
                    values: Vec::new(),
                    control: Control::Radio(list.get(at) == Some(&Item::Context(c))),
                    dim: false,
                    pending: false,
                },
                Item::Style => Line::Row {
                    label: t("look.menu_style.label").to_owned(),
                    value: style_words[usize::from(menu::classic(s))].clone(),
                    values: style_words.to_vec(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Export => Line::Row {
                    label: t("look.share.export.label").to_owned(),
                    value: t("look.share.export.value").to_owned(),
                    values: vec![t("look.share.export.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Import => Line::Row {
                    label: t("look.share.import.label").to_owned(),
                    value: t("look.share.import.value").to_owned(),
                    values: vec![t("look.share.import.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Restart => Line::Row {
                    label: t("look.restart.label").to_owned(),
                    value: t("look.restart.value").to_owned(),
                    values: vec![t("look.restart.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending: false,
                    }
                }
                Item::SmoothSteering => {
                    let on = mouse::smooth_steering_wanted();
                    Line::Row {
                        label: t("controls.smooth_steering.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending: false,
                    }
                }
                Item::FlightMouse => {
                    let on = mouse::flight_mouse_wanted();
                    Line::Row {
                        label: t("controls.flight_mouse.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending: false,
                    }
                }
                Item::Text => Line::Row {
                    label: t("look.text.label").to_owned(),
                    value: t(text_size(s).1).to_owned(),
                    values: TEXTS.iter().map(|x| t(x.1).to_owned()).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Heap => {
                    let read = super::extra::heap();
                    let pending = super::extra::asked().is_some_and(|a| Some(Some(a)) != read);
                    pending_any |= pending;
                    let shown = super::extra::asked().map(Some).or(read);
                    Line::Row {
                        label: t("look.heap.label").to_owned(),
                        value: shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name),
                        values: super::extra::HEAPS.iter().map(|&mb| heap_name(Some(mb))).collect(),
                        control: Control::Choice,
                        dim: read.is_none(),
                        pending,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let at = super::extra::current(s, i);
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> = o.values.iter().map(|v| super::extra::name(v.1).to_owned()).collect();
                    let off_on = o.values.len() == 2 && o.values.iter().all(|v| v.1.starts_with("menu.choice.o"));
                    let control = if off_on {
                        Control::Switch(o.values[at].0 == "1")
                    } else if is_slider_key(o.key) && values.len() > 2 {
                        Control::Slider(numeric_slider_fraction(&values, at))
                    } else {
                        Control::Choice
                    };
                    Line::Row {
                        label: t(&format!("look.start.{}.label", o.key)).to_owned(),
                        value: values[at].clone(),
                        control,
                        values,
                        dim: fixed,
                        pending: false,
                    }
                }
                Item::See => {
                    let cur = menu::see(s);
                    let idx = menu::SEES.iter().position(|&v| v == cur).unwrap_or(0);
                    Line::Row {
                        label: t("look.see.label").to_owned(),
                        value: format!("{cur} %"),
                        values: menu::SEES.iter().map(|v| format!("{v} %")).collect(),
                        control: Control::Slider(slider_fraction(idx, menu::SEES.len())),
                        dim: false,
                        pending: false,
                    }
                }
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::console::current() == crate::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    let label = menu::setting_label(opt.def).to_owned();
                    match &opt.env {
                        Some((text, _)) => Line::Row {
                            label,
                            value: text.clone(),
                            values: vec![text.clone()],
                            control: Control::Choice,
                            dim: true,
                            pending: false,
                        },
                        None => {
                            let picks = menu::visible_picks_for_vendor(menu::current_vendor(), opt.def);
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let control = match opt.wanted {
                                Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                Some(i) if is_slider_key(opt.def.key) && opt.def.choices.len() > 2 => {
                                    Control::Slider(slider_fraction(i, opt.def.choices.len()))
                                }
                                None if is_slider_key(opt.def.key) && opt.def.choices.len() > 2 => {
                                    let def_idx = opt
                                        .def
                                        .target
                                        .layer_default()
                                        .and_then(|d| opt.def.choices.iter().position(|c| c.text.eq_ignore_ascii_case(d)))
                                        .or_else(|| {
                                            opt.title.and_then(|tv| {
                                                opt.def.choices.iter().position(|c| (c.value - tv).abs() < 1e-4)
                                            })
                                        });
                                    let frac = def_idx.map_or(0.5, |i| slider_fraction(i, opt.def.choices.len()));
                                    Control::Slider(frac)
                                }
                                _ => Control::Choice,
                            };
                            let pending = opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let values: Vec<String> = picks
                                .iter()
                                .map(|&p| with_size(s, opt, p, opt.display_text(p)))
                                .collect();
                            let value = with_size(s, opt, opt.wanted, opt.display_text(opt.wanted));
                            Line::Row { label, value, values, control, dim: unused(s, opt), pending }
                        }
                    }
                }
            });
        }
    }
    let (help_title, help_text, options, mut notes) = match list.get(at) {
        Some(Item::Scheme | Item::Context(_)) => (String::new(), String::new(), Vec::new(), Vec::new()),
        Some(Item::Style) => (
            t("look.menu_style.label").to_owned(),
            t("look.menu_style.about").to_owned(),
            vec![(style_words[0].clone(), !menu::classic(s)), (style_words[1].clone(), menu::classic(s))],
            Vec::new(),
        ),
        Some(Item::Export) => (
            t("look.share.export.label").to_owned(),
            larp_core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
            Vec::new(),
            vec![(NoteKind::Live, t("look.share.effect").to_owned())],
        ),
        Some(Item::Import) => (
            t("look.share.import.label").to_owned(),
            t("look.share.import.about").to_owned(),
            Vec::new(),
            vec![(NoteKind::Live, t("look.share.effect").to_owned())],
        ),
        Some(Item::Restart) => (
            t("look.restart.label").to_owned(),
            t("look.restart.about").to_owned(),
            Vec::new(),
            Vec::new(),
        ),
        Some(Item::KeyboardDriving) => (
            t("controls.keyboard_driving.label").to_owned(),
            t("controls.about.keyboard_driving").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::keyboard_driving_wanted()),
                (t("menu.choice.on").to_owned(), mouse::keyboard_driving_wanted()),
            ],
            vec![(NoteKind::Live, t("menu.when.now").to_owned())],
        ),
        Some(Item::SmoothSteering) => (
            t("controls.smooth_steering.label").to_owned(),
            t("controls.about.smooth_steering").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::smooth_steering_wanted()),
                (t("menu.choice.on").to_owned(), mouse::smooth_steering_wanted()),
            ],
            vec![(NoteKind::Live, t("menu.when.now").to_owned())],
        ),
        Some(Item::FlightMouse) => (
            t("controls.flight_mouse.label").to_owned(),
            t("controls.about.flight_mouse").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::flight_mouse_wanted()),
                (t("menu.choice.on").to_owned(), mouse::flight_mouse_wanted()),
            ],
            vec![
                (NoteKind::Live, t("menu.when.now").to_owned()),
                (NoteKind::Info, "Tip: Open the KEYS tab -> Aircraft to view or rebind any plane/helicopter key live.".to_owned()),
            ],
        ),
        Some(Item::Text) => (
            t("look.text.label").to_owned(),
            t("look.text.about").to_owned(),
            TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
            Vec::new(),
        ),
        Some(Item::Heap) => {
            let read = super::extra::heap();
            let mut notes = vec![(NoteKind::Warn, t("look.heap.admin").to_owned())];
            if read.is_none() {
                notes.push((NoteKind::Warn, t("look.heap.unknown").to_owned()));
            }
            if let Some(a) = super::extra::asked() {
                notes.push((NoteKind::Info, larp_core::i18n::format("look.heap.asked", &[&heap_name(Some(a))])));
            }
            (
                t("look.heap.label").to_owned(),
                t("look.heap.about").to_owned(),
                super::extra::HEAPS.iter().map(|&mb| (heap_name(Some(mb)), read == Some(Some(mb)))).collect(),
                notes,
            )
        }
        Some(&Item::Start(i)) => {
            let o = &super::extra::STARTS[i];
            let at = super::extra::current(s, i);
            let is_live = matches!(
                o.key,
                "display_mode"
                    | "graphics_preset"
                    | "sensitivity"
                    | "invert_y"
                    | "wheel_invert"
                    | "vehicle_auto_center"
                    | "ds_trigger_strength"
                    | "ds_lightbar"
                    | "haptics_gain"
            ) || o.key.starts_with("panel_")
                || (o.key == "prompts" && crate::modules::gameinput::live_prompts_active())
                || (o.key == "ds_haptics" && crate::modules::gameinput::dualsense_haptics_live());
            let mut notes = if is_live {
                vec![(NoteKind::Live, t("menu.effect.now").to_owned())]
            } else {
                vec![(NoteKind::Warn, t("look.console.next").to_owned())]
            };
            if super::extra::fixed(i) {
                notes.push((NoteKind::Warn, larp_core::i18n::format("look.start.fixed_by", &[&o.first.unwrap_or("")])));
            }
            (
                t(&format!("look.start.{}.label", o.key)).to_owned(),
                t(&format!("look.start.{}.about", o.key)).to_owned(),
                o.values.iter().enumerate().map(|(j, v)| (super::extra::name(v.1).to_owned(), j == at)).collect(),
                notes,
            )
        }
        Some(Item::See) => (
            t("look.see.label").to_owned(),
            t("look.see.about").to_owned(),
            menu::SEES.iter().map(|&v| (format!("{v} %"), v == menu::see(s))).collect(),
            Vec::new(),
        ),
        Some(Item::Console) => {
            let chosen = menu::series_s(s);
            let running = crate::console::current() == crate::console::Console::SeriesS;
            let mut notes = vec![(NoteKind::Warn, t("look.console.next").to_owned())];
            if menu::console_fixed() {
                notes.push((NoteKind::Warn, t("look.console.cli").to_owned()));
            }
            notes.push((NoteKind::Info, larp_core::i18n::format("menu.status.this_run", &[&console_name(running)])));
            (
                t("look.console.label").to_owned(),
                t("look.console.about").to_owned(),
                vec![(console_words[0].clone(), !chosen), (console_words[1].clone(), chosen)],
                notes,
            )
        }
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            // The default named for whose it is: the game's or the layer's.
            let layer = opt.def.target.layer_default().is_some();
            let short = larp_core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
            let shown = opt.display_text(None);
            let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
            // "Default (Larp): DLSS ...", the value known after a colon.
            let detail = shown.strip_prefix(short).map(str::trim).and_then(|d| d.strip_prefix('(')).and_then(|d| d.strip_suffix(')'));
            let default_text = match detail {
                Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                _ => whose.to_owned(),
            };
            let vendor = menu::current_vendor();
            let picks = menu::visible_picks_for_vendor(vendor, opt.def);
            let mut options = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];
            options.extend(
                picks
                    .into_iter()
                    .flatten()
                    .map(|i| (with_size(s, opt, Some(i), opt.display_text(Some(i))), opt.wanted == Some(i))),
            );
            let mut notes = Vec::new();
            if matches!(opt.def.key, "scaling_mode" | "upscaler_mode") {
                let (w, h) = output_size(s);
                notes.push((NoteKind::Info, larp_core::i18n::format("look.res.output", &[&format!("{w} × {h}")])));
                if unused(s, opt) {
                    let non_nvidia = matches!(
                        vendor,
                        larp_gpu::HostVendor::Amd | larp_gpu::HostVendor::Intel | larp_gpu::HostVendor::Other
                    );
                    let note_key = match (opt.def.key == "scaling_mode", non_nvidia) {
                        (true, true) => "look.res.unused_upscaler_amd",
                        (true, false) => "look.res.unused_upscaler",
                        (false, true) => "look.res.needs_upscaler_amd",
                        (false, false) => "look.res.needs_upscaler",
                    };
                    notes.push((NoteKind::Warn, t(note_key).to_owned()));
                }
            }
            match (&opt.env, opt.def.env) {
                (Some((text, _)), Some(var)) => notes.push((NoteKind::Warn, larp_core::i18n::format("menu.effect.env", &[&var, text]))),
                _ => {
                    let when = opt.when(s.live);
                    let soon = matches!(when, When::Now | When::Reset);
                    let running = if opt.wanted != opt.running && !soon {
                        larp_core::i18n::format("menu.status.this_run", &[&opt.display_text(opt.running)])
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    notes.push((if soon { NoteKind::Live } else { NoteKind::Warn }, super::file::when_localized(when)));
                    if !running.trim().is_empty() {
                        notes.push((NoteKind::Info, running));
                    }
                }
            }
            if opt.env.is_none() {
                // What the first value, the default, is.
                let key = if opt.def.target.layer_default().is_some() { "look.default.layer" } else { "look.default.title" };
                notes.push((NoteKind::Info, t(key).to_owned()));
            }
            if s.manager.is_none() && opt.def.target.in_block() {
                notes.push((NoteKind::Warn, t("menu.status.no_hooks").to_owned()));
            }
            (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned(), options, notes)
        }
        None => (String::new(), String::new(), Vec::new(), Vec::new()),
    };
    let experimental = tabs[tab].sections.iter().any(|s| s.title == "look.section.untested");
    if experimental {
        notes.push((NoteKind::Info, t("menu.page_about.untested").to_owned()));
    }
    let foot_note = match &s.menu.note {
        Some(note) => Some(note.clone()),
        None if pending_any => Some(t("look.pending_restart").to_owned()),
        None => None,
    };
    View {
        chinese,
        title: brand_header_title(t("look.title")),
        brand: brand_wordmark(),
        build_tag: build_meta_tag(),
        tabs: tabs.iter().map(|t_| upper(t(t_.name), chinese)).collect(),
        tab,
        lines,
        picked,
        help_title: upper(&help_title, chinese),
        help_text,
        options,
        choosing: s.menu.look.choosing,
        keys: (tabs[tab].name == "look.tab.keys").then(|| {
            let (sc, ctx) = (
                scheme(s),
                match list.get(at) {
                    Some(&Item::Context(c)) => c,
                    _ => 0,
                },
            );
            Keys {
                title: upper(t(CONTEXTS[ctx]), chinese),
                slots: (0..18).map(|i| (action_words(action(sc, ctx, i)), slot_key(ctx, i))).collect(),
                at: s.menu.look.keys_at,
            }
        }),
        notes,
        foot_note,
        pad: s.menu.look.pad,
        ask_reset: s.menu.look.ask_reset,
        ask_key: menu::asking(s).map(|(c, step, of)| {
            let arrow = match mouse::CONTROLS[c].key.rsplit('_').next() {
                Some("up") => "↑",
                Some("left") => "←",
                Some("down") => "↓",
                _ => "→",
            };
            let ctx = if let Some(&Item::Context(c)) = list.get(at) { c } else { 0 };
            let name = s.menu.look.keys_at.map_or(String::new(), |k| action_words(action(scheme(s), ctx, k)));
            let what = if of > 1 { format!("{arrow}   [{step}/{of}]") } else { name };
            [upper(t("look.keys.press"), chinese), what, upper(t("look.keys.cancel"), chinese)]
        }),
        see: menu::see(s),
        text: text_size(s).2,
        experimental,
        words: Words {
            options: t("look.options").to_owned(),
            buttons: [
                (upper(t("look.foot.reset_all"), chinese), 'Y'),
                (upper(t("look.foot.reset_default"), chinese), 'X'),
                (upper(t("look.foot.switch_tab"), chinese), 'T'),
                (upper(t("look.foot.select"), chinese), 'A'),
                (upper(t("look.foot.back"), chinese), 'B'),
            ],
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t(if tabs[tab].name == "look.tab.keys" { "look.keys.reset" } else { "look.reset.text" }).to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
        },
    }
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

/// The value an option has in the file (the environment's first), if any.
fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

/// The output size chosen (at the next start), else the display-adapted default.
fn output_size(s: &State) -> (u32, u32) {
    match opt_of(s, "resolution").and_then(value_of) {
        Some(v) => larp_game::settings::size_of(v),
        None => {
            if let Some(adapted) = opt_of(s, "resolution").and_then(|o| super::effective_default_resolution(o.def)) {
                return adapted;
            }
            if crate::console::current() == crate::console::Console::SeriesS {
                (1920, 1080)
            } else {
                (3840, 2160)
            }
        }
    }
}

/// Whether DLSS or FSR upscales (the default is the layer's DLSS or FSR).
fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

/// Whether the option does nothing as the others stand.
fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" => upscaler_on(s),
        "upscaler_mode" => !upscaler_on(s),
        _ => false,
    }
}

/// The render size of a value of the render scale or of the upscaler's mode,
/// after its name: "2/3 · 1280 × 720".
fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title_in_effect().map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let asked = match &opt.env {
                Some((_, v)) => *v,
                None => pick.map_or(0.5, |i| opt.def.choices[i].value),
            };
            Some(upscaler_size((w, h), asked))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · {a} × {b}"),
        None => text,
    }
}

/// The render size the upscaler is given for an output of `output` at `r`, as
/// the menu shows it: [`larp_core::upscale::render_size`], on the title's grid
/// and never past the output. The nearest grid line can be past it (1920x1080
/// at native: 1088), and the menu must not show more than the upscaler gets.
fn upscaler_size(output: (u32, u32), r: f64) -> (u32, u32) {
    let (w, h) = larp_core::upscale::render_size(output.0 as i32, output.1 as i32, r);
    (w as u32, h as u32)
}

fn brand_wordmark() -> String {
    let raw = larp_gpu::build_name();
    if raw == "dev" || raw.is_empty() {
        "HURRICANE".to_owned()
    } else {
        raw.split('-').next().unwrap_or(raw).trim().to_ascii_uppercase()
    }
}

fn brand_header_title(localized_title: &str) -> String {
    let trimmed = localized_title.trim();
    if let Some(rest) = trimmed
        .strip_prefix("LARPCITY ")
        .or_else(|| trimmed.strip_prefix("LarpCity "))
        .or_else(|| trimmed.strip_prefix("LARP "))
    {
        rest.trim().to_owned()
    } else if trimmed.is_empty() {
        "SETTINGS".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn build_meta_tag() -> String {
    let build = larp_gpu::build_name();
    let console = match crate::console::current() {
        crate::console::Console::SeriesS => "XBOX SERIES S",
        crate::console::Console::SeriesX => "XBOX SERIES X",
    };
    if build == "dev" || build.is_empty() {
        console.to_owned()
    } else {
        format!("{}  ·  {}", build.to_ascii_uppercase(), console)
    }
}

static LOGGED_GTA_MENU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GDI_VERIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Shows the menu as it stands in the native GTA look, from the next present on.
/// False if it cannot be (the caller falls back to the classic panel).
pub(super) fn show(s: &State) -> bool {
    if s.opts.is_empty() {
        return false;
    }
    if !LOGGED_GTA_MENU.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!("settings: Hurricane obsidian studio F10 menu active");
    }
    let v = view(s);
    // Probe GDI once per process instead of re-painting 320x180 on every keypress.
    if !GDI_VERIFIED.load(std::sync::atomic::Ordering::Relaxed) {
        if paint(&v, 320, 180).is_none() {
            return false;
        }
        GDI_VERIFIED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    larp_gpu::overlay::show_painted(Arc::new(move |w, h| paint(&v, w, h)));
    true
}

// ---------------------------------------------------------------- painting

type Rgb = (u8, u8, u8);

// Hurricane Studio Obsidian-Plum palette (unified with Hurricane.exe & F9 Telemetry HUD).
const BG_TL: Rgb = (0x1B, 0x0C, 0x26);
const BG_BL: Rgb = (0x10, 0x07, 0x17);
const BG_TR: Rgb = (0x2D, 0x14, 0x3C);
const BG_BR: Rgb = (0x1C, 0x0C, 0x28);

const BAR_TOP: Rgb = (0x12, 0x08, 0x1C);
const BAR_BOT: Rgb = (0x1A, 0x0C, 0x26);
const FOOT_BG: Rgb = (0x0D, 0x06, 0x15);

const CARD_TOP: Rgb = (0x15, 0x0B, 0x20);
const CARD_BOT: Rgb = (0x0F, 0x07, 0x18);
const RECESS_BG: Rgb = (0x0B, 0x05, 0x12);
const PILL_BG: Rgb = (0x24, 0x12, 0x35);
const TAB_ACTIVE: Rgb = (0x2F, 0x17, 0x45);

const PALM_DARK: Rgb = (0x0A, 0x04, 0x10);
const MODAL_BG: Rgb = (0x19, 0x0C, 0x25);
const MODAL_FOOT: Rgb = (0x10, 0x07, 0x19);

const ROW_SEL_L: Rgb = (0x36, 0x1B, 0x4D);
const ROW_SEL_R: Rgb = (0x22, 0x10, 0x34);
const ROW_OPT_ACTIVE: Rgb = (0x26, 0x13, 0x38);
const ROW_OPT_CHOOSE: Rgb = (0x3B, 0x1E, 0x52);

const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const BODY_TEXT: Rgb = (0xEF, 0xE6, 0xF5);
const LILAC: Rgb = (0xC6, 0xAC, 0xD4);
const DIM: Rgb = (0x8D, 0x77, 0x9C);
const PINK: Rgb = (0xFD, 0x74, 0xAF);
const PINK_LIGHT: Rgb = (0xFF, 0xA8, 0xD0);
const LIVE_MINT: Rgb = (0x8A, 0xEC, 0xB8);
const LIVE_BG: Rgb = (0x14, 0x30, 0x26);
const AMBER: Rgb = (0xFF, 0xC8, 0x6B);
const AMBER_BG: Rgb = (0x35, 0x22, 0x13);
const LOCK_BG: Rgb = (0x38, 0x15, 0x2C);
const EXP_BG: Rgb = (0x28, 0x19, 0x3C);
const CALLOUT_BG: Rgb = (0x1A, 0x0E, 0x26);
const TRACK_BG: Rgb = (0x0B, 0x05, 0x12);
const SWITCH_OFF: Rgb = (0x2F, 0x1B, 0x40);
const KEYCAP_BG: Rgb = (0x26, 0x14, 0x38);

const TITLE_FACE: &str = "Bahnschrift SemiBold Condensed";
const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Segoe UI";
const CHINESE_FACE: &str = "Microsoft YaHei UI";

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct TextMetricW {
    tm_height: i32,
    tm_ascent: i32,
    tm_descent: i32,
    tm_internal_leading: i32,
    tm_external_leading: i32,
    tm_ave_char_width: i32,
    tm_max_char_width: i32,
    tm_weight: i32,
    tm_overhang: i32,
    tm_digitized_aspect_x: i32,
    tm_digitized_aspect_y: i32,
    tm_first_char: u16,
    tm_last_char: u16,
    tm_default_char: u16,
    tm_break_char: u16,
    tm_italic: u8,
    tm_underlined: u8,
    tm_struck_out: u8,
    tm_pitch_and_family: u8,
    tm_charset: u8,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GetTextMetricsW(hdc: *mut c_void, lptm: *mut TextMetricW) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;

type Font = (&'static str, u32, i32);

/// A DIB section to paint on: shapes into its pixels, text with GDI as it
/// comes (GDI leaves the alpha byte of the pixels it touched at 0, which
/// [`Canvas::finish`] makes solid).
struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    w: i32,
    h: i32,
    fonts: HashMap<Font, *mut c_void>,
    chinese: bool,
    /// True once GDI text has been drawn into `dc` since the last `GdiFlush`.
    gdi_dirty: bool,
}

impl Canvas {
    fn new(w: u32, h: u32, chinese: bool) -> Option<Canvas> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        // SAFETY: a DC and a DIB section of our own, released in `drop`.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                w: w as i32,
                h: h as i32,
                fonts: HashMap::new(),
                chinese,
                gdi_dirty: false,
            })
        }
    }

    fn px(&mut self) -> &mut [u8] {
        // SAFETY: the DIB section's pixels, 4 bytes each, ours while the canvas lives;
        // flush queued GDI text commands only when GDI actually drew since last access.
        unsafe {
            if self.gdi_dirty {
                GdiFlush();
                self.gdi_dirty = false;
            }
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font(&mut self, (face, px, weight): Font) -> *mut c_void {
        let face = if self.chinese { CHINESE_FACE } else { face };
        *self.fonts.entry((face, px, weight)).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            // SAFETY: a font of our own, deleted in `drop`.
            unsafe { CreateFontW(-(px as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, ANTIALIASED_QUALITY, 0, name.as_ptr()) }
        })
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = GdiSize { cx: 0, cy: 0 };
        // SAFETY: our DC and font; the text and size are ours.
        unsafe {
            SelectObject(self.dc, f);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    /// Text at `x` with its visual cap-height middle centered accurately at `mid`.
    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: our DC and font; `tm` is initialized before GDI populates it.
        let top = unsafe {
            SelectObject(self.dc, f);
            let mut tm: TextMetricW = std::mem::zeroed();
            if GetTextMetricsW(self.dc, &mut tm) != 0 && tm.tm_ascent > 0 {
                // Visual cap center lies midway between internal leading and baseline (tm_ascent).
                mid - (tm.tm_ascent + tm.tm_internal_leading) as f32 * 0.5
            } else {
                mid - font.1 as f32 * if font.0 == BODY_FACE { 0.63 } else { 0.58 }
            }
        };
        // SAFETY: our DC and font; the text is ours.
        unsafe {
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
        self.gdi_dirty = true;
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    #[allow(clippy::too_many_arguments)]
    /// `text` in `room`, on two lines if wider; `right`: ending at `x`.
    fn two_lines(&mut self, x: f32, mid: f32, room: f32, text: &str, font: Font, rgb: Rgb, right: bool) {
        let lines = if self.width(text, font) > room {
            self.wrap(&text.replace('/', "/ "), font, room)
        } else {
            vec![text.to_owned()]
        };
        let step = font.1 as f32 * 1.1;
        let top = mid - step * (lines.len().min(2) - 1) as f32 / 2.0;
        for (i, line) in lines.iter().take(2).enumerate() {
            let left = if right { x - self.width(line, font) } else { x };
            self.text(left, top + step * i as f32, line, font, rgb);
        }
    }

    /// `text` cut with "…" to fit `room`.
    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    /// `text` broken into lines no wider than `room`.
    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let cjk = text.chars().any(|c| larp_core::i18n::char_width(c) > 1);
        let pieces: Vec<String> =
            if cjk { text.chars().map(String::from).collect() } else { text.split_whitespace().map(|w| format!("{w} ")).collect() };
        for p in pieces {
            let next = format!("{line}{p}");
            if !line.is_empty() && self.width(next.trim_end(), font) > room {
                lines.push(line.trim_end().to_owned());
                line = p;
            } else {
                line = next;
            }
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    /// `rgb` over pixel `(x, y)` by `a`; `solid`: raises pixel alpha toward opaque.
    fn put(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, (r, g, b): Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= w || y >= h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * w + x) as usize * 4;
        let p = &mut px[i..i + 4];
        if a == 1.0 {
            Self::fill(p, (r, g, b), solid);
            return;
        }
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    /// Fast opaque span fill (#5165): sets BGRA pixels without per-pixel float math.
    fn fill(px: &mut [u8], (r, g, b): Rgb, solid: bool) {
        for p in px.chunks_exact_mut(4) {
            p[0] = b;
            p[1] = g;
            p[2] = r;
            if solid {
                p[3] = 255;
            }
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let (left, right) = ((x0.floor() as i32).max(0), (x1.ceil() as i32).min(w));
        let (inner_left, inner_right) = ((x0.ceil() as i32).max(left), (x1.floor() as i32).min(right));
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            let mut x = left;
            while x < right {
                if x == inner_left && inner_left < inner_right && a * cy >= 1.0 {
                    let at = (y * w) as usize * 4;
                    Self::fill(&mut px[at + inner_left as usize * 4..at + inner_right as usize * 4], rgb, solid);
                    x = inner_right;
                    continue;
                }
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, solid);
                x += 1;
            }
        }
    }

    fn outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, rgb: Rgb, a: f32) {
        self.rect(x0, y0, x1, y0 + t, rgb, a, true);
        self.rect(x0, y1 - t, x1, y1, rgb, a, true);
        self.rect(x0, y0 + t, x0 + t, y1 - t, rgb, a, true);
        self.rect(x1 - t, y0 + t, x1, y1 - t, rgb, a, true);
    }

    /// A shape by its signed distance (negative inside) over its box, smoothed at the edge.
    fn shape(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), rgb: Rgb, a: f32, solid: bool, d: impl Fn(f32, f32) -> f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    Self::put(px, w, h, x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    fn capsule(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb) {
        self.capsule_alpha(x, y, w, h, rgb, 1.0, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn capsule_alpha(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb, a: f32, solid: bool) {
        let r = h / 2.0;
        let ax = x + r;
        let bx = (x + w - r).max(ax);
        let cy = y + r;
        self.shape((x, y, x + w, y + h), rgb, a, solid, |px, py| {
            let qx = px.clamp(ax, bx);
            ((px - qx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, rgb: Rgb, a: f32, solid: bool) {
        let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let (ix0, iy0, ix1, iy1) = (x0 + r, y0 + r, x1 - r, y1 - r);
        self.shape((x0, y0, x1, y1), rgb, a, solid, |px, py| {
            let qx = px.clamp(ix0, ix1);
            let qy = py.clamp(iy0, iy1);
            let dx = (px - qx).abs();
            let dy = (py - qy).abs();
            let outside = (dx * dx + dy * dy).sqrt();
            if dx > 0.0 || dy > 0.0 {
                outside - r
            } else {
                let inside = (px - x0).min(x1 - px).min(py - y0).min(y1 - py);
                -inside
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn rounded_outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, t: f32, rgb: Rgb, a: f32) {
        let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let (ix0, iy0, ix1, iy1) = (x0 + r, y0 + r, x1 - r, y1 - r);
        let half = (t * 0.5).max(0.5);
        self.shape((x0 - half, y0 - half, x1 + half, y1 + half), rgb, a, true, |px, py| {
            let qx = px.clamp(ix0, ix1);
            let qy = py.clamp(iy0, iy1);
            let dx = (px - qx).abs();
            let dy = (py - qy).abs();
            let sd = if dx > 0.0 || dy > 0.0 {
                (dx * dx + dy * dy).sqrt() - r
            } else {
                -(px - x0).min(x1 - px).min(py - y0).min(y1 - py)
            };
            (sd + half).abs() - half
        });
    }

    /// Fast integer fixed-point horizontal alpha blend for a uniform `(rgb, a)` span.
    #[inline]
    fn blend_span(px: &mut [u8], (r, g, b): Rgb, a: f32, solid: bool) {
        if a <= 0.0 {
            return;
        }
        if a >= 1.0 {
            Self::fill(px, (r, g, b), solid);
            return;
        }
        let ia = (a * 256.0).round().clamp(0.0, 256.0) as u32;
        if ia == 0 {
            return;
        }
        if ia >= 256 {
            Self::fill(px, (r, g, b), solid);
            return;
        }
        let inv = 256 - ia;
        let rb = u32::from(b) * ia;
        let rg = u32::from(g) * ia;
        let rr = u32::from(r) * ia;
        if solid {
            let ra = 255 * ia;
            for p in px.chunks_exact_mut(4) {
                p[0] = ((u32::from(p[0]) * inv + rb + 128) >> 8) as u8;
                p[1] = ((u32::from(p[1]) * inv + rg + 128) >> 8) as u8;
                p[2] = ((u32::from(p[2]) * inv + rr + 128) >> 8) as u8;
                let old = if p[3] == 0 { 255u32 } else { u32::from(p[3]) };
                p[3] = ((old * inv + ra + 128) >> 8).clamp(1, 255) as u8;
            }
        } else {
            for p in px.chunks_exact_mut(4) {
                p[0] = ((u32::from(p[0]) * inv + rb + 128) >> 8) as u8;
                p[1] = ((u32::from(p[1]) * inv + rg + 128) >> 8) as u8;
                p[2] = ((u32::from(p[2]) * inv + rr + 128) >> 8) as u8;
            }
        }
    }

    /// Vertical gradient rectangle with crisp edges (fast row-constant interior span blend).
    #[allow(clippy::too_many_arguments)]
    fn fill_rect_grad_y(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, top: Rgb, bot: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (y1 - y0).max(1.0);
        let (left, right) = ((x0.floor() as i32).max(0), (x1.ceil() as i32).min(w));
        let (inner_left, inner_right) = ((x0.ceil() as i32).max(left), (x1.floor() as i32).min(right));
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let t = ((y as f32 + 0.5 - y0) / span).clamp(0.0, 1.0);
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            let c = mix_rgb(top, bot, t);
            let row_a = a * cy;
            let mut x = left;
            while x < right {
                if x == inner_left && inner_left < inner_right {
                    let at = (y * w) as usize * 4;
                    Self::blend_span(&mut px[at + inner_left as usize * 4..at + inner_right as usize * 4], c, row_a, solid);
                    x = inner_right;
                    continue;
                }
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, c, row_a * cx, solid);
                x += 1;
            }
        }
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, 1.0, true, |px, py| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, t: f32, rgb: Rgb) {
        self.shape((cx - r - t, cy - r - t, cx + r + t, cy + r + t), rgb, 1.0, true, |px, py| {
            (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - t / 2.0
        });
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, true, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    /// A horizontal chevron pointing left or right, centered at `(x, y)`, `h` high.
    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.44 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.14).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb);
    }

    /// Horizontal gradient rectangle interpolating both RGB and opacity from left to right.
    /// Iterates row-major with a precomputed column LUT to stay sequential in L1 cache.
    #[allow(clippy::too_many_arguments)]
    fn fade_rect_x(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        left: Rgb,
        right: Rgb,
        a0: f32,
        a1: f32,
        solid: bool,
    ) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        let (xl, xr) = ((x0.floor() as i32).max(0), (x1.ceil() as i32).min(w));
        let (yt, yb) = ((y0.floor() as i32).max(0), (y1.ceil() as i32).min(h));
        if xl >= xr || yt >= yb {
            return;
        }
        let cols: Vec<(u8, u8, u8, f32)> = (xl..xr)
            .map(|x| {
                let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                let c = mix_rgb(left, right, t);
                let a = (a0 + (a1 - a0) * t) * cx;
                (c.0, c.1, c.2, a)
            })
            .collect();
        for y in yt..yb {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            let row = (y * w + xl) as usize * 4;
            for (dx, &(r, g, b, a_col)) in cols.iter().enumerate() {
                let a = (a_col * cy).min(1.0);
                if a <= 0.001 {
                    continue;
                }
                let p = &mut px[row + dx * 4..row + dx * 4 + 4];
                if a >= 1.0 {
                    p[0] = b;
                    p[1] = g;
                    p[2] = r;
                    if solid {
                        p[3] = 255;
                    }
                } else {
                    let ia = (a * 256.0).round() as u32;
                    let inv = 256 - ia;
                    p[0] = ((u32::from(p[0]) * inv + u32::from(b) * ia + 128) >> 8) as u8;
                    p[1] = ((u32::from(p[1]) * inv + u32::from(g) * ia + 128) >> 8) as u8;
                    p[2] = ((u32::from(p[2]) * inv + u32::from(r) * ia + 128) >> 8) as u8;
                    if solid {
                        let old = if p[3] == 0 { 255u32 } else { u32::from(p[3]) };
                        p[3] = ((old * inv + 255 * ia + 128) >> 8).clamp(1, 255) as u8;
                    }
                }
            }
        }
    }

    /// The picture as RGBA: GDI's letters (alpha left at 0) made solid.
    fn finish(mut self) -> Vec<[u8; 4]> {
        to_rgba(self.px())
    }
}

/// Branchless word-at-a-time BGRA->RGBA conversion (#5165), fixing GDI's 0 alpha to 255.
fn to_rgba(px: &[u8]) -> Vec<[u8; 4]> {
    #[inline]
    fn rgba(bgra: u32) -> [u8; 4] {
        let rgba = (bgra & 0xFF00_FF00) | ((bgra >> 16) & 0xFF) | ((bgra & 0xFF) << 16);
        (rgba | (u32::from(rgba >> 24 == 0) * 0xFF00_0000)).to_le_bytes()
    }
    // SAFETY: `align_to` is safe on initialized bytes for plain `u32` reads.
    let (head, words, tail) = unsafe { px.align_to::<u32>() };
    if head.is_empty() && tail.is_empty() {
        words.iter().map(|&w| rgba(u32::from_le(w))).collect()
    } else {
        px.chunks_exact(4).map(|p| rgba(u32::from_le_bytes([p[0], p[1], p[2], p[3]]))).collect()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects created by `new` and `font`, deselected before deletion.
        unsafe {
            SelectObject(self.dc, self.old);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

/// The reference's measures scaled into the picture: `k` reference pixels to one, and the
/// 16:9 area's corner.
#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    /// The text's own scale ([`TEXTS`]).
    text: f32,
}

impl Geo {
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn px(&self, v: f32) -> u32 {
        (v * self.k * self.text).round().max(8.0) as u32
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn quad_bezier((x0, y0): (f32, f32), (cx, cy): (f32, f32), (x1, y1): (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (u * u * x0 + 2.0 * u * t * cx + t * t * x1, u * u * y0 + 2.0 * u * t * cy + t * t * y1)
}

/// Stamps a tapered anti-aliased segment into a flat silhouette coverage mask (`max` union, so
/// crossing palm fronds never double-darken).
fn stamp_segment(
    mask: &mut [u8],
    mw: usize,
    mh: usize,
    ox: f32,
    oy: f32,
    (ax, ay): (f32, f32),
    (bx, by): (f32, f32),
    r0: f32,
    r1: f32,
) {
    let (ax, ay, bx, by) = (ax - ox, ay - oy, bx - ox, by - oy);
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = (dx * dx + dy * dy).max(1e-6);
    let rmax = r0.max(r1) + 1.2;
    let ix0 = ((ax.min(bx) - rmax).floor() as i32).max(0) as usize;
    let iy0 = ((ay.min(by) - rmax).floor() as i32).max(0) as usize;
    let ix1 = ((ax.max(bx) + rmax).ceil() as i32).min(mw as i32).max(0) as usize;
    let iy1 = ((ay.max(by) + rmax).ceil() as i32).min(mh as i32).max(0) as usize;
    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        let row = y * mw;
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            let r = r0 + (r1 - r0) * s;
            let d = ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r;
            let cov = ((0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8;
            if cov > mask[row + x] {
                mask[row + x] = cov;
            }
        }
    }
}

/// Draws a tropical palm tree silhouette (curved tapered trunk + arching fronds with
/// drooping tapered leaflets) into a flat union coverage mask.
#[allow(clippy::too_many_arguments)]
fn stamp_palm(
    mask: &mut [u8],
    mw: usize,
    mh: usize,
    ox: f32,
    oy: f32,
    geo: Geo,
    base: (f32, f32),
    ctrl: (f32, f32),
    crown: (f32, f32),
    trunk_base_r: f32,
    trunk_top_r: f32,
    frond_scale: f32,
    seed: f32,
) {
    let p0 = (geo.x(base.0), geo.y(base.1));
    let pc = (geo.x(ctrl.0), geo.y(ctrl.1));
    let p1 = (geo.x(crown.0), geo.y(crown.1));
    // Curved tapered trunk.
    let steps = 20;
    let mut prev = p0;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let cur = quad_bezier(p0, pc, p1, t);
        let r0 = geo.s(trunk_base_r + (trunk_top_r - trunk_base_r) * ((i - 1) as f32 / steps as f32));
        let r1 = geo.s(trunk_base_r + (trunk_top_r - trunk_base_r) * t);
        stamp_segment(mask, mw, mh, ox, oy, prev, cur, r0, r1);
        prev = cur;
    }
    // Crown heart bulge.
    stamp_segment(mask, mw, mh, ox, oy, p1, (p1.0, p1.1 + geo.s(4.0)), geo.s(trunk_top_r * 1.45), geo.s(trunk_top_r * 1.25));

    // 12 arching tropical palm fronds radiating around the crown.
    let fronds: [(f32, f32, f32, f32); 12] = [
        (-2.85, 0.92, 0.58, 1.0),
        (-2.45, 1.05, 0.44, 1.0),
        (-2.05, 0.98, 0.30, 1.0),
        (-1.68, 0.86, 0.20, 0.9),
        (-1.32, 0.84, 0.22, -0.9),
        (-0.94, 0.98, 0.34, -1.0),
        (-0.56, 1.06, 0.48, -1.0),
        (-0.20, 0.94, 0.62, -1.0),
        (0.18, 0.78, 0.66, -1.0),
        (2.92, 0.76, 0.64, 1.0),
        (-2.68, 0.72, 0.34, 1.0),
        (-0.38, 0.74, 0.38, -1.0),
    ];
    for (idx, &(ang, len_f, droop_f, side_bias)) in fronds.iter().enumerate() {
        let jitter = ((idx as f32 * 1.7 + seed).sin()) * 0.08;
        let a = ang + jitter;
        let len = geo.s(frond_scale * len_f);
        let dir_x = a.cos();
        let dir_y = a.sin();
        let mid_pt = (p1.0 + dir_x * len * 0.54, p1.1 + dir_y * len * 0.54 - geo.s(frond_scale * 0.14));
        let end_pt = (p1.0 + dir_x * len, p1.1 + dir_y * len + geo.s(frond_scale * droop_f * 0.52));

        // Frond central spine (rachis).
        let fsteps = 14;
        let mut fprev = p1;
        for s in 1..=fsteps {
            let t = s as f32 / fsteps as f32;
            let fcur = quad_bezier(p1, mid_pt, end_pt, t);
            let r0 = geo.s(3.2 * (1.0 - 0.82 * ((s - 1) as f32 / fsteps as f32))).max(0.8);
            let r1 = geo.s(3.2 * (1.0 - 0.82 * t)).max(0.6);
            stamp_segment(mask, mw, mh, ox, oy, fprev, fcur, r0, r1);

            // Organic drooping palm leaflets hanging off the arch.
            if s >= 2 && s <= fsteps - 1 {
                let env = (t * std::f32::consts::PI).sin().powf(0.75);
                let leaf_len = geo.s(frond_scale * 0.30 * env);
                let tx = fcur.0 - fprev.0;
                let ty = fcur.1 - fprev.1;
                let tl = (tx * tx + ty * ty).sqrt().max(1e-4);
                let (ux, uy) = (tx / tl, ty / tl);
                // Leaflets droop downward with gentle wind sweep along the frond.
                let lx = ux * 0.42 + side_bias * 0.14;
                let ly = (uy * 0.25 + 0.92).max(0.55);
                let ll = (lx * lx + ly * ly).sqrt().max(1e-4);
                let tip = (fcur.0 + (lx / ll) * leaf_len, fcur.1 + (ly / ll) * leaf_len);
                let mid_leaf = ((fcur.0 + tip.0) * 0.5 + ux * leaf_len * 0.12, (fcur.1 + tip.1) * 0.5 - leaf_len * 0.08);
                let lr = geo.s(2.6 * env).max(0.9);
                stamp_segment(mask, mw, mh, ox, oy, fcur, mid_leaf, lr, lr * 0.65);
                stamp_segment(mask, mw, mh, ox, oy, mid_leaf, tip, lr * 0.65, 0.55);

                // Smaller upper-edge serrated leaflets for fuller tropical canopy.
                if s <= fsteps - 3 {
                    let up_len = leaf_len * 0.55;
                    let up_x = ux * 0.72 - uy * 0.42 * side_bias.signum();
                    let up_y = uy * 0.72 + ux * 0.42 * side_bias.signum();
                    let ul = (up_x * up_x + up_y * up_y).sqrt().max(1e-4);
                    let utip = (fcur.0 + (up_x / ul) * up_len, fcur.1 + (up_y / ul) * up_len);
                    stamp_segment(mask, mw, mh, ox, oy, fcur, utip, lr * 0.72, 0.5);
                }
            }
            fprev = fcur;
        }
    }
}

/// Renders two atmospheric layers of tropical palm tree silhouettes in the bottom-right.
fn draw_palm_silhouettes(c: &mut Canvas, geo: Geo) {
    let rx0 = geo.x(920.0).floor().max(0.0) as usize;
    let ry0 = geo.y(460.0).floor().max(0.0) as usize;
    let rx1 = (c.w as usize).min(geo.x(1920.0).ceil() as usize);
    let ry1 = (c.h as usize).min(geo.y(1080.0).ceil() as usize);
    if rx1 <= rx0 + 8 || ry1 <= ry0 + 8 {
        return;
    }
    let (mw, mh) = (rx1 - rx0, ry1 - ry0);
    let (ox, oy) = (rx0 as f32, ry0 as f32);

    // Layer 1: soft distant palms (faint atmospheric depth).
    let mut far_mask = vec![0u8; mw * mh];
    stamp_palm(&mut far_mask, mw, mh, ox, oy, geo, (1175.0, 1110.0), (1152.0, 965.0), (1125.0, 868.0), 13.0, 5.5, 130.0, 1.2);
    stamp_palm(&mut far_mask, mw, mh, ox, oy, geo, (1825.0, 1115.0), (1800.0, 930.0), (1765.0, 805.0), 14.0, 6.0, 150.0, 3.7);

    // Layer 2: foreground palms rising gently behind the bottom-right corner.
    let mut near_mask = vec![0u8; mw * mh];
    stamp_palm(&mut near_mask, mw, mh, ox, oy, geo, (1475.0, 1125.0), (1440.0, 885.0), (1385.0, 695.0), 21.0, 8.5, 225.0, 0.4);
    stamp_palm(&mut near_mask, mw, mh, ox, oy, geo, (1695.0, 1125.0), (1675.0, 935.0), (1642.0, 790.0), 17.0, 7.0, 180.0, 2.3);
    stamp_palm(&mut near_mask, mw, mh, ox, oy, geo, (1915.0, 1120.0), (1895.0, 965.0), (1870.0, 865.0), 15.0, 6.5, 165.0, 5.1);

    let (w, h) = (c.w, c.h);
    let px = c.px();
    for y in 0..mh {
        let py = (ry0 + y) as i32;
        let row = y * mw;
        for x in 0..mw {
            let far_a = f32::from(far_mask[row + x]) / 255.0 * 0.16;
            let near_a = f32::from(near_mask[row + x]) / 255.0 * 0.34;
            let a = near_a.max(far_a);
            if a > 0.002 {
                Canvas::put(px, w, h, (rx0 + x) as i32, py, PALM_DARK, a, false);
            }
        }
    }
}

/// The pad's outline (580 x 580 box), `;` between shapes: a start point, then three a curve.
const PAD_PATH: &str = "\
    506 152 490 141 501 135 484 122 468 110 399 88 387 98 376 108 362 110 362 110 362 110 290 110 290 110 290 110 290 110 290 110 290 110 \
    218 110 218 110 218 110 204 108 193 98 181 88 113 110 96 122 79 135 91 141 74 152 58 162 16 306 16 306 16 306 -40 465 59 485 59 485 83 469 \
    104 445 125 420 165 385 187 384 208 384 286 384 290 384 290 384 290 384 290 384 290 384 290 384 290 384 290 384 290 384 290 384 290 384 \
    290 384 290 384 294 384 372 384 393 384 415 385 455 420 476 445 497 469 521 485 521 485 620 465 564 306 564 306 564 306 522 162 506 152 ; \
    438 149 452 149 463 160 463 174 463 188 452 199 438 199 424 199 413 188 413 174 413 160 424 149 438 149 ; 400 187 414 187 425 198 425 212 \
    425 226 414 237 400 237 386 237 375 226 375 212 375 198 386 187 400 187 ; 332 196 341 196 348 203 348 212 348 221 341 228 332 228 323 228 \
    316 221 316 212 316 203 323 196 332 196 ; 93 211 93 184 115 162 142 162 169 162 191 184 191 211 191 238 169 260 142 260 115 260 93 238 \
    93 211 ; 256 318 256 319 255 321 253 321 253 321 231 321 231 321 231 321 231 343 231 343 231 345 229 346 228 346 228 346 204 346 204 346 \
    202 346 200 345 200 343 200 343 200 321 200 321 200 321 178 321 178 321 176 321 175 319 175 318 175 318 175 293 175 293 175 292 176 290 \
    178 290 178 290 200 290 200 290 200 290 200 268 200 268 200 266 202 265 204 265 204 265 228 265 228 265 229 265 231 266 231 268 231 268 \
    231 290 231 290 231 290 253 290 253 290 255 290 256 292 256 293 256 293 256 318 256 318 ; 249 228 240 228 233 221 233 212 233 203 240 196 \
    249 196 258 196 265 203 265 212 265 221 258 228 249 228 ; 290 178 274 178 260 165 260 148 260 132 274 118 290 118 306 118 320 132 320 148 \
    320 165 306 178 290 178 ; 365 350 338 350 316 328 316 301 316 273 338 251 365 251 392 251 414 274 414 301 414 328 392 350 365 350 ; 438 277 \
    424 277 413 266 413 252 413 238 424 227 438 227 452 227 463 238 463 252 463 266 452 277 438 277 ; 479 237 465 237 454 226 454 212 454 198 \
    465 187 479 187 493 187 504 198 504 212 504 226 493 237 479 237";

fn pad_lines() -> Vec<((f32, f32), (f32, f32))> {
    let mut out = Vec::new();
    for shape in PAD_PATH.split(';') {
        let n: Vec<f32> = shape.split_whitespace().filter_map(|w| w.parse().ok()).collect();
        let p: Vec<(f32, f32)> = n.chunks_exact(2).map(|c| (c[0], c[1])).collect();
        for c in (0..p.len().saturating_sub(3)).step_by(3) {
            let at = |j: usize| {
                let (u, v) = (j as f32 / 8.0, 1.0 - j as f32 / 8.0);
                let w = [v * v * v, 3.0 * v * v * u, 3.0 * v * u * u, u * u * u];
                (0..4).fold((0.0, 0.0), |q, i| (q.0 + w[i] * p[c + i].0, q.1 + w[i] * p[c + i].1))
            };
            out.extend((0..8).map(|j| (at(j), at(j + 1))));
        }
    }
    out
}

/// The pad outline centered inside the right Hurricane card, with the picked slot in coral-pink.
fn draw_pad(c: &mut Canvas, geo: Geo, k: &Keys) {
    let s = geo.s(0.68);
    let (cx, cy) = (geo.x(1222.0), geo.y(568.0));
    let p = |(x, y): (f32, f32)| (cx + (x - 290.0) * s, cy + (y - 291.0) * s);
    let t = (1.4 * s / 0.68).max(1.0);
    for (a, b) in pad_lines() {
        let ((x0, y0), (x1, y1)) = (p(a), p(b));
        let (dx, dy) = (x1 - x0, y1 - y0);
        let l = (dx * dx + dy * dy).max(1e-6);
        c.shape((x0.min(x1) - t, y0.min(y1) - t, x0.max(x1) + t, y0.max(y1) + t), WHITE, 0.85, true, move |px, py| {
            let h = (((px - x0) * dx + (py - y0) * dy) / l).clamp(0.0, 1.0);
            (px - x0 - dx * h).hypot(py - y0 - dy * h) - t / 2.0
        });
    }
    for (i, &(mark, _, xy, (a, b))) in SLOTS.iter().enumerate() {
        let on = k.at == Some(i);
        let (mx, my) = p(xy);
        if b == 0.0 {
            if on {
                c.disc(mx, my, a * s, PINK);
            }
        } else if on || boxed(mark) {
            let (hw, hh, r) = (a * s / 2.0, b * s / 2.0, if boxed(mark) { b * s / 2.0 } else { 3.0 * s });
            c.shape((mx - hw - t, my - hh - t, mx + hw + t, my + hh + t), if on { PINK } else { WHITE }, 1.0, true, move |px, py| {
                let (qx, qy) = ((px - mx).abs() - hw + r, (py - my).abs() - hh + r);
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                if on { d } else { d.abs() - t / 2.0 }
            });
        }
    }
}

/// Renders the visual Keys diagram, controller marks, action names, and live keycaps inside the right card.
fn paint_keys(c: &mut Canvas, geo: Geo, k: &Keys, head: Font, label: Font, line_t: f32) {
    let cx = geo.x(1222.0);
    let tw = c.width(&k.title, head);
    c.text(cx - tw / 2.0, geo.y(198.0), &k.title, head, WHITE);
    c.fade_rect_x(geo.x(600.0), geo.y(226.0), geo.x(1844.0), geo.y(226.0) + geo.s(1.6).max(1.0), PINK, PINK, 0.70, 0.0, false);
    draw_pad(c, geo, k);
    let small = (HEAD_FACE, geo.px(16.5), 700);
    let cap = |c: &mut Canvas, x: f32, y: f32, text: &str, active: bool| {
        let fit = (geo.s(92.0) / c.width(text, small).max(1.0)).min(1.0);
        let kf = (HEAD_FACE, geo.px(16.5 * fit), 700);
        let kw = c.width(text, kf);
        let (bw, bh) = ((kw + geo.s(14.0)).max(geo.s(30.0)), geo.s(26.0));
        let x0 = x - bw / 2.0;
        let y0 = y - bh / 2.0;
        c.rounded_rect(x0, y0, x0 + bw, y0 + bh, geo.s(4.5), if active { ROW_SEL_L } else { KEYCAP_BG }, 0.96, true);
        c.rounded_outline(x0, y0, x0 + bw, y0 + bh, geo.s(4.5), geo.s(1.5).max(1.0), PINK, if active { 1.0 } else { 0.65 });
        c.text(x0 + (bw - kw) / 2.0, y, text, kf, WHITE);
    };
    for col in 0..2 {
        let mut y = 276.0;
        for i in col * 9..col * 9 + 9 {
            let (act, key) = &k.slots[i];
            if act.is_empty() {
                continue;
            }
            let active = k.at == Some(i);
            let (mid, ink) = (geo.y(y), if active { PINK_LIGHT } else { BODY_TEXT });
            let mx = geo.x(if col == 0 { 885.0 } else { 1559.0 });
            cap(c, geo.x(if col == 0 { 958.0 } else { 1486.0 }), mid, key, active);
            let (mark, ring) = (SLOTS[i].0, !boxed(SLOTS[i].0));
            if ring {
                c.ring(mx, mid, geo.s(15.0), geo.s(1.5), if active { PINK } else { WHITE });
            } else {
                c.rounded_rect(
                    mx - geo.s(19.0),
                    mid - geo.s(12.5),
                    mx + geo.s(19.0),
                    mid + geo.s(12.5),
                    geo.s(4.0),
                    if active { PINK } else { WHITE },
                    1.0,
                    true,
                );
            }
            let nw = c.width(mark, small);
            c.text(mx - nw / 2.0, mid, mark, small, if ring { WHITE } else { BG_TL });
            let (x, room) = if col == 0 { (858.0, 276.0) } else { (1586.0, 276.0) };
            c.two_lines(geo.x(x), mid, geo.s(room), act, label, ink, col == 0);
            y += 69.0;
        }
    }
    let hint_y = geo.y(946.0);
    c.rect(geo.x(580.0), geo.y(922.0), geo.x(1864.0), geo.y(922.0) + line_t, WHITE, 0.09, false);
    let hint = if k.at.is_some() {
        "Arrows Pick Button   ·   Enter Rebind Key   ·   Space Reset Slot   ·   Esc Back to Contexts"
    } else {
        "Press Enter on a Context to pick and live-rebind any PC key (saves to controls.ini)"
    };
    let hf = (BODY_FACE, geo.px(16.0), 400);
    let hw = c.width(hint, hf);
    c.text(cx - hw / 2.0, hint_y, hint, hf, DIM);
}

/// A row's right-aligned Hurricane Studio control, centered vertically at `mid`.
#[allow(clippy::too_many_arguments)]
fn draw_control(
    c: &mut Canvas,
    geo: Geo,
    control: Control,
    value: &str,
    values: &[String],
    mid: f32,
    right_edge: f32,
    picked: bool,
    dim: bool,
    font: Font,
    label_end: f32,
    yes_no: (&str, &str),
) {
    let ink = if dim { DIM } else if picked { WHITE } else { BODY_TEXT };
    let arrow_ink = if dim { DIM } else if picked { PINK } else { LILAC };
    let chevron_h = geo.s(13.0);
    let one = geo.s(1.1).max(1.0);
    match control {
        Control::Radio(on) => {
            let x = geo.x(right_edge - 12.0);
            c.ring(x, mid, geo.s(10.5), geo.s(1.8), if picked { PINK_LIGHT } else { LILAC });
            if on {
                c.disc(x, mid, geo.s(6.2), PINK);
            }
        }
        Control::Switch(on) => {
            let wd = geo.s(46.0);
            let ht = geo.s(22.0);
            let sx = geo.x(right_edge) - wd;
            let sy = mid - ht / 2.0;
            if on {
                c.capsule(sx, sy, wd, ht, if dim { DIM } else { PINK });
            } else {
                c.capsule(sx, sy, wd, ht, SWITCH_OFF);
                c.rounded_outline(sx, sy, sx + wd, sy + ht, ht / 2.0, one, WHITE, if picked { 0.34 } else { 0.18 });
            }
            let r = ht / 2.0 - geo.s(2.6);
            let cx = if on { sx + wd - ht / 2.0 } else { sx + ht / 2.0 };
            c.disc(cx, mid, r, if dim { LILAC } else { WHITE });
            let word = capitalize_first(if on { yes_no.0 } else { yes_no.1 });
            let word_ink = if dim {
                DIM
            } else if on {
                if picked { WHITE } else { LIVE_MINT }
            } else if picked {
                LILAC
            } else {
                DIM
            };
            c.text_right(sx - geo.s(14.0), mid, &word, font, word_ink);
        }
        Control::Slider(frac) => {
            // Precision studio slider: pill track, coral-pink gradient fill, circular white thumb,
            // and crisp right-aligned tabular readout box.
            let val_right = geo.x(right_edge);
            let shown = c.fitted(value, font, geo.s(175.0));
            let val_w = c.width(&shown, font);
            let box_w = (val_w + geo.s(18.0)).max(geo.s(62.0));
            let box_h = geo.s(28.0);
            let bx_val0 = val_right - box_w;
            c.rounded_rect(
                bx_val0,
                mid - box_h / 2.0,
                val_right,
                mid + box_h / 2.0,
                geo.s(4.5),
                if picked { PILL_BG } else { RECESS_BG },
                0.92,
                true,
            );
            c.rounded_outline(
                bx_val0,
                mid - box_h / 2.0,
                val_right,
                mid + box_h / 2.0,
                geo.s(4.5),
                one,
                if picked { PINK } else { WHITE },
                if picked { 0.45 } else { 0.14 },
            );
            c.text(bx_val0 + (box_w - val_w) * 0.5, mid, &shown, font, ink);

            let bar_w = geo.s(186.0);
            let bar_h = geo.s(7.0).max(5.0);
            let bx1 = bx_val0 - geo.s(16.0);
            let bx0 = (bx1 - bar_w).max(label_end + geo.s(24.0));
            let by0 = mid - bar_h / 2.0;
            let by1 = mid + bar_h / 2.0;
            if bx1 - bx0 > geo.s(36.0) {
                let f = frac.clamp(0.0, 1.0);
                c.capsule_alpha(bx0, by0, bx1 - bx0, bar_h, TRACK_BG, 0.96, true);
                c.rounded_outline(bx0, by0, bx1, by1, bar_h / 2.0, one, WHITE, 0.16);
                let inner_span = (bx1 - bx0 - 2.0 * one).max(0.0);
                let fill_w = inner_span * f;
                if fill_w > 1.0 {
                    c.fade_rect_x(
                        bx0 + one,
                        by0 + one,
                        bx0 + one + fill_w,
                        by1 - one,
                        if dim { DIM } else { PINK },
                        if dim { LILAC } else { PINK_LIGHT },
                        1.0,
                        1.0,
                        true,
                    );
                }
                // Crisp circular white thumb knob with coral-pink outer halo.
                let thumb_x = (bx0 + one + fill_w).clamp(bx0 + bar_h * 0.5, bx1 - bar_h * 0.5);
                let r_outer = geo.s(if picked { 8.0 } else { 6.8 });
                let r_inner = geo.s(if picked { 5.4 } else { 4.6 });
                c.disc(thumb_x, mid, r_outer, if dim { DIM } else { PINK });
                c.disc(thumb_x, mid, r_inner, WHITE);
            }
        }
        Control::Choice => {
            // Crisp AAA multi-choice row: `Value   [1/5]   <  >` with refined typographic hierarchy.
            let multi = values.len() > 1;
            let rx = geo.x(right_edge - 6.0);
            let lx = geo.x(right_edge - 34.0);
            let mut end = if multi { geo.x(right_edge - 54.0) } else { geo.x(right_edge) };
            if multi {
                if let Some(i) = values.iter().position(|v| v == value) {
                    let count_font = (HEAD_FACE, geo.px(15.0), 600);
                    let count = format!("{}/{}", i + 1, values.len());
                    let cw = c.width(&count, count_font);
                    let badge_w = (cw + geo.s(12.0)).max(geo.s(36.0));
                    let badge_h = geo.s(22.0);
                    let bx0 = end - badge_w;
                    c.rounded_rect(
                        bx0,
                        mid - badge_h / 2.0,
                        end,
                        mid + badge_h / 2.0,
                        geo.s(4.0),
                        if picked { PILL_BG } else { RECESS_BG },
                        0.88,
                        true,
                    );
                    c.rounded_outline(
                        bx0,
                        mid - badge_h / 2.0,
                        end,
                        mid + badge_h / 2.0,
                        geo.s(4.0),
                        one,
                        if picked { PINK } else { WHITE },
                        if picked { 0.38 } else { 0.12 },
                    );
                    c.text(bx0 + (badge_w - cw) * 0.5, mid, &count, count_font, if picked { PINK_LIGHT } else { DIM });
                    end = bx0 - geo.s(14.0);
                }
            }
            let room = (end - label_end - geo.s(26.0)).max(geo.s(140.0));
            let shown = c.fitted(value, font, room);
            c.text_right(end, mid, &shown, font, ink);
            if multi {
                c.chevron(lx, mid, chevron_h, false, arrow_ink);
                c.chevron(rx, mid, chevron_h, true, arrow_ink);
            }
        }
    }
}

/// Sleek precision keycap + label prompt aligned to `right` inside the bottom footer bar.
#[allow(clippy::too_many_arguments)]
fn foot_button(c: &mut Canvas, geo: Geo, right: f32, mid: f32, word: &str, key: char, pad: bool, px: u32) -> f32 {
    let chip_h = geo.s(27.0) * geo.text.min(1.18);
    let gap = geo.s(10.0) * geo.text.min(1.18);
    let one = geo.s(1.2).max(1.0);
    let key_font = (HEAD_FACE, geo.px(15.5), 700);
    let keycap = |c: &mut Canvas, k: &str| {
        let kw = c.width(k, key_font);
        let key_w = (kw + geo.s(18.0)).max(chip_h + geo.s(4.0));
        let x0 = right - key_w;
        let y0 = mid - chip_h / 2.0;
        c.rounded_rect(x0, y0, right, y0 + chip_h, geo.s(5.0), KEYCAP_BG, 0.98, true);
        c.rounded_outline(x0, y0, right, y0 + chip_h, geo.s(5.0), one, WHITE, 0.42);
        c.text(x0 + (key_w - kw) / 2.0, mid, k, key_font, WHITE);
        key_w
    };
    let key_w = if key == 'T' {
        keycap(c, if pad { "LB / RB" } else { "Q / E" })
    } else if pad {
        let r = chip_h * 0.50;
        let cx = right - r;
        c.disc(cx, mid, r, KEYCAP_BG);
        c.ring(cx, mid, r, one, WHITE);
        let k = key.to_string();
        let kf = (HEAD_FACE, geo.px(16.5), 700);
        let kw = c.width(&k, kf);
        c.text(cx - kw / 2.0, mid, &k, kf, WHITE);
        2.0 * r
    } else {
        keycap(
            c,
            match key {
                'A' => "ENTER",
                'X' => "SPACE",
                'Y' => "F",
                _ => "ESC",
            },
        )
    };
    let font = (HEAD_FACE, px, 600);
    let ww = c.width(word, font);
    let x = right - key_w - gap - ww;
    c.text(x, mid, word, font, BODY_TEXT);
    x
}

/// Derives a crisp top-right inspector status badge `(label, ink, fill)` for the selected setting.
fn inspector_badge(v: &View) -> Option<(&'static str, Rgb, Rgb)> {
    let mut has_live = false;
    let mut has_restart = false;
    let mut has_lock = false;
    for (kind, text) in &v.notes {
        let low = text.to_ascii_lowercase();
        match kind {
            NoteKind::Live => has_live = true,
            NoteKind::Warn => {
                if low.contains("fixed by") || low.contains("environment") || low.contains("--console") {
                    has_lock = true;
                } else if low.contains("next start") || low.contains("restart") || low.contains("administrator") {
                    has_restart = true;
                }
            }
            NoteKind::Info => {}
        }
    }
    if has_lock {
        Some(("LOCKED", PINK, LOCK_BG))
    } else if has_restart {
        Some(("RESTART REQUIRED", AMBER, AMBER_BG))
    } else if has_live {
        Some(("LIVE", LIVE_MINT, LIVE_BG))
    } else if v.experimental {
        Some(("EXPERIMENTAL", LILAC, EXP_BG))
    } else {
        None
    }
}

/// The picture of `v` for an output `w` x `h` in the Hurricane Studio Obsidian-Plum look.
fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if w < 64 || h < 36 {
        return None;
    }
    let mut c = Canvas::new(w, h, v.chinese)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };

    // 1. Deep cinematic obsidian-plum scrim + Vice palm silhouettes, cached per (w, h, see)
    // so arrow-key / tab navigation reuses the pre-rendered static backdrop in a single memcpy
    // instead of rasterizing 5 procedural Bezier palm trees on every keypress.
    {
        static BACKDROP_CACHE: std::sync::Mutex<Option<(u32, u32, u8, Vec<u8>)>> = std::sync::Mutex::new(None);
        let mut cache = BACKDROP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cw, ch, csee, bytes)) = cache.as_ref()
            && *cw == w
            && *ch == h
            && *csee == v.see
            && bytes.len() == (w as usize) * (h as usize) * 4
        {
            c.px().copy_from_slice(bytes);
        } else {
            let alpha = (255.0 * (1.0 - f32::from(v.see) / 100.0)).round().clamp(165.0, 255.0) as u8;
            let (wu, hu) = (w as usize, h as usize);
            let row_bytes = wu * 4;
            let denom_x = (wu.saturating_sub(1)).max(1) as i32;
            let fh = (h.max(2) - 1) as f32;
            let px = c.px();
            let mut above: Option<(Rgb, Rgb)> = None;
            for y in 0..hu {
                let ty = y as f32 / fh;
                let ends = (mix_rgb(BG_TL, BG_BL, ty), mix_rgb(BG_TR, BG_BR, ty));
                if above == Some(ends) {
                    px.copy_within((y - 1) * row_bytes..y * row_bytes, y * row_bytes);
                    continue;
                }
                above = Some(ends);
                let (l, r) = ends;
                let mut cr = (i32::from(l.0) << 16) + 32768;
                let mut cg = (i32::from(l.1) << 16) + 32768;
                let mut cb = (i32::from(l.2) << 16) + 32768;
                let dr = ((i32::from(r.0) - i32::from(l.0)) << 16) / denom_x;
                let dg = ((i32::from(r.1) - i32::from(l.1)) << 16) / denom_x;
                let db = ((i32::from(r.2) - i32::from(l.2)) << 16) / denom_x;
                let row = &mut px[y * row_bytes..(y + 1) * row_bytes];
                for chunk in row.chunks_exact_mut(4) {
                    chunk[0] = (cb >> 16) as u8;
                    chunk[1] = (cg >> 16) as u8;
                    chunk[2] = (cr >> 16) as u8;
                    chunk[3] = alpha;
                    cr += dr;
                    cg += dg;
                    cb += db;
                }
            }
            // Subtle atmospheric Vice palm silhouettes in the bottom-right backdrop.
            draw_palm_silhouettes(&mut c, geo);
            *cache = Some((w, h, v.see, c.px().to_vec()));
        }
    }

    let line_t = geo.s(1.2).max(1.0);
    let content_l = 36.0f32;
    let content_r = 1884.0f32;
    let ts = v.text.max(1.0);

    let brand_font = (TITLE_FACE, geo.px(34.0), 700);
    let subtitle_font = (TITLE_FACE, geo.px(26.0), 400);
    let meta_font = (HEAD_FACE, geo.px(15.5), 700);
    let tab_font = (HEAD_FACE, geo.px(20.5), 600);
    let section_font = (HEAD_FACE, geo.px(16.5), 700);
    let label_font = (BODY_FACE, geo.px(20.5), 400);
    let label_bold = (BODY_FACE, geo.px(20.5), 600);
    let help_title_font = (HEAD_FACE, geo.px(29.0), 700);
    let help_font = (BODY_FACE, geo.px(20.0), 400);
    let help_strong = (BODY_FACE, geo.px(20.0), 600);
    let micro_font = (HEAD_FACE, geo.px(15.0), 700);

    // --------------------------------------------------- 2. Top Studio Header & Tab Bar
    let header_bot = geo.y(136.0);
    c.fill_rect_grad_y(0.0, 0.0, w as f32, header_bot, BAR_TOP, BAR_BOT, 0.96, true);
    // Signature 3px Hurricane coral-pink top edge bar.
    c.rect(0.0, 0.0, w as f32, geo.s(3.2).max(2.0), PINK, 1.0, true);
    c.rect(0.0, header_bot - line_t, w as f32, header_bot, WHITE, 0.14, true);

    let header_mid = geo.y(40.0);
    let bx = geo.x(content_l + 4.0);
    c.text(bx, header_mid, &v.brand, brand_font, WHITE);
    let bw = c.width(&v.brand, brand_font);
    let sep_x = bx + bw + geo.s(14.0);
    c.rect(sep_x, header_mid - geo.s(11.0), sep_x + geo.s(2.8).max(2.0), header_mid + geo.s(11.0), PINK, 0.96, true);
    c.text(sep_x + geo.s(14.0), header_mid + geo.s(1.0), &v.title, subtitle_font, LILAC);

    // Crisp right-aligned version & hardware mode badge pill.
    if !v.build_tag.is_empty() {
        let mw = c.width(&v.build_tag, meta_font);
        let dot_room = geo.s(16.0);
        let pill_pad = geo.s(13.0 * ts.min(1.18));
        let pill_h = geo.s(28.0 * ts.min(1.2));
        let px1 = geo.x(content_r);
        let px0 = px1 - mw - dot_room - pill_pad * 2.0;
        let py0 = header_mid - pill_h / 2.0;
        c.rounded_rect(px0, py0, px1, py0 + pill_h, geo.s(5.0), PILL_BG, 0.96, true);
        c.rounded_outline(px0, py0, px1, py0 + pill_h, geo.s(5.0), line_t, PINK, 0.36);
        c.disc(px0 + pill_pad + geo.s(3.5), header_mid, geo.s(3.6), PINK);
        c.text(px0 + pill_pad + dot_room, header_mid, &v.build_tag, meta_font, BODY_TEXT);
    }

    // Subtle divider between top title row and tab navigation strip.
    c.rect(geo.x(content_l), geo.y(72.0), geo.x(content_r), geo.y(72.0) + line_t, WHITE, 0.08, true);

    // Full-width Tab Strip (`x = 96..1824`) so all 10 tabs fit cleanly with zero cut-off!
    let tab_h = (36.0 * ts.min(1.18)).round();
    let (ty0, ty1) = (geo.y(84.0), geo.y(84.0 + tab_h));
    let tmid = (ty0 + ty1) / 2.0;
    let (key_l, key_r) = if v.pad { ("LB", "RB") } else { ("Q", "E") };
    let (room0, room1) = (geo.x(94.0), geo.x(1826.0));
    let (pad_x, gap, fade) = (geo.s(15.0), geo.s(6.0), geo.s(48.0));
    let widths: Vec<f32> = v.tabs.iter().map(|n| c.width(n, tab_font) + 2.0 * pad_x).collect();
    let mut starts = Vec::with_capacity(widths.len());
    let mut tx = 0.0;
    for wd in &widths {
        starts.push(tx);
        tx += wd + gap;
    }
    let row_len = (tx - gap).max(0.0);
    let room = room1 - room0;
    let shown_end = starts[v.tab] + widths[v.tab] + if v.tab + 1 < widths.len() { fade } else { 0.0 };
    let shift = (shown_end - room).max(0.0).min((row_len - room).max(0.0));

    let (sx0, sx1) = (0u32, w);
    let (sy0, sy1) = ((ty0.floor() as u32).saturating_sub(2), (ty1.ceil() as u32 + 3).min(h));
    let ground: Vec<[u8; 4]> = {
        let bits = c.px();
        (sy0..sy1)
            .flat_map(|y| (sx0..sx1).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = ((y * w + x) * 4) as usize;
                [bits[i], bits[i + 1], bits[i + 2], bits[i + 3]]
            })
            .collect()
    };

    for (i, name) in v.tabs.iter().enumerate() {
        let x0 = room0 + starts[i] - shift;
        let x1 = x0 + widths[i];
        if x1 <= room0 || x0 >= room1 {
            continue;
        }
        let active = i == v.tab;
        if active {
            c.rounded_rect(x0, ty0, x1, ty1, geo.s(4.5), TAB_ACTIVE, 0.98, true);
            c.rounded_outline(x0, ty0, x1, ty1, geo.s(4.5), line_t, PINK, 0.36);
            // Signature coral-pink bottom indicator line on the active tab.
            c.rect(x0 + geo.s(3.0), ty1 - geo.s(3.2).max(2.0), x1 - geo.s(3.0), ty1, PINK, 1.0, true);
        } else if i + 1 < v.tabs.len() && i + 1 != v.tab {
            // Delicate hairline separator between inactive tabs.
            let sep = x1 + gap * 0.5;
            c.rect(sep, tmid - geo.s(8.0), sep + line_t, tmid + geo.s(8.0), WHITE, 0.09, false);
        }
        let tw = c.width(name, tab_font);
        c.text(x0 + (widths[i] - tw) / 2.0, tmid, name, tab_font, if active { WHITE } else { LILAC });
    }

    let (hidden_l, hidden_r) = (shift > 0.5, row_len - shift > room + 0.5);
    if hidden_l || hidden_r {
        let out = c.px();
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let fx = x as f32 + 0.5;
                let back = if fx < room0 || fx > room1 {
                    1.0
                } else if hidden_r && fx > room1 - fade {
                    (fx - (room1 - fade)) / fade
                } else if hidden_l && fx < room0 + fade {
                    ((room0 + fade) - fx) / fade
                } else {
                    0.0
                };
                if back > 0.0 {
                    let g = ground[((y - sy0) * (sx1 - sx0) + (x - sx0)) as usize];
                    let (i, mix_k) = (((y * w + x) * 4) as usize, back.min(1.0));
                    for b in 0..3 {
                        out[i + b] = (f32::from(out[i + b]) * (1.0 - mix_k) + f32::from(g[b]) * mix_k).round() as u8;
                    }
                    out[i + 3] = g[3].max(out[i + 3]);
                }
            }
        }
    }

    // Precision [Q] / [E] (or [LB] / [RB]) tab keycaps.
    let right_key = (room0 + row_len.min(room) + geo.s(34.0)).min(geo.x(1862.0));
    let kf = (HEAD_FACE, geo.px(16.0), 700);
    for (kname, kx) in [(key_l, geo.x(58.0)), (key_r, right_key)] {
        let kw = c.width(kname, kf);
        let (bw, bh) = ((kw + geo.s(16.0 * ts.min(1.18))).max(geo.s(32.0 * ts.min(1.18))), geo.s(25.0 * ts.min(1.18)));
        let x0 = kx - bw / 2.0;
        let y0 = tmid - bh / 2.0;
        c.rounded_rect(x0, y0, x0 + bw, y0 + bh, geo.s(5.0), KEYCAP_BG, 0.98, true);
        c.rounded_outline(x0, y0, x0 + bw, y0 + bh, geo.s(5.0), line_t, WHITE, 0.40);
        c.text(kx - kw / 2.0, tmid, kname, kf, WHITE);
    }

    // --------------------------------------------------- 3. Left Settings Glass Card
    let narrow = v.keys.is_some();
    let (card_y0, card_y1) = (156.0f32, 974.0f32);
    let (lcard_x0, lcard_x1) = (content_l, if narrow { 540.0f32 } else { 1070.0f32 });
    c.fill_rect_grad_y(geo.x(lcard_x0), geo.y(card_y0), geo.x(lcard_x1), geo.y(card_y1), CARD_TOP, CARD_BOT, 0.93, true);
    c.outline(geo.x(lcard_x0), geo.y(card_y0), geo.x(lcard_x1), geo.y(card_y1), line_t, WHITE, 0.13);
    c.rect(geo.x(lcard_x0 + 1.0), geo.y(card_y0 + 1.0), geo.x(lcard_x1 - 1.0), geo.y(card_y0 + 2.5), WHITE, 0.05, false);

    let (top, bottom): (f32, f32) = (card_y0 + 16.0, card_y1 - 56.0);
    let row_h = (54.0 * ts.min(1.22)).round();
    let head_h = (38.0 * ts.min(1.20)).round();
    let mut ys: Vec<(f32, f32)> = Vec::with_capacity(v.lines.len());
    let mut y = top;
    for (i, l) in v.lines.iter().enumerate() {
        let h_line = match l {
            Line::Heading(_) => {
                if i > 0 {
                    y += 18.0;
                }
                head_h
            }
            Line::Row { .. } => row_h,
        };
        ys.push((y, y + h_line));
        y += h_line;
    }
    let content_end = y;
    let mut scroll: f32 = 0.0;
    if let Some(&(_, end)) = ys.get(v.picked) {
        let at = v.picked;
        let first = if at > 0 && matches!(v.lines[at - 1], Line::Heading(_)) { at - 1 } else { at };
        if end > bottom {
            scroll = end - bottom;
        }
        if ys[first].0 - scroll < top {
            scroll = ys[first].0 - top;
        }
    }
    scroll = scroll.clamp(0.0, (content_end - bottom).max(0.0));

    let (lx0, lx1): (f32, f32) = (lcard_x0 + 20.0, lcard_x1 - 28.0);
    let control_right = lx1 - 18.0;
    let yes_no = (t("menu.choice.on"), t("menu.choice.off"));
    let mut counter = (0usize, 0usize);

    for (i, (l, &(y0, y1))) in v.lines.iter().zip(&ys).enumerate() {
        if matches!(l, Line::Row { .. }) {
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid = geo.y((y0 + y1) / 2.0);
        match l {
            Line::Heading(title) => {
                let hy = geo.y(y0 + head_h * 0.56);
                let tx = geo.x(lx0 + 4.0);
                c.text(tx, hy, title, section_font, PINK);
                let tw = c.width(title, section_font);
                let rule_x0 = tx + tw + geo.s(14.0);
                let rule_x1 = geo.x(lx1 - 8.0);
                if rule_x1 > rule_x0 + geo.s(20.0) {
                    c.fade_rect_x(rule_x0, hy, rule_x1, hy + line_t, WHITE, WHITE, 0.14, 0.0, false);
                }
            }
            Line::Row { label, value, values, control, dim, pending } => {
                let picked = i == v.picked;
                let ink = if *dim { DIM } else if picked { WHITE } else { BODY_TEXT };
                if picked {
                    // Elevated dark-violet highlight row with coral-pink accent bar & rose rim.
                    c.fade_rect_x(
                        geo.x(lx0),
                        geo.y(y0 + 2.0),
                        geo.x(lx1),
                        geo.y(y1 - 2.0),
                        ROW_SEL_L,
                        ROW_SEL_R,
                        0.98,
                        0.94,
                        true,
                    );
                    c.outline(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx1), geo.y(y1 - 2.0), line_t, PINK, 0.52);
                    c.rect(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx0 + 4.0), geo.y(y1 - 2.0), PINK, 1.0, true);
                } else {
                    c.rect(geo.x(lx0 + 4.0), geo.y(y1) - line_t, geo.x(lx1 - 6.0), geo.y(y1), WHITE, 0.07, false);
                }
                if *pending {
                    c.disc(geo.x(lx0 + 12.0), mid, geo.s(3.4), AMBER);
                }
                let rfont = if picked { label_bold } else { label_font };
                let label_x = geo.x(lx0 + if *pending { 24.0 } else { 16.0 });
                let max_lw = if narrow { geo.s(360.0) } else { geo.s(460.0) };
                let label = c.fitted(label, rfont, max_lw);
                c.text(label_x, mid, &label, rfont, ink);
                let label_end = label_x + c.width(&label, rfont);
                draw_control(
                    &mut c,
                    geo,
                    *control,
                    value,
                    values,
                    mid,
                    control_right,
                    picked,
                    *dim,
                    rfont,
                    label_end,
                    yes_no,
                );
            }
        }
    }

    // Slim inset scrollbar along the right edge of the Left Card.
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        let (bx0, bx1) = (geo.x(lcard_x1 - 14.0), geo.x(lcard_x1 - 9.0));
        c.rect(bx0, geo.y(top + 6.0), bx1, geo.y(bottom - 6.0), WHITE, 0.08, false);
        let track_h = bottom - top - 12.0;
        let shown = ((bottom - top) / total).clamp(0.08, 1.0);
        let t0 = top + 6.0 + track_h * (scroll / total);
        let t1 = (t0 + track_h * shown).min(bottom - 6.0);
        c.rect(bx0, geo.y(t0), bx1, geo.y(t1), PINK, 0.65, true);
    }

    // Left Card bottom summary strip (counter + quiet navigation hint).
    let lfoot_y = card_y1 - 46.0;
    c.rect(geo.x(lcard_x0 + 16.0), geo.y(lfoot_y), geo.x(lcard_x1 - 16.0), geo.y(lfoot_y) + line_t, WHITE, 0.09, false);
    let lfoot_mid = geo.y(lfoot_y + 23.0);
    if counter.0 > 0 {
        let cf = (HEAD_FACE, geo.px(17.5), 700);
        let here = format!("{:02}", counter.0);
        let rest = format!("  /  {:02}", counter.1);
        c.text(geo.x(lx0 + 4.0), lfoot_mid, &here, cf, WHITE);
        let hw = c.width(&here, cf);
        c.text(geo.x(lx0 + 4.0) + hw, lfoot_mid, &rest, cf, DIM);
    }
    let hint = if narrow {
        "Enter Pick Slot   ·   Space Reset"
    } else if v.pad {
        "D-Pad Adjust   ·   A Choose From List"
    } else {
        "Left / Right Adjust   ·   Enter Choose From List"
    };
    let hint_font = (BODY_FACE, geo.px(15.5), 400);
    c.text_right(geo.x(lcard_x1 - 24.0), lfoot_mid, hint, hint_font, DIM);

    // --------------------------------------------------- 4. Right Inspector Glass Card (or Visual Keys Diagram)
    let (rcard_x0, rcard_x1) = (if narrow { 560.0f32 } else { 1094.0f32 }, content_r);
    c.fill_rect_grad_y(geo.x(rcard_x0), geo.y(card_y0), geo.x(rcard_x1), geo.y(card_y1), CARD_TOP, CARD_BOT, 0.93, true);
    c.outline(geo.x(rcard_x0), geo.y(card_y0), geo.x(rcard_x1), geo.y(card_y1), line_t, WHITE, 0.13);
    // Matching 3px Hurricane coral-pink top accent cap on the inspector card.
    c.rect(geo.x(rcard_x0), geo.y(card_y0), geo.x(rcard_x1), geo.y(card_y0) + geo.s(3.2).max(2.0), PINK, 0.98, true);

    if let Some(k) = &v.keys {
        paint_keys(&mut c, geo, k, help_title_font, label_font, line_t);
    } else {
    let (hx0, hx1): (f32, f32) = (rcard_x0 + 30.0, rcard_x1 - 30.0);
    let mut hy = card_y0 + 38.0;

    // Optional top-right status badge pill (LIVE / RESTART REQUIRED / LOCKED / EXPERIMENTAL).
    let mut title_room = geo.s(hx1 - hx0);
    if let Some((badge_txt, badge_ink, badge_bg)) = inspector_badge(v) {
        let bf = (HEAD_FACE, geo.px(14.0), 700);
        let bw = c.width(badge_txt, bf);
        let pad_b = geo.s(11.0);
        let pill_w = bw + pad_b * 2.0;
        let pill_h = geo.s(24.0);
        let bx1 = geo.x(hx1);
        let bx0 = bx1 - pill_w;
        let by0 = geo.y(hy) - pill_h / 2.0;
        c.rounded_rect(bx0, by0, bx1, by0 + pill_h, geo.s(4.5), badge_bg, 0.96, true);
        c.rounded_outline(bx0, by0, bx1, by0 + pill_h, geo.s(4.5), line_t, badge_ink, 0.55);
        c.text(bx0 + pad_b, geo.y(hy), badge_txt, bf, badge_ink);
        title_room = (bx0 - geo.x(hx0) - geo.s(16.0)).max(geo.s(140.0));
    }
    let fitted_title = c.fitted(&v.help_title, help_title_font, title_room);
    c.text(geo.x(hx0), geo.y(hy), &fitted_title, help_title_font, WHITE);
    hy += 26.0;
    // Fading coral-pink accent underline.
    c.fade_rect_x(geo.x(hx0), geo.y(hy), geo.x(hx1), geo.y(hy) + geo.s(1.6).max(1.0), PINK, PINK, 0.80, 0.0, false);
    hy += 28.0;

    // Description paragraph.
    let desc_step = (30.0 * ts).round();
    for l in c.wrap(&v.help_text, help_font, geo.s(hx1 - hx0)) {
        if hy > card_y1 - 200.0 {
            break;
        }
        c.text(geo.x(hx0), geo.y(hy), &l, help_font, BODY_TEXT);
        hy += desc_step;
    }

    // Pre-layout bottom advisory callout notes so OPTIONS and NOTES never overlap!
    let note_font = (BODY_FACE, geo.px(18.0), 400);
    let note_step = (25.0 * ts).round();
    let note_pad_x = 18.0f32;
    let note_inner_w = geo.s(hx1 - hx0 - note_pad_x * 2.0);
    let mut laid_notes: Vec<(NoteKind, Vec<String>, f32)> = Vec::new();
    let mut notes_total_h = 0.0f32;
    for (kind, text) in &v.notes {
        if text.trim().is_empty() {
            continue;
        }
        let lines = c.wrap(text, note_font, note_inner_w);
        if lines.is_empty() {
            continue;
        }
        let h_box = 18.0 + lines.len() as f32 * note_step;
        notes_total_h += h_box + 10.0;
        laid_notes.push((kind.clone(), lines, h_box));
    }
    let notes_area_top = (card_y1 - 22.0 - notes_total_h).max(hy + 20.0);

    // Framed inner OPTIONS recess card (with smart windowing for long lists).
    if v.options.len() > 1 && notes_area_top - hy > 110.0 {
        let opt_box_y0 = hy + 10.0;
        let base_row_h = (36.0 * ts.min(1.18)).round();
        let min_row_h = (27.0 * ts.min(1.10)).round();
        let avail_for_rows = (notes_area_top - 16.0 - (opt_box_y0 + 42.0)).max(min_row_h);
        // For short-to-medium option lists (e.g. `upscaler_mode` with 7 items including
        // Native & Ultra Quality), compact row height slightly when needed so every
        // option stays visible at once without cropping entries off the top.
        let opt_row_h = if v.options.len() <= 8 && (v.options.len() as f32) * base_row_h > avail_for_rows {
            (avail_for_rows / v.options.len() as f32).floor().clamp(min_row_h, base_row_h)
        } else {
            base_row_h
        };
        let max_vis = ((avail_for_rows / opt_row_h).floor() as usize).clamp(1, v.options.len());
        let focus = v
            .choosing
            .or_else(|| v.options.iter().position(|(_, cur)| *cur))
            .unwrap_or(0);
        let start = if v.options.len() <= max_vis {
            0
        } else {
            focus.saturating_sub(max_vis / 2).min(v.options.len() - max_vis)
        };
        let end = (start + max_vis).min(v.options.len());
        let opt_box_y1 = (opt_box_y0 + 40.0 + (end - start) as f32 * opt_row_h + 10.0).min(notes_area_top - 14.0);

        c.rounded_rect(geo.x(hx0), geo.y(opt_box_y0), geo.x(hx1), geo.y(opt_box_y1), geo.s(6.0), RECESS_BG, 0.90, true);
        c.rounded_outline(geo.x(hx0), geo.y(opt_box_y0), geo.x(hx1), geo.y(opt_box_y1), geo.s(6.0), line_t, WHITE, 0.10);

        let oh_y = geo.y(opt_box_y0 + 20.0);
        let opt_header = upper(&v.words.options, v.chinese);
        c.text(geo.x(hx0 + 16.0), oh_y, &opt_header, micro_font, LILAC);
        if v.options.len() > max_vis {
            let range_txt = format!("{}–{} of {}", start + 1, end, v.options.len());
            c.text_right(geo.x(hx1 - 16.0), oh_y, &range_txt, micro_font, DIM);
        }
        c.rect(geo.x(hx0 + 14.0), geo.y(opt_box_y0 + 34.0), geo.x(hx1 - 14.0), geo.y(opt_box_y0 + 34.0) + line_t, WHITE, 0.08, false);

        let mut oy = opt_box_y0 + 40.0;
        let active_tag_font = (HEAD_FACE, geo.px(13.0), 700);
        for (n, (o, current)) in v.options.iter().enumerate().take(end).skip(start) {
            let r0 = oy + 2.0;
            let r1 = oy + opt_row_h - 2.0;
            let omid = geo.y((r0 + r1) * 0.5);
            let is_chosen = v.choosing == Some(n);
            if is_chosen {
                c.rect(geo.x(hx0 + 10.0), geo.y(r0), geo.x(hx1 - 10.0), geo.y(r1), ROW_OPT_CHOOSE, 0.98, true);
                c.outline(geo.x(hx0 + 10.0), geo.y(r0), geo.x(hx1 - 10.0), geo.y(r1), line_t, PINK, 0.72);
                c.rect(geo.x(hx0 + 10.0), geo.y(r0), geo.x(hx0 + 13.5), geo.y(r1), PINK, 1.0, true);
            } else if *current {
                c.rect(geo.x(hx0 + 10.0), geo.y(r0), geo.x(hx1 - 10.0), geo.y(r1), ROW_OPT_ACTIVE, 0.92, true);
            }
            if *current {
                c.disc(geo.x(hx0 + 26.0), omid, geo.s(4.0), PINK);
            } else {
                c.ring(geo.x(hx0 + 26.0), omid, geo.s(3.4), geo.s(1.2), if is_chosen { WHITE } else { DIM });
            }
            let ofont = if *current || is_chosen { help_strong } else { help_font };
            let oink = if is_chosen || *current { WHITE } else { LILAC };
            let tag_room = if *current { geo.s(76.0) } else { geo.s(18.0) };
            let fitted = c.fitted(o, ofont, geo.s(hx1 - hx0 - 52.0) - tag_room);
            c.text(geo.x(hx0 + 42.0), omid, &fitted, ofont, oink);
            if *current {
                c.text_right(geo.x(hx1 - 22.0), omid, "ACTIVE", active_tag_font, PINK);
            }
            oy += opt_row_h;
        }
    }

    // Bottom framed Advisory / Status Callouts inside the Right Card.
    let mut ny = notes_area_top;
    for (kind, lines, h_box) in &laid_notes {
        if ny + h_box > card_y1 - 10.0 {
            break;
        }
        let (bar_col, text_col) = match kind {
            NoteKind::Live => (LIVE_MINT, LIVE_MINT),
            NoteKind::Warn => (AMBER, AMBER),
            NoteKind::Info => (LILAC, BODY_TEXT),
        };
        c.rect(geo.x(hx0), geo.y(ny), geo.x(hx1), geo.y(ny + h_box), CALLOUT_BG, 0.92, true);
        c.outline(geo.x(hx0), geo.y(ny), geo.x(hx1), geo.y(ny + h_box), line_t, WHITE, 0.08);
        c.rect(geo.x(hx0), geo.y(ny), geo.x(hx0 + 3.5), geo.y(ny + h_box), bar_col, 0.96, true);
        let mut ly = ny + 9.0 + note_step * 0.5;
        for l in lines {
            c.text(geo.x(hx0 + note_pad_x), geo.y(ly), l, note_font, text_col);
            ly += note_step;
        }
        ny += h_box + 10.0;
    }
    }

    // --------------------------------------------------- 5. Solid Bottom Action Footer Bar
    // Near-opaque obsidian bar (98% alpha) completely blocks any underlying bottom-right game prompts.
    let foot_top = geo.y(994.0);
    c.rect(0.0, foot_top, w as f32, h as f32, FOOT_BG, 0.98, true);
    c.rect(0.0, foot_top, w as f32, foot_top + line_t, WHITE, 0.14, true);

    let foot_mid = geo.y(1037.0);
    let foot_px = geo.px(19.5);
    let mut right = geo.x(content_r);
    for (word, key) in v.words.buttons.iter().rev() {
        right = foot_button(&mut c, geo, right, foot_mid, word, *key, v.pad, foot_px);
        right -= geo.s(26.0);
    }
    let foot_note_font = (BODY_FACE, geo.px(18.0), 400);
    let beside = (right - geo.x(content_l + 30.0)).max(geo.s(120.0));
    if let Some(note) = &v.foot_note {
        let fitted = c.fitted(note, foot_note_font, beside);
        c.disc(geo.x(content_l + 8.0), foot_mid, geo.s(4.2), AMBER);
        c.text(geo.x(content_l + 22.0), foot_mid, &fitted, foot_note_font, AMBER);
    } else {
        let idle = "Changes save automatically   ·   Press F10 to close";
        let fitted = c.fitted(idle, foot_note_font, beside);
        c.disc(geo.x(content_l + 8.0), foot_mid, geo.s(3.2), LIVE_MINT);
        c.text(geo.x(content_l + 22.0), foot_mid, &fitted, foot_note_font, DIM);
    }

    // --------------------------------------------------- 6. Reset Confirmation Modal
    if v.ask_reset {
        c.rect(0.0, 0.0, w as f32, h as f32, (0x0A, 0x04, 0x10), 0.82, true);
        let (mx0, my0, mx1, my1) = (560.0f32, 368.0f32, 1360.0f32, 692.0f32);
        c.rect(geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my1), MODAL_BG, 0.98, true);
        c.outline(geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my1), line_t, WHITE, 0.20);
        c.rect(geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my0 + 4.0), PINK, 1.0, true);

        let big = (HEAD_FACE, geo.px(36.0), 700);
        let mut yy = my0 + 54.0;
        for l in c.wrap(&v.words.reset_title, big, geo.s(mx1 - mx0 - 72.0)) {
            c.text(geo.x(mx0 + 36.0), geo.y(yy), &l, big, WHITE);
            yy += 42.0;
        }
        let div_y = yy + 6.0;
        c.fade_rect_x(geo.x(mx0 + 36.0), geo.y(div_y), geo.x(mx1 - 36.0), geo.y(div_y) + geo.s(1.6).max(1.0), PINK, PINK, 0.85, 0.0, false);

        let mut ty = div_y + 34.0;
        for l in c.wrap(&v.words.reset_text, help_font, geo.s(mx1 - mx0 - 72.0)) {
            c.text(geo.x(mx0 + 36.0), geo.y(ty), &l, help_font, BODY_TEXT);
            ty += 30.0;
        }

        let mf_top = my1 - 68.0;
        c.rect(geo.x(mx0 + 1.0), geo.y(mf_top), geo.x(mx1 - 1.0), geo.y(my1 - 1.0), MODAL_FOOT, 0.98, true);
        c.rect(geo.x(mx0 + 1.0), geo.y(mf_top), geo.x(mx1 - 1.0), geo.y(mf_top) + line_t, WHITE, 0.14, true);
        let mf_mid = geo.y((mf_top + my1) / 2.0);
        let mut mright = geo.x(mx1 - 32.0);
        mright = foot_button(&mut c, geo, mright, mf_mid, &v.words.no, 'B', v.pad, foot_px);
        mright -= geo.s(28.0);
        foot_button(&mut c, geo, mright, mf_mid, &v.words.yes, 'A', v.pad, foot_px);
    }

    // --------------------------------------------------- 7. Live Key-Rebind Capture Modal
    if let Some([title, what, cancel]) = &v.ask_key {
        c.rect(0.0, 0.0, w as f32, h as f32, (0x0A, 0x04, 0x10), 0.78, true);
        let (mx0, my0, mx1, my1) = (560.0f32, 360.0f32, 1360.0f32, 700.0f32);
        c.rect(geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my1), MODAL_BG, 0.98, true);
        c.outline(geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my1), line_t, WHITE, 0.22);
        c.rect(geo.x(mx0), geo.y(my0), geo.x(mx1), geo.y(my0 + 4.0), PINK, 1.0, true);
        c.text(geo.x(600.0), geo.y(420.0), title, (HEAD_FACE, geo.px(34.0), 700), WHITE);
        let button = (HEAD_FACE, geo.px(22.0), 700);
        let wide = c.width(cancel, button);
        let width = (wide + geo.s(36.0)).max(geo.s(190.0));
        let left = geo.x(1320.0) - width;
        c.rounded_rect(left, geo.y(396.0), geo.x(1320.0), geo.y(444.0), geo.s(5.0), KEYCAP_BG, 0.98, true);
        c.rounded_outline(left, geo.y(396.0), geo.x(1320.0), geo.y(444.0), geo.s(5.0), line_t, PINK, 0.65);
        c.text(left + (width - wide) / 2.0, geo.y(420.0), cancel, button, WHITE);
        c.fade_rect_x(geo.x(600.0), geo.y(460.0), geo.x(1320.0), geo.y(460.0) + geo.s(1.6).max(1.0), PINK, PINK, 0.75, 0.0, false);

        let (arrow, count) = what.split_once("   ").unwrap_or(("", what));
        let (huge, big) = ((BODY_FACE, geo.px(110.0), 700), (BODY_FACE, geo.px(54.0), 600));
        let (aw, gap) = (c.width(arrow, huge), if arrow.is_empty() { 0.0 } else { geo.s(36.0) });
        if arrow.is_empty() {
            let room = geo.s(700.0);
            let mut lines = c.wrap(&count.replace('/', "/ "), big, room);
            let font = if lines.len() > 2 { (BODY_FACE, geo.px(38.0), 600) } else { big };
            if lines.len() > 2 {
                lines = c.wrap(&count.replace('/', "/ "), font, room);
            }
            let step = font.1 as f32 * 1.15;
            let top = geo.y(575.0) - step * (lines.len().saturating_sub(1)) as f32 / 2.0;
            for (i, line) in lines.iter().enumerate() {
                let lw = c.width(line, font);
                c.text(geo.x(960.0) - lw / 2.0, top + step * i as f32, line, font, PINK_LIGHT);
            }
        } else {
            let x = geo.x(960.0) - (aw + gap + c.width(count, big)) / 2.0;
            c.text(x, geo.y(568.0), arrow, huge, PINK_LIGHT);
            c.text(x + aw + gap, geo.y(575.0), count, big, WHITE);
        }
    }

    Some((w, h, c.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untested_tabs() {
        assert_eq!(untested_tab("shadow_soft_shadows"), 1);
        assert_eq!(untested_tab("rt_local_shadows"), 1);
        assert_eq!(untested_tab("water_quality"), 3);
        assert_eq!(untested_tab("texture_distance_hd_models"), 2);
        assert_eq!(untested_tab("object_detail_distance"), 2);
        assert_eq!(untested_tab("lighting_quality"), 0);
    }

    #[test]
    fn the_upscaler_mode_size_is_the_one_the_upscaler_gets() {
        // #6572: a 1920x1080 output at native. The nearest 16-line multiple is
        // 1088, past the output; the upscaler is given 1072.
        assert_eq!(upscaler_size((1920, 1080), 1.0), (1920, 1072));
        assert_eq!(upscaler_size((1920, 1080), 0.5), (960, 544));
        assert_eq!(upscaler_size((1920, 1080), 2.0 / 3.0), (1280, 720));
        // Past the lighting's 4096 pixels a side the scale is held, as the
        // render size holds it.
        assert_eq!(upscaler_size((5120, 1440), 1.0), (4096, 1152));
        assert_eq!(upscaler_size((3840, 2160), 1.0), (3840, 2160));
    }

    #[test]
    fn the_display_tab_has_the_hdr_and_screen_effect_rows_and_each_is_an_option() {
        let display = LAYOUT.iter().find(|(tab, _)| *tab == "look.tab.display").expect("display tab");
        let section = |title: &str| display.1.iter().find(|(t, _)| *t == title).map(|(_, keys)| *keys);
        assert_eq!(section("look.section.hdr"), Some(&["hdr", "hdr_paper_white", "hdr_peak_nits"][..]));
        assert_eq!(section("look.section.effects"), Some(&["vignette", "film_grain", "lens_flares", "depth_of_field"][..]));
        for key in ["hdr", "hdr_paper_white", "hdr_peak_nits", "vignette", "film_grain", "lens_flares", "depth_of_field", "motion_blur"] {
            assert!(larp_game::settings::SETTINGS.iter().any(|s| s.key == key), "{key} is no option");
            assert!(
                LAYOUT.iter().flat_map(|(_, sections)| sections.iter()).any(|(_, keys)| keys.contains(&key)),
                "{key} has no row"
            );
        }
    }

    #[test]
    fn the_display_tab_has_the_weather_fix_row_and_it_is_an_option() {
        let display = LAYOUT.iter().find(|(tab, _)| *tab == "look.tab.display").expect("display tab");
        let section = display.1.iter().find(|(title, _)| *title == "look.section.weather").map(|(_, keys)| *keys);
        assert_eq!(section, Some(&["weather_fix"][..]));
        assert!(larp_game::settings::SETTINGS.iter().any(|s| s.key == "weather_fix"), "weather_fix is no option");
        // Its strings are in the catalog (every locale has every English key: `larp_core::i18n`).
        for key in ["look.section.weather", "setting.weather_fix.label", "setting.weather_fix.about"] {
            assert_ne!(larp_core::i18n::text(key), key, "{key} has no text");
        }
    }

    #[test]
    fn controls_tab_includes_keyboard_driving_toggle() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "look.tab.controls")
            .expect("controls tab");
        assert!(controls.1.iter().any(|(_, items)| items.contains(&"*keyboard_driving")));
        assert!(controls.1.iter().any(|(_, items)| items.contains(&"*smooth_steering")));
        assert!(controls.1.iter().any(|(_, items)| items.contains(&"*flight_mouse")));
    }

    #[test]
    fn enter_on_a_slot_with_several_controls_asks_for_each_in_turn() {
        let mut s = State {
            path: std::path::PathBuf::new(),
            file: super::super::file::File::parse(""),
            opts: vec![],
            menu: Default::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let tabs = tabs(&s);
        let tab = tabs.iter().position(|t| t.name == "look.tab.keys").unwrap();
        s.menu.look.tab = tab;
        s.menu.look.row = vec![0; tabs.len()];
        s.menu.look.row[tab] = rows(&tabs[tab]).iter().position(|i| *i == Item::Context(0)).unwrap();
        s.menu.look.keys_at = SLOTS.iter().position(|slot| slot.1 == "move");
        act_on(&mut s, CONFIRM);
        let asked = view(&mut s).ask_key.expect("the window");
        assert!(asked[1].ends_with("[1/4]"));
        assert!(paint(&view(&mut s), 1280, 720).is_some());
        let left: Vec<&str> = s.menu.rebind_next.iter().map(|&c| mouse::CONTROLS[c].key).collect();
        assert_eq!(left, ["move_left", "move_down", "move_right"]);
        menu::close(&mut s);
        assert!(s.menu.rebind_next.is_empty());
    }

    #[test]
    fn every_slot_key_is_a_control_and_paints() {
        let slots = (0..8).flat_map(|c| (0..18).map(move |i| (c, i))).filter(|&(c, i)| !matches!((c, i), (3 | 5, 4 | 13)));
        let keys = slots.flat_map(|(c, i)| slot_controls(c, i, true, true)).chain(["radio_wheel", "headlights"]);
        for key in keys {
            assert!(mouse::CONTROLS.iter().any(|m| m.key == key), "{key}");
        }
        assert_eq!(slot_controls(3, 11, true, false), ["move_up"]);
        assert_eq!(slot_controls(3, 11, false, false), ["shoot_key"]);
        assert_eq!(slot_controls(4, 8, false, true), ["flight_pitch_down", "flight_roll_left", "flight_pitch_up", "flight_roll_right"]);
        let slots = (0..18).map(|i| (action(0, 4, i).to_owned(), "K".to_owned())).collect();
        let v = View { keys: Some(Keys { title: "AIRCRAFT".into(), slots, at: Some(8) }), ..sample(false) };
        assert!(paint(&v, 1280, 720).is_some());
    }

    #[test]
    fn numeric_slider_fraction_maps_default_first_arrays_proportionally() {
        let sens = ["1", "0.25", "0.5", "0.75", "1.25", "1.5", "2", "3"];
        let f_default = numeric_slider_fraction(&sens, 0);
        assert!((f_default - (0.75 / 2.75)).abs() < 1e-3, "expected ~0.273 for 1.0 in [0.25..3.0], got {f_default}");
        assert!((numeric_slider_fraction(&sens, 1) - 0.0).abs() < 1e-4);
        assert!((numeric_slider_fraction(&sens, 7) - 1.0).abs() < 1e-4);

        let opacity = ["50%", "0%", "25%", "75%", "100%"];
        assert!((numeric_slider_fraction(&opacity, 0) - 0.5).abs() < 1e-4);

        let gain = ["+8 dB", "0 dB", "+4 dB", "+6 dB", "+10 dB", "+12 dB", "+14 dB"];
        assert!((numeric_slider_fraction(&gain, 0) - (8.0 / 14.0)).abs() < 1e-3);
    }

    fn sample(ask_reset: bool) -> View {
        let choice = |label: &str, value: &str, values: &[&str], pending: bool| Line::Row {
            label: label.into(),
            value: value.into(),
            values: values.iter().map(|s| (*s).into()).collect(),
            control: Control::Choice,
            dim: false,
            pending,
        };
        let sw = |label: &str, on: bool, pending: bool| Line::Row {
            label: label.into(),
            value: if on { "On" } else { "Off" }.into(),
            values: vec!["Off".into(), "On".into()],
            control: Control::Switch(on),
            dim: false,
            pending,
        };
        let slider = |label: &str, value: &str, frac: f32| Line::Row {
            label: label.into(),
            value: value.into(),
            values: vec!["0".into(), value.into(), "100".into()],
            control: Control::Slider(frac),
            dim: false,
            pending: false,
        };
        View {
            chinese: false,
            brand: "HURRICANE".into(),
            title: "SETTINGS".into(),
            build_tag: "HURRICANE-V72  ·  XBOX SERIES X".into(),
            tabs: vec![
                "DISPLAY".into(),
                "CONTROLS".into(),
                "HUD & STATS".into(),
                "MEMORY".into(),
                "UPSCALING".into(),
                "FRAMES".into(),
                "QUALITY".into(),
                "SHADOWS".into(),
                "TEXTURES".into(),
                "WATER & VOLUMETRICS".into(),
            ],
            tab: 4,
            lines: vec![
                Line::Heading("UPSCALER & FOV".into()),
                choice("Upscaler", "DLSS", &["Auto (Recommended)", "Off", "DLSS", "FSR"], false),
                slider("Upscaler sharpening", "0.35", 0.35),
                slider("Third-person FOV (on foot)", "75°", 0.72),
                slider("First-person FOV (vehicle)", "82°", 0.80),
                choice(
                    "Upscaler mode",
                    "Quality · 1712 × 960",
                    &["Auto (Recommended)", "Performance", "Balanced", "Quality · 1712 × 960", "Native"],
                    false,
                ),
                Line::Heading("DETAIL & WEATHER".into()),
                sw("Weather fix", true, false),
                sw("Film grain", false, false),
                choice("Texture detail", "Full", &["Auto", "Full", "1 level down", "2 levels down"], true),
            ],
            picked: 2,
            help_title: "UPSCALER SHARPENING".into(),
            help_text: "Adjusts post-upscale sharpness applied after DLSS or FSR reconstruction. Higher values bring out fine road, palm, and architecture detail without extra GPU cost.".into(),
            options: vec![
                ("Auto (Recommended): Off".into(), false),
                ("0.20".into(), false),
                ("0.35".into(), true),
                ("0.50".into(), false),
            ],
            choosing: None,
            keys: None,
            notes: vec![
                (NoteKind::Live, "Takes effect at once.".into()),
                (NoteKind::Info, "Output: 2560 × 1440 · DLSS Quality (1712 × 960).".into()),
            ],
            foot_note: Some("Some changes apply when the game restarts.".into()),
            pad: false,
            ask_reset,
            ask_key: None,
            see: 18,
            text: 1.0,
            experimental: false,
            words: Words {
                options: "Options".into(),
                buttons: [
                    ("RESET ALL", 'Y'),
                    ("RESET TO DEFAULT", 'X'),
                    ("SWITCH TAB", 'T'),
                    ("SELECT", 'A'),
                    ("BACK", 'B'),
                ]
                .map(|(w, k)| (w.to_owned(), k)),
                reset_title: "RESET SETTINGS TO DEFAULT?".into(),
                reset_text: "All settings in the current tab will be restored to their default values.".into(),
                yes: "YES".into(),
                no: "NO".into(),
            },
        }
    }

    fn sample_controls() -> View {
        let mut v = sample(false);
        let sens = ["1", "0.25", "0.5", "0.75", "1.25", "1.5", "2", "3"];
        v.tab = 1;
        v.lines = vec![
            Line::Heading("MOUSE".into()),
            Line::Row {
                label: "Mouse sensitivity".into(),
                value: "1".into(),
                values: sens.iter().map(|s| (*s).into()).collect(),
                control: Control::Slider(numeric_slider_fraction(&sens, 0)),
                dim: false,
                pending: false,
            },
            Line::Row {
                label: "Invert mouse Y axis".into(),
                value: "Off".into(),
                values: vec!["Off".into(), "On".into()],
                control: Control::Switch(false),
                dim: false,
                pending: false,
            },
            Line::Row {
                label: "Invert mouse wheel".into(),
                value: "Off".into(),
                values: vec!["Off".into(), "On".into()],
                control: Control::Switch(false),
                dim: false,
                pending: false,
            },
            Line::Heading("CAMERA".into()),
            Line::Row {
                label: "First-person view".into(),
                value: "Auto (off)".into(),
                values: vec!["Auto (off)".into(), "Off".into(), "On".into()],
                control: Control::Choice,
                dim: false,
                pending: false,
            },
            Line::Row {
                label: "Auto-center the camera when driving".into(),
                value: "Auto".into(),
                values: vec!["On".into(), "Auto".into(), "Off".into()],
                control: Control::Choice,
                dim: false,
                pending: false,
            },
            Line::Heading("VEHICLE".into()),
            Line::Row {
                label: "Keyboard driving".into(),
                value: "On".into(),
                values: vec!["Off".into(), "On".into()],
                control: Control::Switch(true),
                dim: false,
                pending: false,
            },
        ];
        v.picked = 1;
        v.help_title = "MOUSE SENSITIVITY".into();
        v.help_text = "Adjusts camera turn speed for mouse movement (1.0 is default).".into();
        v.options = sens.iter().enumerate().map(|(i, s)| ((*s).to_owned(), i == 0)).collect();
        v.notes = vec![(NoteKind::Warn, "Takes effect at the next start.".into())];
        v.foot_note = None;
        v
    }

    fn sample_water() -> View {
        let mut v = sample(false);
        let levels = |d: &str| vec![format!("Game ({d})"), "low".into(), "medium".into(), "high".into(), "ultra".into()];
        v.tab = 9;
        v.experimental = true;
        v.lines = vec![
            Line::Heading("EXPERIMENTAL ENGINE SETTINGS".into()),
            Line::Row { label: "Volumetrics quality".into(), value: "Game (4)".into(), values: levels("4"), control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water quality".into(), value: "Game (4)".into(), values: levels("4"), control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Volumetric lighting quality".into(), value: "Game (low)".into(), values: levels("low"), control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Volumetric full resolution".into(), value: "Game (off)".into(), values: vec!["Game (off)".into(), "off".into(), "on".into()], control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water lighting quality".into(), value: "Game (high)".into(), values: levels("high"), control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water reflection width".into(), value: "Game (512)".into(), values: vec!["Game (512)".into(), "256".into(), "512".into(), "1024".into(), "2048".into()], control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water reflection height".into(), value: "Game (256)".into(), values: vec!["Game (256)".into(), "128".into(), "256".into(), "512".into(), "1024".into()], control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water screen-space reflection".into(), value: "Game (on)".into(), values: vec!["Game (on)".into(), "off".into(), "on".into()], control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water simulation quality".into(), value: "Game (medium)".into(), values: levels("medium"), control: Control::Choice, dim: false, pending: false },
            Line::Row { label: "Water wave simulation".into(), value: "Game (medium)".into(), values: levels("medium"), control: Control::Choice, dim: false, pending: false },
        ];
        v.picked = 1;
        v.help_title = "VOLUMETRICS QUALITY".into();
        v.help_text = "Quality of volumetric effects (fog, light shafts).".into();
        v.options = vec![
            ("Game Default: 4".into(), true),
            ("low".into(), false),
            ("medium".into(), false),
            ("high".into(), false),
            ("ultra".into(), false),
        ];
        v.notes = vec![
            (NoteKind::Live, "Takes effect at once.".into()),
            (NoteKind::Info, "Game Default uses the original console preset.".into()),
            (NoteKind::Info, "Experimental: read directly by the game engine. Visual impact and stability may vary.".into()),
        ];
        v.foot_note = None;
        v
    }

    #[test]
    fn paints_keyboard_and_pad_at_fractional_1440p_and_ultrawide_resolutions() {
        for pad in [false, true] {
            for (w, h) in [(1280, 720), (2560, 1440), (3440, 1440), (3840, 2160)] {
                let mut v = sample(false);
                v.pad = pad;
                let (pw, ph, px) = paint(&v, w, h).expect("painted");
                assert_eq!((pw, ph), (w, h));
                assert_eq!(px.len(), (w * h) as usize);
            }
        }
    }

    #[test]
    fn paints() {
        for ask in [false, true] {
            let (w, h, px) = paint(&sample(ask), 1280, 720).expect("painted");
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] == 255));
        }
        // The background scrim is see-through (see = 18 -> alpha ~ 209).
        let (_, _, px) = paint(&sample(false), 1280, 720).unwrap();
        assert!(px.iter().any(|p| p[3] > 180 && p[3] < 230));

        if let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(dir);
            let previews = [
                ("f10_studio_upscaling_1080p.ppm", sample(false)),
                ("f10_studio_controls_1080p.ppm", sample_controls()),
                ("f10_studio_water_1080p.ppm", sample_water()),
                ("f10_studio_reset_1080p.ppm", sample(true)),
            ];
            for (name, view) in previews {
                let (w, h, px) = paint(&view, 1920, 1080).unwrap();
                let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
                for (idx, p) in px.iter().enumerate() {
                    // Composite over a vibrant Vice sunset scene backdrop to verify card contrast.
                    let y = (idx as u32 / w) as f32 / h as f32;
                    let x = (idx as u32 % w) as f32 / w as f32;
                    let bg = [
                        (180.0 * (1.0 - y) + 42.0 * x) as u8,
                        (92.0 * (1.0 - y) + 52.0) as u8,
                        (130.0 * (1.0 - y) + 78.0) as u8,
                    ];
                    let a = u32::from(p[3]);
                    let mix = |b: u8, f: u8| ((u32::from(f) * a + u32::from(b) * (255 - a)) / 255) as u8;
                    ppm.extend_from_slice(&[mix(bg[0], p[0]), mix(bg[1], p[1]), mix(bg[2], p[2])]);
                }
                std::fs::write(dir.join(name), ppm).expect("write f10 preview");
            }
        }
    }

    #[test]
    fn amd_and_intel_f10_menus_hide_all_nvidia_options_and_expose_antilag2_on_amd() {
        use larp_gpu::HostVendor;

        let all_opts: Vec<crate::settings::Opt> = larp_game::settings::SETTINGS
            .iter()
            .map(|def| crate::settings::Opt {
                def,
                title: None,
                wanted: None,
                running: None,
                queued: None,
                env: None,
            })
            .collect();
        let mut state = State {
            path: std::path::PathBuf::new(),
            file: crate::settings::file::File::parse(""),
            opts: all_opts,
            menu: menu::Menu::default(),
            manager: None,
            live: true,
            applied: false,
        };

        let collect_keys = |vendor: HostVendor| -> Vec<String> {
            tabs_for_vendor(&state, vendor)
                .into_iter()
                .flat_map(|t| t.sections)
                .flat_map(|s| s.items)
                .map(|item| match item {
                    Item::Heap => "*heap".to_owned(),
                    Item::Start(i) => format!("+{}", crate::settings::extra::STARTS[i].key),
                    Item::Opt(o) => state.opts[o].def.key.to_owned(),
                    other => format!("{other:?}"),
                })
                .collect()
        };

        let amd_keys = collect_keys(HostVendor::Amd);
        for forbidden in ["*heap", "nvapi_cvv", "+fg_backend", "+mfg_unlocker", "ray_reconstruction"] {
            assert!(!amd_keys.iter().any(|k| k == forbidden), "AMD F10 leaked {forbidden}");
        }
        assert!(amd_keys.iter().any(|k| k == "reflex"), "AMD F10 should show AMD Anti-Lag 2 row");

        let intel_keys = collect_keys(HostVendor::Intel);
        for forbidden in ["*heap", "nvapi_cvv", "+fg_backend", "+mfg_unlocker", "ray_reconstruction", "reflex"] {
            assert!(!intel_keys.iter().any(|k| k == forbidden), "Intel F10 leaked {forbidden}");
        }

        let nv_keys = collect_keys(HostVendor::Nvidia);
        for expected in ["*heap", "nvapi_cvv", "+fg_backend", "+mfg_unlocker", "ray_reconstruction", "reflex"] {
            assert!(nv_keys.iter().any(|k| k == expected), "NVIDIA F10 missing {expected}");
        }

        // Verify AMD label, description, and filtered choices (no DLSS, no Boost).
        let reflex_def = larp_game::settings::SETTINGS.iter().find(|d| d.key == "reflex").unwrap();
        assert_eq!(menu::setting_label_for_vendor(HostVendor::Amd, reflex_def), "AMD Anti-Lag 2");
        let amd_about = menu::setting_about_for_vendor(HostVendor::Amd, reflex_def);
        assert!(amd_about.contains("Anti-Lag 2"), "{amd_about}");
        assert!(!amd_about.to_ascii_lowercase().contains("nvidia"), "{amd_about}");
        let amd_reflex_picks = menu::visible_picks_for_vendor(HostVendor::Amd, reflex_def);
        assert_eq!(amd_reflex_picks.len(), 3); // Default, Off, On (no Boost)
        assert!(!amd_reflex_picks.iter().flatten().any(|&i| reflex_def.choices[i].text == "boost"));

        let upscaler_def = larp_game::settings::SETTINGS.iter().find(|d| d.key == "upscaler").unwrap();
        let amd_up_picks = menu::visible_picks_for_vendor(HostVendor::Amd, upscaler_def);
        assert!(!amd_up_picks.iter().flatten().any(|&i| upscaler_def.choices[i].text == "dlss"));
        assert!(!amd_up_picks.iter().flatten().any(|&i| upscaler_def.choices[i].text == "dittosr"));

        let fg_def = larp_game::settings::SETTINGS.iter().find(|d| d.key == "frame_generator").unwrap();
        let amd_fg_picks = menu::visible_picks_for_vendor(HostVendor::Amd, fg_def);
        assert!(!amd_fg_picks.iter().flatten().any(|&i| fg_def.choices[i].text == "dlss"));
        assert!(!amd_fg_picks.iter().flatten().any(|&i| fg_def.choices[i].text == "dittosr"));

        // Verify AMD F10 exposes Ultra Quality & Native AA for FSR and computes 1920x1072 (not 1920x1088).
        let mode_def = larp_game::settings::SETTINGS.iter().find(|d| d.key == "upscaler_mode").unwrap();
        let amd_mode_picks = menu::visible_picks_for_vendor(HostVendor::Amd, mode_def);
        assert!(amd_mode_picks.iter().flatten().any(|&i| mode_def.choices[i].text == "ultra quality"));
        assert!(amd_mode_picks.iter().flatten().any(|&i| mode_def.choices[i].text == "native"));
        let res_opt = state.opts.iter_mut().find(|o| o.def.key == "resolution").unwrap();
        res_opt.wanted = res_opt.def.choices.iter().position(|c| c.text == "1920x1080");
        let mode_opt = state.opts.iter().find(|o| o.def.key == "upscaler_mode").unwrap();
        let native_i = mode_def.choices.iter().position(|c| c.text == "native").unwrap();
        let uq_i = mode_def.choices.iter().position(|c| c.text == "ultra quality").unwrap();
        assert_eq!(with_size(&state, mode_opt, Some(native_i), "native".into()), "native · 1920 × 1072");
        assert_eq!(with_size(&state, mode_opt, Some(uq_i), "ultra quality".into()), "ultra quality · 1472 × 832");

        // Verify F10 Resolution picker hides resolutions larger than the user's monitor (no 4K on 1080p/1440p).
        let res_def = larp_game::settings::SETTINGS.iter().find(|d| d.key == "resolution").unwrap();
        let picks_1080 = menu::visible_picks_for_host(HostVendor::Nvidia, Some((1920, 1080)), res_def);
        assert!(!picks_1080.iter().flatten().any(|&i| res_def.choices[i].text == "3840x2160"));
        assert!(!picks_1080.iter().flatten().any(|&i| res_def.choices[i].text == "2560x1440"));
        assert!(picks_1080.iter().flatten().any(|&i| res_def.choices[i].text == "1920x1080"));
        let picks_1440 = menu::visible_picks_for_host(HostVendor::Amd, Some((2560, 1440)), res_def);
        assert!(!picks_1440.iter().flatten().any(|&i| res_def.choices[i].text == "3840x2160"));
        assert!(picks_1440.iter().flatten().any(|&i| res_def.choices[i].text == "2560x1440"));
        let picks_4k = menu::visible_picks_for_host(HostVendor::Nvidia, Some((3840, 2160)), res_def);
        assert!(picks_4k.iter().flatten().any(|&i| res_def.choices[i].text == "3840x2160"));
    }

    #[test]
    fn to_rgba_handles_aligned_and_unaligned_slices_and_zero_alpha() {
        // BGRA pixels: (B=10, G=20, R=30, A=0 -> 255) and (B=40, G=50, R=60, A=180 -> 180).
        let raw = [0u8, 10, 20, 30, 0, 40, 50, 60, 180];
        let expected = vec![[30, 20, 10, 255], [60, 50, 40, 180]];
        assert_eq!(to_rgba(&raw[1..]), expected);
        let aligned = [10u8, 20, 30, 0, 40, 50, 60, 180];
        assert_eq!(to_rgba(&aligned), expected);
    }
}

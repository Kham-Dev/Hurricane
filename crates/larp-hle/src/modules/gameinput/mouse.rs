//! Bridge exposing Hurricane's painted F10 Controls / Key Bindings / Share UI API
//! cleanly over the active `mnk` + `truekeys` + `vehicle` input backend.
//!
//! Every binding edit from `settings::look`, `settings::keybinds`, `settings::extra`,
//! and `settings::share` translates directly to `mnk`'s `bindings.ini` so changes take
//! effect live in-game without duplicating input pipelines.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

pub(crate) use crate::vehicle::AutoCenterMode;

use super::{mnk, truekeys};

pub(crate) const VK_WHEEL_UP: u8 = 0x88;
pub(crate) const VK_WHEEL_DOWN: u8 = 0x89;
pub(crate) const MIN_SENS: f32 = 0.05;
pub(crate) const MAX_SENS: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlsMode {
    Auto,
    Mnk,
    Pad,
    Native,
}

pub fn controls_mode() -> ControlsMode {
    if truekeys::native_controls() {
        return ControlsMode::Native;
    }
    let v = std::env::var("LARP_CONTROLS")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match v.as_str() {
        "mnk" | "mouse" | "kb" | "kbm" => ControlsMode::Mnk,
        "pad" | "gamepad" | "controller" => ControlsMode::Pad,
        "native" | "truekeys" => ControlsMode::Native,
        _ => ControlsMode::Auto,
    }
}

pub fn native_controls() -> bool {
    truekeys::native_controls()
}

pub(crate) fn truekeys_detected() -> Option<&'static str> {
    truekeys::truekeys_detected()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum BindSlot {
    #[default]
    Primary,
    Secondary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BindScope {
    Global,
    Driving,
    Flying,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Profile {
    #[default]
    Modern,
    Classic,
    Custom,
}

impl Profile {
    pub(crate) const ALL: [Profile; 3] = [Profile::Classic, Profile::Modern, Profile::Custom];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Profile::Modern => "modern",
            Profile::Classic => "classic",
            Profile::Custom => "custom",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Profile::Modern => "Modern",
            Profile::Classic => "Classic",
            Profile::Custom => "Custom",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "modern" => Some(Profile::Modern),
            "classic" => Some(Profile::Classic),
            "custom" => Some(Profile::Custom),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PadLayout {
    #[default]
    Default,
    Classic,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ControlMeta {
    pub(crate) key: &'static str,
    pub(crate) aliases: &'static [&'static str],
    pub(crate) label: &'static str,
    pub(crate) about: &'static str,
    pub(crate) default_text: &'static str,
}

pub(crate) const CONTROLS: &[ControlMeta] = &[
    ControlMeta { key: "move_up", aliases: &["MoveUp"], label: "Move forward / Gas", about: "Move forward on foot, accelerate in vehicles.", default_text: "W" },
    ControlMeta { key: "move_down", aliases: &["MoveDown"], label: "Move backward / Brake", about: "Move backward on foot, brake/reverse in vehicles.", default_text: "S" },
    ControlMeta { key: "move_left", aliases: &["MoveLeft"], label: "Move left / Steer left", about: "Strafe left on foot, steer left in vehicles.", default_text: "A" },
    ControlMeta { key: "move_right", aliases: &["MoveRight"], label: "Move right / Steer right", about: "Strafe right on foot, steer right in vehicles.", default_text: "D" },
    ControlMeta { key: "sprint", aliases: &["A"], label: "Sprint / Confirm (A)", about: "Xbox A button: sprint/run, swim faster, confirm in menus.", default_text: "Shift, Enter" },
    ControlMeta { key: "jump", aliases: &["X"], label: "Jump / Melee (X)", about: "Xbox X button: jump, climb, melee.", default_text: "Space, X" },
    ControlMeta { key: "reload", aliases: &["B"], label: "Reload / Cancel (B)", about: "Xbox B button: reload, cancel/back.", default_text: "R, Backspace" },
    ControlMeta { key: "enter_vehicle", aliases: &["Y"], label: "Enter / Exit Vehicle (Y)", about: "Xbox Y button: enter or exit vehicle.", default_text: "F" },
    ControlMeta { key: "interact", aliases: &["DpadRight"], label: "Interact / D-Pad Right", about: "Context interact / D-Pad Right.", default_text: "E, Right" },
    ControlMeta { key: "weapon_wheel", aliases: &["LB"], label: "Weapon Wheel (LB)", about: "Xbox Left Bumper.", default_text: "Tab" },
    ControlMeta { key: "cover", aliases: &["RB"], label: "Cover / Car Fire (RB)", about: "Xbox Right Bumper.", default_text: "Q, Mouse5" },
    ControlMeta { key: "crouch", aliases: &["LS"], label: "Crouch / Gear (LS)", about: "Crouch on foot, landing gear in aircraft.", default_text: "Ctrl" },
    ControlMeta { key: "look_behind", aliases: &["RS"], label: "Look Behind (RS)", about: "Xbox Right Stick click.", default_text: "C, Mouse3" },
    ControlMeta { key: "focus", aliases: &["Focus"], label: "Focus / Special", about: "1-button LS+RS press.", default_text: "CapsLock, Mouse4" },
    ControlMeta { key: "menu", aliases: &["Menu"], label: "Pause / Menu", about: "Open pause menu.", default_text: "Esc" },
    ControlMeta { key: "view", aliases: &["View"], label: "Map / View", about: "Open map / View button.", default_text: "V" },
    ControlMeta { key: "dpad_up", aliases: &["DpadUp"], label: "D-Pad Up (Phone)", about: "D-Pad Up / Cellphone.", default_text: "Up" },
    ControlMeta { key: "dpad_down", aliases: &["DpadDown"], label: "D-Pad Down", about: "Hold for quick navigation.", default_text: "Down" },
    ControlMeta { key: "dpad_left", aliases: &["DpadLeft"], label: "D-Pad Left", about: "D-Pad Left / Vehicle menu.", default_text: "Left" },
    ControlMeta { key: "dpad_right", aliases: &["DpadRight"], label: "D-Pad Right", about: "D-Pad Right / Partner menu.", default_text: "E, Right" },
    ControlMeta { key: "shoot_key", aliases: &["RT"], label: "Shoot / Right Trigger", about: "Fire weapon / Right Trigger.", default_text: "Mouse1" },
    ControlMeta { key: "aim_key", aliases: &["LT"], label: "Aim / Left Trigger", about: "Aim weapon / Left Trigger.", default_text: "Mouse2" },
    ControlMeta { key: "handbrake", aliases: &["Handbrake"], label: "Handbrake", about: "Vehicle handbrake.", default_text: "Space" },
    ControlMeta { key: "right_stick_mouse", aliases: &["RightStickMouse"], label: "Mouse -> Right Stick", about: "Hold to steer Right Stick with mouse.", default_text: "Alt" },
    ControlMeta { key: "walk", aliases: &["Sprint"], label: "Walk / Auto-Sprint", about: "Optional dedicated walk/sprint modifier.", default_text: "none" },
    ControlMeta { key: "horn", aliases: &["Horn"], label: "Horn", about: "Vehicle horn.", default_text: "N" },
    ControlMeta { key: "radio_wheel", aliases: &["DpadLeft"], label: "Radio / Vehicle Menu", about: "Vehicle radio / menu.", default_text: "Left" },
    ControlMeta { key: "headlights", aliases: &["Headlights"], label: "Headlights", about: "Native PC vehicle headlights.", default_text: "H" },
    ControlMeta { key: "left_stick_drag", aliases: &[], label: "Puzzle Left-Stick Drag", about: "Optional puzzle left-stick drag modifier.", default_text: "none" },
    ControlMeta { key: "right_stick_drag", aliases: &[], label: "Puzzle Right-Stick Drag", about: "Optional puzzle right-stick drag modifier.", default_text: "none" },
    ControlMeta { key: "flight_throttle_up", aliases: &["MoveUp"], label: "Flight Throttle Up", about: "Aircraft throttle up.", default_text: "W" },
    ControlMeta { key: "flight_throttle_down", aliases: &["MoveDown"], label: "Flight Throttle Down", about: "Aircraft throttle down.", default_text: "S" },
    ControlMeta { key: "flight_yaw_left", aliases: &["AircraftYawLeft"], label: "Aircraft Yaw Left", about: "Aircraft yaw left.", default_text: "Q" },
    ControlMeta { key: "flight_yaw_right", aliases: &["AircraftYawRight"], label: "Aircraft Yaw Right", about: "Aircraft yaw right.", default_text: "E" },
    ControlMeta { key: "flight_pitch_down", aliases: &["AircraftPitchForward"], label: "Aircraft Pitch Down", about: "Lower aircraft nose.", default_text: "Shift" },
    ControlMeta { key: "flight_pitch_up", aliases: &["AircraftPitchBack"], label: "Aircraft Pitch Up", about: "Raise aircraft nose.", default_text: "Ctrl" },
    ControlMeta { key: "flight_roll_left", aliases: &["MoveLeft"], label: "Aircraft Roll Left", about: "Roll aircraft left.", default_text: "A" },
    ControlMeta { key: "flight_roll_right", aliases: &["MoveRight"], label: "Aircraft Roll Right", about: "Roll aircraft right.", default_text: "D" },
    ControlMeta { key: "flight_fire", aliases: &["RB"], label: "Aircraft Weapons", about: "Fire aircraft weapons.", default_text: "Q, Mouse5" },
    ControlMeta { key: "flight_gear", aliases: &["AircraftGear"], label: "Landing Gear", about: "Toggle aircraft landing gear.", default_text: "G" },
    ControlMeta { key: "veh_gas", aliases: &["MoveUp"], label: "Accelerate (Gas)", about: "Vehicle gas.", default_text: "W" },
    ControlMeta { key: "veh_brake", aliases: &["MoveDown"], label: "Brake / Reverse", about: "Vehicle brake/reverse.", default_text: "S" },
    ControlMeta { key: "veh_lean_fwd", aliases: &[], label: "Bike / Boat Lean Forward", about: "Lean forward on bikes/boats.", default_text: "none" },
    ControlMeta { key: "veh_lean_back", aliases: &[], label: "Bike / Boat Lean Back", about: "Lean back on bikes/boats.", default_text: "none" },
];

fn to_mnk_key(control_key: &str) -> Option<&'static str> {
    match control_key {
        "move_up" | "veh_gas" | "flight_throttle_up" => Some("MoveUp"),
        "move_down" | "veh_brake" | "flight_throttle_down" => Some("MoveDown"),
        "move_left" | "flight_roll_left" => Some("MoveLeft"),
        "move_right" | "flight_roll_right" => Some("MoveRight"),
        "sprint" => Some("A"),
        "jump" => Some("X"),
        "reload" => Some("B"),
        "enter_vehicle" => Some("Y"),
        "interact" | "dpad_right" => Some("DpadRight"),
        "weapon_wheel" => Some("LB"),
        "cover" | "flight_fire" => Some("RB"),
        "crouch" => Some("LS"),
        "look_behind" => Some("RS"),
        "focus" => Some("Focus"),
        "menu" => Some("Menu"),
        "view" => Some("View"),
        "dpad_up" => Some("DpadUp"),
        "dpad_down" => Some("DpadDown"),
        "dpad_left" | "radio_wheel" => Some("DpadLeft"),
        "shoot_key" => Some("RT"),
        "aim_key" => Some("LT"),
        "handbrake" => Some("Handbrake"),
        "right_stick_mouse" => Some("RightStickMouse"),
        "walk" => Some("Sprint"),
        "horn" => Some("Horn"),
        "headlights" => Some("Headlights"),
        "flight_yaw_left" => Some("AircraftYawLeft"),
        "flight_yaw_right" => Some("AircraftYawRight"),
        "flight_pitch_down" => Some("AircraftPitchForward"),
        "flight_pitch_up" => Some("AircraftPitchBack"),
        "flight_gear" => Some("AircraftGear"),
        other => mnk::CONTROLS
            .iter()
            .find(|m| m.key.eq_ignore_ascii_case(other))
            .map(|m| m.key),
    }
}

static PROFILE: AtomicU8 = AtomicU8::new(0);
static WHEEL_INVERT: AtomicBool = AtomicBool::new(false);
static SMOOTH_STEERING: AtomicBool = AtomicBool::new(false);
static FLIGHT_MOUSE: AtomicBool = AtomicBool::new(false);
static LMB_MELEE: AtomicBool = AtomicBool::new(false);

fn extras_state() -> &'static Mutex<(HashMap<String, bool>, HashMap<String, u8>)> {
    static STATE: OnceLock<Mutex<(HashMap<String, bool>, HashMap<String, u8>)>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new((HashMap::new(), HashMap::new())))
}

pub(crate) fn profile() -> Profile {
    match PROFILE.load(Ordering::Relaxed) {
        1 => Profile::Classic,
        2 => Profile::Custom,
        _ => Profile::Modern,
    }
}

pub(crate) fn set_profile(p: Profile) -> Result<PathBuf, String> {
    let code = match p {
        Profile::Modern => 0,
        Profile::Classic => 1,
        Profile::Custom => 2,
    };
    PROFILE.store(code, Ordering::Relaxed);
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

pub(crate) fn live_enabled() -> bool {
    mnk::enabled()
}

fn truekeys_ini_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for candidate in [
        dir.join("truekeys").join("truekeys.ini"),
        dir.join("bin").join("truekeys").join("truekeys.ini"),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn read_truekeys_sensitivity() -> Option<f32> {
    let text = std::fs::read_to_string(truekeys_ini_path()?).ok()?;
    let mut in_mouse = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_mouse = line.eq_ignore_ascii_case("[mouse]");
            continue;
        }
        if in_mouse
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("sensitivity")
            && let Ok(val) = v.trim().parse::<f32>()
            && val.is_finite()
        {
            return Some(val.clamp(MIN_SENS, MAX_SENS));
        }
    }
    None
}

fn write_truekeys_sensitivity(val: f32) {
    let Some(path) = truekeys_ini_path() else { return };
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let formatted = format!("sensitivity = {val:.2}");
    let mut out = String::with_capacity(text.len() + 32);
    let mut in_mouse = false;
    let mut replaced = false;
    for raw in text.lines() {
        let trimmed = raw.trim();
        let code = raw.split('#').next().unwrap_or("").trim();
        if code.starts_with('[') && code.ends_with(']') {
            if in_mouse && !replaced {
                out.push_str(&formatted);
                out.push_str("\r\n");
                replaced = true;
            }
            in_mouse = code.eq_ignore_ascii_case("[mouse]");
            out.push_str(raw);
            out.push_str("\r\n");
            continue;
        }
        if in_mouse
            && !replaced
            && let Some((k, _)) = code.split_once('=')
            && k.trim().eq_ignore_ascii_case("sensitivity")
            && !trimmed.starts_with('#')
        {
            out.push_str(&formatted);
            out.push_str("\r\n");
            replaced = true;
        } else {
            out.push_str(raw);
            out.push_str("\r\n");
        }
    }
    if in_mouse && !replaced {
        out.push_str(&formatted);
        out.push_str("\r\n");
        replaced = true;
    }
    if !replaced {
        out.push_str("\r\n[mouse]\r\n");
        out.push_str(&formatted);
        out.push_str("\r\n");
    }
    let tmp = path.with_extension("ini.tmp");
    if std::fs::write(&tmp, out).is_ok() {
        let _ = std::fs::rename(&tmp, &path).or_else(|_| std::fs::copy(&tmp, &path).map(|_| ()));
        let _ = std::fs::remove_file(&tmp);
    }
}

static CACHED_SENS_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub(crate) fn look_sensitivity() -> f32 {
    let cached = CACHED_SENS_BITS.load(Ordering::Relaxed);
    if cached != 0 {
        return f32::from_bits(cached).clamp(MIN_SENS, MAX_SENS);
    }
    if super::truekeys::native_controls()
        && let Some(tk) = read_truekeys_sensitivity()
    {
        CACHED_SENS_BITS.store(tk.to_bits(), Ordering::Relaxed);
        return tk;
    }
    // Map mnk AimSensitivity (default 0.0015 rad) cleanly to 1.00x multiplier scale.
    (mnk::aim_sensitivity() / 0.0015).clamp(MIN_SENS, MAX_SENS)
}

pub(crate) fn set_sensitivity(sens: f32) -> Result<PathBuf, String> {
    let clamped = sens.clamp(MIN_SENS, MAX_SENS);
    CACHED_SENS_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    if super::truekeys::native_controls() || truekeys_ini_path().is_some() {
        write_truekeys_sensitivity(clamped);
    }
    mnk::set_aim_sensitivity(clamped * 0.0015)
}

pub(crate) fn look_invert_y() -> bool {
    mnk::invert_y()
}

pub(crate) fn set_invert_y(on: bool) -> Result<PathBuf, String> {
    mnk::set_invert_y(on)
}

pub(crate) fn wheel_invert() -> bool {
    WHEEL_INVERT.load(Ordering::Relaxed)
}

pub(crate) fn set_wheel_invert(on: bool) -> Result<PathBuf, String> {
    WHEEL_INVERT.store(on, Ordering::Relaxed);
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

pub(crate) fn vehicle_auto_center_mode() -> AutoCenterMode {
    mnk::vehicle_auto_center_mode()
}

pub(crate) fn set_vehicle_auto_center_mode(mode: AutoCenterMode) -> Result<PathBuf, String> {
    mnk::set_vehicle_auto_center_mode(mode)
}

pub(crate) fn keyboard_driving_wanted() -> bool {
    mnk::keyboard_driving_setting()
}

pub(crate) fn set_keyboard_driving(on: bool) -> Result<PathBuf, String> {
    mnk::set_keyboard_driving(on)
}

pub(crate) fn smooth_steering_wanted() -> bool {
    SMOOTH_STEERING.load(Ordering::Relaxed)
}

pub(crate) fn set_smooth_steering(on: bool) -> Result<PathBuf, String> {
    SMOOTH_STEERING.store(on, Ordering::Relaxed);
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

pub(crate) fn flight_mouse_wanted() -> bool {
    FLIGHT_MOUSE.load(Ordering::Relaxed)
}

pub(crate) fn set_flight_mouse(on: bool) -> Result<PathBuf, String> {
    FLIGHT_MOUSE.store(on, Ordering::Relaxed);
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

pub(crate) fn flight_keys_wanted() -> bool {
    keyboard_driving_wanted()
}

pub(crate) fn lmb_melee_wanted() -> bool {
    LMB_MELEE.load(Ordering::Relaxed)
}

pub(crate) fn set_lmb_melee(on: bool) -> Result<PathBuf, String> {
    LMB_MELEE.store(on, Ordering::Relaxed);
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

pub(crate) fn normalize_key_vk(vk: u8) -> u8 {
    match vk {
        0xA0 | 0xA1 => 0x10,
        0xA2 | 0xA3 => 0x11,
        0xA4 | 0xA5 => 0x12,
        other => other,
    }
}

pub(crate) fn vk_name(vk: u8) -> String {
    match vk {
        VK_WHEEL_UP => "WheelUp".to_owned(),
        VK_WHEEL_DOWN => "WheelDown".to_owned(),
        other => mnk::vk_name(other),
    }
}

pub(crate) fn vk_short_label(vk: u8) -> String {
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    match vk {
        0x01 => "LMB".to_owned(),
        0x02 => "RMB".to_owned(),
        0x04 => "MMB".to_owned(),
        0x05 => "M4".to_owned(),
        0x06 => "M5".to_owned(),
        VK_WHEEL_UP => "WHL↑".to_owned(),
        VK_WHEEL_DOWN => "WHL↓".to_owned(),
        0x08 => "BKSP".to_owned(),
        0x09 => "TAB".to_owned(),
        0x0D => "RET".to_owned(),
        0x10 | 0xA0 | 0xA1 => "SHFT".to_owned(),
        0x11 | 0xA2 | 0xA3 => "CTRL".to_owned(),
        0x12 | 0xA4 | 0xA5 => "ALT".to_owned(),
        0x14 => "CAPS".to_owned(),
        0x1B => "ESC".to_owned(),
        0x20 => "SPC".to_owned(),
        0x21 => "PGUP".to_owned(),
        0x22 => "PGDN".to_owned(),
        0x23 => "END".to_owned(),
        0x24 => "HOME".to_owned(),
        0x25 => "←".to_owned(),
        0x26 => "↑".to_owned(),
        0x27 => "→".to_owned(),
        0x28 => "↓".to_owned(),
        0x2D => "INS".to_owned(),
        0x2E => "DEL".to_owned(),
        0x60..=0x69 => format!("N{}", vk - 0x60),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0xBA => ";".to_owned(),
        0xBB => "=".to_owned(),
        0xBC => ",".to_owned(),
        0xBD => "-".to_owned(),
        0xBE => ".".to_owned(),
        0xBF => "/".to_owned(),
        0xC0 => "`".to_owned(),
        0xDB => "[".to_owned(),
        0xDC => "\\".to_owned(),
        0xDD => "]".to_owned(),
        0xDE => "'".to_owned(),
        _ => mnk::vk_name(vk),
    }
}

pub(crate) fn control_scope(control_key: &str) -> BindScope {
    if control_key.starts_with("flight_") {
        BindScope::Flying
    } else if matches!(
        control_key,
        "handbrake" | "horn" | "radio_wheel" | "headlights" | "veh_gas" | "veh_brake" | "veh_lean_fwd" | "veh_lean_back"
    ) {
        BindScope::Driving
    } else {
        BindScope::Global
    }
}

pub(crate) fn is_toggleable(control_key: &str) -> bool {
    matches!(control_key, "crouch" | "aim_key" | "sprint" | "walk")
}

pub(crate) fn toggle_enabled(control_key: &str) -> bool {
    extras_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .get(control_key)
        .copied()
        .unwrap_or(false)
}

pub(crate) fn set_toggle_enabled(control_key: &str, on: bool) -> Result<PathBuf, String> {
    if !is_toggleable(control_key) {
        return Err(format!("{control_key} does not support toggle mode"));
    }
    extras_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .insert(control_key.to_owned(), on);
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

pub(crate) fn analog_pct(control_key: &str) -> Option<u8> {
    if control_key == "walk" {
        let map = &extras_state().lock().unwrap_or_else(|e| e.into_inner()).1;
        Some(map.get("walk").copied().unwrap_or(45))
    } else {
        None
    }
}

pub(crate) fn step_analog_pct(control_key: &str, delta_steps: i8) -> Result<u8, String> {
    if control_key != "walk" {
        return Err(format!("no analog setting for {control_key}"));
    }
    let mut guard = extras_state().lock().unwrap_or_else(|e| e.into_inner());
    let cur = guard.1.get("walk").copied().unwrap_or(45);
    let next = (i32::from(cur) + i32::from(delta_steps) * 10).clamp(10, 90) as u8;
    guard.1.insert("walk".to_owned(), next);
    Ok(next)
}

fn parse_pair_from_text(text: &str) -> [Option<u8>; 2] {
    let mut out = [None, None];
    let mut idx = 0usize;
    for part in text.split(',') {
        let p = part.trim();
        if p.is_empty()
            || p.eq_ignore_ascii_case("none")
            || p.eq_ignore_ascii_case("(unbound)")
            || p.eq_ignore_ascii_case("(off)")
            || p.eq_ignore_ascii_case("(unknown)")
        {
            continue;
        }
        let parsed = match p.to_ascii_uppercase().as_str() {
            "WHEELUP" | "WHLUP" | "MWHEELUP" => Some(VK_WHEEL_UP),
            "WHEELDOWN" | "WHLDOWN" | "MWHEELDOWN" => Some(VK_WHEEL_DOWN),
            _ => mnk::parse_key(p),
        };
        if let Some(vk) = parsed
            && idx < 2
        {
            out[idx] = Some(vk);
            idx += 1;
        }
    }
    out
}

pub(crate) fn format_binding(control_key: &str) -> String {
    if let Some(mk) = to_mnk_key(control_key) {
        let s = mnk::format_binding(mk);
        if s != "(off)" && s != "(unknown)" {
            return s;
        }
    }
    CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .map_or_else(
            || "(unbound)".to_owned(),
            |m| {
                if m.default_text.eq_ignore_ascii_case("none") {
                    "(unbound)".to_owned()
                } else {
                    m.default_text.to_owned()
                }
            },
        )
}

pub(crate) fn binding_text(control_key: &str) -> Option<String> {
    let shown = format_binding(control_key);
    match shown.as_str() {
        "(unknown)" => None,
        "(unbound)" | "(off)" => Some("none".to_owned()),
        _ => Some(shown),
    }
}

pub(crate) fn control_binds(control_key: &str) -> [Option<u8>; 2] {
    parse_pair_from_text(&format_binding(control_key))
}

fn write_pair(control_key: &str, pair: [Option<u8>; 2]) -> Result<PathBuf, String> {
    let mk = to_mnk_key(control_key).ok_or_else(|| format!("control `{control_key}` is not bindable"))?;
    let names: Vec<String> = pair.into_iter().flatten().map(vk_name).collect();
    let text = if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    };
    PROFILE.store(2, Ordering::Relaxed);
    mnk::set_binding_text(mk, &text)
}

pub(crate) fn set_control_slot(
    control_key: &str,
    slot: BindSlot,
    raw_vk: Option<u8>,
) -> Result<(Option<String>, PathBuf), String> {
    let mut pair = control_binds(control_key);
    let idx = match slot {
        BindSlot::Primary => 0,
        BindSlot::Secondary => 1,
    };
    pair[idx] = raw_vk.map(normalize_key_vk);
    if pair[0].is_none() && pair[1].is_some() {
        pair[0] = pair[1].take();
    }
    let path = write_pair(control_key, pair)?;
    Ok((None, path))
}

pub(crate) fn swap_control_slot(
    a_key: &str,
    a_slot: BindSlot,
    b_key: &str,
    b_slot: BindSlot,
) -> Result<PathBuf, String> {
    let mut pa = control_binds(a_key);
    let mut pb = control_binds(b_key);
    let ai = usize::from(a_slot == BindSlot::Secondary);
    let bi = usize::from(b_slot == BindSlot::Secondary);
    std::mem::swap(&mut pa[ai], &mut pb[bi]);
    let _ = write_pair(a_key, pa)?;
    write_pair(b_key, pb)
}

pub(crate) fn replace_control_slot(
    control_key: &str,
    slot: BindSlot,
    raw_vk: u8,
    clear: &[(&str, BindSlot)],
) -> Result<(String, PathBuf), String> {
    for &(ck, cslot) in clear {
        let _ = set_control_slot(ck, cslot, None);
    }
    let (_, path) = set_control_slot(control_key, slot, Some(raw_vk))?;
    Ok((vk_name(raw_vk), path))
}

pub(crate) fn reset_control(control_key: &str) -> Result<PathBuf, String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    let mk = to_mnk_key(control_key).ok_or_else(|| format!("control `{control_key}` is not bindable"))?;
    mnk::set_binding_text(mk, meta.default_text)
}

pub(crate) fn reset_defaults() -> Result<PathBuf, String> {
    PROFILE.store(0, Ordering::Relaxed);
    mnk::reset_defaults()
}

pub(crate) fn find_conflicts(
    control_key: &str,
    scope: BindScope,
    raw_vk: u8,
) -> Vec<(&'static str, BindSlot)> {
    let needle = normalize_key_vk(raw_vk);
    let mut hits = Vec::new();
    for meta in CONTROLS {
        if meta.key == control_key || control_scope(meta.key) != scope {
            continue;
        }
        let pair = control_binds(meta.key);
        if pair[0].map(normalize_key_vk) == Some(needle) {
            hits.push((meta.key, BindSlot::Primary));
        }
        if pair[1].map(normalize_key_vk) == Some(needle) {
            hits.push((meta.key, BindSlot::Secondary));
        }
    }
    hits
}

pub(crate) fn clean_binding(text: &str) -> Option<String> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("unbound") {
        return Some("none".to_owned());
    }
    let pair = parse_pair_from_text(t);
    let names: Vec<String> = pair.into_iter().flatten().map(vk_name).collect();
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

pub(crate) fn parse_ini_text(text: &str) -> HashMap<String, String> {
    let mut custom = HashMap::new();
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let t = line.split([';', '#']).next().unwrap_or("").trim();
        if t.is_empty() || t.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let val = v.trim();
            if !val.is_empty() {
                custom.insert(k.trim().to_ascii_lowercase(), val.to_owned());
            }
        }
    }
    custom
}

pub(crate) fn decode_controls(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let words = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
        char::decode_utf16(words).map(|c| c.unwrap_or('\u{FFFD}')).collect()
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let words = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
        char::decode_utf16(words).map(|c| c.unwrap_or('\u{FFFD}')).collect()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[derive(Default)]
pub(crate) struct ControlsImport {
    pub(crate) profile: Option<Profile>,
    #[allow(dead_code)]
    pub(crate) pad_layout: Option<PadLayout>,
    pub(crate) enabled: Option<bool>,
    pub(crate) sensitivity: Option<f32>,
    pub(crate) invert_y: Option<bool>,
    pub(crate) wheel_invert: Option<bool>,
    pub(crate) vehicle_auto_center: Option<AutoCenterMode>,
    pub(crate) keyboard_driving: Option<bool>,
    pub(crate) binds: Vec<(&'static str, String)>,
}

impl ControlsImport {
    pub(crate) fn count(&self) -> usize {
        usize::from(self.profile.is_some())
            + usize::from(self.enabled.is_some())
            + usize::from(self.sensitivity.is_some())
            + usize::from(self.invert_y.is_some())
            + usize::from(self.wheel_invert.is_some())
            + usize::from(self.vehicle_auto_center.is_some())
            + usize::from(self.keyboard_driving.is_some())
            + self.binds.len()
    }
}

pub(crate) fn import_controls(c: &ControlsImport) -> Result<PathBuf, String> {
    if let Some(p) = c.profile {
        let _ = set_profile(p);
    }
    if let Some(s) = c.sensitivity {
        let _ = set_sensitivity(s);
    }
    if let Some(inv) = c.invert_y {
        let _ = set_invert_y(inv);
    }
    if let Some(w) = c.wheel_invert {
        let _ = set_wheel_invert(w);
    }
    if let Some(ac) = c.vehicle_auto_center {
        let _ = set_vehicle_auto_center_mode(ac);
    }
    if let Some(kd) = c.keyboard_driving {
        let _ = set_keyboard_driving(kd);
    }
    for (k, v) in &c.binds {
        if let Some(mk) = to_mnk_key(k) {
            let _ = mnk::set_binding_text(mk, v);
        }
    }
    Ok(mnk::bindings_path().unwrap_or_else(|| PathBuf::from("bindings.ini")))
}

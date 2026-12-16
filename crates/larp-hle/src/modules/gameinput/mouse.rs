//! Full Mouse & Keyboard support for `larp` (`LARP_CONTROLS=auto|mnk|pad`).
//!
//! - Raw Input (`WM_INPUT`) mouse look mapped smoothly to the right analog stick
//! - Mouse buttons: LMB = Right Trigger (Shoot/Gas), RMB = Left Trigger (Aim/Brake),
//!   MMB = Right Stick Click, XButton1 = LB, XButton2 = RB
//! - Scroll wheel (`WM_MOUSEWHEEL`) for weapon/radio cycling (`LARP_WHEEL_SENS`, `LARP_WHEEL_SCROLL_INVERT`)
//! - Natural PC action-game keybinds + customizable `controls.ini` beside `larp`
//! - Auto cursor capture on window click (when in `mnk` mode or no controller used),
//!   auto release on focus loss, `F10` menu open, or `Alt+Tab`
//! - In gamepad-only mode, hide the OS cursor only over the client area while
//!   the game window is foreground; keep title-bar and resize cursors visible
//! - While captured, the OS cursor is centre-locked (`ClipCursor` 1×1) so relative
//!   Raw Input look does not stall at the window edges (#1063)
//! - On the world map the mouse is let go and drives the map (`crate::mapmouse`:
//!   click = waypoint, drag = pan, wheel = zoom); it is taken back when the map closes.
//!   With `LARP_MAP_MOUSE=wheel` it stays captured there (no cursor): the wheel
//!   zooms and the buttons press what they press in play

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::time::Instant;

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK,
    UP, VIEW, X, Y, KeyState,
};
use crate::vehicle::Seat;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControlsMode {
    Auto,
    Mnk,
    Pad,
    /// Native title action bindings (`FiveNine/truekeys` or `LARP_CONTROLS=native`):
    /// keeps `WM_INPUT` raw mouse capture active for the mod's camera while sending
    /// only the minimal [`native_pad`] boot-screen keys instead of pad emulation.
    Native,
}

static NATIVE_RUNTIME_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Enables or disables runtime native controls handoff (`truekeys.dll` active).
pub fn set_native_controls_active(on: bool) {
    NATIVE_RUNTIME_ACTIVE.store(on, Ordering::Release);
}

/// Whether native action-table controls (`LARP_CONTROLS=native` or active `truekeys.dll`)
/// are driving gameplay input instead of Hurricane's gamepad emulation.
pub fn native_controls() -> bool {
    let mode = controls_mode();
    mode == ControlsMode::Native
        || (mode != ControlsMode::Pad && NATIVE_RUNTIME_ACTIVE.load(Ordering::Acquire))
}

/// Minimal boot-screen stand-in pad in native mode (`Enter = A`, `Backspace = B`,
/// `Y = Y`, arrows = D-pad; no sticks, triggers, or face-button gameplay remaps).
pub(super) fn native_pad(keys: &[KeyState]) -> PadState {
    const KEYS: [(u8, u32); 7] = [
        (0x0D, A),
        (0x08, B),
        (b'Y', Y),
        (0x26, UP),
        (0x28, DOWN),
        (0x25, LEFT),
        (0x27, RIGHT),
    ];
    PadState {
        buttons: KEYS
            .iter()
            .filter(|(vk, _)| key_held(keys, *vk))
            .fold(0, |all, (_, bit)| all | bit),
        ..PadState::default()
    }
}

pub fn controls_mode() -> ControlsMode {
    static MODE: OnceLock<ControlsMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let v = std::env::var("LARP_CONTROLS")
            .or_else(|_| std::env::var("DARNER_CONTROLS"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match v.as_str() {
            "mnk" | "kbm" | "kb" | "mouse" | "keyboard" => ControlsMode::Mnk,
            "pad" | "controller" | "gamepad" => ControlsMode::Pad,
            "native" | "actions" | "truekeys" => ControlsMode::Native,
            _ => ControlsMode::Auto,
        }
    })
}

pub fn mnk_enabled() -> bool {
    if controls_mode() == ControlsMode::Pad {
        return false;
    }
    if native_controls() {
        return true;
    }
    if !STORE_INIT.load(Ordering::Acquire) {
        let _ = store();
    }
    MNK_LIVE_ENABLED.load(Ordering::Relaxed)
}

/// The fewest counts one raw mouse packet moves for the mouse to count as
/// used (`super::last_input`): a nudged desk does not switch the prompts.
#[cfg(any(windows, test))]
const DELIBERATE_MOTION_COUNTS: i32 = 4;

/// Whether one raw packet of `dx`, `dy` counts as the player using the mouse.
#[cfg(any(windows, test))]
fn deliberate_motion(dx: i32, dy: i32) -> bool {
    dx.saturating_abs().saturating_add(dy.saturating_abs()) >= DELIBERATE_MOTION_COUNTS
}

/// Raw mouse motion pending one poll: dx in the low half, dy in the high
/// half, one word so a packet's axes are added and taken together -- a
/// poll between the two updates cannot split one diagonal packet across
/// two samples (#5954 / #6003).
static RAW_MOTION: AtomicU64 = AtomicU64::new(0);

fn pack_motion(dx: i32, dy: i32) -> u64 {
    (u64::from(dy as u32) << 32) | u64::from(dx as u32)
}

fn unpack_motion(v: u64) -> (i32, i32) {
    (v as u32 as i32, (v >> 32) as u32 as i32)
}

fn add_raw_motion(dx: i32, dy: i32) {
    loop {
        let cur = RAW_MOTION.load(Ordering::Relaxed);
        let (x, y) = unpack_motion(cur);
        let next = pack_motion(x.wrapping_add(dx), y.wrapping_add(dy));
        if RAW_MOTION
            .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            break;
        }
    }
}

fn take_raw_motion() -> (i32, i32) {
    unpack_motion(RAW_MOTION.swap(0, Ordering::Relaxed))
}

#[cfg(test)]
fn pending_motion() -> (i32, i32) {
    unpack_motion(RAW_MOTION.load(Ordering::Relaxed))
}

static WHEEL_ACCUM: AtomicI32 = AtomicI32::new(0);
/// The poll after a wheel notch's press shows none (`wheel_press`).
static WHEEL_GAP: AtomicBool = AtomicBool::new(false);
static MOUSE_BUTTONS: AtomicU32 = AtomicU32::new(0);
/// Buttons that went down since the last poll: a click whose up message
/// came before the poll (messages handled in a burst after a stall) still
/// shows down once (`mouse_down`).
static MOUSE_PRESSED: AtomicU32 = AtomicU32::new(0);
static CAPTURED: AtomicBool = AtomicBool::new(false);
/// True after physical controller input takes over so the OS cursor stays hidden
/// over the foreground game client area until a menu/map opens or capture resumes.
static PAD_HIDES_CURSOR: AtomicBool = AtomicBool::new(false);
/// True when a physical controller took over from an active captured mouse session:
/// deliberate mouse movement after the controller goes idle automatically restores
/// mouse capture without requiring an extra click.
static PAD_RELEASED: AtomicBool = AtomicBool::new(false);
/// Packed `(x, y)` baseline from the first `WM_MOUSEMOVE` after `PAD_RELEASED`
/// (`bit 32 = valid`, `0 = unset`), so tiny 1–2 px desk bumps never steal capture.
static PAD_RELEASE_POS: AtomicU64 = AtomicU64::new(0);
const PAD_RECAPTURE_DIST_PX: i32 = 12;
static RAW_INPUT_HWND: Mutex<usize> = Mutex::new(0);
static CAPTURE_HWND: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static CAPTURE_STATE_LOCK: Mutex<()> = Mutex::new(());
static STORE_INIT: AtomicBool = AtomicBool::new(false);
static MNK_LIVE_ENABLED: AtomicBool = AtomicBool::new(true);
static REBIND_CAPTURING: AtomicBool = AtomicBool::new(false);
static REBIND_MOUSE_VK: AtomicU8 = AtomicU8::new(0);
static REBIND_MOUSE_HELD: AtomicU32 = AtomicU32::new(0);

/// Suspends external WndProc cursor locks (`truekeys.dll`) when Hurricane needs
/// a free cursor (F10 menu, rebind capture, controller play, or `F6` manual unlock).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum TkSuspend {
    Active = 0,
    MenuLoop = 1,
    Full = 2,
}

impl TkSuspend {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::MenuLoop,
            2 => Self::Full,
            _ => Self::Active,
        }
    }
}

fn desired_tk_suspend(
    native: bool,
    menu_open: bool,
    rebind_capturing: bool,
    pad_unlock: bool,
    manual_unlock: bool,
) -> TkSuspend {
    if !native {
        TkSuspend::Active
    } else if menu_open || rebind_capturing {
        TkSuspend::Full
    } else if pad_unlock || manual_unlock {
        TkSuspend::MenuLoop
    } else {
        TkSuspend::Active
    }
}

static TK_SUSPEND_STATE: AtomicU8 = AtomicU8::new(0);
static OVERLAY_GUARD_INSTALLED: AtomicBool = AtomicBool::new(false);
static NATIVE_PAD_UNLOCK: AtomicBool = AtomicBool::new(false);
static NATIVE_MANUAL_UNLOCK: AtomicBool = AtomicBool::new(false);
static OVERLAY_GUARD_POLL_TICK: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static OVERLAY_GUARD_STACKS: OnceLock<Mutex<HashMap<usize, Vec<isize>>>> = OnceLock::new();
static LAST_TOGGLE_SEAT: AtomicU8 = AtomicU8::new(0);
static TOGGLE_PREV: AtomicU64 = AtomicU64::new(0);
static TOGGLE_LATCHED: AtomicU64 = AtomicU64::new(0);
static CONFIG_REV: AtomicU64 = AtomicU64::new(0);
static SENS_BITS: AtomicU32 = AtomicU32::new(0);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
static WHEEL_INVERT: AtomicBool = AtomicBool::new(false);
/// `lmb_melee` / `LARP_LMB_MELEE` (on by default in native PC builds): on foot
/// and unarmed, the left mouse button also presses X (melee). Needs the weapon read
/// (`crate::vehicle::is_unarmed`, build 1.0.2.1).
static LMB_MELEE: AtomicBool = AtomicBool::new(false);

pub(crate) const VK_WHEEL_UP: u8 = 0x88;
pub(crate) const VK_WHEEL_DOWN: u8 = 0x89;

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
/// `ads_sensitivity` / `LARP_ADS_SENS` (1.0 by default: no change): the look
/// sensitivity multiplier while aiming a weapon on foot (stick and direct camera).
static ADS_SENS_BITS: AtomicU32 = AtomicU32::new(0);
/// Aiming a weapon on foot now (set by `mnk_pad`).
static ARMED_AIMING: AtomicBool = AtomicBool::new(false);
/// `walk_scale` / `LARP_WALK_SCALE`: the left stick's length while the walk key is held.
static WALK_SCALE_BITS: AtomicU32 = AtomicU32::new(0);
const DEFAULT_WALK_SCALE: f32 = 0.4;
/// Vehicle camera auto-center mode (`vehicle_auto_center` / `LARP_VEHICLE_AUTO_CENTER`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum AutoCenterMode {
    /// Stock title behavior: auto-center vehicle camera normally.
    #[default]
    On = 0,
    /// Hold camera free for 1.5 s after mouse motion, then auto-center smoothly.
    Auto = 1,
    /// Never auto-center vehicle camera while in a vehicle.
    Off = 2,
}

impl AutoCenterMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    pub fn ini_value(self) -> &'static str {
        match self {
            Self::On => "1",
            Self::Auto => "auto",
            Self::Off => "0",
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Auto,
            2 => Self::Off,
            _ => Self::On,
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "auto" | "delay" | "pc" => Some(Self::Auto),
            "0" | "off" | "false" | "no" => Some(Self::Off),
            "1" | "on" | "true" | "yes" => Some(Self::On),
            _ => None,
        }
    }
}

static VEHICLE_AUTO_CENTER_MODE: AtomicU8 = AtomicU8::new(AutoCenterMode::On as u8);
/// `keyboard_driving` / `LARP_KEYBOARD_DRIVING` (on by default in Classic PC; `crate::vehicle`).
static KEYBOARD_DRIVING: AtomicBool = AtomicBool::new(false);
/// `smooth_steering` / `LARP_SMOOTH_STEERING` (off by default): progressive
/// exponential steering ramp on `left_x` while driving (`Seat::Driver`),
/// lifted past the title's stick dead zone (`DRAG_DEAD_ZONE`).
/// Stores `0` when disabled, or `f32::to_bits(ramp_ms)` when enabled.
static SMOOTH_STEERING_MS_BITS: AtomicU32 = AtomicU32::new(0);
const DEFAULT_STEERING_RAMP_MS: f32 = 120.0;
const MIN_STEERING_RAMP_MS: f32 = 30.0;
const MAX_STEERING_RAMP_MS: f32 = 500.0;
const STEER_RELEASE_SCALE: f32 = 0.55;
const STEER_REST: f32 = 0.01;
const STEER_GAP_RESET_US: u64 = 250_000;
const STEER_FIRST_TICK_S: f32 = 1.0 / 60.0;
/// The capture was let go because the world map opened; taken back when it closes.
static MAP_RELEASED: AtomicBool = AtomicBool::new(false);
/// The capture was let go because the native ESC pause menu opened; taken back when it closes.
static PAUSE_RELEASED: AtomicBool = AtomicBool::new(false);
/// The capture was let go because the window lost focus; taken back once it is
/// in front again (instead of waiting for a click or mouse move).
static FOCUS_RELEASED: AtomicBool = AtomicBool::new(false);
/// Capture handoff across the F10 settings menu open/close lifecycle (matching
/// `MAP_RELEASED`): 0 = idle, 1 = F10 released capture before the 8 ms poll
/// thread opened the menu, 2 = menu observed open (re-capture once it closes).
const MENU_CAP_IDLE: u8 = 0;
const MENU_CAP_F10_PENDING: u8 = 1;
const MENU_CAP_OPEN: u8 = 2;
static MENU_CAPTURE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(MENU_CAP_IDLE);
/// Whether the F10 overlay has restored a visible desktop cursor (`IDC_ARROW` / `IDC_HAND`).
static MENU_CURSOR_SYNCED: AtomicBool = AtomicBool::new(false);
/// Whether physical mouse movement occurred while the F10 overlay is open.
static MENU_MOUSE_MOVED: AtomicBool = AtomicBool::new(false);
/// Previous `settings::is_open()` state seen by [`retake_after_release`].
static MENU_WAS_OPEN: AtomicBool = AtomicBool::new(false);
/// True while the player holds `right_stick_mouse` (default Alt) under
/// `LARP_MOUSE_CAMERA=direct` to steer the 360-degree Right Stick with the mouse.
static RIGHT_STICK_MOUSE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Previous `wheel_open` state observed by `mnk_pad` so edges clear `mousehook` motion.
static WAS_WHEEL_OPEN: AtomicBool = AtomicBool::new(false);
/// `wheel_phone_back` / `LARP_WHEEL_PHONE_BACK` (default true): while driving a bike or boat,
/// tracks when the in-game phone opens via D-pad Up and yields Shift/Ctrl lean until exited with B.
static WHEEL_PHONE_BACK: AtomicBool = AtomicBool::new(true);
/// Cached map-open flag updated every 8 ms poll so high-rate `WM_INPUT` packets
/// avoid calling `mapmouse::is_map_active()` during live captured gameplay (with
/// a 50 ms staleness guard for hybrid `HOST_PAD_USED` sessions).
static MAP_OPEN_HINT: AtomicBool = AtomicBool::new(false);
static LAST_MAP_POLL_US: AtomicU64 = AtomicU64::new(0);
const MAP_HINT_MAX_AGE_US: u64 = 50_000;

pub fn right_stick_mouse_active() -> bool {
    RIGHT_STICK_MOUSE_ACTIVE.load(Ordering::Relaxed)
}

pub(crate) const MIN_SENS: f32 = 0.05;
pub(crate) const MAX_SENS: f32 = 10.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ControlMeta {
    pub(crate) key: &'static str,
    pub(crate) aliases: &'static [&'static str],
    pub(crate) label: &'static str,
    pub(crate) about: &'static str,
    pub(crate) default_text: &'static str,
}

/// Ordered list of controls editable live in `F10 -> Controls`.
pub(crate) const CONTROLS: &[ControlMeta] = &[
    ControlMeta {
        key: "move_up",
        aliases: &["moveup"],
        label: "Move forward / Gas",
        about: "Move forward on foot. Gas in a vehicle only with Keyboard driving on (Vehicle section; applies after a restart); otherwise LMB.",
        default_text: "W",
    },
    ControlMeta {
        key: "move_down",
        aliases: &["movedown"],
        label: "Move backward / Brake",
        about: "Move backward on foot. Brake/reverse in a vehicle only with Keyboard driving on (Vehicle section; applies after a restart); otherwise RMB.",
        default_text: "S",
    },
    ControlMeta {
        key: "move_left",
        aliases: &["moveleft"],
        label: "Move left / Steer left",
        about: "Strafe left on foot, or steer left in a vehicle.",
        default_text: "A",
    },
    ControlMeta {
        key: "move_right",
        aliases: &["moveright"],
        label: "Move right / Steer right",
        about: "Strafe right on foot, or steer right in a vehicle.",
        default_text: "D",
    },
    ControlMeta {
        key: "sprint",
        aliases: &["a"],
        label: "Jump / Confirm (A)",
        about: "Default game layout: jump on foot, confirm in menus, handbrake in vehicles.",
        default_text: "Shift",
    },
    ControlMeta {
        key: "jump",
        aliases: &["x"],
        label: "Melee (X)",
        about: "Default game layout: melee on foot and contextual actions.",
        default_text: "Space",
    },
    ControlMeta {
        key: "reload",
        aliases: &["b"],
        label: "Crouch / Back (B)",
        about: "Default game layout: crouch on foot and go back in menus.",
        default_text: "R",
    },
    ControlMeta {
        key: "enter_vehicle",
        aliases: &["y"],
        label: "Enter / Hijack (Y)",
        about: "Xbox Y: enter, hijack, or exit vehicles.",
        default_text: "F",
    },
    ControlMeta {
        key: "interact",
        aliases: &[],
        label: "Interact (D-pad Right)",
        about: "Context interact action (also drives D-pad Right).",
        default_text: "E",
    },
    ControlMeta {
        key: "weapon_wheel",
        aliases: &["lb"],
        label: "Weapon wheel (LB)",
        about: "Left bumper: hold to open the weapon/item wheel.",
        default_text: "Tab",
    },
    ControlMeta {
        key: "cover",
        aliases: &["rb"],
        label: "Cover / Next inventory (RB)",
        about: "Take cover on foot, switch inventory panels while holding the wheel key, fire from vehicles.",
        default_text: "Q",
    },
    ControlMeta {
        key: "crouch",
        aliases: &["ls"],
        label: "Sprint / Horn (LS)",
        about: "Default game layout: sprint on foot, horn in vehicles.",
        default_text: "Ctrl",
    },
    ControlMeta {
        key: "look_behind",
        aliases: &["rs"],
        label: "Look behind (RS)",
        about: "Right stick click: look behind you. An unassigned middle click also sends this input.",
        default_text: "C",
    },
    ControlMeta {
        key: "focus",
        aliases: &[],
        label: "Focus / Special (LS+RS)",
        about: "Presses LS + RS together in one button (CapsLock, Mouse4, Mouse5, or any key).",
        default_text: "CapsLock",
    },
    ControlMeta {
        key: "menu",
        aliases: &["start"],
        label: "Pause / Menu (Start)",
        about: "Open the pause menu.",
        default_text: "Esc",
    },
    ControlMeta {
        key: "view",
        aliases: &["back", "select"],
        label: "Camera / View (Back)",
        about: "Cycle camera distance or view mode.",
        default_text: "V",
    },
    ControlMeta {
        key: "dpad_up",
        aliases: &["dpadup"],
        label: "D-pad Up (Phone)",
        about: "D-pad Up: phone / menu up.",
        default_text: "Up",
    },
    ControlMeta {
        key: "dpad_down",
        aliases: &["dpaddown"],
        label: "D-pad Down",
        about: "D-pad Down: character switch / menu down.",
        default_text: "Down",
    },
    ControlMeta {
        key: "dpad_left",
        aliases: &["dpadleft"],
        label: "D-pad Left",
        about: "D-pad Left: context action / menu left.",
        default_text: "Left",
    },
    ControlMeta {
        key: "dpad_right",
        aliases: &["dpadright"],
        label: "D-pad Right",
        about: "D-pad Right: interact / menu right.",
        default_text: "Right",
    },
    ControlMeta {
        key: "shoot_key",
        aliases: &["rt"],
        label: "Shoot fallback (RT)",
        about: "Keyboard fallback for Right Trigger (LMB always fires/accelerates).",
        default_text: "X",
    },
    ControlMeta {
        key: "aim_key",
        aliases: &["lt"],
        label: "Aim fallback (LT)",
        about: "Keyboard fallback for Left Trigger (RMB always aims/brakes).",
        default_text: "Z",
    },
    ControlMeta {
        key: "handbrake",
        aliases: &[],
        label: "Driving handbrake (A)",
        about: "Vehicle handbrake when keyboard_driving=1 (yields to X in Cinematic Camera for Auto Drive).",
        default_text: "Space",
    },
    ControlMeta {
        key: "right_stick_mouse",
        aliases: &["rightstickmouse"],
        label: "Mouse -> Right stick",
        about: "Hold under LARP_MOUSE_CAMERA=direct to steer the 360-degree Right Stick with mouse (minigames).",
        default_text: "Alt",
    },
    ControlMeta {
        key: "walk",
        aliases: &[],
        label: "Walk (hold)",
        about: "Hold to walk slowly: the left stick is shortened to walk_scale (LARP_WALK_SCALE, 0.4). Unbound unless set here or by LARP_WALK_KEY.",
        default_text: "none",
    },
    ControlMeta {
        key: "horn",
        aliases: &[],
        label: "Horn (in vehicle)",
        about: "Hold to sound the horn while driving (presses LS; needs keyboard_driving). Replaces that key's on-foot action in a vehicle. Unbound by default.",
        default_text: "none",
    },
    ControlMeta {
        key: "radio_wheel",
        aliases: &[],
        label: "Radio / vehicle menu (in vehicle)",
        about: "While driving (keyboard_driving): D-pad Left, which is radio on foot and the indicator / vehicle menu at the wheel. Replaces that key's on-foot action in a vehicle. Unbound by default.",
        default_text: "none",
    },
    ControlMeta {
        key: "headlights",
        aliases: &[],
        label: "Headlights (in vehicle)",
        about: "While driving (keyboard_driving): toggles headlights (presses X; also duck if held). Replaces that key's on-foot action in a vehicle. Unbound by default.",
        default_text: "none",
    },
    ControlMeta {
        key: "left_stick_drag",
        aliases: &[],
        label: "Puzzle drag: left stick (hold)",
        about: "For left-stick puzzles, hold the binding and move the mouse. Releasing it centers the stick. Classic PC uses Mouse4.",
        default_text: "none",
    },
    ControlMeta {
        key: "right_stick_drag",
        aliases: &[],
        label: "Puzzle drag: right stick (R icon)",
        about: "When a puzzle shows the R stick icon, hold R or Mouse5 and move the mouse. Releasing it centers the stick. The binding can be changed here.",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_throttle_up",
        aliases: &["flightthrottleup"],
        label: "Aircraft: throttle up / climb",
        about: "Pilot seat only: plane throttle, helicopter climb (Right Trigger). Replaces the key's normal action while flying. Unbound by default (Classic PC profile: W, Num+).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_throttle_down",
        aliases: &["flightthrottledown"],
        label: "Aircraft: throttle down / descend",
        about: "Pilot seat only: plane brake / reverse, helicopter descend (Left Trigger). Unbound by default (Classic PC profile: S, Num-).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_yaw_left",
        aliases: &["flightyawleft"],
        label: "Aircraft: yaw left (X)",
        about: "Pilot seat only: yaw / rudder left (sends X, the game's aircraft scheme). Unbound by default (Classic PC profile: A, Num7).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_yaw_right",
        aliases: &["flightyawright"],
        label: "Aircraft: yaw right (B)",
        about: "Pilot seat only: yaw / rudder right (sends B, the game's aircraft scheme). Unbound by default (Classic PC profile: D, Num9).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_pitch_down",
        aliases: &["flightpitchdown"],
        label: "Aircraft: pitch forward (nose down)",
        about: "Pilot seat only: left stick forward. Unbound by default (Classic PC profile: Num8, I).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_pitch_up",
        aliases: &["flightpitchup"],
        label: "Aircraft: pitch back (nose up)",
        about: "Pilot seat only: left stick back (lift off / climb). Unbound by default (Classic PC profile: Num5, K).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_roll_left",
        aliases: &["flightrollleft"],
        label: "Aircraft: roll left",
        about: "Pilot seat only: left stick left. Unbound by default (Classic PC profile: Num4, J).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_roll_right",
        aliases: &["flightrollright"],
        label: "Aircraft: roll right",
        about: "Pilot seat only: left stick right. Unbound by default (Classic PC profile: Num6, L).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_fire",
        aliases: &["flightfire"],
        label: "Aircraft: fire (RB)",
        about: "Pilot seat only: fire the aircraft's weapons (sends RB, the game's aircraft scheme). Unbound by default (Classic PC profile: Space, Num0).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_gear",
        aliases: &["flightgear"],
        label: "Aircraft: landing gear (L3)",
        about: "Pilot seat only: landing gear (sends Left Stick click). Unbound by default (Classic PC profile: G).",
        default_text: "none",
    },
    ControlMeta {
        key: "veh_gas",
        aliases: &[],
        label: "Driving: gas override (RT)",
        about: "Optional driving-only accelerator key (Right Trigger). When unbound, uses Move forward (W).",
        default_text: "none",
    },
    ControlMeta {
        key: "veh_brake",
        aliases: &[],
        label: "Driving: brake / reverse override (LT)",
        about: "Optional driving-only brake/reverse key (Left Trigger). When unbound, uses Move backward (S).",
        default_text: "none",
    },
    ControlMeta {
        key: "veh_lean_fwd",
        aliases: &[],
        label: "Driving: lean forward override (LS Up)",
        about: "Optional bike/boat lean-forward key while driving. When unbound, bikes/boats use Shift (cars leave Shift free).",
        default_text: "none",
    },
    ControlMeta {
        key: "veh_lean_back",
        aliases: &[],
        label: "Driving: lean back override (LS Down)",
        about: "Optional bike/boat lean-back key while driving. When unbound, bikes/boats use Ctrl (cars leave Ctrl free for phone Exit).",
        default_text: "none",
    },
];

const _: () = assert!(CONTROLS.len() <= 64);

/// The keys that fly an aircraft from the pilot's seat (`flight_*`,
/// `flight_gear` in `controls.ini`). All unbound by default (the Modern PC
/// profile): mouse & keyboard then flies as before, through the on-foot keys.
#[derive(Clone, Debug, Default, PartialEq)]
struct FlightBinds {
    throttle_up: Vec<u8>,
    throttle_down: Vec<u8>,
    yaw_left: Vec<u8>,
    yaw_right: Vec<u8>,
    pitch_down: Vec<u8>,
    pitch_up: Vec<u8>,
    roll_left: Vec<u8>,
    roll_right: Vec<u8>,
    fire: Vec<u8>,
    gear: Vec<u8>,
}

impl FlightBinds {
    fn all(&self) -> impl Iterator<Item = u8> + '_ {
        [
            &self.throttle_up,
            &self.throttle_down,
            &self.yaw_left,
            &self.yaw_right,
            &self.pitch_down,
            &self.pitch_up,
            &self.roll_left,
            &self.roll_right,
            &self.fire,
            &self.gear,
        ]
        .into_iter()
        .flatten()
        .copied()
    }

    /// Any flight key is bound: only then is the pilot's seat read and flown.
    fn any(&self) -> bool {
        self.all().next().is_some()
    }

    fn claims(&self, vk: u8) -> bool {
        self.all().any(|k| k == vk)
    }
}

const MB_LEFT: u32 = 1 << 0;
const MB_RIGHT: u32 = 1 << 1;
const MB_MIDDLE: u32 = 1 << 2;
const MB_X1: u32 = 1 << 3;
const MB_X2: u32 = 1 << 4;
const MB_WHEEL_UP: u32 = 1 << 5;
const MB_WHEEL_DOWN: u32 = 1 << 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToggleTarget {
    Button { bit: u32, scope: BindScope },
    Headlights,
    LeftTrigger(BindScope),
    RightTrigger(BindScope),
    LeftStickDrag,
    RightStickDrag,
    Walk,
}

/// The title's in-game controller layout that a `controls.ini` profile targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadLayout {
    /// Title's Default layout (`Classic PC` preset): `B` toggles headlights (`X` is door shove).
    Default,
    /// Title's Classic layout (`Modern PC` preset): `X` toggles headlights (`B` is door shove).
    Classic,
}

impl PadLayout {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Classic => "classic",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "classic" => Some(Self::Classic),
            _ => None,
        }
    }

    const fn headlights_button(self) -> u32 {
        match self {
            Self::Default => B,
            Self::Classic => X,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ToggleBind {
    index: u8,
    vks: Vec<u8>,
    target: ToggleTarget,
}

#[derive(Clone, Debug, PartialEq)]
struct Bindings {
    // Map of virtual key code -> button bit
    buttons: Vec<(u8, u32)>,
    /// Keys or side mouse buttons that press LS + RS simultaneously (Focus / Special).
    focus_vks: Vec<u8>,
    left_trigger_vks: Vec<u8>,
    right_trigger_vks: Vec<u8>,
    move_up: Vec<u8>,
    move_down: Vec<u8>,
    move_left: Vec<u8>,
    move_right: Vec<u8>,
    /// Vehicle handbrake key(s) when `keyboard_driving = 1` (default Space -> Xbox A,
    /// yielding back to Xbox X in Cinematic Camera so holding Space enables Auto Drive).
    handbrake_vks: Vec<u8>,
    /// Modifier held under `LARP_MOUSE_CAMERA=direct` to steer the analog Right Stick
    /// with the mouse (carjacking, lockpicking, fishing; default Alt).
    right_stick_mouse_vk: u8,
    /// Held: walk (the left stick shortened to `walk_scale`). None unless
    /// `walk` in controls.ini or `LARP_WALK_KEY` names keys.
    walk_vks: Vec<u8>,
    /// Held while driving (`keyboard_driving`): sounds the horn (presses LS). None by default.
    horn_vks: Vec<u8>,
    /// Held while driving: radio / vehicle menu (presses D-pad Left). None by default.
    radio_vks: Vec<u8>,
    /// Held while driving: headlights / duck (`pad_layout.headlights_button()`:
    /// `B` on Classic PC / Default game layout, `X` on Modern PC / Classic game layout).
    /// None by default.
    headlights_vks: Vec<u8>,
    /// Title controller layout targeted by the active bindings (`Default` -> `B`,
    /// `Classic` -> `X` for `headlights_vks` while driving).
    pad_layout: PadLayout,
    /// Optional driving-only overrides (default empty -> fall back to `move_*` / bike `Shift`/`Ctrl`).
    veh_gas_vks: Vec<u8>,
    veh_brake_vks: Vec<u8>,
    veh_lean_fwd_vks: Vec<u8>,
    veh_lean_back_vks: Vec<u8>,
    /// Held: the mouse places the left / right stick (puzzle drag). None by default.
    left_drag_vks: Vec<u8>,
    right_drag_vks: Vec<u8>,
    /// Pilot-seat keys. None by default.
    flight: FlightBinds,
    /// Bitmask into `CONTROLS` for Hold -> Toggle controls.
    toggle_mask: u64,
    /// Per-control toggle target and VK list (empty by default).
    toggle_binds: Vec<ToggleBind>,
    /// Custom trigger analog press strength (`0.10..=1.0`, default `1.0`).
    analog_lt: f32,
    analog_rt: f32,
}

impl Bindings {
    fn claims_vk(&self, vk: u8) -> bool {
        if vk == 0 {
            return false;
        }
        self.buttons.iter().any(|&(k, _)| k == vk)
            || self.focus_vks.contains(&vk)
            || self.left_trigger_vks.contains(&vk)
            || self.right_trigger_vks.contains(&vk)
            || self.move_up.contains(&vk)
            || self.move_down.contains(&vk)
            || self.move_left.contains(&vk)
            || self.move_right.contains(&vk)
            || self.handbrake_vks.contains(&vk)
            || self.right_stick_mouse_vk == vk
            || self.walk_vks.contains(&vk)
            || self.horn_vks.contains(&vk)
            || self.radio_vks.contains(&vk)
            || self.headlights_vks.contains(&vk)
            || self.veh_gas_vks.contains(&vk)
            || self.veh_brake_vks.contains(&vk)
            || self.veh_lean_fwd_vks.contains(&vk)
            || self.veh_lean_back_vks.contains(&vk)
            || self.left_drag_vks.contains(&vk)
            || self.right_drag_vks.contains(&vk)
            || self.flight.claims(vk)
    }
}

fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b);
        }
    }
    if let Some(hex) = s.strip_prefix("0X") {
        if let Ok(v) = u8::from_str_radix(hex, 16) {
            return Some(v);
        }
    }
    match s.as_str() {
        "MOUSE1" | "LMB" | "LEFTMOUSE" => Some(0x01),
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => Some(0x02),
        "MOUSE3" | "MMB" => Some(0x04),
        "MOUSE4" | "XBUTTON1" => Some(0x05),
        "MOUSE5" | "XBUTTON2" => Some(0x06),
        "WHEELUP" | "MWHEELUP" | "MOUSEWHEELUP" => Some(VK_WHEEL_UP),
        "WHEELDOWN" | "MWHEELDOWN" | "MOUSEWHEELDOWN" => Some(VK_WHEEL_DOWN),
        "OEM102" | "OEM_102" | "ISO_BACKSLASH" => Some(0xE2),
        "SPACE" | "SPACEBAR" => Some(0x20),
        "SHIFT" => Some(0x10),
        "LSHIFT" | "LEFT_SHIFT" | "LEFTSHIFT" => Some(0xA0),
        "RSHIFT" | "RIGHT_SHIFT" | "RIGHTSHIFT" => Some(0xA1),
        "CTRL" | "CONTROL" => Some(0x11),
        "LCTRL" | "LCONTROL" | "LEFT_CTRL" | "LEFTCTRL" => Some(0xA2),
        "RCTRL" | "RCONTROL" | "RIGHT_CTRL" | "RIGHTCTRL" => Some(0xA3),
        "ALT" | "MENU" => Some(0x12),
        "LALT" | "LMENU" | "LEFT_ALT" | "LEFTALT" => Some(0xA4),
        "RALT" | "RMENU" | "RIGHT_ALT" | "RIGHTALT" => Some(0xA5),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "UP" | "ARROW_UP" => Some(0x26),
        "DOWN" | "ARROW_DOWN" => Some(0x28),
        "LEFT" | "ARROW_LEFT" => Some(0x25),
        "RIGHT" | "ARROW_RIGHT" => Some(0x27),
        "CAPSLOCK" | "CAPS" => Some(0x14),
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "F1" => Some(0x70),
        "F2" => Some(0x71),
        "F3" => Some(0x72),
        "F4" => Some(0x73),
        "F5" => Some(0x74),
        "F6" => Some(0x75),
        "F7" => Some(0x76),
        "F8" => Some(0x77),
        "F9" => Some(0x78),
        "F10" => Some(0x79),
        "F11" => Some(0x7A),
        "F12" => Some(0x7B),
        "NUM0" | "NUMPAD0" => Some(0x60),
        "NUM1" | "NUMPAD1" => Some(0x61),
        "NUM2" | "NUMPAD2" => Some(0x62),
        "NUM3" | "NUMPAD3" => Some(0x63),
        "NUM4" | "NUMPAD4" => Some(0x64),
        "NUM5" | "NUMPAD5" => Some(0x65),
        "NUM6" | "NUMPAD6" => Some(0x66),
        "NUM7" | "NUMPAD7" => Some(0x67),
        "NUM8" | "NUMPAD8" => Some(0x68),
        "NUM9" | "NUMPAD9" => Some(0x69),
        "NUMMULTIPLY" | "NUMPADMULTIPLY" | "NUM*" => Some(0x6A),
        "NUMADD" | "NUMPADADD" | "NUMPLUS" | "NUM+" => Some(0x6B),
        "NUMSUBTRACT" | "NUMPADSUBTRACT" | "NUMMINUS" | "NUM-" => Some(0x6D),
        "NUMDECIMAL" | "NUMPADDECIMAL" | "NUM." => Some(0x6E),
        "NUMDIVIDE" | "NUMPADDIVIDE" | "NUM/" => Some(0x6F),
        "MINUS" | "-" => Some(0xBD),
        "EQUALS" | "PLUS" | "=" => Some(0xBB),
        "COMMA" | "," => Some(0xBC),
        "PERIOD" | "DOT" | "." => Some(0xBE),
        "SLASH" | "/" => Some(0xBF),
        "SEMICOLON" | ";" => Some(0xBA),
        "LBRACKET" | "[" => Some(0xDB),
        "RBRACKET" | "]" => Some(0xDD),
        "BACKSLASH" | "\\" => Some(0xDC),
        "GRAVE" | "TILDE" | "`" => Some(0xC0),
        "QUOTE" | "'" => Some(0xDE),
        _ => None,
    }
}

pub(crate) fn vk_name(vk: u8) -> String {
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    match vk {
        0x01 => "Mouse1".to_owned(),
        0x02 => "Mouse2".to_owned(),
        0x04 => "Mouse3".to_owned(),
        0x05 => "Mouse4".to_owned(),
        0x06 => "Mouse5".to_owned(),
        VK_WHEEL_UP => "WheelUp".to_owned(),
        VK_WHEEL_DOWN => "WheelDown".to_owned(),
        0xE2 => "OEM102".to_owned(),
        0x20 => "Space".to_owned(),
        0x10 => "Shift".to_owned(),
        0xA0 => "LShift".to_owned(),
        0xA1 => "RShift".to_owned(),
        0x11 => "Ctrl".to_owned(),
        0xA2 => "LCtrl".to_owned(),
        0xA3 => "RCtrl".to_owned(),
        0x12 => "Alt".to_owned(),
        0xA4 => "LAlt".to_owned(),
        0xA5 => "RAlt".to_owned(),
        0x09 => "Tab".to_owned(),
        0x0D => "Enter".to_owned(),
        0x1B => "Esc".to_owned(),
        0x08 => "Backspace".to_owned(),
        0x26 => "Up".to_owned(),
        0x28 => "Down".to_owned(),
        0x25 => "Left".to_owned(),
        0x27 => "Right".to_owned(),
        0x14 => "CapsLock".to_owned(),
        0x2D => "Insert".to_owned(),
        0x2E => "Delete".to_owned(),
        0x24 => "Home".to_owned(),
        0x23 => "End".to_owned(),
        0x21 => "PageUp".to_owned(),
        0x22 => "PageDown".to_owned(),
        0x70..=0x7B => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x6A => "NumMultiply".to_owned(),
        0x6B => "NumAdd".to_owned(),
        0x6D => "NumSubtract".to_owned(),
        0x6E => "NumDecimal".to_owned(),
        0x6F => "NumDivide".to_owned(),
        0xBD => "Minus".to_owned(),
        0xBB => "Equals".to_owned(),
        0xBC => "Comma".to_owned(),
        0xBE => "Period".to_owned(),
        0xBF => "Slash".to_owned(),
        0xBA => "Semicolon".to_owned(),
        0xDB => "LBracket".to_owned(),
        0xDD => "RBracket".to_owned(),
        0xDC => "Backslash".to_owned(),
        0xC0 => "Grave".to_owned(),
        0xDE => "Quote".to_owned(),
        other => format!("0x{other:02X}"),
    }
}

fn normalize_rebind_vk(vk: u8) -> u8 {
    match vk {
        0xA0 | 0xA1 => 0x10, // LShift / RShift -> Shift
        0xA2 | 0xA3 => 0x11, // LCtrl / RCtrl -> Ctrl
        0xA4 | 0xA5 => 0x12, // LAlt / RAlt -> Alt
        other => other,
    }
}

pub(crate) fn normalize_key_vk(vk: u8) -> u8 {
    normalize_rebind_vk(vk)
}

pub(crate) fn any_rebind_mouse_held() -> bool {
    REBIND_MOUSE_HELD.load(Ordering::Relaxed) != 0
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
        0x20 => "SPACE".to_owned(),
        0x10 | 0xA0 | 0xA1 => "SHIFT".to_owned(),
        0x11 | 0xA2 | 0xA3 => "CTRL".to_owned(),
        0x12 | 0xA4 | 0xA5 => "ALT".to_owned(),
        0x09 => "TAB".to_owned(),
        0x0D => "ENTER".to_owned(),
        0x1B => "ESC".to_owned(),
        0x08 => "BKSP".to_owned(),
        0x26 => "↑".to_owned(),
        0x28 => "↓".to_owned(),
        0x25 => "←".to_owned(),
        0x27 => "→".to_owned(),
        0x14 => "CAPS".to_owned(),
        0x2D => "INS".to_owned(),
        0x2E => "DEL".to_owned(),
        0x24 => "HOME".to_owned(),
        0x23 => "END".to_owned(),
        0x21 => "PGUP".to_owned(),
        0x22 => "PGDN".to_owned(),
        0x70..=0x7B => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("N{}", vk - 0x60),
        0x6A => "N*".to_owned(),
        0x6B => "N+".to_owned(),
        0x6D => "N-".to_owned(),
        0x6E => "N.".to_owned(),
        0x6F => "N/".to_owned(),
        0xE2 => "\\|".to_owned(),
        0xBD => "-".to_owned(),
        0xBB => "=".to_owned(),
        0xBC => ",".to_owned(),
        0xBE => ".".to_owned(),
        0xBF => "/".to_owned(),
        0xBA => ";".to_owned(),
        0xDB => "[".to_owned(),
        0xDD => "]".to_owned(),
        0xDC => "\\".to_owned(),
        0xC0 => "`".to_owned(),
        0xDE => "'".to_owned(),
        _ => vk_name(vk).to_ascii_uppercase(),
    }
}

pub(crate) fn control_scope(control_key: &str) -> BindScope {
    if control_key.starts_with("flight_") {
        BindScope::Flying
    } else if matches!(
        control_key,
        "handbrake"
            | "horn"
            | "radio_wheel"
            | "headlights"
            | "veh_gas"
            | "veh_brake"
            | "veh_lean_fwd"
            | "veh_lean_back"
    ) {
        BindScope::Driving
    } else {
        BindScope::Global
    }
}

fn toggle_target_for(control_key: &str) -> Option<ToggleTarget> {
    match control_key {
        "sprint" => Some(ToggleTarget::Button { bit: A, scope: BindScope::Global }),
        "jump" => Some(ToggleTarget::Button { bit: X, scope: BindScope::Global }),
        "reload" => Some(ToggleTarget::Button { bit: B, scope: BindScope::Global }),
        "enter_vehicle" => Some(ToggleTarget::Button { bit: Y, scope: BindScope::Global }),
        "interact" | "dpad_right" => Some(ToggleTarget::Button { bit: RIGHT, scope: BindScope::Global }),
        "weapon_wheel" => Some(ToggleTarget::Button { bit: LEFT_SHOULDER, scope: BindScope::Global }),
        "cover" => Some(ToggleTarget::Button { bit: RIGHT_SHOULDER, scope: BindScope::Global }),
        "crouch" => Some(ToggleTarget::Button { bit: LEFT_STICK, scope: BindScope::Global }),
        "look_behind" => Some(ToggleTarget::Button { bit: RIGHT_STICK, scope: BindScope::Global }),
        "focus" => Some(ToggleTarget::Button { bit: LEFT_STICK | RIGHT_STICK, scope: BindScope::Global }),
        "view" => Some(ToggleTarget::Button { bit: VIEW, scope: BindScope::Global }),
        "dpad_up" => Some(ToggleTarget::Button { bit: UP, scope: BindScope::Global }),
        "dpad_down" => Some(ToggleTarget::Button { bit: DOWN, scope: BindScope::Global }),
        "dpad_left" => Some(ToggleTarget::Button { bit: LEFT, scope: BindScope::Global }),
        "aim_key" => Some(ToggleTarget::LeftTrigger(BindScope::Global)),
        "shoot_key" => Some(ToggleTarget::RightTrigger(BindScope::Global)),
        "walk" => Some(ToggleTarget::Walk),
        "handbrake" => Some(ToggleTarget::Button { bit: A, scope: BindScope::Driving }),
        "horn" => Some(ToggleTarget::Button { bit: LEFT_STICK, scope: BindScope::Driving }),
        "radio_wheel" => Some(ToggleTarget::Button { bit: LEFT, scope: BindScope::Driving }),
        "headlights" => Some(ToggleTarget::Headlights),
        "veh_brake" => Some(ToggleTarget::LeftTrigger(BindScope::Driving)),
        "veh_gas" => Some(ToggleTarget::RightTrigger(BindScope::Driving)),
        "left_stick_drag" => Some(ToggleTarget::LeftStickDrag),
        "right_stick_drag" => Some(ToggleTarget::RightStickDrag),
        "flight_throttle_down" => Some(ToggleTarget::LeftTrigger(BindScope::Flying)),
        "flight_throttle_up" => Some(ToggleTarget::RightTrigger(BindScope::Flying)),
        "flight_yaw_left" => Some(ToggleTarget::Button { bit: X, scope: BindScope::Flying }),
        "flight_yaw_right" => Some(ToggleTarget::Button { bit: B, scope: BindScope::Flying }),
        "flight_fire" => Some(ToggleTarget::Button { bit: RIGHT_SHOULDER, scope: BindScope::Flying }),
        "flight_gear" => Some(ToggleTarget::Button { bit: LEFT_STICK, scope: BindScope::Flying }),
        _ => None,
    }
}

pub(crate) fn is_toggleable(control_key: &str) -> bool {
    toggle_target_for(control_key).is_some()
}

fn step_toggle_mask(raw_down: u64, enabled: u64, prev: u64, latched: u64) -> (u64, u64, u64) {
    let down = raw_down & enabled;
    let rising = down & !(prev & enabled);
    let next_latched = (latched & enabled) ^ rising;
    let effective = next_latched & !down;
    // Note: while physically held, direct eval already activates the control;
    // once released, `next_latched` keeps it active until the next rising press.
    (next_latched | effective, down, next_latched)
}

pub(crate) fn parse_ini_text(text: &str) -> HashMap<String, String> {
    let mut custom = HashMap::new();
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let t = line.split([';', '#']).next().unwrap_or("").trim();
        if t.is_empty() || t.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim().trim_start_matches('\u{FEFF}').to_ascii_lowercase();
            let val = v.trim().to_owned();
            if !key.is_empty() && !val.is_empty() {
                custom.insert(key, val);
            }
        }
    }
    custom
}

/// The text of the `controls.ini` at `path`, or none when it cannot be read:
/// UTF-16 by its byte order mark (LE or BE), else UTF-8 with any byte that
/// is not (a code page's accented letter in a comment) replaced. The keys
/// and values are ASCII, so no binding is lost to the encoding.
fn read_controls(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| decode_controls(&bytes))
}

/// A `controls.ini`'s bytes as text, as [`read_controls`] decodes them.
pub(crate) fn decode_controls(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn key_held(keys: &[KeyState], vk: u8) -> bool {
    // `gameinput::host::keys()` intentionally omits generic VK_SHIFT/CONTROL/MENU
    // (0x10..=0x12) and reports left/right virtual keys (0xA0..=0xA5) instead.
    match vk {
        0x10 => keys.iter().any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1)),
        0x11 => keys.iter().any(|k| matches!(k.virtual_key, 0x11 | 0xA2 | 0xA3)),
        0x12 => keys.iter().any(|k| matches!(k.virtual_key, 0x12 | 0xA4 | 0xA5)),
        _ => keys.iter().any(|k| k.virtual_key == vk),
    }
}

struct LiveStore {
    path: PathBuf,
    raw_text: String,
    entries: HashMap<String, String>,
    bindings: Arc<Bindings>,
    sens: f32,
    invert_y: bool,
    wheel_invert: bool,
    vehicle_auto_center: AutoCenterMode,
    keyboard_driving: bool,
    smooth_steering_ms: Option<f32>,
    flight_mouse: bool,
    lmb_melee: bool,
    walk_scale: f32,
    enabled: bool,
    profile: Profile,
}

/// The places a `controls.ini` is looked for, in order: `searched` (the
/// environment's, the Larp folder's, the folder of `larp.exe`, the working
/// folder), then the folder of the title's `settings.ini` (its data folder,
/// by `LARP_DATA_DIR` or in the user's folder), each place once (the folder
/// of `larp.exe` is often the working folder).
/// The first of `candidates` that can be read, with its text (an empty
/// file counts: it is the user's, and says "no custom keys"); and the
/// places tried, in order, up to and with it.
fn first_controls(candidates: &[PathBuf]) -> (Option<(PathBuf, String)>, Vec<String>) {
    let mut tried = Vec::new();
    for path in candidates {
        tried.push(path.display().to_string());
        if let Some(text) = read_controls(path) {
            return (Some((path.clone(), text)), tried);
        }
    }
    (None, tried)
}

fn controls_candidates(mut searched: Vec<PathBuf>, settings: &std::path::Path) -> Vec<PathBuf> {
    if let Some(dir) = settings.parent().filter(|d| !d.as_os_str().is_empty()) {
        searched.push(dir.join("controls.ini"));
    }
    let mut seen = std::collections::HashSet::new();
    searched.retain(|p| seen.insert(place_key(p)));
    searched
}

/// What makes two candidate paths one place on Windows: its paths ignore
/// case and take either slash, so `C:\Games\Larp` and `c:/games/larp` name
/// the same folder.
fn place_key(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn default_controls_save_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("LARP_CONTROLS_INI") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin) = exe.parent() {
            if bin
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
                && let Some(root) = bin.parent()
            {
                return root.join("controls.ini");
            }
            return bin.join("controls.ini");
        }
    }
    PathBuf::from("controls.ini")
}

/// The walk keys: `walk` in controls.ini, else `LARP_WALK_KEY`, else none.
fn walk_keys(custom: &HashMap<String, String>) -> Vec<u8> {
    let raw = custom
        .get("walk")
        .cloned()
        .or_else(|| std::env::var("LARP_WALK_KEY").ok())
        .unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("unbound")
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        if let Some(vk) = parse_vk(part.trim())
            && !out.contains(&vk)
        {
            out.push(vk);
        }
    }
    out
}

fn key_list(custom: &HashMap<String, String>, names: &[&str], default: u8) -> Vec<u8> {
    for &name in names {
        if let Some(raw) = custom.get(name) {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unbound") {
                return Vec::new();
            }
            let mut parsed = Vec::new();
            for part in trimmed.split(',') {
                if let Some(vk) = parse_vk(part.trim())
                    && !parsed.contains(&vk)
                {
                    parsed.push(vk);
                }
            }
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    vec![default]
}

fn build_bindings(custom: &HashMap<String, String>) -> Bindings {
    let key_for = |names: &[&str], default: u8| -> Vec<u8> {
        for &name in names {
            if let Some(raw) = custom.get(name) {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("none")
                    || trimmed.eq_ignore_ascii_case("unbound")
                {
                    return Vec::new();
                }
                let parsed: Vec<u8> = trimmed
                    .split(',')
                    .filter_map(|part| parse_vk(part.trim()))
                    .collect();
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
        vec![default]
    };

    // Supports both larp controls.ini names (sprint, jump, enter_vehicle, ...)
    // and Darner bindings.ini names (A, X, Y, B, LB, RB, LS, RS, Menu, View, DpadUp, MoveUp, ...),
    // including comma-separated multi-key binds (e.g. `A = Shift, Enter`).
    let mut buttons: Vec<(u8, u32)> = Vec::new();
    let mut push_bind = |names: &[&str], default: u8, bit: u32| {
        for vk in key_for(names, default) {
            buttons.push((vk, bit));
        }
    };
    push_bind(&["menu", "start"], 0x1B, MENU);
    push_bind(&["pause"], b'P', MENU);
    push_bind(&["view", "back", "select"], b'V', VIEW);
    push_bind(&["map"], b'M', MENU);
    push_bind(&["a", "sprint"], 0x10, A);
    push_bind(&["confirm"], 0x0D, A);
    push_bind(&["x", "jump"], 0x20, X);
    push_bind(&["b", "reload"], b'R', B);
    push_bind(&["cancel"], 0x08, B);
    push_bind(&["y", "enter_vehicle"], b'F', Y);
    push_bind(&["interact"], b'E', RIGHT);
    push_bind(&["lb", "weapon_wheel"], 0x09, LEFT_SHOULDER);
    push_bind(&["rb", "cover"], b'Q', RIGHT_SHOULDER);
    push_bind(&["ls", "crouch"], 0x11, LEFT_STICK);
    push_bind(&["rs", "look_behind"], b'C', RIGHT_STICK);
    push_bind(&["dpadup", "dpad_up"], 0x26, UP);
    push_bind(&["dpaddown", "dpad_down"], 0x28, DOWN);
    push_bind(&["dpadleft", "dpad_left"], 0x25, LEFT);
    push_bind(&["dpadright", "dpad_right"], 0x27, RIGHT);
    // `melee`: more keys for X beside jump's, none by default.
    for vk in key_for(&["melee"], 0) {
        if vk != 0 {
            buttons.push((vk, X));
        }
    }

    let single_key = |names: &[&str], default: u8| -> u8 {
        for &name in names {
            if let Some(raw) = custom.get(name) {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("none")
                    || trimmed.eq_ignore_ascii_case("unbound")
                {
                    return 0;
                }
                if let Some(vk) = trimmed.split(',').find_map(|part| parse_vk(part.trim())) {
                    return vk;
                }
            }
        }
        default
    };

    // Keys that are unbound unless the file names them.
    let optional_keys = |names: &[&str]| -> Vec<u8> {
        key_for(names, 0).into_iter().filter(|&vk| vk != 0).collect()
    };

    let left_trigger_vks = key_for(&["lt", "aim_key"], b'Z');
    let right_trigger_vks = key_for(&["rt", "shoot_key"], b'X');
    let move_up = key_list(custom, &["moveup", "move_up"], b'W');
    let move_down = key_list(custom, &["movedown", "move_down"], b'S');
    let move_left = key_list(custom, &["moveleft", "move_left"], b'A');
    let move_right = key_list(custom, &["moveright", "move_right"], b'D');
    let handbrake_vks = key_for(&["handbrake"], 0x20);
    let focus_vks = key_for(&["focus"], 0x14);
    let right_stick_mouse_vk = single_key(&["rightstickmouse", "right_stick_mouse"], 0x12);
    let walk_vks = walk_keys(custom);
    let horn_vks = optional_keys(&["horn"]);
    let radio_vks = optional_keys(&["radio_wheel"]);
    let headlights_vks = optional_keys(&["headlights"]);
    let veh_gas_vks = optional_keys(&["veh_gas"]);
    let veh_brake_vks = optional_keys(&["veh_brake"]);
    let veh_lean_fwd_vks = optional_keys(&["veh_lean_fwd"]);
    let veh_lean_back_vks = optional_keys(&["veh_lean_back"]);
    let left_drag_vks = optional_keys(&["left_stick_drag"]);
    let right_drag_vks = optional_keys(&["right_stick_drag"]);
    let flight = FlightBinds {
        throttle_up: optional_keys(&["flight_throttle_up", "flightthrottleup"]),
        throttle_down: optional_keys(&["flight_throttle_down", "flightthrottledown"]),
        yaw_left: optional_keys(&["flight_yaw_left", "flightyawleft"]),
        yaw_right: optional_keys(&["flight_yaw_right", "flightyawright"]),
        pitch_down: optional_keys(&["flight_pitch_down", "flightpitchdown"]),
        pitch_up: optional_keys(&["flight_pitch_up", "flightpitchup"]),
        roll_left: optional_keys(&["flight_roll_left", "flightrollleft"]),
        roll_right: optional_keys(&["flight_roll_right", "flightrollright"]),
        fire: optional_keys(&["flight_fire", "flightfire"]),
        gear: optional_keys(&["flight_gear", "flightgear"]),
    };
    let user_claims = |vk: u8| -> bool {
        buttons.iter().any(|&(k, _)| k == vk)
            || focus_vks.contains(&vk)
            || left_trigger_vks.contains(&vk)
            || right_trigger_vks.contains(&vk)
            || move_up.contains(&vk)
            || move_down.contains(&vk)
            || move_left.contains(&vk)
            || move_right.contains(&vk)
            || handbrake_vks.contains(&vk)
            || right_stick_mouse_vk == vk
            || walk_vks.contains(&vk)
            || horn_vks.contains(&vk)
            || radio_vks.contains(&vk)
            || headlights_vks.contains(&vk)
            || veh_gas_vks.contains(&vk)
            || veh_brake_vks.contains(&vk)
            || veh_lean_fwd_vks.contains(&vk)
            || veh_lean_back_vks.contains(&vk)
            || left_drag_vks.contains(&vk)
            || right_drag_vks.contains(&vk)
            || flight.claims(vk)
    };
    let extra_dpad: Vec<(u8, u32)> = [(b'1', UP), (b'2', DOWN), (b'3', LEFT), (b'4', RIGHT)]
        .into_iter()
        .filter(|&(vk, _)| !user_claims(vk))
        .collect();
    buttons.extend(extra_dpad);
    let pad_layout = resolve_pad_layout(custom, &buttons);

    let on_word = |v: &str| {
        let low = v.trim();
        low == "1" || low.eq_ignore_ascii_case("true") || low.eq_ignore_ascii_case("on")
    };
    let mut toggle_mask = 0u64;
    let mut toggle_binds = Vec::new();
    for (idx, meta) in CONTROLS.iter().enumerate() {
        let Some(target) = toggle_target_for(meta.key) else { continue };
        let tkey = format!("toggle_{}", meta.key);
        if custom.get(&tkey).is_some_and(|v| on_word(v)) {
            let vks = match meta.key {
                "sprint" => key_for(&["a", "sprint"], 0x10),
                "jump" => key_for(&["x", "jump"], 0x20),
                "reload" => key_for(&["b", "reload"], b'R'),
                "enter_vehicle" => key_for(&["y", "enter_vehicle"], b'F'),
                "interact" => key_for(&["interact"], b'E'),
                "weapon_wheel" => key_for(&["lb", "weapon_wheel"], 0x09),
                "cover" => key_for(&["rb", "cover"], b'Q'),
                "crouch" => key_for(&["ls", "crouch"], 0x11),
                "look_behind" => key_for(&["rs", "look_behind"], b'C'),
                "focus" => focus_vks.clone(),
                "view" => key_for(&["view", "back", "select"], b'V'),
                "dpad_up" => key_for(&["dpadup", "dpad_up"], 0x26),
                "dpad_down" => key_for(&["dpaddown", "dpad_down"], 0x28),
                "dpad_left" => key_for(&["dpadleft", "dpad_left"], 0x25),
                "dpad_right" => key_for(&["dpadright", "dpad_right"], 0x27),
                "aim_key" => left_trigger_vks.clone(),
                "shoot_key" => right_trigger_vks.clone(),
                "walk" => walk_vks.clone(),
                "handbrake" => handbrake_vks.clone(),
                "horn" => horn_vks.clone(),
                "radio_wheel" => radio_vks.clone(),
                "headlights" => headlights_vks.clone(),
                "veh_brake" => veh_brake_vks.clone(),
                "veh_gas" => veh_gas_vks.clone(),
                "left_stick_drag" => left_drag_vks.clone(),
                "right_stick_drag" => right_drag_vks.clone(),
                "flight_throttle_down" => flight.throttle_down.clone(),
                "flight_throttle_up" => flight.throttle_up.clone(),
                "flight_yaw_left" => flight.yaw_left.clone(),
                "flight_yaw_right" => flight.yaw_right.clone(),
                "flight_fire" => flight.fire.clone(),
                "flight_gear" => flight.gear.clone(),
                _ => Vec::new(),
            };
            toggle_mask |= 1u64 << idx;
            toggle_binds.push(ToggleBind { index: idx as u8, vks, target });
        }
    }
    let parse_pct = |key: &str| -> f32 {
        let pct = custom
            .get(key)
            .and_then(|s| s.trim().trim_end_matches('%').parse::<u8>().ok())
            .unwrap_or(100)
            .clamp(10, 100);
        f32::from(pct) / 100.0
    };

    Bindings {
        buttons,
        focus_vks,
        left_trigger_vks,
        right_trigger_vks,
        move_up,
        move_down,
        move_left,
        move_right,
        handbrake_vks,
        right_stick_mouse_vk,
        walk_vks,
        horn_vks,
        radio_vks,
        headlights_vks,
        pad_layout,
        veh_gas_vks,
        veh_brake_vks,
        veh_lean_fwd_vks,
        veh_lean_back_vks,
        left_drag_vks,
        right_drag_vks,
        flight,
        toggle_mask,
        toggle_binds,
        analog_lt: parse_pct("analog_lt"),
        analog_rt: parse_pct("analog_rt"),
    }
}

/// Resolves which title controller layout (`Default` vs `Classic`) the active
/// bindings target, so vehicle `headlights` emits the matching pad button
/// (`B` on Default, `X` on Classic):
/// 1. Explicit `pad_layout` key (`default` / `classic`).
/// 2. Explicit preset `profile` (`classic` -> Default, `modern` -> Classic),
///    preserving layout identity even if all sentinel keys are rebound.
/// 3. Key-binding heuristics for bare or `profile = custom` configs without
///    `pad_layout`: `Space`, `Shift` (generic / `VK_LSHIFT` / `VK_RSHIFT`),
///    `Ctrl`, and `R` / `E` / `B`, defaulting to `PadLayout::Classic` (Modern PC).
fn resolve_pad_layout(custom: &HashMap<String, String>, buttons: &[(u8, u32)]) -> PadLayout {
    if let Some(layout) = custom.get("pad_layout").and_then(|v| PadLayout::parse(v)) {
        return layout;
    }
    if let Some(layout) = custom
        .get("profile")
        .and_then(|v| Profile::parse(v))
        .and_then(Profile::pad_layout)
    {
        return layout;
    }
    let has = |vk: u8, bit: u32| buttons.iter().any(|&(k, b)| k == vk && b == bit);
    let any_shift = |bit: u32| has(0x10, bit) || has(0xA0, bit) || has(0xA1, bit);
    let any_ctrl = |bit: u32| has(0x11, bit) || has(0xA2, bit) || has(0xA3, bit);

    let space_a = has(0x20, A);
    let space_x = has(0x20, X);
    if space_a != space_x {
        return if space_a { PadLayout::Default } else { PadLayout::Classic };
    }

    let shift_ls = any_shift(LEFT_STICK);
    let shift_a = any_shift(A);
    if shift_ls != shift_a {
        return if shift_ls { PadLayout::Default } else { PadLayout::Classic };
    }

    let ctrl_b = any_ctrl(B);
    let ctrl_ls = any_ctrl(LEFT_STICK);
    if ctrl_b != ctrl_ls {
        return if ctrl_b { PadLayout::Default } else { PadLayout::Classic };
    }

    if has(b'R', B) || has(b'E', RIGHT) {
        PadLayout::Classic
    } else if has(b'B', X) || has(b'E', Y) {
        PadLayout::Default
    } else {
        PadLayout::Classic
    }
}

/// Updates `key = value` inside an INI text in place while preserving comments,
/// sections, and unrelated lines. Removes duplicate `aliases` so old alias keys
/// cannot shadow a newly edited value.
fn upsert_ini_key(text: &str, key: &str, aliases: &[&str], value: &str) -> String {
    let matches_target = |k: &str| -> bool {
        k.eq_ignore_ascii_case(key) || aliases.iter().any(|a| k.eq_ignore_ascii_case(a))
    };
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out_lines: Vec<String> = Vec::new();
    let mut replaced = false;
    for raw_line in text.trim_start_matches('\u{FEFF}').lines() {
        let trimmed = raw_line.trim();
        let code = trimmed.split([';', '#']).next().unwrap_or("").trim();
        if !code.is_empty()
            && !code.starts_with('[')
            && let Some((lhs, _)) = code.split_once('=')
            && matches_target(lhs.trim())
        {
            if !replaced {
                out_lines.push(format!("{key} = {value}"));
                replaced = true;
            }
            continue;
        }
        out_lines.push(raw_line.to_owned());
    }
    if !replaced {
        if out_lines.is_empty() {
            out_lines.push("# Mouse & Keyboard controls for larp (editable live via F10 -> Controls)".to_owned());
        }
        out_lines.push(format!("{key} = {value}"));
    }
    let mut joined = out_lines.join(eol);
    joined.push_str(eol);
    joined
}

fn save_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("ini.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

fn sync_atomics(s: &LiveStore) {
    SENS_BITS.store(s.sens.to_bits(), Ordering::Relaxed);
    INVERT_Y.store(s.invert_y, Ordering::Relaxed);
    WHEEL_INVERT.store(s.wheel_invert, Ordering::Relaxed);
    VEHICLE_AUTO_CENTER_MODE.store(s.vehicle_auto_center as u8, Ordering::Relaxed);
    crate::vehicle::set_auto_center_mode(s.vehicle_auto_center);
    KEYBOARD_DRIVING.store(s.keyboard_driving, Ordering::Relaxed);
    crate::vehicle::set_keyboard_driving(s.keyboard_driving);
    set_smooth_steering_ms(s.smooth_steering_ms);
    FLIGHT_MOUSE.store(s.flight_mouse, Ordering::Relaxed);
    LMB_MELEE.store(s.lmb_melee, Ordering::Relaxed);
    WALK_SCALE_BITS.store(s.walk_scale.to_bits(), Ordering::Relaxed);
    MNK_LIVE_ENABLED.store(s.enabled, Ordering::Relaxed);
    CONFIG_REV.fetch_add(1, Ordering::Release);
    STORE_INIT.store(true, Ordering::Release);
}

fn store() -> &'static Mutex<LiveStore> {
    static STORE: OnceLock<Mutex<LiveStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        let mut sens = std::env::var("LARP_MOUSE_SENS")
            .or_else(|_| std::env::var("DARNER_MOUSE_SENS"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.05)
            .unwrap_or(1.0);
        let mut invert_y = std::env::var("LARP_MOUSE_INVERT_Y")
            .or_else(|_| std::env::var("DARNER_MOUSE_INVERT_Y"))
            .is_ok_and(|v| v.trim() == "1");
        let mut wheel_inv = std::env::var("LARP_WHEEL_SCROLL_INVERT")
            .or_else(|_| std::env::var("DARNER_WHEEL_SCROLL_INVERT"))
            .is_ok_and(|v| v.trim() == "1");
        let mut auto_center = std::env::var("LARP_VEHICLE_AUTO_CENTER")
            .or_else(|_| std::env::var("DARNER_VEHICLE_AUTO_CENTER"))
            .ok()
            .and_then(|v| AutoCenterMode::parse(&v))
            .unwrap_or(AutoCenterMode::Auto);
        let mut enabled = controls_mode() != ControlsMode::Pad;

        let mut custom: HashMap<String, String> = HashMap::new();
        let mut raw_text = String::new();
        let mut loaded_path: Option<PathBuf> = None;
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(explicit) = std::env::var("LARP_CONTROLS_INI") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                candidates.push(PathBuf::from(trimmed));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(root) = exe.parent().and_then(|p| p.parent()) {
                candidates.push(root.join("controls.ini"));
                candidates.push(root.join("data").join("7952987A").join("controls.ini"));
            }
            if let Some(bin) = exe.parent() {
                candidates.push(bin.join("controls.ini"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("controls.ini"));
        }
        let candidates = controls_candidates(candidates, &crate::runtime::title().settings_file());
        let (found, tried) = first_controls(&candidates);
        if let Some((path, text)) = found {
            custom = parse_ini_text(&text);
            raw_text = text;
            tracing::info!(
                path = %path.display(),
                entries = custom.len(),
                "loaded custom controls.ini"
            );
            loaded_path = Some(path);
        }
        if loaded_path.is_none() {
            tracing::warn!(
                searched = %tried.join("; "),
                "no controls.ini found (default keybinds in use). To customise keys, copy controls.example.ini to controls.ini in your Larp folder (next to options.ini), or set LARP_CONTROLS_INI to its full path"
            );
        }

        if let Some(v) = custom
            .get("sensitivity")
            .or_else(|| custom.get("mouse_sensitivity"))
            .and_then(|s| s.parse::<f32>().ok())
        {
            if v.is_finite() && v >= 0.01 {
                sens = v;
            }
        }
        if let Some(v) = custom.get("invert_y") {
            invert_y = v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on");
        }
        if let Some(v) = custom.get("wheel_invert") {
            wheel_inv = v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on");
        }
        if let Some(v) = custom.get("vehicle_auto_center")
            && let Some(mode) = AutoCenterMode::parse(v)
        {
            auto_center = mode;
        }
        if controls_mode() == ControlsMode::Auto
            && let Some(v) = custom.get("enabled")
        {
            enabled = !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"));
        }
        let profile = load_profile(&mut raw_text, &mut custom);
        let on_off = |v: &str| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on");
        let keyboard_driving = if let Some(v) = custom.get("keyboard_driving") {
            on_off(v)
        } else if let Ok(v) = std::env::var("LARP_KEYBOARD_DRIVING") {
            on_off(v.trim())
        } else {
            // Native PC default: keyboard driving (W/S gas/brake, A/D steer, Space handbrake,
            // Space jump on boats) is always ON out of the box unless explicitly turned off.
            custom.insert("keyboard_driving".to_owned(), "1".to_owned());
            raw_text = upsert_ini_key(&raw_text, "keyboard_driving", &[], "1");
            true
        };
        let env_f32 = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
        };
        let lmb_melee = if let Some(v) = custom.get("lmb_melee") {
            on_off(v)
        } else if let Ok(v) = std::env::var("LARP_LMB_MELEE") {
            on_off(v.trim())
        } else {
            true
        };
        let ads_sens = custom
            .get("ads_sensitivity")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .or_else(|| env_f32("LARP_ADS_SENS"))
            .unwrap_or(1.0)
            .clamp(0.1, 2.0);
        let walk_scale = custom
            .get("walk_scale")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .or_else(|| env_f32("LARP_WALK_SCALE"))
            .unwrap_or(DEFAULT_WALK_SCALE)
            .clamp(0.1, 0.95);
        let flight_mouse = custom
            .get("flight_mouse")
            .map(|v| on_off(v))
            .unwrap_or_else(|| std::env::var("LARP_FLIGHT_MOUSE").is_ok_and(|v| on_off(v.trim())));
        let smooth_steering_ms = if let Some(v) = custom.get("smooth_steering") {
            parse_smooth_steering_ms(v)
        } else if let Ok(v) = std::env::var("LARP_SMOOTH_STEERING") {
            parse_smooth_steering_ms(&v)
        } else {
            // Native PC default: progressive A/D car & bike steering ON out of the box
            // (zero effect when using a physical controller; toggleable live in F10 -> Controls).
            Some(DEFAULT_STEERING_RAMP_MS)
        };
        let drag_range_override = custom
            .get("stick_drag_range")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .or_else(|| env_f32("LARP_STICK_DRAG_RANGE"))
            .map(|v| v.clamp(50.0, 5000.0));
        let wheel_phone_back = if let Some(v) = custom.get("wheel_phone_back") {
            on_off(v)
        } else if let Ok(v) = std::env::var("LARP_WHEEL_PHONE_BACK") {
            on_off(v.trim())
        } else {
            true
        };
        FLIGHT_MOUSE.store(flight_mouse, Ordering::Relaxed);
        set_smooth_steering_ms(smooth_steering_ms);
        DRAG_RANGE_BITS.store(drag_range_override.map_or(0, f32::to_bits), Ordering::Relaxed);
        WHEEL_PHONE_BACK.store(wheel_phone_back, Ordering::Relaxed);
        LMB_MELEE.store(lmb_melee, Ordering::Relaxed);
        ADS_SENS_BITS.store(ads_sens.to_bits(), Ordering::Relaxed);
        WALK_SCALE_BITS.store(walk_scale.to_bits(), Ordering::Relaxed);

        let bindings = Arc::new(build_bindings(&custom));
        if lmb_melee || ads_sens != 1.0 || !bindings.walk_vks.is_empty() || smooth_steering_ms.is_some() {
            tracing::info!(
                lmb_melee,
                ads_sensitivity = ads_sens,
                walk_keys = ?bindings.walk_vks.iter().map(|&vk| vk_name(vk)).collect::<Vec<_>>(),
                walk_scale,
                smooth_steering_ms,
                "mouse & keyboard extras on"
            );
        }
        if bindings.flight.any() || flight_mouse || !bindings.left_drag_vks.is_empty() || !bindings.right_drag_vks.is_empty() {
            let names = |vks: &[u8]| vks.iter().map(|&vk| vk_name(vk)).collect::<Vec<_>>();
            tracing::info!(
                left_stick_drag = ?names(&bindings.left_drag_vks),
                right_stick_drag = ?names(&bindings.right_drag_vks),
                stick_drag_range = drag_range_override.unwrap_or_else(|| drag_range_for(sens)),
                flight_keys = bindings.flight.any(),
                flight_mouse,
                "mouse & keyboard: puzzle drag / pilot-seat flight keys"
            );
        }
        tracing::info!(
            sensitivity = sens,
            invert_y,
            wheel_invert = wheel_inv,
            binds = bindings.buttons.len(),
            profile = profile.as_str(),
            keyboard_driving,
            smooth_steering_ms = ?smooth_steering_ms,
            vehicle_auto_center = auto_center.as_str(),
            flight_keys = bindings.flight.any(),
            flight_mouse,
            "mouse & keyboard native PC config ready (seamless KB+M <-> controller auto-handoff)"
        );

        let live = LiveStore {
            path: loaded_path.unwrap_or_else(default_controls_save_path),
            raw_text,
            entries: custom,
            bindings,
            sens,
            invert_y,
            wheel_invert: wheel_inv,
            vehicle_auto_center: auto_center,
            keyboard_driving,
            smooth_steering_ms,
            flight_mouse,
            lmb_melee,
            walk_scale,
            enabled,
            profile,
        };
        sync_atomics(&live);
        Mutex::new(live)
    })
}

/// Returns the active bindings snapshot (cached per thread via `CONFIG_REV` so
/// the 8 ms poll never contends on `store()` unless settings were edited).
fn load_config() -> Arc<Bindings> {
    if !STORE_INIT.load(Ordering::Acquire) {
        let _ = store();
    }
    thread_local! {
        static CACHE: std::cell::RefCell<Option<(u64, Arc<Bindings>)>> = const { std::cell::RefCell::new(None) };
    }
    let rev = CONFIG_REV.load(Ordering::Acquire);
    CACHE.with(|cell| {
        if let Some((cached_rev, ref b)) = *cell.borrow()
            && cached_rev == rev
        {
            return Arc::clone(b);
        }
        let guard = store().lock().unwrap_or_else(|e| e.into_inner());
        let b = Arc::clone(&guard.bindings);
        let cur_rev = CONFIG_REV.load(Ordering::Acquire);
        drop(guard);
        *cell.borrow_mut() = Some((cur_rev, Arc::clone(&b)));
        b
    })
}

fn mutate_and_save(f: impl FnOnce(&mut LiveStore)) -> Result<PathBuf, String> {
    let (path, text) = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard);
        guard.bindings = Arc::new(build_bindings(&guard.entries));
        sync_atomics(&guard);
        (guard.path.clone(), guard.raw_text.clone())
    };
    save_atomic(&path, &text)
        .map(|()| path)
        .map_err(|e| e.to_string())
}

pub(crate) fn controls_path() -> PathBuf {
    store().lock().unwrap_or_else(|e| e.into_inner()).path.clone()
}

pub(crate) fn set_capturing_rebind(capturing: bool) {
    REBIND_CAPTURING.store(capturing, Ordering::Relaxed);
    REBIND_MOUSE_VK.store(0, Ordering::Relaxed);
}

pub(crate) fn take_rebind_mouse_vk() -> Option<u8> {
    match REBIND_MOUSE_VK.swap(0, Ordering::Relaxed) {
        0 => None,
        vk => Some(vk),
    }
}

pub(crate) fn live_enabled() -> bool {
    mnk_enabled()
}

pub(crate) fn set_live_enabled(on: bool) -> Result<PathBuf, String> {
    if controls_mode() == ControlsMode::Pad {
        return Err("fixed by LARP_CONTROLS=pad".to_owned());
    }
    mutate_and_save(|s| {
        s.enabled = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("enabled".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "enabled", &[], val);
    })
}

pub(crate) fn set_sensitivity(sens: f32) -> Result<PathBuf, String> {
    let clamped = sens.clamp(MIN_SENS, MAX_SENS);
    mutate_and_save(|s| {
        s.sens = clamped;
        let val = format!("{clamped:.2}");
        s.entries.insert("sensitivity".to_owned(), val.clone());
        s.entries.remove("mouse_sensitivity");
        s.raw_text = upsert_ini_key(&s.raw_text, "sensitivity", &["mouse_sensitivity"], &val);
    })
}

pub(crate) fn adjust_sensitivity(factor: f32) -> f32 {
    let cur = look_sensitivity();
    let next = (cur * factor).clamp(MIN_SENS, MAX_SENS);
    let _ = set_sensitivity(next);
    next
}

pub(crate) fn set_invert_y(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.invert_y = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("invert_y".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "invert_y", &[], val);
    })
}

pub(crate) fn wheel_invert() -> bool {
    let _ = load_config();
    WHEEL_INVERT.load(Ordering::Relaxed)
}

pub(crate) fn set_wheel_invert(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.wheel_invert = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("wheel_invert".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "wheel_invert", &[], val);
    })
}

pub(crate) fn set_vehicle_auto_center_mode(mode: AutoCenterMode) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.vehicle_auto_center = mode;
        let val = mode.ini_value();
        s.entries
            .insert("vehicle_auto_center".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "vehicle_auto_center", &[], val);
    })
}

/// Saves whether W/S should drive the vehicle throttle and brake. Takes effect at once.
pub(crate) fn set_keyboard_driving(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.keyboard_driving = on;
        let val = if on { "1" } else { "0" };
        s.entries
            .insert("keyboard_driving".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "keyboard_driving", &[], val);
    })
}

/// Whether progressive keyboard vehicle steering (`smooth_steering`) is on.
pub fn smooth_steering_wanted() -> bool {
    let _ = load_config();
    smooth_steering_ms().is_some()
}

/// Saves progressive keyboard vehicle steering (`smooth_steering`). Takes effect at once.
pub(crate) fn set_smooth_steering(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.smooth_steering_ms = on.then_some(DEFAULT_STEERING_RAMP_MS);
        let val = if on { "1" } else { "0" };
        s.entries
            .insert("smooth_steering".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "smooth_steering", &[], val);
    })
}

/// Whether pilot-seat mouse flying (`flight_mouse`) is on.
pub fn flight_mouse_wanted() -> bool {
    let _ = load_config();
    FLIGHT_MOUSE.load(Ordering::Relaxed)
}

/// Saves pilot-seat mouse flying (`flight_mouse`: mouse steers aircraft pitch/roll).
/// Takes effect at once.
pub(crate) fn set_flight_mouse(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.flight_mouse = on;
        let val = if on { "1" } else { "0" };
        s.entries
            .insert("flight_mouse".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "flight_mouse", &[], val);
    })
}

pub(crate) fn format_binding(control_key: &str) -> String {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    let Some(meta) = CONTROLS.iter().find(|m| m.key == control_key) else {
        return "(unknown)".to_owned();
    };
    let lookup = std::iter::once(meta.key)
        .chain(meta.aliases.iter().copied())
        .find_map(|k| guard.entries.get(k));
    match lookup {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unbound") {
                "(unbound)".to_owned()
            } else {
                let names: Vec<String> = trimmed
                    .split(',')
                    .filter_map(|p| parse_vk(p.trim()).map(vk_name))
                    .collect();
                if names.is_empty() {
                    meta.default_text.to_owned()
                } else {
                    names.join(", ")
                }
            }
        }
        None if meta.key == "walk" => {
            let names: Vec<String> = guard.bindings.walk_vks.iter().map(|&vk| vk_name(vk)).collect();
            if names.is_empty() { "(unbound)".to_owned() } else { names.join(", ") }
        }
        None if meta.default_text == "none" => "(unbound)".to_owned(),
        None => meta.default_text.to_owned(),
    }
}

pub(crate) fn rebind_control(control_key: &str, raw_vk: u8) -> Result<(String, PathBuf), String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    let vk = normalize_rebind_vk(raw_vk);
    let name = vk_name(vk);
    let path = mutate_and_save(|s| {
        for &alias in meta.aliases {
            s.entries.remove(alias);
        }
        s.entries.insert(meta.key.to_owned(), name.clone());
        s.raw_text = upsert_ini_key(&s.raw_text, meta.key, meta.aliases, &name);
        mark_custom(s);
    })?;
    Ok((name, path))
}

pub(crate) fn clear_control(control_key: &str) -> Result<PathBuf, String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    mutate_and_save(|s| {
        for &alias in meta.aliases {
            s.entries.remove(alias);
        }
        s.entries.insert(meta.key.to_owned(), "none".to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, meta.key, meta.aliases, "none");
        mark_custom(s);
    })
}

/// One control back to its Classic default.
pub(crate) fn reset_control(control_key: &str) -> Result<PathBuf, String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    mutate_and_save(|s| {
        default_binding(&mut s.raw_text, &mut s.entries, meta);
        mark_custom(s);
    })
}

/// `meta`'s lines replaced by its Classic default, or dropped when it has none.
fn default_binding(raw_text: &mut String, entries: &mut HashMap<String, String>, meta: &ControlMeta) {
    let names: Vec<&str> = meta.aliases.iter().copied().chain([meta.key]).collect();
    entries.retain(|k, _| !names.contains(&k.as_str()));
    *raw_text = remove_ini_keys(raw_text, &names);
    if let Some(&(_, v)) = Profile::Classic.preset().iter().find(|p| p.0 == meta.key) {
        entries.insert(meta.key.to_owned(), v.to_owned());
        *raw_text = upsert_ini_key(raw_text, meta.key, &[], v);
    }
}

fn parse_two_vks(raw: &str) -> [Option<u8>; 2] {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unbound") {
        return [None, None];
    }
    let mut out = [None, None];
    let mut len = 0usize;
    for part in trimmed.split(',') {
        let Some(vk) = parse_vk(part.trim()).map(normalize_rebind_vk) else {
            continue;
        };
        if out[..len].contains(&Some(vk)) {
            continue;
        }
        out[len] = Some(vk);
        len += 1;
        if len == 2 {
            break;
        }
    }
    out
}

fn resolve_slot_pair_in_entries(
    entries: &HashMap<String, String>,
    walk_vks: &[u8],
    meta: &ControlMeta,
) -> [Option<u8>; 2] {
    let lookup = std::iter::once(meta.key)
        .chain(meta.aliases.iter().copied())
        .find_map(|k| entries.get(k));
    match lookup {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unbound") {
                [None, None]
            } else {
                let pair = parse_two_vks(trimmed);
                if pair == [None, None] {
                    parse_two_vks(meta.default_text)
                } else {
                    pair
                }
            }
        }
        None if meta.key == "walk" => {
            let a = walk_vks.first().copied().map(normalize_rebind_vk);
            let b = walk_vks
                .get(1)
                .copied()
                .map(normalize_rebind_vk)
                .filter(|&vk| Some(vk) != a);
            [a, b]
        }
        None if meta.default_text == "none" => [None, None],
        None => parse_two_vks(meta.default_text),
    }
}

fn format_slot_pair(pair: [Option<u8>; 2]) -> String {
    match pair {
        [Some(a), Some(b)] => format!("{}, {}", vk_name(a), vk_name(b)),
        [Some(a), None] | [None, Some(a)] => vk_name(a),
        [None, None] => "none".to_owned(),
    }
}

fn set_slot_in_store(
    s: &mut LiveStore,
    meta: &ControlMeta,
    slot: BindSlot,
    raw_vk: Option<u8>,
) -> Option<String> {
    let mut pair = resolve_slot_pair_in_entries(&s.entries, &s.bindings.walk_vks, meta);
    let vk = raw_vk.map(normalize_rebind_vk);
    match slot {
        BindSlot::Primary => {
            pair[0] = vk;
            if vk.is_some() && pair[1] == vk {
                pair[1] = None;
            }
            if pair[0].is_none() && pair[1].is_some() {
                pair[0] = pair[1].take();
            }
        }
        BindSlot::Secondary => {
            if vk.is_some() && pair[0] == vk {
                pair[1] = None;
            } else if pair[0].is_none() {
                pair[0] = vk;
                pair[1] = None;
            } else {
                pair[1] = vk;
            }
        }
    }
    let formatted = format_slot_pair(pair);
    for &alias in meta.aliases {
        s.entries.remove(alias);
    }
    s.entries.insert(meta.key.to_owned(), formatted.clone());
    s.raw_text = upsert_ini_key(&s.raw_text, meta.key, meta.aliases, &formatted);
    vk.map(vk_name)
}

fn find_conflicts_in_entries(
    entries: &HashMap<String, String>,
    walk_vks: &[u8],
    target_key: &str,
    scope: BindScope,
    raw_vk: u8,
) -> Vec<(&'static str, BindSlot)> {
    let needle = normalize_rebind_vk(raw_vk);
    let mut hits = Vec::new();
    for meta in CONTROLS {
        if meta.key == target_key || control_scope(meta.key) != scope {
            continue;
        }
        let pair = resolve_slot_pair_in_entries(entries, walk_vks, meta);
        if pair[0] == Some(needle) {
            hits.push((meta.key, BindSlot::Primary));
        }
        if pair[1] == Some(needle) {
            hits.push((meta.key, BindSlot::Secondary));
        }
    }
    hits
}

pub(crate) fn control_binds(control_key: &str) -> [Option<u8>; 2] {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    let Some(meta) = CONTROLS.iter().find(|m| m.key == control_key) else {
        return [None, None];
    };
    resolve_slot_pair_in_entries(&guard.entries, &guard.bindings.walk_vks, meta)
}

pub(crate) fn set_control_slot(
    control_key: &str,
    slot: BindSlot,
    raw_vk: Option<u8>,
) -> Result<(Option<String>, PathBuf), String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    let mut bound_name = None;
    let path = mutate_and_save(|s| {
        bound_name = set_slot_in_store(s, meta, slot, raw_vk);
        mark_custom(s);
    })?;
    Ok((bound_name, path))
}

pub(crate) fn find_conflicts(
    control_key: &str,
    scope: BindScope,
    raw_vk: u8,
) -> Vec<(&'static str, BindSlot)> {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    find_conflicts_in_entries(
        &guard.entries,
        &guard.bindings.walk_vks,
        control_key,
        scope,
        raw_vk,
    )
}

pub(crate) fn swap_control_slot(
    a_key: &str,
    a_slot: BindSlot,
    b_key: &str,
    b_slot: BindSlot,
) -> Result<PathBuf, String> {
    let meta_a = CONTROLS
        .iter()
        .find(|m| m.key == a_key)
        .ok_or_else(|| format!("unknown control: {a_key}"))?;
    let meta_b = CONTROLS
        .iter()
        .find(|m| m.key == b_key)
        .ok_or_else(|| format!("unknown control: {b_key}"))?;
    mutate_and_save(|s| {
        let a_cur = resolve_slot_pair_in_entries(&s.entries, &s.bindings.walk_vks, meta_a);
        let b_cur = resolve_slot_pair_in_entries(&s.entries, &s.bindings.walk_vks, meta_b);
        let a_vk = match a_slot {
            BindSlot::Primary => a_cur[0],
            BindSlot::Secondary => a_cur[1],
        };
        let b_vk = match b_slot {
            BindSlot::Primary => b_cur[0],
            BindSlot::Secondary => b_cur[1],
        };
        set_slot_in_store(s, meta_a, a_slot, b_vk);
        set_slot_in_store(s, meta_b, b_slot, a_vk);
        mark_custom(s);
    })
}

pub(crate) fn replace_control_slot(
    control_key: &str,
    slot: BindSlot,
    raw_vk: u8,
    clear: &[(&str, BindSlot)],
) -> Result<(String, PathBuf), String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    let mut name = String::new();
    let path = mutate_and_save(|s| {
        for &(ck, cslot) in clear {
            if let Some(cmeta) = CONTROLS.iter().find(|m| m.key == ck) {
                set_slot_in_store(s, cmeta, cslot, None);
            }
        }
        name = set_slot_in_store(s, meta, slot, Some(raw_vk)).unwrap_or_default();
        mark_custom(s);
    })?;
    Ok((name, path))
}

pub fn lmb_melee_wanted() -> bool {
    let _ = load_config();
    LMB_MELEE.load(Ordering::Relaxed)
}

pub(crate) fn set_lmb_melee(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.lmb_melee = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("lmb_melee".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "lmb_melee", &[], val);
    })
}

pub(crate) fn toggle_enabled(control_key: &str) -> bool {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    CONTROLS
        .iter()
        .position(|m| m.key == control_key)
        .is_some_and(|i| (guard.bindings.toggle_mask & (1u64 << i)) != 0)
}

pub(crate) fn set_toggle_enabled(control_key: &str, on: bool) -> Result<PathBuf, String> {
    if !is_toggleable(control_key) {
        return Err(format!("{control_key} does not support toggle mode"));
    }
    let key_name = format!("toggle_{control_key}");
    mutate_and_save(|s| {
        if on {
            s.entries.insert(key_name.clone(), "1".to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, &key_name, &[], "1");
        } else {
            s.entries.remove(&key_name);
            s.raw_text = remove_ini_keys(&s.raw_text, &[key_name.as_str()]);
        }
    })
}

fn analog_key_for(control_key: &str) -> Option<(&'static str, u8)> {
    match control_key {
        "aim_key" | "veh_brake" | "flight_throttle_down" => Some(("analog_lt", 100)),
        "shoot_key" | "veh_gas" | "flight_throttle_up" => Some(("analog_rt", 100)),
        "walk" => Some(("walk_scale", 90)),
        _ => None,
    }
}

pub(crate) fn analog_pct(control_key: &str) -> Option<u8> {
    let (ini_key, max_pct) = analog_key_for(control_key)?;
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    if ini_key == "walk_scale" {
        let pct = ((guard.walk_scale * 100.0).round() as i32).clamp(10, i32::from(max_pct)) as u8;
        return Some(pct);
    }
    let pct = guard
        .entries
        .get(ini_key)
        .and_then(|s| s.trim().trim_end_matches('%').parse::<u8>().ok())
        .unwrap_or(100)
        .clamp(10, max_pct);
    Some(pct)
}

pub(crate) fn step_analog_pct(control_key: &str, delta_steps: i8) -> Result<u8, String> {
    let (ini_key, max_pct) =
        analog_key_for(control_key).ok_or_else(|| format!("no analog setting for {control_key}"))?;
    let cur = analog_pct(control_key).unwrap_or(max_pct);
    let next = (i32::from(cur) + i32::from(delta_steps) * 10).clamp(10, i32::from(max_pct)) as u8;
    mutate_and_save(|s| {
        if ini_key == "walk_scale" {
            let scale = f32::from(next) / 100.0;
            s.walk_scale = scale;
            let val = format!("{scale:.2}");
            s.entries.insert("walk_scale".to_owned(), val.clone());
            s.raw_text = upsert_ini_key(&s.raw_text, "walk_scale", &[], &val);
        } else {
            let val = next.to_string();
            s.entries.insert(ini_key.to_owned(), val.clone());
            s.raw_text = upsert_ini_key(&s.raw_text, ini_key, &[], &val);
        }
    })?;
    Ok(next)
}

fn find_truekeys_in_names(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|&&name| {
            let low = name.to_ascii_lowercase();
            low.contains("truekeys") && (low.ends_with(".dll") || low.ends_with(".asi"))
        })
        .map(|&name| name.to_owned())
}

pub(crate) fn truekeys_detected() -> Option<&'static str> {
    static FOUND: OnceLock<Option<String>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            if larp_core::switch::on("LARP_NO_MODS") {
                return None;
            }
            let mut dirs = Vec::new();
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    dirs.push(dir.join("mods"));
                    if let Some(parent) = dir.parent() {
                        dirs.push(parent.join("mods"));
                    }
                }
            }
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                dirs.push(PathBuf::from(local).join("larp").join("mods"));
            }
            for dir in dirs {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let file_names: Vec<String> = entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                let refs: Vec<&str> = file_names.iter().map(String::as_str).collect();
                if let Some(hit) = find_truekeys_in_names(&refs) {
                    tracing::info!(
                        file = %hit,
                        "controls: third-party truekeys mod detected; external hooks may override built-in key bindings"
                    );
                    return Some(hit);
                }
            }
            None
        })
        .as_deref()
}

/// The key text of a control as the F10 Controls tab has it now, for the
/// settings export: key names joined by `, `, or `none` when unbound.
pub(crate) fn binding_text(control_key: &str) -> Option<String> {
    let shown = format_binding(control_key);
    match shown.as_str() {
        "(unknown)" => None,
        "(unbound)" => Some("none".to_owned()),
        _ => Some(shown),
    }
}

/// A key text from a settings file checked and written the way the file
/// keeps it: each key name known (`none` for unbound), none otherwise.
pub(crate) fn clean_binding(text: &str) -> Option<String> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("unbound") {
        return Some("none".to_owned());
    }
    let names: Option<Vec<String>> = t.split(',').map(|p| parse_vk(p.trim()).map(vk_name)).collect();
    names.filter(|n| !n.is_empty()).map(|n| n.join(", "))
}

/// What a settings import changes in `controls.ini` (the F10 Controls tab's
/// own values, each checked by the caller); every part is optional.
#[derive(Default)]
pub(crate) struct ControlsImport {
    pub(crate) profile: Option<Profile>,
    pub(crate) pad_layout: Option<PadLayout>,
    pub(crate) enabled: Option<bool>,
    pub(crate) sensitivity: Option<f32>,
    pub(crate) invert_y: Option<bool>,
    pub(crate) wheel_invert: Option<bool>,
    pub(crate) vehicle_auto_center: Option<AutoCenterMode>,
    pub(crate) keyboard_driving: Option<bool>,
    /// Control key (`CONTROLS`) and its key text (`clean_binding`'s).
    pub(crate) binds: Vec<(&'static str, String)>,
}

impl ControlsImport {
    /// How many values it sets.
    pub(crate) fn count(&self) -> usize {
        [
            self.profile.is_some(),
            self.pad_layout.is_some(),
            self.enabled.is_some(),
            self.sensitivity.is_some(),
            self.invert_y.is_some(),
            self.wheel_invert.is_some(),
            self.vehicle_auto_center.is_some(),
            self.keyboard_driving.is_some(),
        ]
        .into_iter()
        .filter(|&b| b)
        .count()
            + self.binds.len()
    }
}

/// Applies the import live and saves `controls.ini` once. A profile other
/// than Custom replaces every binding first; the listed bindings come after
/// and make the profile Custom.
pub(crate) fn import_controls(c: &ControlsImport) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        if let Some(p) = c.profile {
            apply_profile_to(&mut s.raw_text, &mut s.entries, p);
            s.profile = p;
        }
        if let Some(layout) = c.pad_layout {
            let val = layout.as_str();
            s.entries.insert("pad_layout".to_owned(), val.to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, "pad_layout", &[], val);
            if s.profile.pad_layout().is_some_and(|preset| preset != layout) {
                set_profile_entry(s, Profile::Custom);
            }
        }
        if let Some(on) = c.enabled
            && controls_mode() != ControlsMode::Pad
        {
            s.enabled = on;
            let val = if on { "1" } else { "0" };
            s.entries.insert("enabled".to_owned(), val.to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, "enabled", &[], val);
        }
        if let Some(sens) = c.sensitivity {
            let clamped = sens.clamp(MIN_SENS, MAX_SENS);
            s.sens = clamped;
            let val = format!("{clamped:.2}");
            s.entries.insert("sensitivity".to_owned(), val.clone());
            s.entries.remove("mouse_sensitivity");
            s.raw_text = upsert_ini_key(&s.raw_text, "sensitivity", &["mouse_sensitivity"], &val);
        }
        if let Some(on) = c.invert_y {
            s.invert_y = on;
            let val = if on { "1" } else { "0" };
            s.entries.insert("invert_y".to_owned(), val.to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, "invert_y", &[], val);
        }
        if let Some(on) = c.wheel_invert {
            s.wheel_invert = on;
            let val = if on { "1" } else { "0" };
            s.entries.insert("wheel_invert".to_owned(), val.to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, "wheel_invert", &[], val);
        }
        if let Some(mode) = c.vehicle_auto_center {
            s.vehicle_auto_center = mode;
            let val = mode.ini_value();
            s.entries.insert("vehicle_auto_center".to_owned(), val.to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, "vehicle_auto_center", &[], val);
        }
        if let Some(on) = c.keyboard_driving {
            s.keyboard_driving = on;
            let val = if on { "1" } else { "0" };
            s.entries.insert("keyboard_driving".to_owned(), val.to_owned());
            s.raw_text = upsert_ini_key(&s.raw_text, "keyboard_driving", &[], val);
        }
        for (key, value) in &c.binds {
            let Some(meta) = CONTROLS.iter().find(|m| m.key == *key) else { continue };
            for &alias in meta.aliases {
                s.entries.remove(alias);
            }
            s.entries.insert(meta.key.to_owned(), value.clone());
            s.raw_text = upsert_ini_key(&s.raw_text, meta.key, meta.aliases, value);
        }
        if !c.binds.is_empty() {
            mark_custom(s);
        }
    })
}

/// A set of key & mouse bindings the F10 Controls tab can switch between.
///
/// `Modern` is the built-in layout (a file without binding keys); `Classic` is the
/// classic PC action-game layout (`CLASSIC_PRESET`); `Custom` is whatever the file
/// says, and is what any single rebind, clear or hand-edit turns the profile into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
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
            Profile::Modern => "Modern PC",
            Profile::Classic => "Classic PC (default)",
            Profile::Custom => "Custom",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Profile> {
        match text.trim().to_ascii_lowercase().as_str() {
            "modern" | "default" => Some(Profile::Modern),
            "classic" => Some(Profile::Classic),
            "custom" => Some(Profile::Custom),
            _ => None,
        }
    }

    /// The `controls.ini` entries the profile sets (every binding key it does
    /// not list is unbound from the file, i.e. at the built-in default).
    fn preset(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Profile::Classic => CLASSIC_PRESET,
            Profile::Modern | Profile::Custom => &[],
        }
    }

    /// Target in-game controller layout for a preset profile, if fixed by it.
    fn pad_layout(self) -> Option<PadLayout> {
        match self {
            Profile::Classic => Some(PadLayout::Default),
            Profile::Modern => Some(PadLayout::Classic),
            Profile::Custom => None,
        }
    }
}

/// The Classic PC layout, mapped onto the title's Default pad scheme.
///
/// `controls.ini` names follow the pad buttons (`sprint` is Xbox A, ...).
/// Under the title's Default pad scheme those buttons perform different actions
/// (A jumps, L3 sprints, B crouches, X is melee, Y interacts). This table binds
/// traditional PC keys to the ini names that emit the matching pad button.
const CLASSIC_PRESET: &[(&str, &str)] = &[
    ("move_up", "W"),
    ("move_down", "S"),
    ("move_left", "A"),
    ("move_right", "D"),
    ("walk", "G"),
    // Space -> A (jump / climb; handbrake in a vehicle): the ini's `sprint`.
    ("sprint", "SPACE"),
    // X is melee in the game's Default layout.
    ("jump", "B"),
    // Shift -> L3 (run). Not `sprint` (that is A).
    ("crouch", "SHIFT"),
    // Ctrl -> B (crouch / rest).
    ("reload", "CTRL"),
    // F / E -> Y (interact on foot, enter / exit vehicle).
    ("enter_vehicle", "F, E"),
    ("interact", "none"),
    ("weapon_wheel", "TAB"),
    // The middle button can press RB while the other hand holds Tab (LB).
    ("cover", "Q, MOUSE3"),
    ("look_behind", "C"),
    ("focus", "CAPSLOCK"),
    ("confirm", "ENTER"),
    ("cancel", "BACKSPACE"),
    ("view", "V, M"),
    ("menu", "ESC"),
    ("pause", "P"),
    ("map", "none"),
    ("dpad_up", "UP, T"),
    ("dpad_down", "DOWN"),
    ("dpad_left", "LEFT"),
    ("dpad_right", "RIGHT"),
    ("aim_key", "Z"),
    ("shoot_key", "X"),
    ("handbrake", "SPACE"),
    ("right_stick_mouse", "ALT"),
    ("horn", "G"),
    // Q in a vehicle -> D-pad Left (radio on foot; indicator / vehicle menu at the wheel).
    ("radio_wheel", "Q"),
    ("headlights", "H"),
    // Added after the profile shipped (see `PRESET_ADDITIONS`): puzzle drag
    // on the mouse's side buttons, and classic PC flight keys (pilot seat only).
    ("left_stick_drag", "MOUSE4"),
    ("right_stick_drag", "R, MOUSE5"),
    // W/S work the throttle, A/D the rudder. IJKL mirror the numpad pitch and roll
    // so the throttle and stick can be held together on any keyboard.
    ("flight_throttle_up", "W, NUMADD"),
    ("flight_throttle_down", "S, NUMSUBTRACT"),
    ("flight_yaw_left", "A, NUM7"),
    ("flight_yaw_right", "D, NUM9"),
    ("flight_pitch_down", "NUM8, I"),
    ("flight_pitch_up", "NUM5, K"),
    ("flight_roll_left", "NUM4, J"),
    ("flight_roll_right", "NUM6, L"),
    ("flight_fire", "SPACE, NUM0"),
    ("flight_gear", "G"),
];

/// Preset keys added after `profile = classic` files were already written. A
/// file that names the profile but not these keys is still that profile:
/// the missing keys take the preset's value (filled in at load, so the
/// Classic PC profile picks up new bindings without turning Custom).
const PRESET_ADDITIONS: &[&str] = &[
    "left_stick_drag",
    "right_stick_drag",
    "flight_throttle_up",
    "flight_throttle_down",
    "flight_yaw_left",
    "flight_yaw_right",
    "flight_pitch_down",
    "flight_pitch_up",
    "flight_roll_left",
    "flight_roll_right",
    "flight_fire",
    "flight_gear",
];

fn has_binding(entries: &HashMap<String, String>, key: &str) -> bool {
    entries.contains_key(key)
        || CONTROLS.iter().any(|meta| meta.key == key && meta.aliases.iter().any(|alias| entries.contains_key(*alias)))
}

/// `entries` with every [`PRESET_ADDITIONS`] key it lacks set to `p`'s value.
fn with_preset_additions(entries: &HashMap<String, String>, p: Profile) -> HashMap<String, String> {
    let mut filled = entries.clone();
    for &(k, v) in p.preset() {
        if PRESET_ADDITIONS.contains(&k) && !has_binding(entries, k) {
            filled.insert(k.to_owned(), v.to_owned());
        }
    }
    filled
}

/// Every `controls.ini` key (and alias) that binds a key or mouse button.
fn binding_key_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for m in CONTROLS {
        names.push(m.key);
        names.extend(m.aliases.iter().copied());
    }
    names.extend(["melee", "confirm", "cancel", "pause", "map"]);
    names
}

/// `text` without the lines that set any of `names` (comments and the rest stay).
fn remove_ini_keys(text: &str, names: &[&str]) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let kept: Vec<&str> = text
        .trim_start_matches('\u{FEFF}')
        .lines()
        .filter(|raw_line| {
            let code = raw_line.split([';', '#']).next().unwrap_or("").trim();
            if code.is_empty() || code.starts_with('[') {
                return true;
            }
            match code.split_once('=') {
                Some((lhs, _)) => !names.iter().any(|n| lhs.trim().eq_ignore_ascii_case(n)),
                None => true,
            }
        })
        .collect();
    let mut joined = kept.join(eol);
    if !joined.is_empty() {
        joined.push_str(eol);
    }
    joined
}

fn preset_entries(p: Profile) -> HashMap<String, String> {
    p.preset().iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
}

fn matches_preset(entries: &HashMap<String, String>, p: Profile) -> bool {
    build_bindings(&preset_entries(p)) == build_bindings(&with_preset_additions(entries, p))
}

const PREVIOUS_CLASSIC_FLIGHT: &[(&str, &str)] = &[
    ("flight_throttle_up", "NUMADD"),
    ("flight_throttle_down", "NUMSUBTRACT"),
    ("flight_yaw_left", "Q, NUM7"),
    ("flight_yaw_right", "E, NUM9"),
    ("flight_pitch_down", "W, NUM8"),
    ("flight_pitch_up", "S, NUM5"),
    ("flight_roll_left", "A, NUM4"),
    ("flight_roll_right", "D, NUM6"),
];

/// Recognize older stock layouts without treating edited layouts as presets.
fn matches_previous_classic(entries: &HashMap<String, String>) -> bool {
    let current = preset_entries(Profile::Classic);
    let filled = with_preset_additions(entries, Profile::Classic);
    let explicit_drag = entries.contains_key("right_stick_drag");
    if matches_classic_before_drag_update(filled.clone(), current.clone(), explicit_drag) {
        return true;
    }

    let mut previous = current;
    let mut actual = filled;
    for &(key, value) in PREVIOUS_CLASSIC_FLIGHT {
        previous.insert(key.into(), value.into());
        if !has_binding(entries, key) {
            actual.insert(key.into(), value.into());
        }
    }
    build_bindings(&actual) == build_bindings(&previous)
        || matches_classic_before_drag_update(actual, previous, explicit_drag)
}

fn matches_classic_before_drag_update(
    mut actual: HashMap<String, String>,
    mut previous: HashMap<String, String>,
    explicit_drag: bool,
) -> bool {
    previous.insert("right_stick_drag".into(), "MOUSE5".into());
    if !explicit_drag {
        actual.insert("right_stick_drag".into(), "MOUSE5".into());
    }
    let actual = build_bindings(&actual);
    if actual == build_bindings(&previous) {
        return true;
    }
    previous.insert("cover".into(), "Q".into());
    previous.insert("jump".into(), "MOUSE3, B".into());
    if actual == build_bindings(&previous) {
        return true;
    }
    // Some older files set the same keys in the separate melee entry.
    previous.insert("jump".into(), "none".into());
    previous.insert("melee".into(), "MOUSE3, B".into());
    actual == build_bindings(&previous)
}

/// Read presets by name or exact layout. Keep edited and explicitly custom
/// files as they are. A file with only non-binding options uses Classic PC.
fn infer_profile(entries: &HashMap<String, String>) -> Profile {
    let no_bindings = || !binding_key_names().iter().any(|key| entries.contains_key(*key));
    let classic = || {
        no_bindings()
            || matches_preset(entries, Profile::Classic)
            || matches_previous_classic(entries)
    };
    match entries.get("profile").and_then(|v| Profile::parse(v)) {
        Some(Profile::Classic) | None if classic() => Profile::Classic,
        Some(Profile::Modern) | None if matches_preset(entries, Profile::Modern) => Profile::Modern,
        _ => Profile::Custom,
    }
}

fn load_profile(raw_text: &mut String, entries: &mut HashMap<String, String>) -> Profile {
    let profile = infer_profile(entries);
    if profile == Profile::Classic {
        if matches_preset(entries, profile) {
            // Older Classic files may omit the puzzle and flight keys.
            for &(key, value) in profile.preset() {
                if PRESET_ADDITIONS.contains(&key) && !has_binding(entries, key) {
                    entries.insert(key.to_owned(), value.to_owned());
                    *raw_text = upsert_ini_key(raw_text, key, &[], value);
                }
            }
        } else {
            apply_profile_to(raw_text, entries, profile);
        }
    }
    profile
}

fn set_profile_entry(s: &mut LiveStore, p: Profile) {
    s.profile = p;
    s.entries.insert("profile".to_owned(), p.as_str().to_owned());
    s.raw_text = upsert_ini_key(&s.raw_text, "profile", &[], p.as_str());
}

fn preserve_pad_layout(raw_text: &mut String, entries: &mut HashMap<String, String>, layout: PadLayout) {
    if !entries.get("pad_layout").is_some_and(|v| PadLayout::parse(v).is_some()) {
        let val = layout.as_str();
        entries.insert("pad_layout".to_owned(), val.to_owned());
        *raw_text = upsert_ini_key(raw_text, "pad_layout", &[], val);
    }
}

/// Any edit of a single binding makes the profile Custom while keeping its
/// target in-game pad layout in `controls.ini`.
fn mark_custom(s: &mut LiveStore) {
    let layout = s.profile.pad_layout().unwrap_or(s.bindings.pad_layout);
    preserve_pad_layout(&mut s.raw_text, &mut s.entries, layout);
    set_profile_entry(s, Profile::Custom);
}

/// Makes `p` the active profile in the file's text and entries: a preset
/// replaces every binding (options such as sensitivity stay), Custom only
/// names the bindings as they are while preserving any preset pad layout.
fn apply_profile_to(raw_text: &mut String, entries: &mut HashMap<String, String>, p: Profile) {
    if p == Profile::Custom {
        if let Some(layout) = entries
            .get("profile")
            .and_then(|v| Profile::parse(v))
            .and_then(Profile::pad_layout)
        {
            preserve_pad_layout(raw_text, entries, layout);
        }
    } else {
        let names = binding_key_names();
        *raw_text = remove_ini_keys(raw_text, &names);
        entries.retain(|k, _| !names.contains(&k.as_str()));
        for &(k, v) in p.preset() {
            entries.insert(k.to_owned(), v.to_owned());
            *raw_text = upsert_ini_key(raw_text, k, &[], v);
        }
        entries.remove("pad_layout");
        *raw_text = remove_ini_keys(raw_text, &["pad_layout"]);
    }
    entries.insert("profile".to_owned(), p.as_str().to_owned());
    *raw_text = upsert_ini_key(raw_text, "profile", &[], p.as_str());
}

/// The active profile.
pub(crate) fn profile() -> Profile {
    store().lock().unwrap_or_else(|e| e.into_inner()).profile
}

/// The active target in-game controller layout.
#[allow(dead_code)]
pub(crate) fn pad_layout() -> PadLayout {
    store().lock().unwrap_or_else(|e| e.into_inner()).bindings.pad_layout
}

/// Switches to profile `p` and saves `controls.ini`.
pub(crate) fn set_profile(p: Profile) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        if p == Profile::Custom {
            let layout = s.profile.pad_layout().unwrap_or(s.bindings.pad_layout);
            preserve_pad_layout(&mut s.raw_text, &mut s.entries, layout);
        }
        apply_profile_to(&mut s.raw_text, &mut s.entries, p);
        s.profile = p;
    })
}

fn default_controls_ini_text(keyboard_driving: bool) -> String {
    let mut lines = vec![
        "# Mouse & Keyboard controls for larp (editable live via F10 -> Controls)".to_owned(),
        "enabled = 1".to_owned(),
        "sensitivity = 1.00".to_owned(),
        "invert_y = 0".to_owned(),
        "wheel_invert = 0".to_owned(),
        "vehicle_auto_center = auto".to_owned(),
        format!(
            "keyboard_driving = {}",
            if keyboard_driving { "1" } else { "0" }
        ),
        "smooth_steering = 1".to_owned(),
        "flight_mouse = 0".to_owned(),
        "lmb_melee = 1".to_owned(),
    ];
    for m in CONTROLS.iter().filter(|m| m.default_text != "none") {
        lines.push(format!("{} = {}", m.key, m.default_text));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

pub(crate) fn reset_defaults() -> Result<PathBuf, String> {
    TOGGLE_PREV.store(0, Ordering::Relaxed);
    TOGGLE_LATCHED.store(0, Ordering::Relaxed);
    LAST_TOGGLE_SEAT.store(0, Ordering::Relaxed);
    mutate_and_save(|s| {
        s.keyboard_driving = true;
        s.smooth_steering_ms = Some(DEFAULT_STEERING_RAMP_MS);
        s.flight_mouse = false;
        s.lmb_melee = true;
        s.walk_scale = DEFAULT_WALK_SCALE;
        s.raw_text = default_controls_ini_text(s.keyboard_driving);
        s.entries = parse_ini_text(&s.raw_text);
        s.sens = 1.0;
        s.invert_y = false;
        s.wheel_invert = false;
        s.vehicle_auto_center = AutoCenterMode::Auto;
        s.enabled = controls_mode() != ControlsMode::Pad;
        apply_profile_to(&mut s.raw_text, &mut s.entries, Profile::Classic);
        s.profile = Profile::Classic;
    })
}

/// The keys mouse & keyboard binds to each gamepad control (`controls.ini`,
/// or the defaults), first choice first: what the key-cap prompts show
/// (`larp_game::prompts::use_bound_keys`). The right stick's directions are
/// the mouse and are left out, so their prompts keep the stick's picture.
pub fn bound_keys() -> Vec<(larp_core::pad::PadControl, Vec<u8>)> {
    let cfg = load_config();
    bound_keys_of(&cfg)
}

fn bound_keys_of(cfg: &Bindings) -> Vec<(larp_core::pad::PadControl, Vec<u8>)> {
    use larp_core::pad::PadControl as C;
    // Virtual keys of the mouse buttons, as `prompts::key_label` names them.
    const VK_LBUTTON: u8 = 0x01;
    const VK_RBUTTON: u8 = 0x02;
    const VK_MBUTTON: u8 = 0x04;
    const VK_XBUTTON1: u8 = 0x05;
    const VK_XBUTTON2: u8 = 0x06;

    // In the order `load_config` binds them, which puts a control's named
    // action (sprint, enter_vehicle, interact, ...) before its extra keys.
    let keys = |bit: u32| -> Vec<u8> {
        let mut found: Vec<u8> = Vec::new();
        for &(vk, bound) in &cfg.buttons {
            if bound == bit && !found.contains(&vk) {
                found.push(vk);
            }
        }
        found
    };
    let then = |mut first: Vec<u8>, more: &[u8]| -> Vec<u8> {
        for &vk in more {
            if vk != 0 && !first.contains(&vk) {
                first.push(vk);
            }
        }
        first
    };
    let mouse_claimed = |vk: u8| {
        cfg.buttons.iter().any(|&(k, _)| k == vk)
            || cfg.focus_vks.contains(&vk)
            || cfg.walk_vks.contains(&vk)
            || cfg.left_drag_vks.contains(&vk)
            || cfg.right_drag_vks.contains(&vk)
    };
    let then_mouse = |first: Vec<u8>, vk: u8| -> Vec<u8> {
        if mouse_claimed(vk) {
            first
        } else {
            then(first, &[vk])
        }
    };
    vec![
        (C::Menu, keys(MENU)),
        (C::View, keys(VIEW)),
        (C::A, keys(A)),
        (C::B, keys(B)),
        (C::X, keys(X)),
        (C::Y, keys(Y)),
        (C::Up, keys(UP)),
        (C::Down, keys(DOWN)),
        (C::Left, keys(LEFT)),
        (C::Right, keys(RIGHT)),
        (C::LeftShoulder, then_mouse(keys(LEFT_SHOULDER), VK_XBUTTON1)),
        (C::RightShoulder, then_mouse(keys(RIGHT_SHOULDER), VK_XBUTTON2)),
        (C::LeftStick, keys(LEFT_STICK)),
        (C::RightStick, then_mouse(keys(RIGHT_STICK), VK_MBUTTON)),
        // The mouse buttons are the triggers first (`mnk_pad`): aim and shoot.
        (C::LeftTrigger, then(vec![VK_RBUTTON], &cfg.left_trigger_vks)),
        (C::RightTrigger, then(vec![VK_LBUTTON], &cfg.right_trigger_vks)),
        (C::LeftStickUp, cfg.move_up.clone()),
        (C::LeftStickDown, cfg.move_down.clone()),
        (C::LeftStickLeft, cfg.move_left.clone()),
        (C::LeftStickRight, cfg.move_right.clone()),
    ]
}

pub fn mouse_captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

/// Tracks deliberate pointer movement after a controller released capture so
/// returning to the mouse restores camera look without an extra click, while
/// ignoring 1–2 px desk vibration.
fn pad_recapture_moved(prev_packed: u64, x: i32, y: i32) -> (bool, u64) {
    let packed = (1u64 << 32) | ((y as u16 as u64) << 16) | (x as u16 as u64);
    if prev_packed == 0 {
        return (false, packed);
    }
    let px = (prev_packed & 0xFFFF) as u16 as i16 as i32;
    let py = ((prev_packed >> 16) & 0xFFFF) as u16 as i16 as i32;
    let dist = (x - px).saturating_abs().saturating_add((y - py).saturating_abs());
    (dist >= PAD_RECAPTURE_DIST_PX, prev_packed)
}

/// Releases mouse capture on controller takeover or live MnK disable, without
/// scheduling re-capture on menu close, and hides the OS cursor over the client area.
pub(super) fn release_capture() {
    MAP_RELEASED.store(false, Ordering::Relaxed);
    PAUSE_RELEASED.store(false, Ordering::Relaxed);
    FOCUS_RELEASED.store(false, Ordering::Relaxed);
    MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
    let was_captured = CAPTURED.load(Ordering::Relaxed);
    let native_unlocked = if native_controls() && controls_mode() != ControlsMode::Native {
        !NATIVE_PAD_UNLOCK.swap(true, Ordering::Relaxed)
    } else {
        false
    };
    if was_captured || native_unlocked {
        if was_captured {
            PAD_RELEASED.store(true, Ordering::Relaxed);
        }
        PAD_RELEASE_POS.store(0, Ordering::Relaxed);
    }
    let newly_hidden = !PAD_HIDES_CURSOR.swap(true, Ordering::Relaxed);
    #[cfg(windows)]
    if was_captured {
        set_capture(std::ptr::null_mut(), false);
    } else if newly_hidden || native_unlocked {
        let hwnd = raw_input_hwnd();
        if hwnd != 0 {
            os_post_cursor_sync(hwnd);
        }
    }
}

pub(super) fn discard_motion() {
    RAW_MOTION.store(0, Ordering::Relaxed);
    WHEEL_ACCUM.store(0, Ordering::Relaxed);
    WHEEL_GAP.store(false, Ordering::Relaxed);
    MOUSE_PRESSED.store(0, Ordering::Relaxed);
    TOGGLE_PREV.store(0, Ordering::Relaxed);
    TOGGLE_LATCHED.store(0, Ordering::Relaxed);
    LAST_TOGGLE_SEAT.store(0, Ordering::Relaxed);
    // F10 / other blocked input stops calling `mnk_pad`, which is what
    // otherwise clears this. Leave it set and the F10 Controls row (and
    // `[` / `]` adjustment) would read the ADS-scaled sensitivity.
    ARMED_AIMING.store(false, Ordering::Relaxed);
    RIGHT_STICK_MOUSE_ACTIVE.store(false, Ordering::Relaxed);
    WAS_WHEEL_OPEN.store(false, Ordering::Relaxed);
    *MINIGAME_STICK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner()) = WheelPhone::default();
    *DRAG.lock().unwrap_or_else(|e| e.into_inner()) = DragSticks::default();
    *STEER.lock().unwrap_or_else(|e| e.into_inner()) = SteerState::default();
    crate::mousehook::clear_motion();
    clear_radial_wheel();
    let mut f = LOOK_FILTER.lock().unwrap_or_else(|e| e.into_inner());
    f.vx = 0.0;
    f.vy = 0.0;
    f.last = None;
    f.last_motion = None;
}

/// The saved look sensitivity (`controls.ini` `sensitivity`, `LARP_MOUSE_SENS`;
/// 1.0 by default). Used by F10 Controls and the `[` / `]` adjustment; this is
/// never multiplied by `ads_sensitivity`.
pub fn look_sensitivity() -> f32 {
    let _ = load_config();
    f32::from_bits(SENS_BITS.load(Ordering::Relaxed)).max(0.01)
}

/// Runtime camera look: `look_sensitivity()` times `ads_sensitivity` while
/// aiming a weapon. Used by `mnk_pad` and the direct mouse camera.
pub fn camera_look_sensitivity() -> f32 {
    effective_look_sensitivity(
        look_sensitivity(),
        ads_multiplier(),
        ARMED_AIMING.load(Ordering::Relaxed),
    )
}

/// `base`, times `ads_mult` while aiming a weapon (`ads_sensitivity`).
fn effective_look_sensitivity(base: f32, ads_mult: f32, armed_aiming: bool) -> f32 {
    if armed_aiming { (base * ads_mult).max(0.01) } else { base.max(0.01) }
}

fn ads_multiplier() -> f32 {
    match ADS_SENS_BITS.load(Ordering::Relaxed) {
        0 => 1.0,
        bits => f32::from_bits(bits).clamp(0.1, 2.0),
    }
}

/// Whether the weapon-aware extras (`lmb_melee`, `ads_sensitivity`) want the
/// equipped weapon read (`crate::vehicle::install`).
pub fn weapon_read_wanted() -> bool {
    let _ = load_config();
    LMB_MELEE.load(Ordering::Relaxed) || ads_multiplier() != 1.0
}

/// On foot and unarmed, LMB also presses X (melee) when `lmb_melee` is on.
/// Unknown weapon state: nothing, so hip fire never reloads.
fn apply_lmb_melee(on_foot: bool, wheel_open: bool, mb: u32, enabled: bool, unarmed: Option<bool>, buttons: &mut u32) {
    if enabled && on_foot && !wheel_open && mb & MB_LEFT != 0 && unarmed == Some(true) {
        *buttons |= X;
    }
}

/// The left stick shortened to `scale` (its direction kept) while walking.
fn walk_stick(x: f32, y: f32, scale: f32) -> (f32, f32) {
    let len = x.hypot(y);
    if len <= 0.001 {
        return (x, y);
    }
    (x / len * scale, y / len * scale)
}

/// Vehicle camera auto-center mode (`vehicle_auto_center`, `LARP_VEHICLE_AUTO_CENTER`).
pub fn vehicle_auto_center_mode() -> AutoCenterMode {
    let _ = load_config();
    AutoCenterMode::from_u8(VEHICLE_AUTO_CENTER_MODE.load(Ordering::Relaxed))
}

/// Whether the title's vehicle camera auto-center is enabled (`on` or `auto`).
pub fn vehicle_auto_center() -> bool {
    vehicle_auto_center_mode() != AutoCenterMode::Off
}

/// Whether keyboard driving is asked for (`keyboard_driving`,
/// `LARP_KEYBOARD_DRIVING`; on by default in Classic PC). `crate::vehicle::keyboard_driving`
/// says whether it is on.
pub fn keyboard_driving_wanted() -> bool {
    let _ = load_config();
    KEYBOARD_DRIVING.load(Ordering::Relaxed)
}

/// Whether any pilot-seat flight key or mouse flight is active:
/// `crate::vehicle` then reads where the player sits.
pub fn flight_keys_wanted() -> bool {
    mnk_enabled() && (load_config().flight.any() || FLIGHT_MOUSE.load(Ordering::Relaxed))
}

/// Whether the mouse's vertical look is inverted (`invert_y`).
pub fn look_invert_y() -> bool {
    let _ = load_config();
    INVERT_Y.load(Ordering::Relaxed)
}

#[cfg(any(windows, test))]
fn needs_raw_input_registration(current_target: usize, hwnd: usize, force_retarget: bool) -> bool {
    if hwnd == 0 || current_target == hwnd {
        return false;
    }
    force_retarget || current_target == 0
}

#[cfg(any(windows, test))]
fn active_capture_matches(captured: bool, capture_hwnd: usize, hwnd: usize) -> bool {
    captured && hwnd != 0 && capture_hwnd == hwnd
}

#[cfg(any(windows, test))]
fn owns_window_focus(capture_hwnd: usize, raw_input_hwnd: usize, hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    if capture_hwnd != 0 {
        return capture_hwnd == hwnd;
    }
    raw_input_hwnd == 0 || raw_input_hwnd == hwnd
}

#[cfg(windows)]
thread_local! {
    static THREAD_HIDDEN_BY_HWND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(windows)]
fn thread_hidden_by_hwnd() -> usize {
    THREAD_HIDDEN_BY_HWND.with(std::cell::Cell::get)
}

#[cfg(all(windows, test))]
fn set_thread_hidden_by_hwnd_for_test(hwnd: usize) {
    THREAD_HIDDEN_BY_HWND.with(|cell| cell.set(hwnd));
}

#[cfg(windows)]
fn is_captured() -> bool {
    CAPTURED.load(Ordering::Acquire)
}

#[cfg(windows)]
fn capture_hwnd() -> usize {
    CAPTURE_HWND.load(Ordering::Acquire)
}

#[cfg(windows)]
fn raw_input_hwnd() -> usize {
    *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
fn owns_capture(hwnd: usize) -> bool {
    active_capture_matches(is_captured(), capture_hwnd(), hwnd)
}

/// Whether a `PeekMessage` for `hwnd` and the message range `min..=max` that found nothing means
/// the capturing window's raw input has all been dispatched: the mouse is captured, and the peek
/// would have found a `WM_INPUT` for that window had one been queued.
#[cfg(any(windows, test))]
fn empty_peek_covers_capture(captured: bool, capture_hwnd: usize, hwnd: usize, min: u32, max: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_INPUT;
    captured
        && capture_hwnd != 0
        && (hwnd == 0 || hwnd == capture_hwnd)
        && ((min == 0 && max == 0) || (min..=max).contains(&WM_INPUT))
}

/// The title's `PeekMessageA` found nothing: if that says the capturing window's raw input is
/// dispatched, the direct camera dates the motion it brought (`mousehook::pump_done`, which
/// takes it only from the thread that dispatches that input).
#[cfg(windows)]
pub(crate) fn peek_found_nothing(hwnd: usize, min: u32, max: u32) {
    if empty_peek_covers_capture(is_captured(), capture_hwnd(), hwnd, min, max) {
        crate::mousehook::pump_done();
    }
}

#[cfg(windows)]
fn hide_cursor_on_this_thread(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    let prev = THREAD_HIDDEN_BY_HWND.with(|cell| {
        let prev = cell.get();
        cell.set(hwnd);
        prev
    });
    if prev == 0 {
        os_hide_cursor();
    }
}

#[cfg(windows)]
fn show_cursor_on_this_thread() {
    if THREAD_HIDDEN_BY_HWND.with(|cell| cell.replace(0)) != 0 {
        os_show_cursor();
    }
}

#[cfg(windows)]
fn reconcile_thread_cursor() {
    let hidden_for = thread_hidden_by_hwnd();
    if hidden_for != 0 && !owns_capture(hidden_for) {
        show_cursor_on_this_thread();
    }
}

#[cfg(all(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockOsOp {
    RegisterRaw(usize),
    ClipCenter(usize),
    HideCursor,
    ShowCursor,
    Unclip,
    PostCursorSync(usize),
}

#[cfg(all(windows, test))]
type RegisterHook = Arc<dyn Fn(usize) -> bool + Send + Sync>;

#[cfg(all(windows, test))]
struct MockOsState {
    register_result: bool,
    register_hook: Option<RegisterHook>,
    raw_mouse_delta: Option<(i32, i32)>,
    ops: Vec<MockOsOp>,
    thread_cursor_counts: HashMap<std::thread::ThreadId, (usize, usize)>,
    foreground: usize,
    ensure_visible_cursor_calls: usize,
    last_cursor_hand: bool,
}

#[cfg(all(windows, test))]
static MOCK_OS: Mutex<Option<MockOsState>> = Mutex::new(None);

#[cfg(all(windows, test))]
fn with_mock_os<R>(f: impl FnOnce(&mut MockOsState) -> R) -> Option<R> {
    let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_mut().map(f)
}

#[cfg(windows)]
fn os_register_raw_mouse(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    #[cfg(test)]
    if let Some((default_ok, hook)) = with_mock_os(|mock| {
        mock.ops.push(MockOsOp::RegisterRaw(hwnd as usize));
        (mock.register_result, mock.register_hook.clone())
    }) {
        return hook.map_or(default_ok, |f| f(hwnd as usize));
    }
    #[cfg(not(test))]
    if super::raw_mouse::ensure_started() {
        return true;
    }
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
        usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
}

#[cfg(windows)]
fn os_clip_center(hwnd: windows_sys::Win32::Foundation::HWND) {
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::ClipCenter(hwnd as usize))).is_some() {
        return;
    }
    clip_cursor_to_client_center(hwnd);
}

#[cfg(windows)]
fn os_hide_cursor() {
    #[cfg(test)]
    if with_mock_os(|mock| {
        mock.ops.push(MockOsOp::HideCursor);
        let counts = mock
            .thread_cursor_counts
            .entry(std::thread::current().id())
            .or_insert((0, 0));
        counts.0 += 1;
    })
    .is_some()
    {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::ShowCursor;
    unsafe {
        while ShowCursor(0) >= 0 {}
    }
}

#[cfg(windows)]
fn os_show_cursor() {
    #[cfg(test)]
    if with_mock_os(|mock| {
        mock.ops.push(MockOsOp::ShowCursor);
        let counts = mock
            .thread_cursor_counts
            .entry(std::thread::current().id())
            .or_insert((0, 0));
        counts.1 += 1;
    })
    .is_some()
    {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::ShowCursor;
    unsafe {
        while ShowCursor(1) < 0 {}
    }
}

/// Ensures the OS cursor display count is non-negative and loads a visible
/// desktop cursor (`IDC_ARROW` or `IDC_HAND`) on the window thread.
#[cfg(windows)]
fn os_ensure_visible_cursor(hand: bool) {
    #[cfg(test)]
    if with_mock_os(|mock| {
        mock.ensure_visible_cursor_calls += 1;
        mock.last_cursor_hand = hand;
    })
    .is_some()
    {
        return;
    }
    #[cfg(not(test))]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        THREAD_HIDDEN_BY_HWND.with(|cell| cell.set(0));
        unsafe {
            for _ in 0..64 {
                let count = wm::ShowCursor(1);
                if count >= 0 {
                    if count > 0 {
                        wm::ShowCursor(0);
                    }
                    break;
                }
            }
            let id = if hand { wm::IDC_HAND } else { wm::IDC_ARROW };
            let cursor = wm::LoadCursorW(std::ptr::null_mut(), id);
            if !cursor.is_null() {
                wm::SetCursor(cursor);
            }
        }
    }
}

#[cfg(windows)]
fn menu_wants_visible_cursor() -> bool {
    !crate::settings::menu_from_pad() || MENU_MOUSE_MOVED.load(Ordering::Relaxed)
}

#[cfg(windows)]
fn handle_menu_setcursor(
    hwnd: windows_sys::Win32::Foundation::HWND,
    target: usize,
    lparam: isize,
) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if (lparam as u16) != wm::HTCLIENT as u16 {
        return false;
    }
    if menu_wants_visible_cursor() {
        os_ensure_visible_cursor(crate::settings::menu_hover_interactive());
        MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
        static LOGGED_MENU_CURSOR: AtomicBool = AtomicBool::new(false);
        if !LOGGED_MENU_CURSOR.load(Ordering::Relaxed)
            && !LOGGED_MENU_CURSOR.swap(true, Ordering::Relaxed)
        {
            tracing::info!("mouse: F10 overlay OS cursor restored (IDC_ARROW)");
        }
        return true;
    }
    if !hwnd.is_null() && os_is_foreground(target) {
        #[cfg(not(test))]
        unsafe {
            wm::SetCursor(std::ptr::null_mut());
        }
    }
    true
}

#[cfg(windows)]
fn os_unclip() {
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::Unclip)).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::ClipCursor;
    unsafe {
        ClipCursor(std::ptr::null());
    }
}

#[cfg(windows)]
fn os_post_cursor_sync(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::PostCursorSync(hwnd))).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_NULL};
    unsafe {
        let _ = PostMessageW(hwnd as windows_sys::Win32::Foundation::HWND, WM_NULL, 0, 0);
    }
}

#[cfg(windows)]
thread_local! {
    static IN_SYNTHETIC_TK_MSG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static OVERLAY_IN_FLIGHT: std::cell::RefCell<Vec<(usize, u32, usize, isize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(all(windows, not(test)))]
struct SynthGuard(bool);

#[cfg(all(windows, not(test)))]
impl SynthGuard {
    fn enter() -> Self {
        let prev = IN_SYNTHETIC_TK_MSG.with(|cell| {
            let p = cell.get();
            cell.set(true);
            p
        });
        Self(prev)
    }
}

#[cfg(all(windows, not(test)))]
impl Drop for SynthGuard {
    fn drop(&mut self) {
        IN_SYNTHETIC_TK_MSG.with(|cell| cell.set(self.0));
    }
}

#[cfg(all(windows, not(test)))]
struct InFlightGuard;

#[cfg(all(windows, not(test)))]
impl InFlightGuard {
    fn push(entry: (usize, u32, usize, isize, usize)) -> Self {
        OVERLAY_IN_FLIGHT.with(|cell| cell.borrow_mut().push(entry));
        Self
    }
}

#[cfg(all(windows, not(test)))]
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        OVERLAY_IN_FLIGHT.with(|cell| {
            let _ = cell.borrow_mut().pop();
        });
    }
}

#[cfg(all(windows, not(test)))]
fn overlay_stacks() -> &'static Mutex<HashMap<usize, Vec<isize>>> {
    OVERLAY_GUARD_STACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(windows)]
fn ensure_overlay_guard(hwnd: windows_sys::Win32::Foundation::HWND) {
    #[cfg(test)]
    {
        let _ = hwnd;
        return;
    }
    #[cfg(not(test))]
    {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        if hwnd.is_null() || !native_controls() {
            return;
        }
        let ours = overlay_guard_proc as *const () as isize;
        let presenter_base = larp_gpu::presenter_window_proc_addr();
        let hle_base = crate::modules::lifecycle::window_proc_addr();
        // SAFETY: `hwnd` is a live window handle on this UI thread; we only read its
        // current `GWLP_WNDPROC` slot and layer `overlay_guard_proc` above external hooks.
        let current = unsafe { wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC) };
        if current == 0 || current == ours || current == presenter_base || current == hle_base {
            return;
        }

        let key = hwnd as usize;
        let depth = {
            let mut stacks = overlay_stacks().lock().unwrap_or_else(|e| e.into_inner());
            let stack = stacks.entry(key).or_default();
            if stack.contains(&current) {
                return;
            }
            stack.push(current);
            // SAFETY: setting `GWLP_WNDPROC` to our valid `extern "system"` callback `ours`.
            let replaced = unsafe {
                SetLastError(0);
                wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, ours)
            };
            if replaced == 0 && unsafe { GetLastError() } != 0 {
                let err = std::io::Error::last_os_error();
                stack.pop();
                tracing::warn!(
                    hwnd = format_args!("{key:#x}"),
                    error = %err,
                    "mouse: failed to install overlay WndProc guard above external subclass"
                );
                return;
            }
            if replaced != 0 && replaced != current && replaced != ours {
                if let Some(last) = stack.last_mut() {
                    *last = replaced;
                }
            }
            stack.len()
        };
        OVERLAY_GUARD_INSTALLED.store(true, Ordering::Release);
        static GUARD_HB: AtomicBool = AtomicBool::new(false);
        if !GUARD_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                hwnd = format_args!("{key:#x}"),
                depth,
                "mouse: installed overlay WndProc guard above external subclass (first)"
            );
        }
    }
}

#[cfg(all(windows, not(test)))]
fn forward_overlay_chain(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    start_idx: Option<usize>,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    let key = hwnd as usize;
    let in_synth = IN_SYNTHETIC_TK_MSG.with(std::cell::Cell::get);
    let stack = {
        let stacks = overlay_stacks().lock().unwrap_or_else(|e| e.into_inner());
        stacks.get(&key).cloned().unwrap_or_default()
    };
    if stack.is_empty() {
        // SAFETY: valid WndProc arguments passed through by OS.
        return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let idx = match start_idx {
        Some(i) if i < stack.len() => i,
        Some(_) => stack.len() - 1,
        None => {
            let reentered = OVERLAY_IN_FLIGHT.with(|cell| {
                cell.borrow()
                    .last()
                    .copied()
                    .filter(|&(h, m, w, l, _)| h == key && m == message && w == wparam && l == lparam)
                    .map(|(_, _, _, _, prev_idx)| prev_idx)
            });
            match reentered {
                Some(0) => {
                    // SAFETY: bottom of stack reached without a non-self target.
                    return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
                }
                Some(prev_idx) => prev_idx - 1,
                None => stack.len() - 1,
            }
        }
    };
    let target = stack[idx];
    let is_top = idx == stack.len() - 1;
    let res = {
        let _guard = InFlightGuard::push((key, message, wparam, lparam, idx));
        // SAFETY: `target` is a previous `GWLP_WNDPROC` token captured by `ensure_overlay_guard`.
        unsafe {
            let proc = std::mem::transmute::<isize, wm::WNDPROC>(target);
            wm::CallWindowProcW(proc, hwnd, message, wparam, lparam)
        }
    };
    if message == wm::WM_NCDESTROY && is_top && !in_synth {
        overlay_stacks()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        TK_SUSPEND_STATE.store(TkSuspend::Active as u8, Ordering::Release);
    }
    res
}

#[cfg(windows)]
fn sync_truekeys_suspend(hwnd: windows_sys::Win32::Foundation::HWND, desired: TkSuspend) {
    #[cfg(test)]
    {
        let _ = hwnd;
        let prev = TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire));
        if prev == desired {
            return;
        }
        TK_SUSPEND_STATE.store(desired as u8, Ordering::Release);
        if desired != TkSuspend::Active {
            os_unclip();
        }
        return;
    }
    #[cfg(not(test))]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        if hwnd.is_null() || !OVERLAY_GUARD_INSTALLED.load(Ordering::Acquire) {
            return;
        }
        let prev = TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire));
        if prev == desired {
            return;
        }
        let top = {
            let stacks = overlay_stacks().lock().unwrap_or_else(|e| e.into_inner());
            stacks.get(&(hwnd as usize)).and_then(|s| s.len().checked_sub(1))
        };
        let Some(top) = top else { return };
        TK_SUSPEND_STATE.store(desired as u8, Ordering::Release);
        {
            let _synth = SynthGuard::enter();
            match (prev, desired) {
                (TkSuspend::Active, TkSuspend::MenuLoop) => {
                    let _ = forward_overlay_chain(hwnd, wm::WM_ENTERMENULOOP, 0, 0, Some(top));
                }
                (TkSuspend::Active, TkSuspend::Full) => {
                    let _ = forward_overlay_chain(hwnd, wm::WM_ENTERMENULOOP, 0, 0, Some(top));
                    let _ = forward_overlay_chain(hwnd, wm::WM_KILLFOCUS, 0, 0, Some(top));
                }
                (TkSuspend::MenuLoop, TkSuspend::Full) => {
                    let _ = forward_overlay_chain(hwnd, wm::WM_KILLFOCUS, 0, 0, Some(top));
                }
                (TkSuspend::Full, TkSuspend::MenuLoop) => {
                    if os_is_foreground(hwnd as usize) {
                        let _ = forward_overlay_chain(hwnd, wm::WM_SETFOCUS, 0, 0, Some(top));
                    }
                }
                (TkSuspend::Full, TkSuspend::Active) => {
                    if os_is_foreground(hwnd as usize) {
                        let _ = forward_overlay_chain(hwnd, wm::WM_SETFOCUS, 0, 0, Some(top));
                    }
                    let _ = forward_overlay_chain(hwnd, wm::WM_EXITMENULOOP, 0, 0, Some(top));
                }
                (TkSuspend::MenuLoop, TkSuspend::Active) => {
                    let _ = forward_overlay_chain(hwnd, wm::WM_EXITMENULOOP, 0, 0, Some(top));
                }
                _ => {}
            }
        }
        if desired != TkSuspend::Active {
            os_unclip();
            static SUSPEND_HB: AtomicBool = AtomicBool::new(false);
            if !SUSPEND_HB.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    state = ?desired,
                    "mouse: suspended external WndProc cursor lock (first)"
                );
            }
        } else {
            static RESUME_HB: AtomicBool = AtomicBool::new(false);
            if !RESUME_HB.swap(true, Ordering::Relaxed) {
                tracing::info!("mouse: resumed external WndProc cursor lock (first)");
            }
        }
    }
}

#[cfg(all(windows, not(test)))]
extern "system" fn overlay_guard_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    if IN_SYNTHETIC_TK_MSG.with(std::cell::Cell::get) {
        return forward_overlay_chain(hwnd, message, wparam, lparam, None);
    }
    let key = hwnd as usize;
    let is_fresh_entry = OVERLAY_IN_FLIGHT.with(|cell| {
        cell.borrow()
            .last()
            .copied()
            .is_none_or(|(h, m, w, l, _)| !(h == key && m == message && w == wparam && l == lparam))
    });
    if !is_fresh_entry {
        return forward_overlay_chain(hwnd, message, wparam, lparam, None);
    }

    let menu_open = crate::settings::is_open();
    let rebind = REBIND_CAPTURING.load(Ordering::Relaxed);
    let desired = desired_tk_suspend(
        native_controls(),
        menu_open,
        rebind,
        NATIVE_PAD_UNLOCK.load(Ordering::Relaxed),
        NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed),
    );
    if !(message == wm::WM_INPUT && TK_SUSPEND_STATE.load(Ordering::Acquire) == desired as u8) {
        sync_truekeys_suspend(hwnd, desired);
    }

    let cur_state = TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire));
    if menu_open {
        match message {
            wm::WM_SETCURSOR => {
                if handle_window_message(hwnd, message, wparam, lparam)
                    || (lparam as u16) == wm::HTCLIENT as u16
                {
                    return 1;
                }
                // SAFETY: non-client cursor message with valid window handle.
                return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
            }
            wm::WM_MOUSEACTIVATE => {
                return wm::MA_ACTIVATE as isize;
            }
            wm::WM_MOUSEMOVE
            | wm::WM_LBUTTONDOWN
            | wm::WM_LBUTTONDBLCLK
            | wm::WM_LBUTTONUP
            | wm::WM_RBUTTONDOWN
            | wm::WM_RBUTTONUP
            | wm::WM_MBUTTONDOWN
            | wm::WM_MBUTTONUP
            | wm::WM_XBUTTONDOWN
            | wm::WM_XBUTTONUP
            | wm::WM_MOUSEWHEEL => {
                let _ = handle_window_message(hwnd, message, wparam, lparam);
                return 0;
            }
            wm::WM_INPUT => {
                // SAFETY: default raw input cleanup without forwarding to external camera hooks.
                return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
            }
            wm::WM_SETFOCUS | wm::WM_KILLFOCUS => {
                let _ = handle_window_message(hwnd, message, wparam, lparam);
                return 0;
            }
            _ => {}
        }
    } else if cur_state != TkSuspend::Active {
        match message {
            wm::WM_MOUSEACTIVATE => {
                return wm::MA_ACTIVATE as isize;
            }
            wm::WM_SETCURSOR if (lparam as u16) == wm::HTCLIENT as u16 => {
                if !handle_window_message(hwnd, message, wparam, lparam) {
                    os_ensure_visible_cursor(false);
                }
                return 1;
            }
            wm::WM_SETFOCUS | wm::WM_KILLFOCUS if cur_state == TkSuspend::Full => {
                let _ = handle_window_message(hwnd, message, wparam, lparam);
                return 0;
            }
            _ => {}
        }
    }

    forward_overlay_chain(hwnd, message, wparam, lparam, None)
}

#[cfg(windows)]
pub(super) fn read_raw_mouse_delta_live(lparam: isize) -> Option<(i32, i32)> {
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
    let mut size = size_of::<RAWINPUT>() as u32;
    let got = unsafe {
        GetRawInputData(
            lparam as HRAWINPUT,
            RID_INPUT,
            raw.as_mut_ptr().cast(),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if got == u32::MAX {
        return None;
    }
    let raw = unsafe { raw.assume_init() };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return None;
    }
    let m = unsafe { raw.data.mouse };
    if (m.usFlags & 1) != 0 {
        return None;
    }
    if m.lLastX == 0 && m.lLastY == 0 {
        return None;
    }
    Some((m.lLastX, m.lLastY))
}

#[cfg(windows)]
fn os_raw_mouse_delta(lparam: isize) -> Option<(i32, i32)> {
    #[cfg(test)]
    if let Some(delta) = with_mock_os(|mock| mock.raw_mouse_delta) {
        return delta;
    }
    read_raw_mouse_delta_live(lparam)
}

/// Lock-free capture/menu/map snapshot polled by the dedicated Raw Input thread.
#[cfg(all(windows, not(test)))]
pub(super) fn raw_sink_state() -> Option<(bool, usize, bool, bool)> {
    let captured = CAPTURED.load(Ordering::Acquire);
    let cap_hwnd = CAPTURE_HWND.load(Ordering::Acquire);
    if !captured || cap_hwnd == 0 || !super::maps_keys() {
        return None;
    }
    let menu_open = crate::settings::is_open();
    let last_poll = LAST_MAP_POLL_US.load(Ordering::Acquire);
    let hint_fresh = last_poll != 0 && super::now().saturating_sub(last_poll) <= MAP_HINT_MAX_AGE_US;
    let map_open = MAP_RELEASED.load(Ordering::Relaxed)
        || (hint_fresh && MAP_OPEN_HINT.load(Ordering::Relaxed));
    Some((captured, cap_hwnd, menu_open, map_open))
}

/// Shared ingestion path for relative Raw Input mouse deltas from either the
/// dedicated `HWND_MESSAGE` thread (`dated_on_arrival = true`) or the fallback
/// game-window `WM_INPUT` path (`dated_on_arrival = false`).
#[cfg(windows)]
pub(super) fn ingest_raw_mouse_delta(dx: i32, dy: i32, dated_on_arrival: bool) {
    if dx == 0 && dy == 0 {
        return;
    }
    if dated_on_arrival {
        let cap = CAPTURE_HWND.load(Ordering::Acquire);
        if cap != 0 {
            keep_clipped(cap as windows_sys::Win32::Foundation::HWND, false);
        }
    }
    add_raw_motion(dx, dy);
    crate::vehicle::note_mouse_motion();
    if deliberate_motion(dx, dy) {
        super::note_motion_input();
    }
    // The direct camera's share (LARP_MOUSE_CAMERA=direct; nothing otherwise).
    if !RIGHT_STICK_MOUSE_ACTIVE.load(Ordering::Relaxed) {
        if dated_on_arrival {
            crate::mousehook::add_raw_motion_dated(dx, dy);
        } else {
            crate::mousehook::add_motion(dx, dy);
        }
    }
}

#[cfg(windows)]
pub fn register_raw_mouse(hwnd: windows_sys::Win32::Foundation::HWND) {
    let _ = register_raw_mouse_if_unset(hwnd as usize);
}

#[cfg(windows)]
fn register_raw_mouse_if_unset(hwnd: usize) -> bool {
    register_raw_mouse_inner(hwnd, false)
}

#[cfg(windows)]
fn register_raw_mouse_for(hwnd: usize) -> bool {
    register_raw_mouse_inner(hwnd, true)
}

#[cfg(windows)]
fn register_raw_mouse_inner(hwnd: usize, force_retarget: bool) -> bool {
    if hwnd == 0 || !mnk_enabled() {
        return false;
    }
    let _ = load_config();
    let raw_hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
    let outcome = {
        let mut guard = RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner());
        let current = *guard;
        if current == hwnd {
            return true;
        }
        if !needs_raw_input_registration(current, hwnd, force_retarget) {
            return false;
        }
        if os_register_raw_mouse(raw_hwnd) {
            *guard = hwnd;
            Ok(current)
        } else {
            Err(())
        }
    };
    match outcome {
        Ok(0) => {
            tracing::info!(
                hwnd = format_args!("{raw_hwnd:p}"),
                "mouse: Raw Input registered for KB+M camera control"
            );
            true
        }
        Ok(prev) => {
            tracing::info!(
                from = format_args!("{prev:#x}"),
                to = format_args!("{raw_hwnd:p}"),
                "mouse: Raw Input retargeted to foreground window"
            );
            true
        }
        Err(()) => {
            tracing::warn!(
                hwnd = format_args!("{raw_hwnd:p}"),
                "mouse: RegisterRawInputDevices failed"
            );
            false
        }
    }
}

#[cfg(windows)]
fn clear_raw_input_hwnd(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut guard = RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner());
    if *guard == hwnd {
        *guard = 0;
        true
    } else {
        false
    }
}

/// Pins the OS cursor to a 1×1 clip at the client centre while captured.
/// Full-client `ClipCursor` lets the pointer ride the edges and stalls relative
/// Raw Input deltas; centre-lock matches Darner/FPS relative-mouse behaviour (#1063).
#[cfg(windows)]
fn clip_cursor_to_client_center(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, SetCursorPos};
    let Some(clip) = centre_clip(hwnd) else {
        return;
    };
    // SAFETY: plain calls with a local rectangle.
    unsafe {
        let _ = SetCursorPos(clip.left, clip.top);
        ClipCursor(&clip);
    }
}

/// The centre of a client rectangle (client coordinates); `None` for an
/// empty one (a minimized window).
fn client_centre(left: i32, top: i32, right: i32, bottom: i32) -> Option<(i32, i32)> {
    (right > left && bottom > top).then_some(((left + right) / 2, (top + bottom) / 2))
}

/// The 1×1 clip at the window's client centre on screen, where a captured
/// cursor is kept (`clip_cursor_to_client_center`).
#[cfg(windows)]
fn centre_clip(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<windows_sys::Win32::Foundation::RECT> {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut rc = RECT::default();
    // SAFETY: plain calls on the title's window with local out values.
    unsafe {
        if GetClientRect(hwnd, &mut rc) == 0 {
            return None;
        }
        let (x, y) = client_centre(rc.left, rc.top, rc.right, rc.bottom)?;
        let mut c = POINT { x, y };
        ClientToScreen(hwnd, &mut c);
        Some(RECT { left: c.x, top: c.y, right: c.x + 1, bottom: c.y + 1 })
    }
}

/// When the captured cursor's clip was last checked (µs, `super::now`).
static CLIP_CHECKED_AT: AtomicU64 = AtomicU64::new(0);
/// How often `keep_clipped` checks the clip at most, unless forced.
const CLIP_CHECK_US: u64 = 50_000;

fn clip_check_due(now: u64, last: u64, force: bool) -> bool {
    force || now.saturating_sub(last) >= CLIP_CHECK_US
}

/// Re-applies the 1×1 centre clip if Windows dropped or replaced it (e.g.
/// toast notifications, overlays, or display/window moves), at most every
/// `CLIP_CHECK_US` unless `force` (#3189).
#[cfg(windows)]
fn keep_clipped(hwnd: windows_sys::Win32::Foundation::HWND, force: bool) {
    #[cfg(test)]
    if with_mock_os(|mock| {
        if force {
            mock.ops.push(MockOsOp::ClipCenter(hwnd as usize));
        }
    })
    .is_some()
    {
        return;
    }
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClipCursor, GetForegroundWindow};
    if !CAPTURED.load(Ordering::Relaxed) {
        return;
    }
    let now = super::now();
    if !clip_check_due(now, CLIP_CHECKED_AT.load(Ordering::Relaxed), force) {
        return;
    }
    CLIP_CHECKED_AT.store(now, Ordering::Relaxed);
    // SAFETY: plain calls with local out values.
    unsafe {
        if GetForegroundWindow() != hwnd {
            return;
        }
        let Some(want) = centre_clip(hwnd) else {
            return;
        };
        let mut clip = RECT::default();
        let same = GetClipCursor(&mut clip) != 0
            && (clip.left, clip.top, clip.right, clip.bottom) == (want.left, want.top, want.right, want.bottom);
        if !same {
            clip_cursor_to_client_center(hwnd);
        }
    }
}

/// Acquires, transfers, or releases relative mouse capture for `hwnd`.
///
/// Returns `true` when `capture` is `true` and `hwnd` holds active mouse capture
/// (with Raw Input registered to `hwnd`), or `false` when releasing capture
/// (`capture == false`) or when capture acquisition fails (`hwnd` is null,
/// KB+M is disabled, or `RegisterRawInputDevices` fails — leaving any existing
/// capture owner undisturbed).
#[cfg(windows)]
pub fn set_capture(hwnd: windows_sys::Win32::Foundation::HWND, capture: bool) -> bool {
    let target = hwnd as usize;
    if capture {
        if target == 0 || !mnk_enabled() {
            return false;
        }
        let _state_guard = CAPTURE_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !register_raw_mouse_for(target) {
            return false;
        }
        let hidden_here = thread_hidden_by_hwnd();
        let prev_hwnd = CAPTURE_HWND.swap(target, Ordering::AcqRel);
        let prev = CAPTURED.swap(true, Ordering::AcqRel);
        PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
        if !prev {
            os_clip_center(hwnd);
            hide_cursor_on_this_thread(target);
            if prev_hwnd != 0 && prev_hwnd != target && hidden_here != prev_hwnd {
                os_post_cursor_sync(prev_hwnd);
            }
            tracing::debug!(
                hwnd = format_args!("{hwnd:p}"),
                "mouse: captured for camera look (centre-locked)"
            );
        } else if prev_hwnd != target {
            os_clip_center(hwnd);
            // Win32 ShowCursor maintains a per-thread display count: hide once on
            // this thread (or hand off ownership on the same thread without a second
            // hide) and post WM_NULL to prev_hwnd when it ran on another thread.
            hide_cursor_on_this_thread(target);
            if prev_hwnd != 0 && hidden_here != prev_hwnd {
                os_post_cursor_sync(prev_hwnd);
            }
            tracing::debug!(
                from = format_args!("{prev_hwnd:#x}"),
                to = format_args!("{hwnd:p}"),
                "mouse: capture transferred to foreground window"
            );
        } else {
            hide_cursor_on_this_thread(target);
        }
        FOCUS_RELEASED.store(false, Ordering::Relaxed);
        true
    } else {
        let _state_guard = CAPTURE_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let current_hwnd = CAPTURE_HWND.load(Ordering::Acquire);
        if target != 0 && current_hwnd != 0 && current_hwnd != target {
            drop(_state_guard);
            reconcile_thread_cursor();
            return false;
        }
        let hidden_here = thread_hidden_by_hwnd();
        let prev_hwnd = CAPTURE_HWND.swap(0, Ordering::AcqRel);
        let prev = CAPTURED.swap(false, Ordering::AcqRel);
        if prev {
            os_unclip();
            if hidden_here != 0 {
                show_cursor_on_this_thread();
            }
            if prev_hwnd != 0 && hidden_here != prev_hwnd {
                os_post_cursor_sync(prev_hwnd);
            }
            MOUSE_BUTTONS.store(0, Ordering::Relaxed);
            RIGHT_STICK_MOUSE_ACTIVE.store(false, Ordering::Relaxed);
            discard_motion();
            tracing::debug!("mouse: released");
        } else if hidden_here != 0 {
            show_cursor_on_this_thread();
        }
        false
    }
}

/// What the open world map does with a window message: whether the mouse is
/// let go for it (and taken back once the map closes), and whether the
/// message goes to the map (`crate::mapmouse`) instead of the play handling.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapRoute {
    let_go: bool,
    to_map: bool,
}

/// [`MapRoute`] of `message` while the map is open. With
/// `LARP_MAP_MOUSE=wheel` (`wheel_only`) the mouse is never let go and the
/// map gets the wheel alone: moves, raw input and the buttons stay on the
/// captured path, as in play.
#[cfg(windows)]
fn map_route(wheel_only: bool, message: u32) -> MapRoute {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if wheel_only {
        return MapRoute {
            let_go: false,
            to_map: message == wm::WM_MOUSEWHEEL,
        };
    }
    let to_map = matches!(
        message,
        wm::WM_MOUSEMOVE
            | wm::WM_LBUTTONDOWN
            | wm::WM_LBUTTONUP
            | wm::WM_RBUTTONDOWN
            | wm::WM_RBUTTONUP
            | wm::WM_MBUTTONDOWN
            | wm::WM_MBUTTONUP
            | wm::WM_XBUTTONDOWN
            | wm::WM_MOUSEWHEEL
    );
    // Only physical mouse activity lets go of the capture: any other window
    // message leaves a pad-driven map alone, so opening the map with a
    // controller never pops the OS cursor. Touching the mouse still takes
    // over at once (raw input releases it; the next move or click drives).
    MapRoute {
        let_go: to_map || message == wm::WM_INPUT,
        to_map,
    }
}

/// A let-go for the map, F10 menu, pause menu or a focus loss was previously
/// taken back only on a mouse move (or click): the OS pointer stayed on screen
/// if the player closed the overlay or alt-tabbed back without nudging the
/// mouse. Called from each input poll; once the overlay closes or focus returns,
/// nudges the foreground window (`WM_NULL`) so `handle_window_message` retakes
/// capture cleanly while preserving Hurricane's controller handoff state.
#[cfg(windows)]
pub(super) fn retake_after_release() {
    let hwnd = raw_input_hwnd();
    if hwnd == 0 {
        return;
    }
    let menu_open = crate::settings::is_open();
    let was_open = MENU_WAS_OPEN.swap(menu_open, Ordering::Relaxed);
    if menu_open {
        if !was_open {
            MENU_MOUSE_MOVED.store(false, Ordering::Relaxed);
            if MENU_CAPTURE.load(Ordering::Relaxed) != MENU_CAP_F10_PENDING {
                MENU_CURSOR_SYNCED.store(false, Ordering::Relaxed);
            }
        }
        // Promote an F10 press observed before the poll thread opened the menu
        // even when no window message arrives while the menu is open.
        let _ = MENU_CAPTURE.compare_exchange(
            MENU_CAP_F10_PENDING,
            MENU_CAP_OPEN,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        let tk_needs_suspend = native_controls()
            && (cfg!(test) || OVERLAY_GUARD_INSTALLED.load(Ordering::Acquire))
            && TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Relaxed)) != TkSuspend::Full;
        if (is_captured()
            || tk_needs_suspend
            || ((PAD_HIDES_CURSOR.load(Ordering::Relaxed)
                || MAP_RELEASED.load(Ordering::Relaxed)
                || native_controls())
                && !MENU_CURSOR_SYNCED.load(Ordering::Relaxed)
                && menu_wants_visible_cursor()))
            && os_is_foreground(hwnd)
        {
            os_post_cursor_sync(hwnd);
        }
        return;
    } else if was_open {
        MENU_MOUSE_MOVED.store(false, Ordering::Relaxed);
        let had_synced = MENU_CURSOR_SYNCED.swap(false, Ordering::Relaxed);
        let tk_full = native_controls()
            && TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Relaxed)) == TkSuspend::Full;
        if ((had_synced && PAD_HIDES_CURSOR.load(Ordering::Relaxed)) || tk_full)
            && os_is_foreground(hwnd)
        {
            os_post_cursor_sync(hwnd);
        }
    }
    #[cfg(not(test))]
    if native_controls()
        && !OVERLAY_GUARD_INSTALLED.load(Ordering::Acquire)
        && (OVERLAY_GUARD_POLL_TICK.fetch_add(1, Ordering::Relaxed) & 31) == 0
        && os_is_foreground(hwnd)
    {
        os_post_cursor_sync(hwnd);
    }
    if !mnk_enabled() || PAD_HIDES_CURSOR.load(Ordering::Relaxed) {
        return;
    }
    let pending = MAP_RELEASED.load(Ordering::Relaxed)
        || PAUSE_RELEASED.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_OPEN
        || FOCUS_RELEASED.load(Ordering::Relaxed);
    // Only while the window is in front: the handler's take-back needs it, so a
    // window behind another is not nudged once a poll until it comes back.
    if pending && os_is_foreground(hwnd) && !crate::mapmouse::is_map_active() {
        static RETAKE_HB: AtomicBool = AtomicBool::new(false);
        if !RETAKE_HB.swap(true, Ordering::Relaxed) {
            tracing::info!("mouse: auto-recapture after map/F10/refocus active (first nudge)");
        }
        os_post_cursor_sync(hwnd);
    }
}

/// Before a focus loss lets the mouse go: remember whether it was held (or let
/// go only for the map/menu) so it is taken back once the window is in front
/// again, without disturbing intentional F6 or controller releases.
#[cfg(windows)]
fn note_focus_release(target: usize) {
    if owns_capture(target)
        || MAP_RELEASED.load(Ordering::Relaxed)
        || PAUSE_RELEASED.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) != MENU_CAP_IDLE
    {
        FOCUS_RELEASED.store(true, Ordering::Relaxed);
    }
}

#[cfg(windows)]
fn os_is_foreground(hwnd: usize) -> bool {
    #[cfg(test)]
    if let Some(fg) = with_mock_os(|mock| mock.foreground) {
        return fg == hwnd;
    }
    // SAFETY: `GetForegroundWindow` takes no arguments and the returned HWND is
    // compared solely as an address without dereferencing.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as usize == hwnd }
}

#[cfg(windows)]
fn should_hide_pad_cursor(message: u32, lparam: isize, foreground: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    message == wm::WM_SETCURSOR && foreground && (lparam as u16) == wm::HTCLIENT as u16
}

#[cfg(windows)]
fn pause_dock_hit(hwnd: windows_sys::Win32::Foundation::HWND, lparam: isize) -> bool {
    if hwnd.is_null() {
        return false;
    }
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: live window handle passed by WndProc.
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return false;
    }
    let cw = (rc.right - rc.left).max(0) as u32;
    let ch = (rc.bottom - rc.top).max(0) as u32;
    let px = (lparam as u32 & 0xFFFF) as i16 as i32;
    let py = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
    larp_gpu::overlay::pause_dock_contains(px, py, cw, ch)
}

#[cfg(windows)]
fn client_pointer_coords(
    hwnd: windows_sys::Win32::Foundation::HWND,
    lparam: isize,
    screen_coords: bool,
) -> Option<(i32, i32, u32, u32)> {
    let px = (lparam as u32 & 0xFFFF) as i16 as i32;
    let py = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
    #[cfg(test)]
    if with_mock_os(|_| {}).is_some() {
        return Some((px, py, 1920, 1080));
    }
    if hwnd.is_null() {
        return None;
    }
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: live window handle passed by WndProc.
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return None;
    }
    let cw = (rc.right - rc.left).max(0) as u32;
    let ch = (rc.bottom - rc.top).max(0) as u32;
    if cw == 0 || ch == 0 {
        return None;
    }
    if screen_coords {
        let mut pt = POINT { x: px, y: py };
        // SAFETY: live window handle and stack POINT.
        if unsafe { ScreenToClient(hwnd, &mut pt) } == 0 {
            return None;
        }
        Some((pt.x, pt.y, cw, ch))
    } else {
        Some((px, py, cw, ch))
    }
}

#[cfg(windows)]
fn menu_mouse_button(message: u32, wparam: usize) -> Option<(u32, u8, bool)> {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    match message {
        wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => Some((MB_LEFT, 0x01, true)),
        wm::WM_LBUTTONUP => Some((MB_LEFT, 0x01, false)),
        wm::WM_RBUTTONDOWN => Some((MB_RIGHT, 0x02, true)),
        wm::WM_RBUTTONUP => Some((MB_RIGHT, 0x02, false)),
        wm::WM_MBUTTONDOWN => Some((MB_MIDDLE, 0x04, true)),
        wm::WM_MBUTTONUP => Some((MB_MIDDLE, 0x04, false)),
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let hi = (wparam >> 16) as u16;
            let down = message == wm::WM_XBUTTONDOWN;
            match hi {
                1 => Some((MB_X1, 0x05, down)),
                2 => Some((MB_X2, 0x06, down)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Routes pointer/wheel/rebind messages inside the F10 settings overlay without
/// stealing capture or calling controller/KB+M handoff timers (C3 invariant).
#[cfg(windows)]
fn dispatch_menu_pointer(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if message == wm::WM_MOUSEMOVE {
        MENU_MOUSE_MOVED.store(true, Ordering::Relaxed);
        if let Some((px, py, cw, ch)) = client_pointer_coords(hwnd, lparam, false) {
            crate::settings::handle_pointer_move(px, py, cw, ch);
        }
        os_ensure_visible_cursor(crate::settings::menu_hover_interactive());
        MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
        return Some(false);
    }
    if message == wm::WM_MOUSEWHEEL {
        let delta = ((wparam >> 16) as u16) as i16;
        if REBIND_CAPTURING.load(Ordering::Relaxed) {
            if delta != 0 {
                REBIND_MOUSE_VK.store(if delta > 0 { VK_WHEEL_UP } else { VK_WHEEL_DOWN }, Ordering::Relaxed);
            }
            return Some(true);
        }
        if let Some((px, py, cw, ch)) = client_pointer_coords(hwnd, lparam, true) {
            crate::settings::handle_pointer_wheel(delta, px, py, cw, ch);
        }
        return Some(true);
    }
    if let Some((bit, vk, down)) = menu_mouse_button(message, wparam) {
        if !down {
            // Let WM_*BUTTONUP fall through to clear `MOUSE_BUTTONS` cleanly.
            return None;
        }
        REBIND_MOUSE_HELD.fetch_or(bit, Ordering::Relaxed);
        static MENU_PTR_HB: AtomicBool = AtomicBool::new(false);
        if !MENU_PTR_HB.swap(true, Ordering::Relaxed) {
            tracing::info!("mouse: F10 overlay pointer/wheel routing active");
        }
        if REBIND_CAPTURING.load(Ordering::Relaxed) {
            if vk == 0x01
                && let Some((px, py, cw, ch)) = client_pointer_coords(hwnd, lparam, false)
                && crate::settings::is_rebind_cancel_hit(px, py, cw, ch)
            {
                crate::settings::handle_pointer_button(false, px, py, cw, ch);
                return Some(true);
            }
            REBIND_MOUSE_VK.store(vk, Ordering::Relaxed);
            return Some(true);
        }
        if (vk == 0x01 || vk == 0x02)
            && let Some((px, py, cw, ch)) = client_pointer_coords(hwnd, lparam, false)
        {
            crate::settings::handle_pointer_button(vk == 0x02, px, py, cw, ch);
        }
        return Some(true);
    }
    None
}

#[cfg(windows)]
pub fn handle_window_message(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    reconcile_thread_cursor();

    if IN_SYNTHETIC_TK_MSG.with(std::cell::Cell::get) {
        return true;
    }
    if native_controls()
        && !hwnd.is_null()
        && !(message == wm::WM_INPUT && OVERLAY_GUARD_INSTALLED.load(Ordering::Acquire))
    {
        ensure_overlay_guard(hwnd);
        let desired = desired_tk_suspend(
            true,
            crate::settings::is_open(),
            REBIND_CAPTURING.load(Ordering::Relaxed),
            NATIVE_PAD_UNLOCK.load(Ordering::Relaxed),
            NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed),
        );
        sync_truekeys_suspend(hwnd, desired);
    }

    let target = hwnd as usize;
    let cleared_raw_target = if matches!(message, wm::WM_DESTROY | wm::WM_NCDESTROY) {
        clear_raw_input_hwnd(target)
    } else {
        false
    };
    if let Some((bit, _, false)) = menu_mouse_button(message, wparam) {
        REBIND_MOUSE_HELD.fetch_and(!bit, Ordering::Relaxed);
    }
    let menu_open = crate::settings::is_open();
    // Interactive ESC pause-menu `KHAMCITY SETTINGS` dock works regardless of MnK toggle
    // and intercepts hover/click before mapmouse or capture logic sees the message.
    if !menu_open
        && !REBIND_CAPTURING.load(Ordering::Relaxed)
        && larp_gpu::overlay::pause_dock_visible()
        && matches!(message, wm::WM_MOUSEMOVE | wm::WM_LBUTTONDOWN)
    {
        let hit = pause_dock_hit(hwnd, lparam);
        if message == wm::WM_MOUSEMOVE {
            crate::settings::set_pause_dock_hover(hit);
        } else if hit {
            if owns_capture(target) {
                set_capture(hwnd, false);
                MENU_CAPTURE.store(MENU_CAP_OPEN, Ordering::Relaxed);
            } else if PAUSE_RELEASED.load(Ordering::Relaxed) || MAP_RELEASED.load(Ordering::Relaxed) {
                MENU_CAPTURE.store(MENU_CAP_OPEN, Ordering::Relaxed);
            }
            if crate::settings::open_from_pause_dock() {
                os_ensure_visible_cursor(crate::settings::menu_hover_interactive());
                MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
                return true;
            }
        }
    }
    if !mnk_enabled() {
        if owns_capture(target) {
            FOCUS_RELEASED.store(false, Ordering::Relaxed);
            MAP_RELEASED.store(false, Ordering::Relaxed);
            PAUSE_RELEASED.store(false, Ordering::Relaxed);
            PAD_RELEASED.store(false, Ordering::Relaxed);
            PAD_RELEASE_POS.store(0, Ordering::Relaxed);
            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
            set_capture(hwnd, false);
        }
        if menu_open
            && let Some(handled) = dispatch_menu_pointer(hwnd, message, wparam, lparam)
        {
            return handled;
        }
        if menu_open {
            if message == wm::WM_SETCURSOR {
                return handle_menu_setcursor(hwnd, target, lparam);
            }
            if message == wm::WM_NULL
                && menu_wants_visible_cursor()
                && !hwnd.is_null()
                && os_is_foreground(target)
            {
                os_ensure_visible_cursor(crate::settings::menu_hover_interactive());
                MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
            }
            return false;
        }
        let foreground = !hwnd.is_null() && unsafe { wm::GetForegroundWindow() == hwnd };
        if should_hide_pad_cursor(message, lparam, foreground) {
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return true;
        }
        return false;
    }
    if target != 0
        && !matches!(message, wm::WM_INPUT | wm::WM_DESTROY | wm::WM_NCDESTROY)
        && raw_input_hwnd() == 0
    {
        let _ = register_raw_mouse_if_unset(target);
    }

    // Fast path for high-rate captured `WM_INPUT` packets: skip `mapmouse::is_map_active()`
    // when the 8 ms poll recently confirmed the map is closed.
    let hint_fresh = {
        let last = LAST_MAP_POLL_US.load(Ordering::Acquire);
        last != 0 && super::now().saturating_sub(last) <= MAP_HINT_MAX_AGE_US
    };
    let on_map = if message == wm::WM_INPUT
        && owns_capture(target)
        && !MAP_RELEASED.load(Ordering::Relaxed)
        && hint_fresh
        && !MAP_OPEN_HINT.load(Ordering::Relaxed)
    {
        false
    } else {
        crate::mapmouse::is_map_active()
    };
    let on_pause = false;
    if menu_open {
        if owns_capture(target) {
            set_capture(hwnd, false);
            MENU_CAPTURE.store(MENU_CAP_OPEN, Ordering::Relaxed);
        } else if MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_F10_PENDING
            && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
        {
            MENU_CAPTURE.store(MENU_CAP_OPEN, Ordering::Relaxed);
        }
        if let Some(handled) = dispatch_menu_pointer(hwnd, message, wparam, lparam) {
            return handled;
        }
    }
    if !menu_open && on_map {
        let route = map_route(crate::mapmouse::wheel_only(), message);
        if route.let_go && owns_capture(target) {
            set_capture(hwnd, false);
            MAP_RELEASED.store(true, Ordering::Relaxed);
        }
        if route.to_map && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target) {
            crate::mapmouse::on_message(hwnd, message, wparam, lparam);
            return false;
        }
    } else if on_pause {
        if !PAD_HIDES_CURSOR.load(Ordering::Relaxed) && owns_capture(target) {
            set_capture(hwnd, false);
            PAUSE_RELEASED.store(true, Ordering::Relaxed);
        }
    } else if (MAP_RELEASED.load(Ordering::Relaxed)
        || PAUSE_RELEASED.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_OPEN
        || (FOCUS_RELEASED.load(Ordering::Relaxed) && os_is_foreground(target)))
        && matches!(message, wm::WM_MOUSEMOVE | wm::WM_INPUT | wm::WM_NULL)
        && !menu_open
        && !PAD_HIDES_CURSOR.load(Ordering::Relaxed)
        && !(native_controls()
            && (NATIVE_PAD_UNLOCK.load(Ordering::Relaxed)
                || NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed)))
        && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
        && set_capture(hwnd, true)
    {
        MAP_RELEASED.store(false, Ordering::Relaxed);
        PAUSE_RELEASED.store(false, Ordering::Relaxed);
        FOCUS_RELEASED.store(false, Ordering::Relaxed);
        PAD_RELEASED.store(false, Ordering::Relaxed);
        PAD_RELEASE_POS.store(0, Ordering::Relaxed);
        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
    } else if native_controls()
        && NATIVE_PAD_UNLOCK.load(Ordering::Relaxed)
        && message == wm::WM_MOUSEMOVE
        && !menu_open
        && !owns_capture(target)
        && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
    {
        let mx = (lparam as u32 & 0xFFFF) as i16 as i32;
        let my = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
        let prev = PAD_RELEASE_POS.load(Ordering::Relaxed);
        let (moved, next) = pad_recapture_moved(prev, mx, my);
        if next != prev {
            PAD_RELEASE_POS.store(next, Ordering::Relaxed);
        }
        if moved && PAD_HIDES_CURSOR.swap(false, Ordering::Relaxed) {
            os_ensure_visible_cursor(false);
        }
    } else if PAD_RELEASED.load(Ordering::Relaxed)
        && message == wm::WM_MOUSEMOVE
        && !menu_open
        && !owns_capture(target)
        && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
    {
        let mx = (lparam as u32 & 0xFFFF) as i16 as i32;
        let my = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
        let prev = PAD_RELEASE_POS.load(Ordering::Relaxed);
        let (moved, next) = pad_recapture_moved(prev, mx, my);
        if next != prev {
            PAD_RELEASE_POS.store(next, Ordering::Relaxed);
        }
        if moved && super::yield_pad_to_mnk_from_motion() {
            if super::maps_keys() && set_capture(hwnd, true) {
                PAD_RELEASED.store(false, Ordering::Relaxed);
                PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                super::note_input(super::LastInput::KeyboardMouse);
                static RECAP_HB: AtomicBool = AtomicBool::new(false);
                if !RECAP_HB.swap(true, Ordering::Relaxed) {
                    tracing::info!("mouse: seamless controller -> KB+M recapture active");
                }
            }
        }
    }

    if !menu_open
        && matches!(
            message,
            wm::WM_LBUTTONDOWN
                | wm::WM_RBUTTONDOWN
                | wm::WM_MBUTTONDOWN
                | wm::WM_XBUTTONDOWN
                | wm::WM_MOUSEWHEEL
        )
    {
        super::note_input(super::LastInput::KeyboardMouse);
    }

    match message {
        wm::WM_NULL => {
            if menu_open {
                if menu_wants_visible_cursor() && !hwnd.is_null() && os_is_foreground(target) {
                    os_ensure_visible_cursor(crate::settings::menu_hover_interactive());
                    MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
                }
            } else if !on_map
                && !REBIND_CAPTURING.load(Ordering::Relaxed)
                && PAD_HIDES_CURSOR.load(Ordering::Relaxed)
                && !hwnd.is_null()
                && unsafe { wm::GetForegroundWindow() == hwnd }
            {
                unsafe { wm::SetCursor(std::ptr::null_mut()) };
            }
            false
        }
        wm::WM_SETCURSOR => {
            if menu_open {
                return handle_menu_setcursor(hwnd, target, lparam);
            }
            let foreground = !hwnd.is_null() && unsafe { wm::GetForegroundWindow() == hwnd };
            if on_map
                && !crate::mapmouse::wheel_only()
                && MENU_CAPTURE.load(Ordering::Relaxed) != MENU_CAP_F10_PENDING
                && foreground
                && (lparam as u16) == wm::HTCLIENT as u16
            {
                MENU_CURSOR_SYNCED.store(false, Ordering::Relaxed);
                unsafe { wm::SetCursor(std::ptr::null_mut()) };
                return true;
            }
            if !on_map
                && !(on_pause && !PAD_HIDES_CURSOR.load(Ordering::Relaxed))
                && !REBIND_CAPTURING.load(Ordering::Relaxed)
                && (owns_capture(target) || PAD_HIDES_CURSOR.load(Ordering::Relaxed))
                && should_hide_pad_cursor(message, lparam, foreground)
            {
                static LOGGED_CURSOR_HIDE: AtomicBool = AtomicBool::new(false);
                if !LOGGED_CURSOR_HIDE.load(Ordering::Relaxed)
                    && !LOGGED_CURSOR_HIDE.swap(true, Ordering::Relaxed)
                {
                    tracing::info!(
                        captured = owns_capture(target),
                        pad_hidden = PAD_HIDES_CURSOR.load(Ordering::Relaxed),
                        "mouse: WM_SETCURSOR hiding OS cursor over foreground game client"
                    );
                }
                unsafe { wm::SetCursor(std::ptr::null_mut()) };
                return true;
            }
            false
        }
        wm::WM_SIZE | wm::WM_MOVE | wm::WM_WINDOWPOSCHANGED | wm::WM_DISPLAYCHANGE => {
            if owns_capture(target) {
                keep_clipped(hwnd, true);
            }
            false
        }
        wm::WM_SETFOCUS => {
            if target != 0 {
                let _ = register_raw_mouse_for(target);
            }
            if owns_capture(target) {
                os_clip_center(hwnd);
            }
            false
        }
        wm::WM_KILLFOCUS => {
            REBIND_MOUSE_HELD.store(0, Ordering::Relaxed);
            if owns_window_focus(capture_hwnd(), raw_input_hwnd(), target) {
                note_focus_release(target);
                MAP_RELEASED.store(false, Ordering::Relaxed);
                PAUSE_RELEASED.store(false, Ordering::Relaxed);
                PAD_RELEASED.store(false, Ordering::Relaxed);
                PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                crate::mapmouse::on_focus_lost();
                set_capture(hwnd, false);
            }
            false
        }
        wm::WM_ACTIVATE => {
            if (wparam & 0xFFFF) == 0 {
                REBIND_MOUSE_HELD.store(0, Ordering::Relaxed);
                if owns_window_focus(capture_hwnd(), raw_input_hwnd(), target) {
                    note_focus_release(target);
                    MAP_RELEASED.store(false, Ordering::Relaxed);
                    PAUSE_RELEASED.store(false, Ordering::Relaxed);
                    PAD_RELEASED.store(false, Ordering::Relaxed);
                    PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                    MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                    crate::mapmouse::on_focus_lost();
                    set_capture(hwnd, false);
                }
            } else {
                if target != 0 {
                    let _ = register_raw_mouse_for(target);
                }
                if owns_capture(target) {
                    os_clip_center(hwnd);
                }
            }
            false
        }
        wm::WM_DESTROY | wm::WM_NCDESTROY => {
            REBIND_MOUSE_HELD.store(0, Ordering::Relaxed);
            let cap = capture_hwnd();
            let owns_focus = if cap != 0 {
                cap == target
            } else {
                cleared_raw_target || owns_window_focus(0, raw_input_hwnd(), target)
            };
            if target != 0 && owns_focus {
                FOCUS_RELEASED.store(false, Ordering::Relaxed);
                MAP_RELEASED.store(false, Ordering::Relaxed);
                PAUSE_RELEASED.store(false, Ordering::Relaxed);
                PAD_RELEASED.store(false, Ordering::Relaxed);
                PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                crate::mapmouse::on_focus_lost();
                set_capture(hwnd, false);
            }
            false
        }
        wm::WM_LBUTTONDOWN => {
            if menu_open || on_pause || REBIND_CAPTURING.load(Ordering::Relaxed) {
                return false;
            }
            if !owns_capture(target) {
                if native_controls()
                    && (NATIVE_PAD_UNLOCK.load(Ordering::Relaxed)
                        || NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed))
                {
                    return false;
                }
                super::yield_pad_to_mnk();
                if super::maps_keys() && set_capture(hwnd, true) {
                    PAD_RELEASED.store(false, Ordering::Relaxed);
                    PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                    MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                    return true;
                }
                return false;
            }
            mouse_down(MB_LEFT);
            false
        }
        wm::WM_LBUTTONUP => {
            if !is_captured() || owns_capture(target) {
                MOUSE_BUTTONS.fetch_and(!MB_LEFT, Ordering::Relaxed);
            }
            false
        }
        wm::WM_RBUTTONDOWN => {
            if menu_open || on_pause || REBIND_CAPTURING.load(Ordering::Relaxed) {
                return false;
            }
            if !owns_capture(target) && PAD_HIDES_CURSOR.load(Ordering::Relaxed) {
                if native_controls()
                    && (NATIVE_PAD_UNLOCK.load(Ordering::Relaxed)
                        || NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed))
                {
                    return false;
                }
                super::yield_pad_to_mnk();
                if super::maps_keys() && set_capture(hwnd, true) {
                    PAD_RELEASED.store(false, Ordering::Relaxed);
                    PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                    MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                    mouse_down(MB_RIGHT);
                    return false;
                }
            }
            if owns_capture(target) {
                mouse_down(MB_RIGHT);
            }
            false
        }
        wm::WM_RBUTTONUP => {
            if !is_captured() || owns_capture(target) {
                MOUSE_BUTTONS.fetch_and(!MB_RIGHT, Ordering::Relaxed);
            }
            false
        }
        wm::WM_MBUTTONDOWN => {
            if REBIND_CAPTURING.load(Ordering::Relaxed) {
                REBIND_MOUSE_VK.store(0x04, Ordering::Relaxed);
                return true;
            }
            if owns_capture(target) {
                mouse_down(MB_MIDDLE);
            }
            false
        }
        wm::WM_MBUTTONUP => {
            if !is_captured() || owns_capture(target) {
                MOUSE_BUTTONS.fetch_and(!MB_MIDDLE, Ordering::Relaxed);
            }
            false
        }
        wm::WM_XBUTTONDOWN => {
            let hi = (wparam >> 16) as u16;
            if REBIND_CAPTURING.load(Ordering::Relaxed) {
                if hi == 1 {
                    REBIND_MOUSE_VK.store(0x05, Ordering::Relaxed);
                    return true;
                } else if hi == 2 {
                    REBIND_MOUSE_VK.store(0x06, Ordering::Relaxed);
                    return true;
                }
            }
            if owns_capture(target) {
                if hi == 1 {
                    mouse_down(MB_X1);
                } else if hi == 2 {
                    mouse_down(MB_X2);
                }
            }
            false
        }
        wm::WM_XBUTTONUP => {
            let hi = (wparam >> 16) as u16;
            if !is_captured() || owns_capture(target) {
                if hi == 1 {
                    MOUSE_BUTTONS.fetch_and(!MB_X1, Ordering::Relaxed);
                } else if hi == 2 {
                    MOUSE_BUTTONS.fetch_and(!MB_X2, Ordering::Relaxed);
                }
            }
            false
        }
        wm::WM_MOUSEWHEEL => {
            if owns_capture(target) {
                let delta = ((wparam >> 16) as u16) as i16;
                let signed = if WHEEL_INVERT.load(Ordering::Relaxed) {
                    -i32::from(delta)
                } else {
                    i32::from(delta)
                };
                WHEEL_ACCUM.fetch_add(signed, Ordering::Relaxed);
            }
            false
        }
        wm::WM_SYSKEYDOWN => {
            // On Windows, F10 delivers WM_SYSKEYDOWN rather than WM_KEYDOWN.
            // Release capture when opening the menu and mark it to re-capture on close.
            if wparam == 0x79 /* VK_F10 */ && !menu_open {
                if owns_capture(target) {
                    set_capture(hwnd, false);
                    MENU_CAPTURE.store(MENU_CAP_F10_PENDING, Ordering::Relaxed);
                }
                if !crate::settings::menu_from_pad() {
                    os_ensure_visible_cursor(false);
                    MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
                }
            }
            false
        }
        wm::WM_KEYDOWN => {
            // F10 releases mouse capture cleanly (and re-captures on close); Ctrl+F5 toggles force on-foot mode
            // (leaving bare F5 free for mod menus such as Kerosene), F6 toggles cursor capture, F8 cycles
            // vehicle camera auto-center when hooked, and '[' / ']' adjust look sensitivity live.
            let is_repeat = (lparam & (1 << 30)) != 0;
            if wparam == 0x79 /* VK_F10 */ {
                if !menu_open {
                    if owns_capture(target) {
                        set_capture(hwnd, false);
                        MENU_CAPTURE.store(MENU_CAP_F10_PENDING, Ordering::Relaxed);
                    }
                    if !crate::settings::menu_from_pad() {
                        os_ensure_visible_cursor(false);
                        MENU_CURSOR_SYNCED.store(true, Ordering::Relaxed);
                    }
                }
            } else if !is_repeat
                && !menu_open
                && !REBIND_CAPTURING.load(Ordering::Relaxed)
            {
                if wparam == 0x74 /* VK_F5 */
                    && unsafe {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11 /* VK_CONTROL */) < 0
                    }
                {
                    let next = !FORCE_ON_FOOT_MODE.fetch_xor(true, Ordering::SeqCst);
                    tracing::info!(active = next, "mouse: force on-foot mode toggled (Ctrl+F5)");
                    return true;
                } else if wparam == 0x75 /* VK_F6 */ {
                    if native_controls() {
                        if NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed)
                            || NATIVE_PAD_UNLOCK.load(Ordering::Relaxed)
                        {
                            NATIVE_MANUAL_UNLOCK.store(false, Ordering::Relaxed);
                            NATIVE_PAD_UNLOCK.store(false, Ordering::Relaxed);
                            PAD_RELEASED.store(false, Ordering::Relaxed);
                            PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
                            PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                            FOCUS_RELEASED.store(false, Ordering::Relaxed);
                            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                            sync_truekeys_suspend(hwnd, TkSuspend::Active);
                            static F6_RELOCK_HB: AtomicBool = AtomicBool::new(false);
                            if !F6_RELOCK_HB.swap(true, Ordering::Relaxed) {
                                tracing::info!("mouse: native controls cursor lock resumed (F6)");
                            }
                        } else {
                            NATIVE_MANUAL_UNLOCK.store(true, Ordering::Relaxed);
                            FOCUS_RELEASED.store(false, Ordering::Relaxed);
                            PAD_RELEASED.store(false, Ordering::Relaxed);
                            PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                            PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
                            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                            if owns_capture(target) {
                                set_capture(hwnd, false);
                            }
                            sync_truekeys_suspend(hwnd, TkSuspend::MenuLoop);
                            os_unclip();
                            os_ensure_visible_cursor(false);
                            static F6_UNLOCK_HB: AtomicBool = AtomicBool::new(false);
                            if !F6_UNLOCK_HB.swap(true, Ordering::Relaxed) {
                                tracing::info!("mouse: native controls cursor unlocked for overlays/trainers (F6)");
                            }
                        }
                        return true;
                    }
                    if is_captured() {
                        if owns_capture(target) {
                            FOCUS_RELEASED.store(false, Ordering::Relaxed);
                            PAD_RELEASED.store(false, Ordering::Relaxed);
                            PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                            set_capture(hwnd, false);
                            return true;
                        }
                    } else if set_capture(hwnd, true) {
                        FOCUS_RELEASED.store(false, Ordering::Relaxed);
                        PAD_RELEASED.store(false, Ordering::Relaxed);
                        PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                        return true;
                    }
                } else if native_controls()
                    && NATIVE_PAD_UNLOCK.load(Ordering::Relaxed)
                    && !NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed)
                    && matches!(wparam, 0x57 | 0x41 | 0x53 | 0x44)
                {
                    super::yield_pad_to_mnk();
                    if super::maps_keys() {
                        NATIVE_PAD_UNLOCK.store(false, Ordering::Relaxed);
                        PAD_RELEASED.store(false, Ordering::Relaxed);
                        PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
                        PAD_RELEASE_POS.store(0, Ordering::Relaxed);
                        sync_truekeys_suspend(hwnd, TkSuspend::Active);
                        super::note_input(super::LastInput::KeyboardMouse);
                    }
                    return false;
                } else if wparam == 0x77 /* VK_F8 */
                    && crate::vehicle::auto_center_hook_active()
                {
                    let next = crate::vehicle::cycle_auto_center();
                    let _ = set_vehicle_auto_center_mode(next);
                    return true;
                } else if owns_capture(target) {
                    if wparam == 0xDB /* '[' */ {
                        let next = adjust_sensitivity(1.0 / 1.15);
                        tracing::info!(sensitivity = next, "mouse sensitivity decreased");
                        return true;
                    } else if wparam == 0xDD /* ']' */ {
                        let next = adjust_sensitivity(1.15);
                        tracing::info!(sensitivity = next, "mouse sensitivity increased");
                        return true;
                    }
                }
            }
            false
        }
        wm::WM_INPUT => {
            if super::raw_mouse::is_active() || !owns_capture(target) || !super::maps_keys() {
                return false;
            }
            keep_clipped(hwnd, false);
            if let Some((dx, dy)) = os_raw_mouse_delta(lparam) {
                ingest_raw_mouse_delta(dx, dy, false);
            }
            false
        }
        _ => false,
    }
}

struct LookFilter {
    vx: f32,
    vy: f32,
    last: Option<Instant>,
    last_motion: Option<Instant>,
}

static LOOK_FILTER: Mutex<LookFilter> = Mutex::new(LookFilter {
    vx: 0.0,
    vy: 0.0,
    last: None,
    last_motion: None,
});

/// Converts raw mouse counts into a responsive right-stick vector using Darner's
/// velocity-filtered radial deadzone-clear curve (`0.24 + 0.76 * len.min(1.0)`).
/// Clearing the game's ~0.24 right-stick deadzone radially preserves exact aim
/// direction while keeping slow and fast mouse sweeps responsive (Issues #11, #30).
fn smooth_mouse_stick(dx: f32, dy: f32, sens: f32, invert_y: bool) -> (f32, f32) {
    let now = Instant::now();
    let (vx, vy) = {
        let mut f = LOOK_FILTER.lock().unwrap_or_else(|e| e.into_inner());
        let dt = f
            .last
            .replace(now)
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.004)
            .clamp(0.001, 0.05);
        if dx != 0.0 || dy != 0.0 {
            f.last_motion = Some(now);
        }
        if f.last_motion
            .is_none_or(|t| now.duration_since(t).as_millis() >= 40)
        {
            f.vx = 0.0;
            f.vy = 0.0;
            return (0.0, 0.0);
        }
        // Exponential smoothing (~20 ms tau, matching Darner's mnk.rs)
        let weight = 1.0 - (-dt / 0.020).exp();
        // Scale so `sensitivity = 1.0` maps ~800 counts/sec to full stick deflection
        // (responsive PC-like feel; scales linearly with `sensitivity` in controls.ini).
        let scale = sens * 0.00125 / dt;
        let y_sign = if invert_y { 1.0 } else { -1.0 };
        let target_x = dx * scale;
        let target_y = dy * y_sign * scale;
        f.vx += weight * (target_x - f.vx);
        f.vy += weight * (target_y - f.vy);
        (f.vx, f.vy)
    };

    let length = vx.hypot(vy);
    if length <= 0.001 {
        return (0.0, 0.0);
    }
    // Darner radial deadzone clear (0.24 floor, linear to 1.0) preserving exact angle.
    let gain = (0.24 + 0.76 * length.min(1.0)) / length;
    ((vx * gain).clamp(-1.0, 1.0), (vy * gain).clamp(-1.0, 1.0))
}

fn bound_vk_held(keys: &[KeyState], mb: u32, vk: u8) -> bool {
    match vk {
        0x01 => mb & MB_LEFT != 0,
        0x02 => mb & MB_RIGHT != 0,
        0x04 => mb & MB_MIDDLE != 0,
        0x05 => mb & MB_X1 != 0,
        0x06 => mb & MB_X2 != 0,
        VK_WHEEL_UP => mb & MB_WHEEL_UP != 0,
        VK_WHEEL_DOWN => mb & MB_WHEEL_DOWN != 0,
        _ => key_held(keys, vk),
    }
}

fn any_bound_vk_held(keys: &[KeyState], mb: u32, vks: &[u8]) -> bool {
    vks.iter().any(|&vk| bound_vk_held(keys, mb, vk))
}

/// Whether `vk` names a mouse button (Mouse1..Mouse5), not a keyboard key.
fn is_mouse_vk(vk: u8) -> bool {
    matches!(vk, 0x01 | 0x02 | 0x04 | 0x05 | 0x06)
}

/// `F5` temporarily overrides `keyboard_driving` back to on-foot bindings
/// (useful in scripted vehicle seats where the game expects normal prompts).
static FORCE_ON_FOOT_MODE: AtomicBool = AtomicBool::new(false);

fn normalize_unit_circle(x: f32, y: f32) -> (f32, f32) {
    let len = x.hypot(y);
    if len > 1.0 { (x / len, y / len) } else { (x, y) }
}

const fn seat_uses_default_lean(seat: Seat) -> bool {
    matches!(seat, Seat::BikeDriver | Seat::BoatDriver)
}

fn vk_overridden_while_driving(cfg: &Bindings, seat: Seat, cinematic: bool, vk: u8) -> bool {
    let default_lean = seat_uses_default_lean(seat);
    let lean_fwd = if cfg.veh_lean_fwd_vks.is_empty() {
        default_lean && matches!(vk, 0x10 | 0xA0 | 0xA1)
    } else {
        cfg.veh_lean_fwd_vks.contains(&vk)
    };
    let lean_back = if cfg.veh_lean_back_vks.is_empty() {
        default_lean && matches!(vk, 0x11 | 0xA2 | 0xA3)
    } else {
        cfg.veh_lean_back_vks.contains(&vk)
    };
    let handbrake = matches!(seat, Seat::Driver | Seat::BikeDriver)
        && !cinematic
        && cfg.handbrake_vks.contains(&vk);
    let gas_default = cfg.veh_gas_vks.is_empty() && cfg.move_up.contains(&vk);
    let brake_default = cfg.veh_brake_vks.is_empty() && cfg.move_down.contains(&vk);
    cfg.horn_vks.contains(&vk)
        || cfg.radio_vks.contains(&vk)
        || cfg.headlights_vks.contains(&vk)
        || cfg.veh_gas_vks.contains(&vk)
        || cfg.veh_brake_vks.contains(&vk)
        || (!cinematic && (lean_fwd || lean_back))
        || handbrake
        || gas_default
        || brake_default
}

/// Latches `radio_vks` (`Q`) in a vehicle across `wheel_open = true` so holding `Q` keeps
/// sending `LEFT` and suppresses on-foot cover (`RB`) until the key is released.
static RADIO_WHEEL_LATCH: AtomicBool = AtomicBool::new(false);

#[allow(clippy::too_many_arguments)]
fn eval_buttons(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    cinematic: bool,
    direct_active: bool,
    wheel_open: bool,
    phone_open: bool,
    stick_puzzle_active: bool,
) -> u32 {
    eval_buttons_with_latch(
        cfg,
        keys,
        mb,
        seat,
        cinematic,
        direct_active,
        wheel_open,
        phone_open,
        stick_puzzle_active,
        &RADIO_WHEEL_LATCH,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_buttons_with_latch(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    cinematic: bool,
    direct_active: bool,
    wheel_open: bool,
    phone_open: bool,
    stick_puzzle_active: bool,
    radio_latch: &AtomicBool,
) -> u32 {
    // Cars (`Seat::Driver`), motorcycles/bicycles (`Seat::BikeDriver`), and boats
    // (`Seat::BoatDriver`) drive with the keyboard. Only bikes and boats use Shift/Ctrl
    // for pitch lean by default; cars leave Shift/Ctrl free so phone `EXIT [Ctrl]` works.
    let driving = matches!(seat, Seat::Driver | Seat::BikeDriver | Seat::BoatDriver);
    let lb_key_held = cfg
        .buttons
        .iter()
        .any(|&(vk, bit)| (bit & LEFT_SHOULDER) != 0 && bound_vk_held(keys, mb, vk));
    let radio_key_held = any_bound_vk_held(keys, mb, &cfg.radio_vks);
    let can_start_radio = driving && !lb_key_held && !wheel_open && !stick_puzzle_active;
    if !driving || lb_key_held || stick_puzzle_active || !radio_key_held {
        radio_latch.store(false, Ordering::Relaxed);
    } else if can_start_radio {
        radio_latch.store(true, Ordering::Relaxed);
    }
    let radio_latched = driving
        && !lb_key_held
        && !stick_puzzle_active
        && radio_key_held
        && radio_latch.load(Ordering::Relaxed);
    // Horn / radio / headlights keys yield when holding LB (`Tab + Q` switches wheel panels),
    // when the radial wheel is open, or during right-stick minigame puzzles.
    let in_vehicle = driving && !lb_key_held && !wheel_open && !stick_puzzle_active;
    let lean_active =
        driving && !cinematic && !wheel_open && !phone_open && !stick_puzzle_active;
    let default_lean = seat_uses_default_lean(seat);
    let lean_fwd_key = |vk: u8| {
        if cfg.veh_lean_fwd_vks.is_empty() {
            default_lean && matches!(vk, 0x10 | 0xA0 | 0xA1)
        } else {
            cfg.veh_lean_fwd_vks.contains(&vk)
        }
    };
    let lean_back_key = |vk: u8| {
        if cfg.veh_lean_back_vks.is_empty() {
            default_lean && matches!(vk, 0x11 | 0xA2 | 0xA3)
        } else {
            cfg.veh_lean_back_vks.contains(&vk)
        }
    };
    let handbrake_active = matches!(seat, Seat::Driver | Seat::BikeDriver)
        && !cinematic
        && !wheel_open
        && !phone_open
        && !stick_puzzle_active
        && !cfg.handbrake_vks.is_empty();
    let mut buttons = cfg
        .buttons
        .iter()
        .filter(|&&(vk, _)| {
            !(lean_active && (lean_fwd_key(vk) || lean_back_key(vk)))
                && !(handbrake_active && cfg.handbrake_vks.contains(&vk))
                && !(radio_latched && cfg.radio_vks.contains(&vk))
                // Driving-only keys act at the wheel, not their on-foot action.
                && !(in_vehicle
                    && (cfg.horn_vks.contains(&vk)
                        || cfg.radio_vks.contains(&vk)
                        || cfg.headlights_vks.contains(&vk)
                        || cfg.veh_gas_vks.contains(&vk)
                        || cfg.veh_brake_vks.contains(&vk)))
                && bound_vk_held(keys, mb, vk)
        })
        .fold(0u32, |all, &(_, bit)| all | bit);
    if in_vehicle {
        if any_bound_vk_held(keys, mb, &cfg.horn_vks) {
            buttons |= LEFT_STICK;
        }
        // D-pad Left is radio on foot and the indicator / vehicle menu at the wheel.
        if any_bound_vk_held(keys, mb, &cfg.radio_vks) {
            buttons |= LEFT;
        }
        if any_bound_vk_held(keys, mb, &cfg.headlights_vks) {
            buttons |= cfg.pad_layout.headlights_button();
        }
    }
    if radio_latched {
        buttons |= LEFT;
    }
    if handbrake_active && any_bound_vk_held(keys, mb, &cfg.handbrake_vks) {
        buttons |= A;
    }

    if cfg.focus_vks.iter().copied().any(|vk| bound_vk_held(keys, mb, vk)) {
        buttons |= LEFT_STICK | RIGHT_STICK;
    }

    let mouse_claimed = |vk: u8| {
        cfg.buttons.iter().any(|&(k, _)| k == vk)
            || cfg.focus_vks.contains(&vk)
            || (handbrake_active && cfg.handbrake_vks.contains(&vk))
            || (radio_latched && cfg.radio_vks.contains(&vk))
            || (direct_active && cfg.right_stick_mouse_vk == vk)
            || cfg.left_trigger_vks.contains(&vk)
            || cfg.right_trigger_vks.contains(&vk)
            || cfg.walk_vks.contains(&vk)
            || cfg.left_drag_vks.contains(&vk)
            || cfg.right_drag_vks.contains(&vk)
            || (lean_active
                && (cfg.veh_lean_fwd_vks.contains(&vk)
                    || cfg.veh_lean_back_vks.contains(&vk)))
            || (in_vehicle
                && (cfg.horn_vks.contains(&vk)
                    || cfg.radio_vks.contains(&vk)
                    || cfg.headlights_vks.contains(&vk)
                    || cfg.veh_gas_vks.contains(&vk)
                    || cfg.veh_brake_vks.contains(&vk)))
    };
    if mb & MB_MIDDLE != 0 && !mouse_claimed(0x04) {
        buttons |= RIGHT_STICK;
    }
    if mb & MB_X1 != 0 && !mouse_claimed(0x05) {
        buttons |= LEFT_SHOULDER;
    }
    if mb & MB_X2 != 0 && !mouse_claimed(0x06) {
        buttons |= RIGHT_SHOULDER;
    }
    buttons
}

#[allow(clippy::too_many_arguments)]
fn apply_driving_overrides(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    radial_wheel_active: bool,
    cinematic: bool,
    phone_open: bool,
    stick_puzzle_active: bool,
    buttons: &mut u32,
    left_trigger: &mut f32,
    right_trigger: &mut f32,
    left_y: &mut f32,
) {
    if stick_puzzle_active {
        // Minigames in vehicles (hotwiring, lockpicking) need W/S intact on left_y without
        // triggers or LMB->RB interfering.
        return;
    }
    let on_any_key = |vks: &[u8]| -> f32 {
        if vks.iter().any(|&vk| key_held(keys, vk)) {
            1.0
        } else {
            0.0
        }
    };
    let on_any = |vks: &[u8]| -> f32 {
        if any_bound_vk_held(keys, mb, vks) {
            1.0
        } else {
            0.0
        }
    };
    let gas_vks = if cfg.veh_gas_vks.is_empty() { &cfg.move_up[..] } else { &cfg.veh_gas_vks[..] };
    let brake_vks = if cfg.veh_brake_vks.is_empty() { &cfg.move_down[..] } else { &cfg.veh_brake_vks[..] };
    if !radial_wheel_active {
        if cinematic {
            *left_trigger = (*left_trigger).max(on_any(brake_vks));
            *right_trigger = (*right_trigger).max(on_any(gas_vks));
        } else {
            *left_trigger = on_any_key(&cfg.left_trigger_vks).max(on_any(brake_vks));
            *right_trigger = on_any_key(&cfg.right_trigger_vks).max(on_any(gas_vks));
            if (mb & MB_LEFT) != 0
                && !cfg.veh_gas_vks.contains(&0x01)
                && !cfg.veh_brake_vks.contains(&0x01)
            {
                *buttons |= RIGHT_SHOULDER;
            }
        }
    }
    let default_lean = seat_uses_default_lean(seat);
    let lean_active = !radial_wheel_active && !cinematic && !phone_open;
    *left_y = if !lean_active {
        0.0
    } else {
        let fwd = if cfg.veh_lean_fwd_vks.is_empty() {
            if default_lean { on_any(&[0x10u8]) } else { 0.0 }
        } else {
            on_any(&cfg.veh_lean_fwd_vks)
        };
        let back = if cfg.veh_lean_back_vks.is_empty() {
            if default_lean { on_any(&[0x11u8]) } else { 0.0 }
        } else {
            on_any(&cfg.veh_lean_back_vks)
        };
        fwd - back
    };
}

/// The game's stick dead zone, cleared radially for the puzzle drag (as the
/// mouse-look curve does) so a small drag already registers its direction.
const DRAG_DEAD_ZONE: f32 = 0.24;
/// Drags shorter than this (stick units) stay centered.
const DRAG_REST: f32 = 0.02;

/// `stick_drag_range` / `LARP_STICK_DRAG_RANGE`: mouse counts from the center
/// to a full stick (when unset, scales dynamically with look sensitivity).
static DRAG_RANGE_BITS: AtomicU32 = AtomicU32::new(0);
/// `flight_mouse` / `LARP_FLIGHT_MOUSE` (off by default): in the pilot's seat
/// (with flight keys bound) the mouse flies (pitch / roll on the left stick)
/// instead of turning the camera, like the classic PC "mouse control for flying".
static FLIGHT_MOUSE: AtomicBool = AtomicBool::new(false);

/// Where the puzzle drag has put each stick (raw, before the dead-zone clear),
/// and whether the right drag is the one pressed last (#4189).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DragSticks {
    left: Option<(f32, f32)>,
    right: Option<(f32, f32)>,
    right_newest: bool,
}

static DRAG: Mutex<DragSticks> = Mutex::new(DragSticks { left: None, right: None, right_newest: false });

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct SteerState {
    raw: f32,
    last_us: u64,
}

static STEER: Mutex<SteerState> = Mutex::new(SteerState { raw: 0.0, last_us: 0 });

/// Parses `smooth_steering` / `LARP_SMOOTH_STEERING`:
/// `0`/`off`/`false`/`no`/blank -> `None`; `1`/`on`/`true`/`yes` -> default `120 ms`;
/// positive finite float -> clamped to `30..=500 ms`.
fn parse_smooth_steering_ms(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" => Some(DEFAULT_STEERING_RAMP_MS),
        _ => trimmed
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(MIN_STEERING_RAMP_MS, MAX_STEERING_RAMP_MS)),
    }
}

fn smooth_steering_ms() -> Option<f32> {
    match SMOOTH_STEERING_MS_BITS.load(Ordering::Acquire) {
        0 => None,
        bits => Some(f32::from_bits(bits)),
    }
}

fn set_smooth_steering_ms(ms: Option<f32>) {
    let mut s = STEER.lock().unwrap_or_else(|e| e.into_inner());
    SMOOTH_STEERING_MS_BITS.store(ms.map_or(0, f32::to_bits), Ordering::Release);
    if ms.is_none() {
        *s = SteerState::default();
    }
}

fn poll_smooth_steering_with_hook(
    left_x: f32,
    now_us: impl FnOnce() -> u64,
    driving: bool,
    wheel_open: bool,
    map_open: bool,
    left_drag_active: bool,
    after_outer_read: impl FnOnce(),
) -> f32 {
    if smooth_steering_ms().is_none() {
        return left_x;
    }
    after_outer_read();
    let mut s = STEER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ramp_ms) = smooth_steering_ms() else {
        *s = SteerState::default();
        return left_x;
    };
    let out = apply_smooth_steering_gate(
        &mut s,
        left_x,
        now_us(),
        ramp_ms,
        driving,
        wheel_open,
        map_open,
        left_drag_active,
    );
    if driving && left_x != 0.0 {
        static HB: AtomicBool = AtomicBool::new(false);
        if !HB.swap(true, Ordering::Relaxed) {
            tracing::info!(ramp_ms, "mouse (#4329): progressive smooth_steering active in driver seat");
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn apply_smooth_steering_gate(
    state: &mut SteerState,
    left_x: f32,
    now_us: u64,
    ramp_ms: f32,
    driving: bool,
    wheel_open: bool,
    map_open: bool,
    left_drag_active: bool,
) -> f32 {
    if driving && !wheel_open && !map_open && !left_drag_active {
        step_smooth_steering(state, left_x, now_us, ramp_ms)
    } else {
        *state = SteerState::default();
        left_x
    }
}

/// First-order exponential steering filter for keyboard driving (`Seat::Driver`):
/// smooth attack ramp (tau = `ramp_ms`), faster self-centering on release,
/// natural fast zero-cross on counter-steer, and dead-zone lift (`DRAG_DEAD_ZONE`).
fn step_smooth_steering(state: &mut SteerState, target: f32, now_us: u64, ramp_ms: f32) -> f32 {
    let target = target.clamp(-1.0, 1.0);
    let dt_s = if state.last_us == 0 || now_us.saturating_sub(state.last_us) > STEER_GAP_RESET_US {
        state.raw = 0.0;
        if target == 0.0 { 0.0 } else { STEER_FIRST_TICK_S }
    } else {
        (now_us.saturating_sub(state.last_us) as f32) * 1e-6
    };
    state.last_us = now_us;

    if dt_s > 0.0 {
        let base_tau_s = (ramp_ms.clamp(MIN_STEERING_RAMP_MS, MAX_STEERING_RAMP_MS)) * 1e-3;
        let tau_s = if target == 0.0 {
            base_tau_s * STEER_RELEASE_SCALE
        } else {
            base_tau_s
        };
        let alpha = 1.0 - (-dt_s / tau_s).exp();
        state.raw = (state.raw + (target - state.raw) * alpha).clamp(-1.0, 1.0);
        if target == 0.0 && state.raw.abs() < STEER_REST {
            state.raw = 0.0;
        }
    }

    let mag = state.raw.abs();
    if mag < STEER_REST {
        0.0
    } else {
        state.raw.signum() * (DRAG_DEAD_ZONE + (1.0 - DRAG_DEAD_ZONE) * mag.min(1.0))
    }
}

/// The stick's place after `dx`, `dy` mouse counts: `range` counts make a
/// full stick, mouse up is stick up (unless `invert_y`), and it stays inside
/// the unit circle, so circling the mouse turns the stick round its rim.
fn drag_step(pos: (f32, f32), dx: f32, dy: f32, range: f32, invert_y: bool) -> (f32, f32) {
    let y_sign = if invert_y { 1.0 } else { -1.0 };
    normalize_unit_circle(pos.0 + dx / range, pos.1 + dy * y_sign / range)
}

/// The stick a drag place gives the game: centered while short, else its
/// direction kept and its length lifted past the dead zone.
fn drag_output(pos: (f32, f32)) -> (f32, f32) {
    let len = pos.0.hypot(pos.1);
    if len < DRAG_REST {
        return (0.0, 0.0);
    }
    let out = DRAG_DEAD_ZONE + (1.0 - DRAG_DEAD_ZONE) * len.min(1.0);
    (pos.0 / len * out, pos.1 / len * out)
}

/// Advances one stick's drag: held, it starts at the center and follows the
/// mouse; released, it is gone (the stick recenters).
fn advance_drag(slot: &mut Option<(f32, f32)>, held: bool, dx: f32, dy: f32, range: f32, invert_y: bool) -> Option<(f32, f32)> {
    if !held {
        *slot = None;
        return None;
    }
    let pos = drag_step(slot.unwrap_or((0.0, 0.0)), dx, dy, range, invert_y);
    *slot = Some(pos);
    Some(drag_output(pos))
}

/// Advances both drags. With both held, the mouse moves only the one pressed
/// last and the other stays where it was left (two-stick hotwiring puzzles, #4189).
fn advance_drags(
    d: &mut DragSticks,
    left_held: bool,
    right_held: bool,
    dx: f32,
    dy: f32,
    range: f32,
    invert_y: bool,
) -> (Option<(f32, f32)>, Option<(f32, f32)>) {
    if right_held && d.right.is_none() {
        d.right_newest = true;
    }
    if left_held && d.left.is_none() {
        d.right_newest = false;
    }
    let both = left_held && right_held;
    let (left_moves, right_moves) = (!both || !d.right_newest, !both || d.right_newest);
    let delta = |moves: bool| if moves { (dx, dy) } else { (0.0, 0.0) };
    let (ldx, ldy) = delta(left_moves);
    let (rdx, rdy) = delta(right_moves);
    (
        advance_drag(&mut d.left, left_held, ldx, ldy, range, invert_y),
        advance_drag(&mut d.right, right_held, rdx, rdy, range, invert_y),
    )
}

/// Positional unit-disc mouse selector for the radial weapon / equipment / radio
/// wheel (`hud_quick_select`, #3172 / #3890). Unlike `smooth_mouse_stick` (velocity
/// filtered with a 40 ms decay to center), this holds the pointer's position on
/// the unit circle while the mouse rests and lets circular sweeps glide around
/// all slots without fighting velocity tangents.
const RADIAL_WHEEL_BASE_COUNTS: f32 = 140.0;
const RADIAL_WHEEL_DEADZONE: f32 = 0.20;
const RADIAL_WHEEL_STICK_MIN: f32 = 0.35;

static RADIAL_WHEEL_ACTIVE: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_GEN: AtomicU64 = AtomicU64::new(0);
static RADIAL_WHEEL: Mutex<Option<(f32, f32)>> = Mutex::new(None);

fn poll_radial_wheel(active: bool, clear_gen: u64, dx: f32, dy: f32) -> (Option<(f32, f32)>, bool) {
    poll_radial_wheel_with_hook(active, clear_gen, dx, dy, || {})
}

fn poll_radial_wheel_with_hook(
    active: bool,
    clear_gen: u64,
    dx: f32,
    dy: f32,
    before_lock: impl FnOnce(),
) -> (Option<(f32, f32)>, bool) {
    if !active && !RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire) {
        return (None, false);
    }
    let range = if active {
        radial_wheel_range(look_sensitivity())
    } else {
        RADIAL_WHEEL_BASE_COUNTS
    };
    before_lock();
    let mut w = RADIAL_WHEEL.lock().unwrap_or_else(|e| e.into_inner());
    if active && RADIAL_WHEEL_GEN.load(Ordering::Acquire) != clear_gen {
        return (None, false);
    }
    let (stick, just_closed) = advance_radial_wheel(&mut w, active, dx, dy, range);
    RADIAL_WHEEL_ACTIVE.store(w.is_some(), Ordering::Release);
    if stick.is_some() {
        static HB: AtomicBool = AtomicBool::new(false);
        if !HB.swap(true, Ordering::Relaxed) {
            tracing::info!(range, "mouse (#3890): positional unit-disc radial wheel selector active");
        }
    }
    (stick, just_closed)
}

fn clear_radial_wheel() {
    let mut w = RADIAL_WHEEL.lock().unwrap_or_else(|e| e.into_inner());
    RADIAL_WHEEL_GEN.fetch_add(1, Ordering::AcqRel);
    *w = None;
    RADIAL_WHEEL_ACTIVE.store(false, Ordering::Release);
}

fn radial_wheel_range(sens: f32) -> f32 {
    (RADIAL_WHEEL_BASE_COUNTS / sens.clamp(0.2, 5.0)).clamp(35.0, 500.0)
}

fn radial_wheel_output(pos: (f32, f32)) -> (f32, f32) {
    let len = pos.0.hypot(pos.1);
    if len < RADIAL_WHEEL_DEADZONE {
        return (0.0, 0.0);
    }
    let frac = ((len - RADIAL_WHEEL_DEADZONE) / (1.0 - RADIAL_WHEEL_DEADZONE)).min(1.0);
    let out = RADIAL_WHEEL_STICK_MIN + (1.0 - RADIAL_WHEEL_STICK_MIN) * frac;
    (pos.0 / len * out, pos.1 / len * out)
}

fn radial_wheel_selector_active(
    wheel_open: bool,
    captured: bool,
    map_open: bool,
    right_drag_held: bool,
    left_drag_held: bool,
    flight_mouse: bool,
    rs_mouse_held: bool,
) -> bool {
    wheel_open
        && captured
        && !map_open
        && !right_drag_held
        && !left_drag_held
        && !flight_mouse
        && !rs_mouse_held
}

fn advance_radial_wheel(
    slot: &mut Option<(f32, f32)>,
    active: bool,
    dx: f32,
    dy: f32,
    range: f32,
) -> (Option<(f32, f32)>, bool) {
    if !active {
        let was_active = slot.take().is_some();
        return (None, was_active);
    }
    let cur = slot.unwrap_or((0.0, 0.0));
    let pos = normalize_unit_circle(cur.0 + dx / range, cur.1 - dy / range);
    *slot = Some(pos);
    (Some(radial_wheel_output(pos)), false)
}

static MINIGAME_STICK: Mutex<Option<(f32, f32)>> = Mutex::new(None);

#[allow(clippy::too_many_arguments)]
fn auto_minigame_stick_active(
    direct_active: bool,
    captured: bool,
    map_open: bool,
    wheel_open: bool,
    flying: bool,
    playing: bool,
    pause_menu: bool,
    shop_menu: bool,
    look_recently_called: bool,
    script_camera: bool,
) -> bool {
    direct_active
        && captured
        && !map_open
        && !wheel_open
        && !flying
        && playing
        && !pause_menu
        && !shop_menu
        && (!look_recently_called || script_camera)
}

fn advance_minigame_stick(
    slot: &mut Option<(f32, f32)>,
    active: bool,
    dx: f32,
    dy: f32,
    range: f32,
    invert_y: bool,
) -> Option<(f32, f32)> {
    advance_drag(slot, active, dx, dy, range, invert_y)
}

const WHEEL_PHONE_IDLE_US: u64 = 30_000_000;
const WHEEL_PHONE_BACK_GRACE_US: u64 = 2_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WheelPhone {
    in_vehicle: bool,
    open: bool,
    prev_up: bool,
    prev_b: bool,
    last_activity_us: u64,
    back_grace_until_us: u64,
}

static WHEEL_PHONE: Mutex<WheelPhone> = Mutex::new(WheelPhone {
    in_vehicle: false,
    open: false,
    prev_up: false,
    prev_b: false,
    last_activity_us: 0,
    back_grace_until_us: 0,
});

impl WheelPhone {
    fn is_active(&self, now_us: u64) -> bool {
        self.open || (self.back_grace_until_us != 0 && now_us < self.back_grace_until_us)
    }

    fn step(
        &mut self,
        now_us: u64,
        enabled: bool,
        in_driving_seat: bool,
        blocked: bool,
        buttons: u32,
    ) -> bool {
        if !enabled {
            *self = Self::default();
            return false;
        }
        let up_held = (buttons & UP) != 0;
        let b_held = (buttons & B) != 0;
        let rising_up = up_held && !self.prev_up;
        let rising_b = b_held && !self.prev_b;
        let exited_vehicle = self.in_vehicle && !in_driving_seat;
        self.prev_up = up_held;
        self.prev_b = b_held;
        self.in_vehicle = in_driving_seat;

        if exited_vehicle || blocked {
            self.open = false;
            self.last_activity_us = 0;
            self.back_grace_until_us = 0;
            return false;
        }

        const PHONE_ACTIVITY_MASK: u32 = UP | DOWN | LEFT | RIGHT | A | B | X | Y;
        if rising_up {
            self.open = true;
            self.last_activity_us = now_us;
            self.back_grace_until_us = 0;
        } else if self.open {
            if rising_b {
                self.open = false;
                self.back_grace_until_us = now_us.saturating_add(WHEEL_PHONE_BACK_GRACE_US);
            } else if (buttons & PHONE_ACTIVITY_MASK) != 0 {
                self.last_activity_us = now_us;
            } else if now_us.saturating_sub(self.last_activity_us) >= WHEEL_PHONE_IDLE_US {
                self.open = false;
            }
        } else if self.back_grace_until_us != 0 {
            if now_us >= self.back_grace_until_us {
                self.back_grace_until_us = 0;
            } else if rising_b {
                self.back_grace_until_us = now_us.saturating_add(WHEEL_PHONE_BACK_GRACE_US);
            }
        }
        self.is_active(now_us)
    }
}

fn drag_range_for(sens: f32) -> f32 {
    match DRAG_RANGE_BITS.load(Ordering::Relaxed) {
        0 => (200.0 / sens.clamp(0.2, 5.0)).clamp(60.0, 600.0),
        bits => f32::from_bits(bits),
    }
}

/// `eval_buttons` in the pilot's seat: keys bound to flying do that only.
fn eval_flight_buttons(cfg: &Bindings, keys: &[KeyState], mb: u32, direct_active: bool) -> u32 {
    let mut free = Bindings {
        buttons: cfg.buttons.iter().copied().filter(|&(vk, _)| !cfg.flight.claims(vk)).collect(),
        focus_vks: cfg.focus_vks.iter().copied().filter(|&vk| !cfg.flight.claims(vk)).collect(),
        ..cfg.clone()
    };
    // A mouse button bound to flying does not also press its stand-in pad button.
    let mut mb_free = mb;
    for (vk, bit) in [(0x04, MB_MIDDLE), (0x05, MB_X1), (0x06, MB_X2)] {
        if cfg.flight.claims(vk) {
            mb_free &= !bit;
        }
    }
    free.walk_vks.clear();
    eval_buttons(&free, keys, mb_free, Seat::None, false, direct_active, false, false, false)
}

/// The seat the keyboard drives from: cars, motorcycles/bicycles, and boats
/// with `keyboard_driving` on, else none (on-foot bindings). Boats keep Space's
/// on-foot binding in `eval_buttons`.
fn driving_seat(keyboard_driving: bool, seat: Seat) -> Seat {
    if keyboard_driving && matches!(seat, Seat::Driver | Seat::BikeDriver | Seat::BoatDriver) {
        seat
    } else {
        Seat::None
    }
}

/// The pilot's-seat keys on the pad the game's aircraft read (RT / LT throttle
/// or climb / descend, X / B yaw, the left stick pitch and roll, RB fire, L3
/// the landing gear). Move keys that are not flight
/// keys still move the left stick; LMB / RMB stay RT / LT unless claimed by
/// a flight binding.
#[allow(clippy::too_many_arguments)]
fn apply_flight_overrides(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    buttons: &mut u32,
    left_trigger: &mut f32,
    right_trigger: &mut f32,
    left_x: &mut f32,
    left_y: &mut f32,
) {
    let f = &cfg.flight;
    let held = |vks: &[u8]| -> f32 { if any_bound_vk_held(keys, mb, vks) { 1.0 } else { 0.0 } };
    let free = |vks: &[u8]| -> f32 {
        if vks.iter().any(|&vk| !f.claims(vk) && bound_vk_held(keys, mb, vk)) { 1.0 } else { 0.0 }
    };
    *left_x = (held(&f.roll_right) - held(&f.roll_left) + free(&cfg.move_right) - free(&cfg.move_left)).clamp(-1.0, 1.0);
    *left_y = (held(&f.pitch_down) - held(&f.pitch_up) + free(&cfg.move_up) - free(&cfg.move_down)).clamp(-1.0, 1.0);
    *right_trigger = right_trigger.max(held(&f.throttle_up));
    *left_trigger = left_trigger.max(held(&f.throttle_down));
    // the game's aircraft scheme (as documented in upstream PRs #482 and #794):
    // yaw left / right are X / B, fire is RB, the landing gear is L3.
    if held(&f.yaw_left) > 0.0 {
        *buttons |= X;
    }
    if held(&f.yaw_right) > 0.0 {
        *buttons |= B;
    }
    if held(&f.fire) > 0.0 {
        *buttons |= RIGHT_SHOULDER;
    }
    if held(&f.gear) > 0.0 {
        *buttons |= LEFT_STICK;
    }
}

/// Of a key axis and a mouse axis, the one pushed further.
fn stronger(key: f32, mouse: f32) -> f32 {
    if mouse.abs() > key.abs() { mouse } else { key }
}

/// A mouse button went down (its window message).
fn mouse_down(bit: u32) {
    MOUSE_BUTTONS.fetch_or(bit, Ordering::Relaxed);
    MOUSE_PRESSED.fetch_or(bit, Ordering::Relaxed);
}

/// The mouse buttons a poll sees: held now, or pressed since the last poll.
fn polled_mouse_buttons(captured: bool) -> u32 {
    let pressed = MOUSE_PRESSED.swap(0, Ordering::Relaxed);
    if captured {
        MOUSE_BUTTONS.load(Ordering::Relaxed) | pressed
    } else {
        0
    }
}

/// One wheel notch (`WHEEL_DELTA`, 120) a press, with one empty poll between two
/// so quick notches stay distinct presses across hitches (at most `WHEEL_BACKLOG` queued).
fn wheel_press() -> i32 {
    const NOTCH: i32 = 120;
    if WHEEL_GAP.swap(false, Ordering::Relaxed) {
        return 0;
    }
    let mut notch = 0;
    let _ = WHEEL_ACCUM.try_update(Ordering::Relaxed, Ordering::Relaxed, |acc| {
        notch = acc.clamp(-NOTCH, NOTCH);
        let most = WHEEL_BACKLOG * NOTCH;
        Some((acc - notch).clamp(-most, most))
    });
    WHEEL_GAP.store(notch != 0, Ordering::Relaxed);
    notch
}

const WHEEL_BACKLOG: i32 = 8;

/// Evaluates a trigger (`LT` or `RT`) from its configured bind and its hard
/// mouse-button fallback (`MB_RIGHT` / `MB_LEFT`). Rebinding the trigger to a
/// mouse button frees the hard mouse button; in the pilot's seat, any key or
/// mouse button claimed by `flight` (e.g. `flight_fire = Mouse1`) is suppressed
/// here so it does not bleed into throttle/brake.
fn trigger_for_seat(
    keys: &[KeyState],
    mb: u32,
    vks: &[u8],
    hard_bit: u32,
    hard_vk: u8,
    flying: bool,
    flight: &FlightBinds,
) -> f32 {
    if vks.iter().any(|&vk| !(flying && flight.claims(vk)) && bound_vk_held(keys, mb, vk)) {
        1.0
    } else if !vks.iter().any(|&vk| is_mouse_vk(vk))
        && !(flying && flight.claims(hard_vk))
        && mb & hard_bit != 0
    {
        1.0
    } else {
        0.0
    }
}

/// Keyboard arrow-style fallback for the right stick (`I/J/K/L`), normalized
/// to the unit circle. While flying, any of `I/J/K/L` claimed by a pilot-seat
/// flight bind (e.g. `flight_pitch_down = I`) is excluded so aircraft controls
/// do not spin the camera.
fn ijkl_right_stick(keys: &[KeyState], flying: bool, flight: &FlightBinds) -> (f32, f32) {
    let axis = |vk: u8| -> f32 {
        if !(flying && flight.claims(vk)) && key_held(keys, vk) {
            1.0
        } else {
            0.0
        }
    };
    normalize_unit_circle(axis(b'L') - axis(b'J'), axis(b'I') - axis(b'K'))
}

/// Decides whether the mouse steers aircraft pitch & roll on the left stick right now,
/// returning `(mouse_steers_aircraft, suppress_lmb_throttle)`.
/// - When `flight_mouse` is toggled ON in F10, mouse always steers pitch/roll.
/// - Otherwise, when pilot-seat PC flight keys are active and `Mouse1` is not explicitly
///   bound to a flight action or trigger, holding Left Mouse Button steers pitch & roll
///   smoothly (native PC style) without firing a stray throttle trigger; releasing LMB
///   immediately returns the mouse to free camera look.
fn pilot_mouse_flight(
    flying: bool,
    captured: bool,
    map_open: bool,
    flight_mouse_toggle: bool,
    mb: u32,
    cfg: &Bindings,
) -> (bool, bool) {
    if !flying || !captured || map_open {
        return (false, false);
    }
    if flight_mouse_toggle {
        return (true, false);
    }
    let lmb_hold = cfg.flight.any()
        && (mb & MB_LEFT) != 0
        && !cfg.flight.claims(0x01)
        && !cfg.right_trigger_vks.iter().any(|&vk| is_mouse_vk(vk));
    (lmb_hold, lmb_hold)
}

/// Builds a `PadState` from PC Mouse & Keyboard when `LARP_CONTROLS=mnk` or mouse is captured.
pub(super) fn mnk_pad(keys: &[KeyState]) -> PadState {
    let cfg = load_config();

    // Snapshot the clear generation before reading `CAPTURED` / `wheel_open`:
    // `clear_radial_wheel()` bumps `RADIAL_WHEEL_GEN` after `CAPTURED` drops on
    // capture loss / F10 transitions, so a stale `wheel_active = true` snapshot
    // cannot resurrect the selector after a concurrent clear.
    let wheel_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
    let direct_active = crate::mousehook::active();
    let captured = CAPTURED.load(Ordering::Relaxed);
    let map_open = crate::mapmouse::is_map_active();
    MAP_OPEN_HINT.store(map_open, Ordering::Relaxed);
    LAST_MAP_POLL_US.store(super::now(), Ordering::Release);
    let wheel_open = crate::mousehook::refresh_radial_wheel_cache();

    let mut mb = polled_mouse_buttons(captured);
    let wheel = wheel_press();
    if wheel > 0 {
        mb |= MB_WHEEL_UP;
    } else if wheel < 0 {
        mb |= MB_WHEEL_DOWN;
    }
    let on_any = |vks: &[u8]| -> f32 {
        if any_bound_vk_held(keys, mb, vks) {
            1.0
        } else {
            0.0
        }
    };

    // Where the player sits, read only when a seat feature is on.
    let force_on_foot = FORCE_ON_FOOT_MODE.load(Ordering::Relaxed);
    let flight_mouse_on = FLIGHT_MOUSE.load(Ordering::Relaxed);
    let seat = if !force_on_foot
        && (crate::vehicle::keyboard_driving() || cfg.flight.any() || flight_mouse_on)
    {
        crate::vehicle::seat()
    } else {
        Seat::None
    };
    let driving_seat = driving_seat(crate::vehicle::keyboard_driving(), seat);
    let driving = driving_seat != Seat::None;
    let flying = (cfg.flight.any() || flight_mouse_on) && seat == Seat::AircraftPilot;
    let (flight_mouse, suppress_lmb_rt) =
        pilot_mouse_flight(flying, captured, map_open, flight_mouse_on, mb, &cfg);
    if suppress_lmb_rt {
        static HOLD_FLIGHT_HB: AtomicBool = AtomicBool::new(false);
        if !HOLD_FLIGHT_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                "mouse: native hold-LMB aircraft pitch/roll steering active in pilot seat"
            );
        }
    }
    if flying {
        static FLIGHT_HB: AtomicBool = AtomicBool::new(false);
        if !FLIGHT_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                flight_keys = cfg.flight.any(),
                flight_mouse,
                "mouse: pilot-seat aircraft controls active"
            );
        }
    }

    let was_wheel = WAS_WHEEL_OPEN.swap(wheel_open, Ordering::Relaxed);
    let playing = direct_active && captured && !map_open && !wheel_open && !flying && crate::vehicle::playing();
    let wp_was_open = WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner()).open;
    let script_camera = (playing || driving || wp_was_open) && crate::vehicle::is_script_camera_active();
    let cinematic = driving && crate::vehicle::is_cinematic_camera_active();

    // Clear per-action toggle latches across vehicle/foot seat transitions (Invariant C4).
    let seat_tag: u8 = match seat {
        Seat::None => 0,
        Seat::Driver => 1,
        Seat::BikeDriver => 2,
        Seat::BoatDriver => 3,
        Seat::AircraftPilot => 4,
        Seat::Passenger => 5,
    };
    if LAST_TOGGLE_SEAT.swap(seat_tag, Ordering::Relaxed) != seat_tag {
        TOGGLE_PREV.store(0, Ordering::Relaxed);
        TOGGLE_LATCHED.store(0, Ordering::Relaxed);
    }

    let rt_mb_for_toggles = if suppress_lmb_rt { mb & !MB_LEFT } else { mb };
    let drag_ok = captured && !map_open;
    let mut toggle_active = 0u64;
    let mut left_drag_toggled = false;
    let mut right_drag_toggled = false;
    if cfg.toggle_mask != 0 {
        let mut raw_down = 0u64;
        for tb in &cfg.toggle_binds {
            let scope_active = match tb.target {
                ToggleTarget::Button { scope, .. } => match scope {
                    BindScope::Global => {
                        !flying
                            && !(driving
                                && tb.vks.iter().any(|&vk| {
                                    vk_overridden_while_driving(&cfg, driving_seat, cinematic, vk)
                                }))
                    }
                    BindScope::Driving => driving,
                    BindScope::Flying => flying,
                },
                ToggleTarget::Headlights => driving,
                ToggleTarget::LeftTrigger(scope) | ToggleTarget::RightTrigger(scope) => {
                    match scope {
                        BindScope::Global => !driving && !flying,
                        BindScope::Driving => driving,
                        BindScope::Flying => flying,
                    }
                }
                ToggleTarget::LeftStickDrag | ToggleTarget::RightStickDrag => drag_ok,
                ToggleTarget::Walk => !driving && !flying,
            };
            if !scope_active {
                continue;
            }
            let extra_mouse = match tb.target {
                ToggleTarget::LeftTrigger(BindScope::Global) => {
                    !cfg.left_trigger_vks.iter().any(|&v| is_mouse_vk(v))
                        && (mb & MB_RIGHT) != 0
                        && !(flying && cfg.flight.claims(0x02))
                }
                ToggleTarget::RightTrigger(BindScope::Global) => {
                    !cfg.right_trigger_vks.iter().any(|&v| is_mouse_vk(v))
                        && (rt_mb_for_toggles & MB_LEFT) != 0
                        && !(flying && cfg.flight.claims(0x01))
                }
                _ => false,
            };
            if extra_mouse || any_bound_vk_held(keys, mb, &tb.vks) {
                raw_down |= 1u64 << tb.index;
            }
        }
        let prev = TOGGLE_PREV.load(Ordering::Relaxed);
        let latched = TOGGLE_LATCHED.load(Ordering::Relaxed);
        let (active, next_prev, next_latched) =
            step_toggle_mask(raw_down, cfg.toggle_mask, prev, latched);
        TOGGLE_PREV.store(next_prev, Ordering::Relaxed);
        TOGGLE_LATCHED.store(next_latched, Ordering::Relaxed);
        toggle_active = active;
        if active != 0 {
            for tb in &cfg.toggle_binds {
                if ((active >> tb.index) & 1) == 0 {
                    continue;
                }
                match tb.target {
                    ToggleTarget::LeftStickDrag => left_drag_toggled = true,
                    ToggleTarget::RightStickDrag => right_drag_toggled = true,
                    _ => {}
                }
            }
        }
    }

    // Right-Stick mouse hold (default Alt) for carjacking / lockpicking / fishing
    // under `LARP_MOUSE_CAMERA=direct`: temporarily pauses direct camera look and
    // steers the 360-degree analog right stick directly with the mouse.
    let rs_mouse_held = direct_active
        && captured
        && cfg.right_stick_mouse_vk != 0
        && bound_vk_held(keys, mb, cfg.right_stick_mouse_vk)
        && !key_held(keys, 0x0D) // don't collide with Alt+Enter
        && !key_held(keys, 0x09) // don't collide with Alt+Tab
        && !key_held(keys, 0x73); // don't collide with Alt+F4
    // Puzzle drag (`left_stick_drag` / `right_stick_drag`): while held/toggled the
    // mouse places that stick, and it stays where the mouse leaves it.
    let left_drag_held =
        drag_ok && (left_drag_toggled || any_bound_vk_held(keys, mb, &cfg.left_drag_vks));
    let right_drag_held =
        drag_ok && (right_drag_toggled || any_bound_vk_held(keys, mb, &cfg.right_drag_vks));
    let auto_minigame = auto_minigame_stick_active(
        direct_active,
        captured,
        map_open,
        wheel_open,
        flying,
        playing,
        playing && crate::vehicle::is_pause_menu_active(),
        playing && crate::vehicle::is_shop_menu_active(),
        playing && crate::mousehook::look_recently_called(),
        script_camera,
    );
    let stick_puzzle_active = rs_mouse_held || left_drag_held || right_drag_held || auto_minigame;
    // The mouse is on a stick now, not the direct camera.
    let mouse_on_pad = stick_puzzle_active || flight_mouse;
    let was_on_pad = RIGHT_STICK_MOUSE_ACTIVE.swap(mouse_on_pad, Ordering::Relaxed);
    if mouse_on_pad != was_on_pad || wheel_open != was_wheel {
        crate::mousehook::clear_motion();
    }

    let now_us = super::now();
    let wheel_phone_enabled = WHEEL_PHONE_BACK.load(Ordering::Relaxed);
    let prev_phone_open = if wheel_phone_enabled
        && driving
        && !wheel_open
        && !script_camera
        && !stick_puzzle_active
    {
        WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner()).is_active(now_us)
    } else {
        false
    };

    let mut buttons = if flying {
        eval_flight_buttons(&cfg, keys, mb, direct_active)
    } else {
        eval_buttons(
            &cfg,
            keys,
            mb,
            driving_seat,
            cinematic,
            direct_active,
            wheel_open,
            prev_phone_open,
            stick_puzzle_active,
        )
    };

    if wheel > 0 && !cfg.claims_vk(VK_WHEEL_UP) {
        buttons |= LEFT;
    } else if wheel < 0 && !cfg.claims_vk(VK_WHEEL_DOWN) {
        buttons |= RIGHT;
    }

    // Triggers: a mouse-button bind (e.g. `rt = Mouse4`) is read from the
    // mouse buttons; the hard LMB/RMB claims only stand while that trigger
    // is not itself bound to a mouse button and, in the pilot's seat, while no
    // flight binding (e.g. `flight_fire = Mouse1`) claims that key or button.
    let mut left_trigger =
        trigger_for_seat(keys, mb, &cfg.left_trigger_vks, MB_RIGHT, 0x02, flying, &cfg.flight);
    let rt_mb = rt_mb_for_toggles;
    let mut right_trigger =
        trigger_for_seat(keys, rt_mb, &cfg.right_trigger_vks, MB_LEFT, 0x01, flying, &cfg.flight);
    let mut left_y = on_any(&cfg.move_up) - on_any(&cfg.move_down);
    let mut left_x = on_any(&cfg.move_right) - on_any(&cfg.move_left);
    if driving {
        apply_driving_overrides(
            &cfg,
            keys,
            mb,
            driving_seat,
            wheel_open,
            cinematic,
            prev_phone_open,
            stick_puzzle_active,
            &mut buttons,
            &mut left_trigger,
            &mut right_trigger,
            &mut left_y,
        );
    } else if flying {
        apply_flight_overrides(
            &cfg,
            keys,
            mb,
            &mut buttons,
            &mut left_trigger,
            &mut right_trigger,
            &mut left_x,
            &mut left_y,
        );
    }

    let mut walk_toggled = false;
    if toggle_active != 0 {
        for tb in &cfg.toggle_binds {
            if ((toggle_active >> tb.index) & 1) == 0 {
                continue;
            }
            match tb.target {
                ToggleTarget::Button { bit, .. } => buttons |= bit,
                ToggleTarget::Headlights => buttons |= cfg.pad_layout.headlights_button(),
                ToggleTarget::LeftTrigger(_) => {
                    if !wheel_open {
                        left_trigger = 1.0;
                    }
                }
                ToggleTarget::RightTrigger(_) => {
                    if !wheel_open {
                        right_trigger = 1.0;
                    }
                }
                ToggleTarget::Walk => walk_toggled = true,
                ToggleTarget::LeftStickDrag | ToggleTarget::RightStickDrag => {}
            }
        }
        static TOGGLE_HB: AtomicBool = AtomicBool::new(false);
        if !TOGGLE_HB.swap(true, Ordering::Relaxed) {
            tracing::info!("mouse: custom toggle/analog keybind evaluation active");
        }
    }

    let phone_yield = {
        let mut wp = WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner());
        wp.step(now_us, wheel_phone_enabled, driving, wheel_open || script_camera, buttons)
    };
    if phone_yield && seat_uses_default_lean(driving_seat) {
        static PHONE_HB: AtomicBool = AtomicBool::new(false);
        if !PHONE_HB.swap(true, Ordering::Relaxed) {
            tracing::info!("mouse: WheelPhone active on bike/boat (yielding Shift/Ctrl lean until B exit)");
        }
    }

    if left_trigger > 0.0 && cfg.analog_lt < 1.0 {
        left_trigger *= cfg.analog_lt;
        static ANALOG_LT_HB: AtomicBool = AtomicBool::new(false);
        if !ANALOG_LT_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(scale = cfg.analog_lt, "mouse: custom LT analog strength active");
        }
    }
    if right_trigger > 0.0 && cfg.analog_rt < 1.0 {
        right_trigger *= cfg.analog_rt;
        static ANALOG_RT_HB: AtomicBool = AtomicBool::new(false);
        if !ANALOG_RT_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(scale = cfg.analog_rt, "mouse: custom RT analog strength active");
        }
    }

    // The world map's clicks (`crate::mapmouse`): short presses of A, B, X,
    // LB, RB and the triggers.
    let map = crate::mapmouse::pad();
    for (pressed, bit) in [
        (map.a, A),
        (map.b, B),
        (map.x, X),
        (map.left_shoulder, LEFT_SHOULDER),
        (map.right_shoulder, RIGHT_SHOULDER),
    ] {
        if pressed {
            buttons |= bit;
        }
    }
    if map.left_trigger {
        left_trigger = 1.0;
    }
    if map.right_trigger {
        right_trigger = 1.0;
    }

    // Weapon-aware extras (off unless asked): unarmed LMB melee, and the
    // aiming sensitivity. The weapon is read only when one of them is on.
    let weapon_extras = LMB_MELEE.load(Ordering::Relaxed) || ads_multiplier() != 1.0;
    let on_foot = weapon_extras && crate::vehicle::seat() == crate::vehicle::Seat::None;
    let unarmed = if weapon_extras && on_foot { crate::vehicle::is_unarmed() } else { None };
    apply_lmb_melee(on_foot, wheel_open, mb, LMB_MELEE.load(Ordering::Relaxed), unarmed, &mut buttons);
    ARMED_AIMING.store(
        on_foot && !wheel_open && unarmed == Some(false) && left_trigger > 0.5,
        Ordering::Relaxed,
    );

    let (pending_dx, pending_dy) = take_raw_motion();
    let dx = pending_dx as f32;
    let dy = pending_dy as f32;
    let sens = camera_look_sensitivity();
    let invert_y = INVERT_Y.load(Ordering::Relaxed);
    let range = drag_range_for(sens);
    let (left_drag, right_drag) = {
        let mut d = DRAG.lock().unwrap_or_else(|e| e.into_inner());
        advance_drags(&mut d, left_drag_held, right_drag_held, dx, dy, range, invert_y)
    };
    let wheel_active = radial_wheel_selector_active(
        wheel_open,
        captured,
        map_open,
        right_drag_held,
        left_drag_held,
        flight_mouse,
        rs_mouse_held,
    );
    let (wheel_stick, wheel_just_closed) = poll_radial_wheel(wheel_active, wheel_gen, dx, dy);
    if wheel_just_closed {
        crate::mousehook::clear_motion();
        let mut f = LOOK_FILTER.lock().unwrap_or_else(|e| e.into_inner());
        f.vx = 0.0;
        f.vy = 0.0;
        f.last = None;
        f.last_motion = None;
    }
    let minigame_active = (auto_minigame || rs_mouse_held)
        && captured
        && !map_open
        && !wheel_active
        && right_drag.is_none()
        && left_drag.is_none()
        && !flight_mouse;
    let minigame_stick = {
        let mut m = MINIGAME_STICK.lock().unwrap_or_else(|e| e.into_inner());
        advance_minigame_stick(&mut m, minigame_active, dx, dy, range, invert_y)
    };
    if minigame_stick.is_some() {
        if auto_minigame && !rs_mouse_held {
            static AUTO_MG_HB: AtomicBool = AtomicBool::new(false);
            if !AUTO_MG_HB.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    range,
                    script_camera,
                    "mouse: automatic positional minigame right-stick active"
                );
            }
        }
        if rs_mouse_held {
            static RS_MOUSE_HB: AtomicBool = AtomicBool::new(false);
            if !RS_MOUSE_HB.swap(true, Ordering::Relaxed) {
                tracing::info!(range, "mouse: positional right_stick_mouse hold active");
            }
        }
    }
    // With the direct camera (LARP_MOUSE_CAMERA=direct) live, the mouse turns the camera
    // itself (`mousehook`), not the stick; on the radial wheel and minigames (carjacking,
    // lockpicking, fishing) a positional unit-disc selector holds the direction cleanly
    // without 40 ms velocity decay; in menus and the map it falls back to the stick.
    let (mut rx, mut ry) = if let Some(r) = right_drag {
        r
    } else if left_drag.is_some() {
        (0.0, 0.0)
    } else if flight_mouse {
        let (mx, my) = smooth_mouse_stick(dx, dy, sens, invert_y);
        left_x = stronger(left_x, mx);
        left_y = stronger(left_y, my);
        (0.0, 0.0)
    } else if let Some(w) = wheel_stick {
        w
    } else if let Some(m) = minigame_stick {
        m
    } else if crate::mousehook::camera_live() {
        (0.0, 0.0)
    } else if crate::mapmouse::wheel_only() && MAP_OPEN_HINT.load(Ordering::Relaxed) {
        // On the map with `LARP_MAP_MOUSE=wheel` the mouse moves nothing.
        (0.0, 0.0)
    } else {
        smooth_mouse_stick(dx, dy, sens, invert_y)
    };

    // Keyboard arrow-style fallback for right stick (I/J/K/L) normalized to unit circle
    // so diagonal minigame sweeps stay circular instead of sqrt(2) corners.
    if rx == 0.0 && ry == 0.0 {
        (rx, ry) = ijkl_right_stick(keys, flying, &cfg.flight);
    }

    if !driving && !flying && (walk_toggled || cfg.walk_vks.iter().any(|&vk| bound_vk_held(keys, mb, vk))) {
        let scale = match WALK_SCALE_BITS.load(Ordering::Relaxed) {
            0 => DEFAULT_WALK_SCALE,
            bits => f32::from_bits(bits),
        };
        (left_x, left_y) = walk_stick(left_x, left_y, scale);
    }
    left_x = poll_smooth_steering_with_hook(
        left_x,
        super::now,
        matches!(driving_seat, Seat::Driver | Seat::BikeDriver) && !stick_puzzle_active,
        wheel_open,
        map_open,
        left_drag.is_some(),
        || {},
    );
    if let Some(l) = left_drag {
        (left_x, left_y) = l;
    }

    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x,
        left_y,
        right_x: rx,
        right_y: ry,
    }
}

#[cfg(test)]
pub(crate) use tests::MOUSE_TEST_LOCK;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_peek_dates_the_motion_only_when_it_covers_the_capturing_windows_input() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        let window = 0x1234;
        // Unfiltered, or for the capturing window, or a range that holds `WM_INPUT`.
        assert!(empty_peek_covers_capture(true, window, 0, 0, 0));
        assert!(empty_peek_covers_capture(true, window, window, 0, 0));
        assert!(empty_peek_covers_capture(true, window, 0, wm::WM_INPUT, wm::WM_INPUT));
        assert!(empty_peek_covers_capture(true, window, 0, 0x00f0, 0x0109));
        // Not captured, or no capturing window.
        assert!(!empty_peek_covers_capture(false, window, 0, 0, 0));
        assert!(!empty_peek_covers_capture(true, 0, 0, 0, 0));
        // Another window's messages, or the thread's own only (`-1`).
        assert!(!empty_peek_covers_capture(true, window, 0x5678, 0, 0));
        assert!(!empty_peek_covers_capture(true, window, usize::MAX, 0, 0));
        // A range without `WM_INPUT`: raw input may still be queued.
        assert!(!empty_peek_covers_capture(true, window, 0, 0x0100, 0x0109));
        assert!(!empty_peek_covers_capture(true, window, 0, wm::WM_QUIT, wm::WM_QUIT));
    }

    pub(crate) static MOUSE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    #[cfg(windows)]
    fn gamepad_cursor_hides_only_over_foreground_client_area() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        assert!(should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTCLIENT as isize, true));
        assert!(!should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTCAPTION as isize, true));
        assert!(!should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTLEFT as isize, true));
        assert!(!should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTCLIENT as isize, false));
        assert!(!should_hide_pad_cursor(wm::WM_MOUSEMOVE, wm::HTCLIENT as isize, true));
    }

    fn ks(vk: u8) -> KeyState {
        KeyState {
            virtual_key: vk,
            ..Default::default()
        }
    }

    #[test]
    fn ini_parses_with_utf8_bom_comments_and_sections() {
        let raw = "\u{FEFF}sensitivity = 2.5 ; fast\r\n[Controls]\r\njump = E # remap jump\r\nsprint = LSHIFT\r\n";
        let map = parse_ini_text(raw);
        assert_eq!(map.get("sensitivity").map(String::as_str), Some("2.5"));
        assert_eq!(map.get("jump").map(String::as_str), Some("E"));
        assert_eq!(map.get("sprint").map(String::as_str), Some("LSHIFT"));
    }

    /// A controls.ini in UTF-16 (PowerShell 5's `>` and `Out-File`, Notepad's
    /// "Unicode") or in a code page (an accented comment saved as ANSI) is
    /// read, not skipped as if there were none.
    #[test]
    fn a_controls_ini_that_is_not_utf8_is_read() {
        let dir = std::env::temp_dir().join(format!("larp-controls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let text = "jump = E\r\nsensitivity = 2\r\n";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        let ansi = b"; touche \xE9\r\njump = E\r\nsensitivity = 2\r\n".to_vec();
        for (name, bytes) in [("le.ini", le), ("be.ini", be), ("ansi.ini", ansi)] {
            let path = dir.join(name);
            std::fs::write(&path, bytes).expect("the file written");
            let map = parse_ini_text(&read_controls(&path).unwrap_or_default());
            let value = |key: &str| map.get(key).cloned();
            assert_eq!(value("jump").as_deref(), Some("E"), "{name}");
            assert_eq!(value("sensitivity").as_deref(), Some("2"), "{name}");
        }
        assert_eq!(read_controls(&dir.join("missing.ini")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn directional_controls_accept_comma_separated_alternatives() {
        use larp_core::pad::PadControl as C;
        let custom = parse_ini_text(
            "move_up = W, Up, W\nmove_down = S, Down\nmove_left = A, Left\nmove_right = D, Right\n",
        );
        let cfg = build_bindings(&custom);
        assert_eq!(cfg.move_up, vec![b'W', 0x26]);
        assert_eq!(cfg.move_down, vec![b'S', 0x28]);
        assert_eq!(cfg.move_left, vec![b'A', 0x25]);
        assert_eq!(cfg.move_right, vec![b'D', 0x27]);

        let bound = bound_keys_of(&cfg);
        assert_eq!(keys_of(&bound, C::LeftStickUp), vec![b'W', 0x26]);
        assert_eq!(keys_of(&bound, C::LeftStickDown), vec![b'S', 0x28]);
        assert_eq!(keys_of(&bound, C::LeftStickLeft), vec![b'A', 0x25]);
        assert_eq!(keys_of(&bound, C::LeftStickRight), vec![b'D', 0x27]);
        assert!(any_bound_vk_held(&[ks(0x26)], 0, &cfg.move_up));
        assert!(any_bound_vk_held(&[ks(b'W')], 0, &cfg.move_up));
        assert!(!any_bound_vk_held(&[ks(b'X')], 0, &cfg.move_up));

        let unbound = build_bindings(&parse_ini_text("move_up = none\n"));
        assert!(unbound.move_up.is_empty());
    }

    #[test]
    fn reset_controls_text_preserves_keyboard_driving_on_and_off() {
        for (enabled, expected) in [(false, "0"), (true, "1")] {
            let parsed = parse_ini_text(&default_controls_ini_text(enabled));
            assert_eq!(
                parsed.get("keyboard_driving").map(String::as_str),
                Some(expected)
            );
        }
    }

    #[test]
    fn walk_key_is_unbound_by_default_and_read_from_controls_ini() {
        let none = build_bindings(&parse_ini_text("sprint = SHIFT\n"));
        if std::env::var("LARP_WALK_KEY").is_err() {
            assert!(none.walk_vks.is_empty());
        }
        let cfg = build_bindings(&parse_ini_text("walk = G, Mouse4\n"));
        assert_eq!(cfg.walk_vks, vec![b'G', 0x05]);
        let off = build_bindings(&parse_ini_text("walk = none\n"));
        assert!(off.walk_vks.is_empty());
    }

    #[test]
    fn profile_of_a_file_without_the_key_keeps_existing_files_working() {
        let mut text = "sensitivity = 2.0\n".to_owned();
        let mut entries = parse_ini_text(&text);
        assert_eq!(load_profile(&mut text, &mut entries), Profile::Classic);
        assert_eq!(entries.get("sensitivity").map(String::as_str), Some("2.0"));
        assert_eq!(parse_ini_text(&text), entries);
        assert!(matches_preset(&entries, Profile::Classic));
        // Bindings from before profiles: Custom, nothing is rewritten.
        assert_eq!(infer_profile(&parse_ini_text("sprint = Ctrl\n")), Profile::Custom);
        // A file that holds exactly the Classic PC layout is recognised as it.
        assert_eq!(infer_profile(&preset_entries(Profile::Classic)), Profile::Classic);
        let modern = parse_ini_text("profile = modern\n");
        assert_eq!(infer_profile(&modern), Profile::Modern);
    }

    #[test]
    fn profile_key_is_believed_only_while_bindings_match() {
        let mut classic = preset_entries(Profile::Classic);
        classic.insert("profile".to_owned(), "classic".to_owned());
        assert_eq!(infer_profile(&classic), Profile::Classic);
        classic.insert("jump".to_owned(), "J".to_owned());
        assert_eq!(infer_profile(&classic), Profile::Custom, "one edited binding");
        let mut modern = HashMap::new();
        modern.insert("profile".to_owned(), "modern".to_owned());
        assert_eq!(infer_profile(&modern), Profile::Modern);
        modern.insert("sprint".to_owned(), "Ctrl".to_owned());
        assert_eq!(infer_profile(&modern), Profile::Custom);
        // Custom stays Custom even if the bindings equal a preset.
        let mut custom = preset_entries(Profile::Classic);
        custom.insert("profile".to_owned(), "custom".to_owned());
        assert_eq!(infer_profile(&custom), Profile::Custom);
    }

    #[test]
    fn older_classic_files_take_the_mouse_shortcut_without_overwriting_edits() {
        for (name, jump, melee) in [("classic", "MOUSE3, B", None), ("an-older-name", "none", Some("MOUSE3, B"))] {
            let mut text = "sensitivity = 2.0\n".to_owned();
            let mut entries = preset_entries(Profile::Classic);
            entries.insert("profile".into(), name.into());
            entries.insert("jump".into(), jump.into());
            entries.insert("cover".into(), "Q".into());
            entries.insert("right_stick_drag".into(), "MOUSE5".into());
            if let Some(melee) = melee {
                entries.insert("melee".into(), melee.into());
            }
            for (key, value) in &entries {
                text = upsert_ini_key(&text, key, &[], value);
            }
            entries = parse_ini_text(&text);
            assert_eq!(load_profile(&mut text, &mut entries), Profile::Classic);
            assert_eq!(entries.get("cover").map(String::as_str), Some("Q, MOUSE3"));
            assert_eq!(entries.get("jump").map(String::as_str), Some("B"));
            assert_eq!(entries.get("right_stick_drag").map(String::as_str), Some("R, MOUSE5"));
            assert_eq!(entries.get("sensitivity").map(String::as_str), Some("2.0"));
            assert_eq!(parse_ini_text(&text), entries);
        }

        let mut text = "profile = classic\ncover = E\n".to_owned();
        let mut entries = parse_ini_text(&text);
        assert_eq!(load_profile(&mut text, &mut entries), Profile::Custom);
        assert_eq!(text, "profile = classic\ncover = E\n");
    }

    #[test]
    fn an_unknown_profile_name_on_the_classic_layout_loads_as_classic_unchanged() {
        // A file written with an older name for the Classic PC profile, layout untouched.
        let mut text = "sensitivity = 1.5\n".to_owned();
        let mut entries = preset_entries(Profile::Classic);
        entries.insert("profile".into(), "an-older-name".into());
        for (key, value) in &entries {
            text = upsert_ini_key(&text, key, &[], value);
        }
        entries = parse_ini_text(&text);
        let before = entries.clone();
        assert_eq!(load_profile(&mut text, &mut entries), Profile::Classic);
        for (key, value) in &before {
            assert_eq!(entries.get(key), Some(value), "{key} kept");
        }
        assert_eq!(parse_ini_text(&text), entries);

        // The same name on a layout that is neither preset stays the user's own.
        let mut text = "profile = an-older-name\ncover = E\n".to_owned();
        let mut entries = parse_ini_text(&text);
        assert_eq!(load_profile(&mut text, &mut entries), Profile::Custom);
        assert_eq!(text, "profile = an-older-name\ncover = E\n");
    }

    #[test]
    fn switching_profile_replaces_bindings_and_keeps_options() {
        let mut text = "# my file\nsensitivity = 2.5\nsprint = Ctrl\nA = Shift\nlb = Q\nprofile = custom\n".to_owned();
        let mut entries = parse_ini_text(&text);
        apply_profile_to(&mut text, &mut entries, Profile::Classic);
        let parsed = parse_ini_text(&text);
        assert_eq!(parsed, entries, "text and entries agree");
        assert_eq!(parsed.get("sensitivity").map(String::as_str), Some("2.5"));
        assert_eq!(parsed.get("sprint").map(String::as_str), Some("SPACE"));
        assert_eq!(parsed.get("crouch").map(String::as_str), Some("SHIFT"));
        assert!(!parsed.contains_key("a") && !parsed.contains_key("lb"));
        assert_eq!(parsed.get("profile").map(String::as_str), Some("classic"));
        assert!(text.contains("# my file"));
        assert_eq!(infer_profile(&parsed), Profile::Classic);

        apply_profile_to(&mut text, &mut entries, Profile::Modern);
        let parsed = parse_ini_text(&text);
        assert_eq!(parsed.get("profile").map(String::as_str), Some("modern"));
        assert!(!parsed.contains_key("jump") && !parsed.contains_key("horn"));
        assert_eq!(parsed.get("sensitivity").map(String::as_str), Some("2.5"));
        assert_eq!(infer_profile(&parsed), Profile::Modern);
        // Modern PC is exactly the default bindings.
        assert_eq!(build_bindings(&parsed), build_bindings(&HashMap::new()));

        // Custom keeps the bindings, only names them.
        let mut text = "jump = J\n".to_owned();
        let mut entries = parse_ini_text(&text);
        apply_profile_to(&mut text, &mut entries, Profile::Custom);
        assert_eq!(parse_ini_text(&text).get("jump").map(String::as_str), Some("J"));
        assert_eq!(infer_profile(&parse_ini_text(&text)), Profile::Custom);
    }

    #[test]
    fn classic_preset_only_uses_known_binding_keys_and_valid_keys() {
        let names = binding_key_names();
        for &(k, v) in CLASSIC_PRESET {
            assert!(names.contains(&k), "{k} is not a binding key");
            if !v.eq_ignore_ascii_case("none") {
                for part in v.split(',') {
                    assert!(parse_vk(part.trim()).is_some(), "{k} = {v}: bad key {part}");
                }
            }
        }
        assert_ne!(build_bindings(&preset_entries(Profile::Classic)), build_bindings(&HashMap::new()));
    }

    #[test]
    fn horn_and_radio_keys_act_only_in_a_vehicle() {
        let mut b = default_bindings();
        b.horn_vks = vec![b'G'];
        b.radio_vks = vec![b'Q'];
        // On foot: Q is cover (RB), G does nothing.
        assert_eq!(eval_buttons(&b, &[ks(b'Q')], 0, Seat::None, false, false, false, false, false), RIGHT_SHOULDER);
        assert_eq!(eval_buttons(&b, &[ks(b'G')], 0, Seat::None, false, false, false, false, false), 0);
        // Driving: G is the horn (LS), Q is D-pad Left (radio / vehicle menu), not cover (RB).
        assert_eq!(eval_buttons(&b, &[ks(b'G')], 0, Seat::Driver, false, false, false, false, false), LEFT_STICK);
        assert_eq!(eval_buttons(&b, &[ks(b'Q')], 0, Seat::Driver, false, false, false, false, false), LEFT);
        b.headlights_vks = vec![b'H'];
        // On foot H does nothing; under default_bindings (Modern PC / Classic layout),
        // driving H is headlights (X).
        assert_eq!(eval_buttons(&b, &[ks(b'H')], 0, Seat::None, false, false, false, false, false), 0);
        assert_eq!(eval_buttons(&b, &[ks(b'H')], 0, Seat::Driver, false, false, false, false, false), X);
    }

    /// W / S drive only with keyboard_driving on (#2278); their help says so.
    #[test]
    fn the_gas_and_brake_rows_name_the_keyboard_driving_toggle() {
        for key in ["move_up", "move_down"] {
            let m = CONTROLS.iter().find(|m| m.key == key).expect("a row");
            assert!(m.about.contains("Keyboard driving"), "{key}: {}", m.about);
            assert!(m.about.contains("restart"), "{key}: {}", m.about);
        }
    }

    #[test]
    fn classic_preset_keys_emit_the_games_default_pad_actions() {
        let b = build_bindings(&preset_entries(Profile::Classic));
        let press = |vk: u8| eval_buttons(&b, &[ks(vk)], 0, Seat::None, false, false, false, false, false);
        // Shift runs (L3), it does not jump (A).
        assert_eq!(press(0x10), LEFT_STICK);
        // Space jumps (A), it does not melee (X).
        assert_eq!(press(0x20), A);
        // Ctrl crouches (B).
        assert_eq!(press(0x11), B);
        // F / E interact or enter (Y), not D-pad Right.
        assert_eq!(press(b'F'), Y);
        assert_eq!(press(b'E'), Y);
        // R moves the puzzle stick without pressing a pad button.
        assert_eq!(press(b'R'), 0);
        assert!(any_bound_vk_held(&[ks(b'R')], 0, &b.right_drag_vks));
        assert!(any_bound_vk_held(&[], MB_X2, &b.right_drag_vks));
        assert_eq!(press(b'Q'), RIGHT_SHOULDER);
        assert_eq!(press(b'C'), RIGHT_STICK);
        // Tab is the loadout / holster (LB); CapsLock is focus (LS+RS).
        assert_eq!(press(0x09), LEFT_SHOULDER);
        assert_eq!(press(0x14), LEFT_STICK | RIGHT_STICK);
        // Tab can stay held while the mouse switches panels (LB + RB).
        assert_eq!(
            eval_buttons(&b, &[ks(0x09)], MB_MIDDLE, Seat::None, false, false, false, false, false),
            LEFT_SHOULDER | RIGHT_SHOULDER,
        );
        assert_eq!(eval_buttons(&b, &[], MB_MIDDLE, Seat::None, false, false, false, false, false), RIGHT_SHOULDER);
        // Keyboard B still sends melee (X).
        assert_eq!(press(b'B'), X);
        // In a vehicle: Space handbrake is A, G horn, Q D-pad Left, H headlights (B in Default layout).
        assert_eq!(eval_buttons(&b, &[ks(0x20)], 0, Seat::Driver, false, false, false, false, false), A);
        assert_eq!(eval_buttons(&b, &[ks(b'G')], 0, Seat::Driver, false, false, false, false, false), LEFT_STICK);
        assert_eq!(eval_buttons(&b, &[ks(b'Q')], 0, Seat::Driver, false, false, false, false, false), LEFT);
        assert_eq!(eval_buttons(&b, &[ks(b'H')], 0, Seat::Driver, false, false, false, false, false), B);
        // On foot G walks (no pad button) and H is only headlights in a vehicle.
        assert_eq!(press(b'G'), 0);
        assert_eq!(press(b'H'), 0);
    }

    #[test]
    fn walk_stick_keeps_direction_and_shortens() {
        let (x, y) = walk_stick(1.0, 1.0, 0.4);
        assert!((x.hypot(y) - 0.4).abs() < 1e-5);
        assert!((x - y).abs() < 1e-6);
        let (x, y) = walk_stick(0.0, -1.0, 0.4);
        assert!(x.abs() < 1e-6 && (y + 0.4).abs() < 1e-6);
        assert_eq!(walk_stick(0.0, 0.0, 0.4), (0.0, 0.0));
    }

    #[test]
    fn ads_sensitivity_scales_only_while_aiming_armed() {
        assert!((effective_look_sensitivity(0.8, 0.5, false) - 0.8).abs() < 1e-6);
        assert!((effective_look_sensitivity(0.8, 0.5, true) - 0.4).abs() < 1e-6);
    }

    #[test]
    fn radio_wheel_latch_keeps_left_held_across_wheel_open_until_release() {
        let mut b = default_bindings();
        b.radio_vks = vec![b'Q'];
        let latch = AtomicBool::new(false);

        // Press Q while driving before the radial wheel opens -> latches + emits LEFT (not RB).
        assert_eq!(
            eval_buttons_with_latch(&b, &[ks(b'Q')], 0, Seat::Driver, false, false, false, false, false, &latch),
            LEFT
        );
        // Once the game opens the radial wheel while Q is still held -> stay latched on LEFT.
        assert_eq!(
            eval_buttons_with_latch(&b, &[ks(b'Q')], 0, Seat::Driver, false, false, true, false, false, &latch),
            LEFT
        );
        // Releasing Q clears the latch.
        assert_eq!(
            eval_buttons_with_latch(&b, &[], 0, Seat::Driver, false, false, true, false, false, &latch),
            0
        );
        // Opening Weapon Wheel first (Tab + Q) while wheel_open = true must NOT start the radio latch.
        assert_eq!(
            eval_buttons_with_latch(&b, &[ks(0x09), ks(b'Q')], 0, Seat::Driver, false, false, true, false, false, &latch),
            LEFT_SHOULDER | RIGHT_SHOULDER
        );
    }

    #[test]
    fn native_pad_maps_only_minimal_boot_keys() {
        assert_eq!(native_pad(&[]).buttons, 0);
        assert_eq!(native_pad(&[ks(0x0D), ks(0x25)]).buttons, A | LEFT);
        assert_eq!(native_pad(&[ks(b'W'), ks(b'Q'), ks(0x20)]).buttons, 0);
    }

    #[test]
    fn only_a_deliberate_mouse_movement_counts_as_using_the_mouse() {
        assert!(!deliberate_motion(0, 0));
        assert!(!deliberate_motion(1, -2));
        assert!(deliberate_motion(-4, 0));
        assert!(deliberate_motion(2, 2));
        assert!(deliberate_motion(i32::MIN, i32::MIN));
    }

    #[cfg(windows)]
    #[test]
    fn on_the_map_the_wheel_mode_keeps_the_mouse_and_gives_the_map_the_wheel_alone() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        let buttons = [
            wm::WM_LBUTTONDOWN,
            wm::WM_LBUTTONUP,
            wm::WM_RBUTTONDOWN,
            wm::WM_RBUTTONUP,
            wm::WM_MBUTTONDOWN,
            wm::WM_MBUTTONUP,
            wm::WM_XBUTTONDOWN,
            wm::WM_XBUTTONUP,
        ];
        // `LARP_MAP_MOUSE=wheel`: the wheel goes to the map and only there
        // (the play handling, which makes D-pad presses of it, never sees it).
        assert_eq!(map_route(true, wm::WM_MOUSEWHEEL), MapRoute { let_go: false, to_map: true });
        // Moves, raw input, the buttons and non-mouse window messages stay on
        // the captured path, as in play. The mouse is never let go, so nothing
        // is taken back when the map closes.
        let non_mouse = [
            wm::WM_KEYDOWN,
            wm::WM_PAINT,
            wm::WM_TIMER,
            wm::WM_SIZE,
            wm::WM_KILLFOCUS,
            wm::WM_SETCURSOR,
            wm::WM_NCHITTEST,
            wm::WM_XBUTTONUP,
        ];
        for m in [wm::WM_MOUSEMOVE, wm::WM_INPUT, wm::WM_KILLFOCUS, wm::WM_SETFOCUS, wm::WM_ACTIVATE]
            .into_iter()
            .chain(buttons)
            .chain(non_mouse)
        {
            assert_eq!(map_route(true, m), MapRoute { let_go: false, to_map: false }, "message {m:#x}");
        }
        // The full map mouse: the map takes moves, buttons (except XBUTTONUP),
        // and the wheel — and only physical mouse activity lets go of capture,
        // so non-mouse window messages leave a pad-opened map alone.
        for m in [wm::WM_MOUSEMOVE, wm::WM_MOUSEWHEEL].into_iter().chain(buttons) {
            let to_map = m != wm::WM_XBUTTONUP;
            assert_eq!(map_route(false, m), MapRoute { let_go: to_map, to_map }, "message {m:#x}");
        }
        assert_eq!(map_route(false, wm::WM_INPUT), MapRoute { let_go: true, to_map: false });
        for m in non_mouse {
            assert_eq!(map_route(false, m), MapRoute { let_go: false, to_map: false }, "message {m:#x}");
        }
    }

    #[test]
    fn discard_motion_clears_armed_aiming_so_look_sensitivity_stays_at_the_base() {
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ARMED_AIMING.store(true, Ordering::Relaxed);
        discard_motion();
        assert!(!ARMED_AIMING.load(Ordering::Relaxed));
    }


    #[test]
    fn lmb_melee_only_on_foot_unarmed_and_when_on() {
        let run = |on_foot, wheel, mb, enabled, unarmed| {
            let mut b = 0;
            apply_lmb_melee(on_foot, wheel, mb, enabled, unarmed, &mut b);
            b & X != 0
        };
        assert!(run(true, false, MB_LEFT, true, Some(true)));
        assert!(!run(true, false, MB_LEFT, false, Some(true)));
        assert!(!run(true, false, MB_LEFT, true, Some(false)));
        assert!(!run(true, false, MB_LEFT, true, None));
        assert!(!run(false, false, MB_LEFT, true, Some(true)));
        assert!(!run(true, true, MB_LEFT, true, Some(true)));
        assert!(!run(true, false, MB_RIGHT, true, Some(true)));
    }

    #[test]
    fn reset_text_leaves_walk_to_the_environment() {
        assert!(!parse_ini_text(&default_controls_ini_text(false)).contains_key("walk"));
    }

    #[test]
    fn modifier_vks_match_left_and_right_host_keys() {
        // Host reports VK_LSHIFT (0xA0), VK_RCONTROL (0xA3), VK_LMENU (0xA4)
        let keys = [ks(0xA0), ks(0xA3), ks(0xA4)];
        assert!(key_held(&keys, 0x10), "generic SHIFT must match VK_LSHIFT");
        assert!(key_held(&keys, 0xA0), "explicit LSHIFT must match VK_LSHIFT");
        assert!(!key_held(&keys, 0xA1), "explicit RSHIFT must not match VK_LSHIFT");
        assert!(key_held(&keys, 0x11), "generic CTRL must match VK_RCONTROL");
        assert!(key_held(&keys, 0x12), "generic ALT must match VK_LMENU");
    }

    fn default_bindings() -> Bindings {
        Bindings {
            buttons: vec![
                (0x1B, MENU),
                (b'V', VIEW),
                (0x10, A),
                (0x0D, A),
                (0x20, X),
                (b'R', B),
                (0x08, B),
                (b'F', Y),
                (b'E', RIGHT),
                (0x27, RIGHT),
                (0x09, LEFT_SHOULDER),
                (b'Q', RIGHT_SHOULDER),
                (0x11, LEFT_STICK),
                (b'C', RIGHT_STICK),
            ],
            focus_vks: vec![0x14],
            left_trigger_vks: vec![b'Z'],
            right_trigger_vks: vec![b'X'],
            move_up: vec![b'W'],
            move_down: vec![b'S'],
            move_left: vec![b'A'],
            move_right: vec![b'D'],
            handbrake_vks: vec![0x20],
            right_stick_mouse_vk: 0x12,
            walk_vks: Vec::new(),
            horn_vks: Vec::new(),
            radio_vks: Vec::new(),
            headlights_vks: Vec::new(),
            pad_layout: PadLayout::Classic,
            veh_gas_vks: Vec::new(),
            veh_brake_vks: Vec::new(),
            veh_lean_fwd_vks: Vec::new(),
            veh_lean_back_vks: Vec::new(),
            left_drag_vks: Vec::new(),
            right_drag_vks: Vec::new(),
            flight: FlightBinds::default(),
            toggle_mask: 0,
            toggle_binds: Vec::new(),
            analog_lt: 1.0,
            analog_rt: 1.0,
        }
    }

    fn keys_of(
        bound: &[(larp_core::pad::PadControl, Vec<u8>)],
        control: larp_core::pad::PadControl,
    ) -> Vec<u8> {
        bound
            .iter()
            .find(|(c, _)| *c == control)
            .map(|(_, keys)| keys.clone())
            .unwrap_or_default()
    }

    #[test]
    fn prompts_get_the_keys_that_drive_each_control() {
        use larp_core::pad::PadControl as C;
        let bound = bound_keys_of(&default_bindings());
        // Issue #62: the prompts named the stand-in pad's keys (Y, X, C, F, ...)
        // while mouse & keyboard reads these.
        assert_eq!(keys_of(&bound, C::Y), vec![b'F']);
        assert_eq!(keys_of(&bound, C::X), vec![0x20]);
        assert_eq!(keys_of(&bound, C::A), vec![0x10, 0x0D]);
        assert_eq!(keys_of(&bound, C::Right), vec![b'E', 0x27]);
        assert_eq!(keys_of(&bound, C::LeftStick), vec![0x11]);
        assert_eq!(keys_of(&bound, C::RightStick), vec![b'C', 0x04]);
        assert_eq!(keys_of(&bound, C::LeftShoulder), vec![0x09, 0x05]);
        assert_eq!(keys_of(&bound, C::RightTrigger), vec![0x01, b'X']);
        assert_eq!(keys_of(&bound, C::LeftTrigger), vec![0x02, b'Z']);
        assert_eq!(keys_of(&bound, C::LeftStickUp), vec![b'W']);
        // The mouse is the right stick: no keys, so its prompts stay a stick.
        assert!(keys_of(&bound, C::RightStickUp).is_empty());
    }

    #[test]
    fn a_key_bound_twice_to_one_control_is_listed_once() {
        use larp_core::pad::PadControl as C;
        let mut cfg = default_bindings();
        cfg.buttons.push((b'F', Y));
        cfg.right_trigger_vks = vec![0x01];
        let bound = bound_keys_of(&cfg);
        assert_eq!(keys_of(&bound, C::Y), vec![b'F']);
        assert_eq!(keys_of(&bound, C::RightTrigger), vec![0x01]);
    }

    #[test]
    fn parse_vk_supports_extended_keys() {
        assert_eq!(parse_vk("SHIFT"), Some(0x10));
        assert_eq!(parse_vk("LSHIFT"), Some(0xA0));
        assert_eq!(parse_vk("RCTRL"), Some(0xA3));
        assert_eq!(parse_vk("F5"), Some(0x74));
        assert_eq!(parse_vk("NUM0"), Some(0x60));
        assert_eq!(parse_vk("0x45"), Some(0x45));
    }

    #[test]
    fn vk_name_round_trips_with_parse_vk() {
        for vk in [
            b'W', b'E', b'0', b'9', 0x20, 0x10, 0x11, 0x12, 0x09, 0x0D, 0x1B, 0x08, 0x25, 0x26,
            0x27, 0x28, 0x14, 0x2D, 0x2E, 0x24, 0x23, 0x21, 0x22, 0x70, 0x7B, 0x60, 0x69, 0x6A, 0x6B, 0x6D, 0x6E, 0x6F, 0xBD,
            0xBB, 0xBC, 0xBE, 0xBF, 0xBA, 0xDB, 0xDD, 0xDC, 0xC0, 0xDE,
        ] {
            let name = vk_name(vk);
            assert_eq!(parse_vk(&name), Some(vk), "round-trip failed for {vk:#x} ({name})");
        }
    }

    #[test]
    fn upsert_ini_key_preserves_comments_and_deduplicates_aliases() {
        let raw = "# User comment\n[Controls]\na = Shift\nsensitivity = 1.5\njump = Space\n";
        let updated = upsert_ini_key(raw, "sprint", &["a"], "Ctrl");
        assert!(updated.contains("# User comment"));
        assert!(updated.contains("[Controls]"));
        assert!(updated.contains("sprint = Ctrl"));
        assert!(!updated.contains("a = Shift"));
        assert!(updated.contains("sensitivity = 1.5"));
        let parsed = parse_ini_text(&updated);
        assert_eq!(parsed.get("sprint").map(String::as_str), Some("Ctrl"));
        assert!(!parsed.contains_key("a"));
    }

    #[test]
    fn unbound_value_clears_control_binding() {
        let map = parse_ini_text("jump = none\nsprint = unbound\nshoot_key = none\n");
        let b = build_bindings(&map);
        assert!(!b.buttons.iter().any(|&(_, bit)| bit == X));
        assert!(!b.buttons.iter().any(|&(vk, bit)| bit == A && vk == 0x10));
        assert!(b.right_trigger_vks.is_empty());
    }

    #[test]
    fn focus_presses_ls_and_rs_and_mouse4_override_suppresses_default_lb() {
        // Default: CapsLock presses LS + RS, while Mouse4 keeps default LB.
        let def = build_bindings(&HashMap::new());
        assert_eq!(eval_buttons(&def, &[ks(0x14)], 0, Seat::None, false, false, false, false, false), LEFT_STICK | RIGHT_STICK);
        assert_eq!(eval_buttons(&def, &[], MB_X1, Seat::None, false, false, false, false, false), LEFT_SHOULDER);

        // Rebound to Mouse4: Mouse4 presses LS + RS only (does not also trigger LB).
        let map = parse_ini_text("focus = Mouse4\n");
        let b = build_bindings(&map);
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, false, false, false, false), LEFT_STICK | RIGHT_STICK);
        assert_eq!(eval_buttons(&b, &[], MB_X2, Seat::None, false, false, false, false, false), RIGHT_SHOULDER);
        assert_eq!(parse_vk("Mouse4"), Some(0x05));
        assert_eq!(parse_vk("Mouse5"), Some(0x06));
        assert_eq!(vk_name(0x05), "Mouse4");
        assert_eq!(vk_name(0x06), "Mouse5");
    }

    #[test]
    fn melee_alias_and_mouse_button_trigger_binds() {
        assert_eq!(parse_vk("Mouse1"), Some(0x01));
        assert_eq!(parse_vk("LMB"), Some(0x01));
        assert_eq!(parse_vk("Mouse2"), Some(0x02));
        assert_eq!(vk_name(0x01), "Mouse1");
        assert_eq!(vk_name(0x02), "Mouse2");
        // `melee = Mouse4`: Mouse4 presses X (melee), not the LB fallback.
        let map = parse_ini_text("melee = Mouse4\n");
        let b = build_bindings(&map);
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, false, false, false, false), X);
        // `rt = Mouse4`: Mouse4 is claimed by the trigger, no LB fallback.
        let map = parse_ini_text("rt = Mouse4\n");
        let b = build_bindings(&map);
        assert_eq!(b.right_trigger_vks, vec![0x05]);
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, false, false, false, false), 0);
    }

    #[test]
    fn melee_adds_a_key_for_x_beside_jump() {
        let mouse4 = |b: &Bindings| eval_buttons(b, &[], MB_X1, Seat::None, false, false, false, false, false);
        let space = |b: &Bindings| eval_buttons(b, &[ks(0x20)], 0, Seat::None, false, false, false, false, false);
        // An explicit X binding and a separate melee binding both emit X.
        let b = build_bindings(&parse_ini_text("jump = SPACE\nmelee = Mouse4\n"));
        assert_eq!(mouse4(&b), X, "Mouse4 presses X, not LB");
        assert_eq!(space(&b), X, "Space still jumps");
        // Melee alone keeps jump's default key.
        let b = build_bindings(&parse_ini_text("melee = Mouse4\n"));
        assert_eq!(space(&b), X, "Space still jumps");
        // Each is cleared on its own.
        let b = build_bindings(&parse_ini_text("jump = none\nmelee = Mouse4\n"));
        assert_eq!(mouse4(&b), X);
        assert_eq!(space(&b), 0);
        let b = build_bindings(&parse_ini_text("jump = SPACE\nmelee = none\n"));
        assert_eq!(space(&b), X);
    }

    #[test]
    fn driving_space_maps_to_a_handbrake_without_on_foot_binding() {
        let cfg = default_bindings();
        let buttons = eval_buttons(&cfg, &[ks(0x20)], 0, Seat::Driver, false, false, false, false, false);
        assert_ne!(buttons & A, 0, "Space should press A handbrake while driving");
        assert_eq!(buttons & X, 0, "Space must not also trigger on-foot X binding");
    }

    #[test]
    fn driving_rmb_does_not_strobe_lb_while_lmb_fires_rb() {
        let cfg = default_bindings();
        let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 1.0, 0.0, 0.0);
        apply_driving_overrides(&cfg, &[], MB_RIGHT, Seat::Driver, false, false, false, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!(buttons & LEFT_SHOULDER, 0, "RMB must not press LB while driving");
        assert_eq!(lt, 0.0, "RMB must not apply brake trigger in keyboard driving");

        apply_driving_overrides(&cfg, &[], MB_LEFT, Seat::Driver, false, false, false, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_ne!(buttons & RIGHT_SHOULDER, 0, "LMB should press RB while driving");

        let mut wheel_buttons = 0u32;
        apply_driving_overrides(&cfg, &[], MB_LEFT, Seat::Driver, true, false, false, false, &mut wheel_buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!(
            wheel_buttons & RIGHT_SHOULDER,
            0,
            "LMB must not press RB while the radial wheel is open"
        );

        // In Cinematic Camera, RMB / LMB stay LT / RT for Auto Drive speed controls.
        let (mut cin_buttons, mut cin_lt, mut cin_rt, mut cin_ly) = (0u32, 1.0, 1.0, 0.0);
        apply_driving_overrides(&cfg, &[], MB_LEFT | MB_RIGHT, Seat::Driver, false, true, false, false, &mut cin_buttons, &mut cin_lt, &mut cin_rt, &mut cin_ly);
        assert_eq!((cin_buttons, cin_lt, cin_rt), (0, 1.0, 1.0));
    }

    #[test]
    fn driving_radial_wheel_keeps_mouse_triggers_without_ws_latching() {
        let cfg = default_bindings();

        // While driving with the radial wheel open, on-foot mouse triggers
        // (RMB -> LT, LMB -> RT) stay intact for cycling items in a slot,
        // and LMB must not fire RB.
        let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 1.0, 0.0, 0.0);
        apply_driving_overrides(
            &cfg,
            &[],
            MB_RIGHT,
            Seat::Driver,
            true,
            false,
            false,
            false,
            &mut buttons,
            &mut lt,
            &mut rt,
            &mut ly,
        );
        assert_eq!((buttons, lt, rt), (0, 1.0, 0.0));

        let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 0.0, 1.0, 0.0);
        apply_driving_overrides(
            &cfg,
            &[],
            MB_LEFT,
            Seat::Driver,
            true,
            false,
            false,
            false,
            &mut buttons,
            &mut lt,
            &mut rt,
            &mut ly,
        );
        assert_eq!((buttons, lt, rt), (0, 0.0, 1.0));

        // Holding W / S while the radial wheel is open must not latch RT / LT
        // (which would otherwise block fresh LMB / RMB clicks or cycle items).
        let ws = [ks(b'W'), ks(b'S')];
        for cinematic in [false, true] {
            let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 0.0, 0.0, 0.0);
            apply_driving_overrides(
                &cfg,
                &ws,
                0,
                Seat::Driver,
                true,
                cinematic,
                false,
                false,
                &mut buttons,
                &mut lt,
                &mut rt,
                &mut ly,
            );
            assert_eq!(
                (buttons, lt, rt),
                (0, 0.0, 0.0),
                "W/S must not drive LT/RT while radial wheel is open (cinematic={cinematic})"
            );
        }
    }

    #[test]
    fn driving_preserves_gas_brake_and_motorcycle_lean() {
        let cfg = default_bindings();
        let keys = [ks(b'W'), ks(0xA0)];
        let mut buttons = eval_buttons(&cfg, &keys, 0, Seat::BikeDriver, false, false, false, false, false);
        let (mut lt, mut rt, mut ly) = (0.0, 0.0, 0.0);
        apply_driving_overrides(&cfg, &keys, 0, Seat::BikeDriver, false, false, false, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!((lt, rt, ly), (0.0, 1.0, 1.0));
        assert_eq!(buttons & A, 0, "Shift lean should suppress on-foot A binding on bikes");

        // Four-wheel cars/trucks (`Seat::Driver`) leave Shift/Ctrl free and keep ly=0.0.
        let classic = build_bindings(&preset_entries(Profile::Classic));
        let car_keys = [ks(b'W'), ks(0x11)];
        let mut car_buttons = eval_buttons(&classic, &car_keys, 0, Seat::Driver, false, false, false, false, false);
        let (mut clt, mut crt, mut cly) = (0.0, 0.0, 0.0);
        apply_driving_overrides(&classic, &car_keys, 0, Seat::Driver, false, false, false, false, &mut car_buttons, &mut clt, &mut crt, &mut cly);
        assert_eq!((clt, crt, cly), (0.0, 1.0, 0.0));
        assert_ne!(car_buttons & B, 0, "Ctrl must emit B (phone Exit) inside four-wheel cars");
    }

    #[test]
    fn driving_handbrake_sends_a_normally_and_yields_to_x_in_cinematic_mode() {
        let mut cfg = default_bindings();
        cfg.buttons.push((b'G', X));
        let space = [ks(0x20)];
        // On foot: Space remains X.
        assert_eq!(eval_buttons(&cfg, &space, 0, Seat::None, false, false, false, false, false), X);
        // Normal driving: Space becomes A (Handbrake) and suppresses X.
        assert_eq!(eval_buttons(&cfg, &space, 0, Seat::Driver, false, false, false, false, false), A);
        assert_eq!(eval_buttons(&cfg, &space, 0, Seat::BikeDriver, false, false, false, false, false), A);
        // Boat driving: Space stays X (boat-to-boat jump) instead of car handbrake (#1954).
        assert_eq!(eval_buttons(&cfg, &space, 0, Seat::BoatDriver, false, false, false, false, false), X);
        assert_eq!(driving_seat(true, Seat::BoatDriver), Seat::BoatDriver);
        assert_eq!(driving_seat(true, Seat::BikeDriver), Seat::BikeDriver);
        assert_eq!(driving_seat(false, Seat::Driver), Seat::None);
        // Normal driving with secondary X key held simultaneously: keeps both A and X.
        let space_and_g = [ks(0x20), ks(b'G')];
        assert_eq!(eval_buttons(&cfg, &space_and_g, 0, Seat::Driver, false, false, false, false, false), A | X);
        // Cinematic camera in vehicle: Space yields back to X (Enable Auto Drive).
        assert_eq!(eval_buttons(&cfg, &space, 0, Seat::Driver, true, false, false, false, false), X);
        // Mouse4 bound to handbrake: stays LB on foot, pulls pure handbrake (A) while driving.
        let mut mb_cfg = default_bindings();
        mb_cfg.handbrake_vks = vec![0x05];
        assert_eq!(eval_buttons(&mb_cfg, &[], MB_X1, Seat::None, false, false, false, false, false), LEFT_SHOULDER);
        assert_eq!(eval_buttons(&mb_cfg, &[], MB_X1, Seat::Driver, false, false, false, false, false), A);
    }

    #[test]
    fn auto_center_mode_parses_all_aliases_and_normalizes_right_stick() {
        assert_eq!(AutoCenterMode::parse("auto"), Some(AutoCenterMode::Auto));
        assert_eq!(AutoCenterMode::parse("pc"), Some(AutoCenterMode::Auto));
        assert_eq!(AutoCenterMode::parse("0"), Some(AutoCenterMode::Off));
        assert_eq!(AutoCenterMode::parse("off"), Some(AutoCenterMode::Off));
        assert_eq!(AutoCenterMode::parse("1"), Some(AutoCenterMode::On));
        assert_eq!(AutoCenterMode::parse("true"), Some(AutoCenterMode::On));
        assert_eq!(AutoCenterMode::parse("invalid"), None);

        assert_eq!(normalize_unit_circle(1.0, 0.0), (1.0, 0.0));
        let (dx, dy) = normalize_unit_circle(1.0, 1.0);
        assert!((dx.hypot(dy) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn modern_default_binds_no_flight_or_drag_keys() {
        let b = build_bindings(&HashMap::new());
        assert!(!b.flight.any());
        assert!(b.left_drag_vks.is_empty() && b.right_drag_vks.is_empty());
        // An explicitly selected Modern PC profile can omit its bindings.
        assert_eq!(infer_profile(&parse_ini_text("profile = modern\n")), Profile::Modern);
        let mut modern = HashMap::new();
        modern.insert("profile".to_owned(), "modern".to_owned());
        assert_eq!(with_preset_additions(&modern, Profile::Modern), modern);
    }

    #[test]
    fn classic_preset_flies_with_letter_keys_and_the_numpad() {
        let b = build_bindings(&preset_entries(Profile::Classic));
        let f = &b.flight;
        assert_eq!(f.throttle_up, vec![b'W', 0x6B]);
        assert_eq!(f.throttle_down, vec![b'S', 0x6D]);
        assert_eq!(f.yaw_left, vec![b'A', 0x67]);
        assert_eq!(f.yaw_right, vec![b'D', 0x69]);
        assert_eq!(f.pitch_down, vec![0x68, b'I']);
        assert_eq!(f.pitch_up, vec![0x65, b'K']);
        assert_eq!(f.roll_left, vec![0x64, b'J']);
        assert_eq!(f.roll_right, vec![0x66, b'L']);
        assert_eq!(f.fire, vec![0x20, 0x60]);
        assert_eq!(f.gear, vec![b'G']);
        // No key does two flight actions.
        let all: Vec<u8> = f.all().collect();
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(all.len(), unique.len(), "a key is bound to two flight actions: {all:?}");
        assert_eq!(b.left_drag_vks, vec![0x05]);
        assert_eq!(b.right_drag_vks, vec![b'R', 0x06]);
        for k in PRESET_ADDITIONS {
            assert!(CLASSIC_PRESET.iter().any(|&(n, _)| n == *k), "{k} is not in the preset");
            assert!(CONTROLS.iter().any(|m| m.key == *k && m.default_text == "none"), "{k}: unbound by default");
        }
    }

    #[test]
    fn a_classic_file_from_before_the_flight_keys_stays_classic_and_takes_them() {
        // The user's file: profile = classic with the layout as it shipped.
        let mut old = preset_entries(Profile::Classic);
        for k in PRESET_ADDITIONS {
            old.remove(*k);
        }
        old.insert("profile".to_owned(), "classic".to_owned());
        assert_eq!(infer_profile(&old), Profile::Classic);
        let filled = with_preset_additions(&old, Profile::Classic);
        assert_eq!(filled.get("flight_pitch_down").map(String::as_str), Some("NUM8, I"));
        assert_eq!(filled.get("left_stick_drag").map(String::as_str), Some("MOUSE4"));
        // Without the profile line, the old exact layout is Classic PC too.
        old.remove("profile");
        assert_eq!(infer_profile(&old), Profile::Classic);
        // An edited old binding is still Custom; additions are not forced on Custom.
        old.insert("jump".to_owned(), "J".to_owned());
        assert_eq!(infer_profile(&old), Profile::Custom);
        assert!(!build_bindings(&with_preset_additions(&old, Profile::Custom)).flight.any());
        // A flight key the user cleared is respected (not refilled): Custom.
        let mut cleared = preset_entries(Profile::Classic);
        cleared.insert("profile".to_owned(), "classic".to_owned());
        cleared.insert("flight_pitch_down".to_owned(), "none".to_owned());
        assert_eq!(infer_profile(&cleared), Profile::Custom);
    }

    #[test]
    fn stock_classic_flight_bindings_upgrade_and_custom_bindings_stay() {
        let mut stock = preset_entries(Profile::Classic);
        for &(key, value) in PREVIOUS_CLASSIC_FLIGHT {
            stock.insert(key.into(), value.into());
        }
        stock.insert("profile".into(), "classic".into());

        let load = |entries: &mut HashMap<String, String>| {
            let mut text = entries.iter().map(|(key, value)| format!("{key} = {value}\n")).collect();
            load_profile(&mut text, entries)
        };
        let mut custom = stock.clone();
        custom.insert("flight_pitch_up".into(), "T".into());
        assert_eq!(load(&mut custom), Profile::Custom);
        assert_eq!(build_bindings(&custom).flight.pitch_up, vec![b'T']);

        let mut compact = stock.clone();
        compact.remove("flight_pitch_up");
        compact.insert("flightpitchup".into(), "T".into());
        assert_eq!(load(&mut compact), Profile::Custom);
        assert_eq!(build_bindings(&compact).flight.pitch_up, vec![b'T']);

        let mut older = stock.clone();
        older.insert("right_stick_drag".into(), "MOUSE5".into());
        assert_eq!(load(&mut older), Profile::Classic);
        assert_eq!(build_bindings(&older), build_bindings(&preset_entries(Profile::Classic)));

        assert_eq!(load(&mut stock), Profile::Classic);
        assert_eq!(build_bindings(&stock), build_bindings(&preset_entries(Profile::Classic)));
    }

    #[test]
    fn switching_to_modern_removes_flight_and_drag_keys() {
        let mut text = "sensitivity = 2.0\nflight_pitch_down = NUM8\nleft_stick_drag = MOUSE4\nprofile = classic\n".to_owned();
        let mut entries = parse_ini_text(&text);
        apply_profile_to(&mut text, &mut entries, Profile::Modern);
        let parsed = parse_ini_text(&text);
        assert!(!parsed.contains_key("flight_pitch_down"));
        assert!(!parsed.contains_key("left_stick_drag"));
        assert_eq!(parsed.get("sensitivity").map(String::as_str), Some("2.0"));
        apply_profile_to(&mut text, &mut entries, Profile::Classic);
        let parsed = parse_ini_text(&text);
        assert_eq!(parsed.get("flight_roll_right").map(String::as_str), Some("NUM6, L"));
        assert_eq!(infer_profile(&parsed), Profile::Classic);
    }

    fn fly(b: &Bindings, keys: &[KeyState], mb: u32) -> (u32, f32, f32, f32, f32) {
        let mut buttons = eval_flight_buttons(b, keys, mb, true);
        let (mut lt, mut rt) = (0.0, 0.0);
        let mut lx = 0.0;
        let mut ly = 0.0;
        apply_flight_overrides(b, keys, mb, &mut buttons, &mut lt, &mut rt, &mut lx, &mut ly);
        (buttons, lt, rt, lx, ly)
    }

    #[test]
    fn pilot_seat_keys_map_to_console_pad_flight_controls() {
        let b = build_bindings(&preset_entries(Profile::Classic));
        // Pitch and roll stay independent of throttle.
        for vk in [0x68, b'I'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, 0.0, 1.0));
        }
        for vk in [0x65, b'K'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, 0.0, -1.0));
        }
        for vk in [0x64, b'J'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, -1.0, 0.0));
        }
        for vk in [0x66, b'L'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, 1.0, 0.0));
        }
        // Yaw sends the game's rudder buttons with the left stick centered.
        for vk in [b'A', 0x67] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (X, 0.0, 0.0, 0.0, 0.0));
        }
        for vk in [b'D', 0x69] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (B, 0.0, 0.0, 0.0, 0.0));
        }
        for vk in [b'W', 0x6B] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 1.0, 0.0, 0.0));
        }
        for vk in [b'S', 0x6D] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 1.0, 0.0, 0.0, 0.0));
        }
        // Takeoff: keep W held and pull up with either pitch key, no mouse buttons.
        for vk in [0x65, b'K'] {
            let held = [ks(b'W'), ks(vk)];
            assert_eq!(fly(&b, &held, 0), (0, 0.0, 1.0, 0.0, -1.0));
            assert_eq!(ijkl_right_stick(&held, true, &b.flight), (0.0, 0.0));
        }
        // Helicopter: climb and pitch forward together, without mouse input.
        assert_eq!(fly(&b, &[ks(b'W'), ks(b'I')], 0), (0, 0.0, 1.0, 0.0, 1.0));
        assert_eq!(fly(&b, &[ks(b'S'), ks(b'I')], 0), (0, 1.0, 0.0, 0.0, 1.0));
        // Space / Num0 fire (RB), it does not jump / handbrake (A).
        for vk in [0x20, 0x60] {
            assert_eq!(fly(&b, &[ks(vk)], 0).0, RIGHT_SHOULDER);
        }
        // G landing gear (L3), not walk.
        assert_eq!(fly(&b, &[ks(b'G')], 0).0, LEFT_STICK);
        // LMB / RMB keep RT / LT (the triggers mnk_pad sets are not cleared).
        let (mut buttons, mut lt, mut rt, mut lx, mut ly) = (0, 1.0, 1.0, 0.0, 0.0);
        apply_flight_overrides(&b, &[], MB_LEFT | MB_RIGHT, &mut buttons, &mut lt, &mut rt, &mut lx, &mut ly);
        assert_eq!((lt, rt), (1.0, 1.0));
        // Diagonals: nose up + roll right together.
        let (_, _, _, lx, ly) = fly(&b, &[ks(0x65), ks(0x66)], 0);
        assert_eq!((lx, ly), (1.0, -1.0));
        // The key and its numpad twin together do not double the stick.
        assert_eq!(fly(&b, &[ks(b'I'), ks(0x68)], 0).4, 1.0);
    }

    #[test]
    fn flight_keys_win_over_their_on_foot_button_and_free_move_keys_still_steer() {
        // Custom: Num8 also bound to D-pad Up, W left as a move key only.
        let b = build_bindings(&parse_ini_text(
            "dpad_up = NUM8\nflight_pitch_down = NUM8\nflight_yaw_left = Q\n",
        ));
        let (buttons, _, rt, _, ly) = fly(&b, &[ks(0x68)], 0);
        assert_eq!(buttons & UP, 0, "Num8 flies, it does not press D-pad Up");
        assert_eq!(ly, 1.0);
        assert_eq!(rt, 0.0);
        // Q is yaw (X), not cover (RB); W still pushes the left stick.
        assert_eq!(fly(&b, &[ks(b'Q')], 0).0, X);
        assert_eq!(fly(&b, &[ks(b'W')], 0).4, 1.0);
        // Off the pilot seat nothing changes: Num8 is D-pad Up, Q is cover.
        assert_eq!(eval_buttons(&b, &[ks(0x68)], 0, Seat::None, false, false, false, false, false), UP);
        assert_eq!(eval_buttons(&b, &[ks(b'Q')], 0, Seat::None, false, false, false, false, false), RIGHT_SHOULDER);
    }

    #[test]
    fn flight_keys_accept_the_compact_spelling_of_upstream_pr_794() {
        let b = build_bindings(&parse_ini_text("FlightPitchDown = Num8\nflightyawleft = Q\nFlightFire = Mouse4, Space\nflightgear = G\n"));
        assert_eq!(b.flight.pitch_down, vec![0x68]);
        assert_eq!(b.flight.yaw_left, vec![b'Q']);
        assert_eq!(parse_vk("NumAdd"), Some(0x6B));
        assert_eq!(vk_name(0x6D), "NumSubtract");
        assert_eq!(b.flight.fire, vec![0x05, 0x20]);
        assert_eq!(b.flight.gear, vec![b'G']);
        // Flying with a fire key: Space does not also jump, and Mouse4 is not LB.
        assert_eq!(fly(&b, &[ks(0x20)], 0).0, RIGHT_SHOULDER);
        assert_eq!(fly(&b, &[], MB_X1).0, RIGHT_SHOULDER);
    }

    #[test]
    fn puzzle_drag_holds_its_place_and_turns_round_the_rim() {
        let range = 400.0;
        // 200 counts right: half a stick, held while the mouse rests.
        let p = drag_step((0.0, 0.0), 200.0, 0.0, range, false);
        assert!((p.0 - 0.5).abs() < 1e-6 && p.1 == 0.0);
        assert_eq!(drag_step(p, 0.0, 0.0, range, false), p);
        // Mouse up (negative counts) is stick up; invert_y flips it.
        assert!(drag_step((0.0, 0.0), 0.0, -400.0, range, false).1 > 0.99);
        assert!(drag_step((0.0, 0.0), 0.0, -400.0, range, true).1 < -0.99);
        // Pushed past the rim it stays on the unit circle and turns with the mouse.
        let rim = drag_step((0.0, 0.0), 4000.0, 0.0, range, false);
        assert!((rim.0 - 1.0).abs() < 1e-6);
        let turned = drag_step(rim, 0.0, -400.0, range, false);
        assert!((turned.0.hypot(turned.1) - 1.0).abs() < 1e-5);
        assert!(turned.1 > 0.5, "moving up at the right rim turns it upward");
        // Output: tiny drags rest, others clear the dead zone keeping the angle.
        assert_eq!(drag_output((0.01, 0.0)), (0.0, 0.0));
        let o = drag_output((0.1, 0.1));
        assert!((o.0 - o.1).abs() < 1e-6 && o.0.hypot(o.1) > DRAG_DEAD_ZONE);
        let full = drag_output((1.0, 0.0));
        assert!((full.0 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn puzzle_drag_recenters_on_release_and_starts_from_the_center() {
        let mut slot = None;
        assert!(advance_drag(&mut slot, true, 400.0, 0.0, 400.0, false).is_some());
        let held = advance_drag(&mut slot, true, 0.0, 0.0, 400.0, false).unwrap();
        assert!((held.0 - 1.0).abs() < 1e-5 && held.1 == 0.0, "held where the mouse left it");
        assert_eq!(advance_drag(&mut slot, false, 50.0, 0.0, 400.0, false), None);
        assert_eq!(slot, None);
        let again = advance_drag(&mut slot, true, 0.0, 0.0, 400.0, false);
        assert_eq!(again, Some((0.0, 0.0)), "a new hold starts centered");
    }

    #[test]
    fn side_buttons_bound_to_a_drag_do_not_press_lb_rb_or_show_in_prompts() {
        let b = build_bindings(&preset_entries(Profile::Classic));
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, true, false, false, false), 0);
        assert_eq!(eval_buttons(&b, &[], MB_X2, Seat::None, false, true, false, false, false), 0);
        use larp_core::pad::PadControl as C;
        let bound = bound_keys_of(&b);
        assert!(!keys_of(&bound, C::LeftShoulder).contains(&0x05));
        assert!(!keys_of(&bound, C::RightShoulder).contains(&0x06));
        // Modern PC default: the side buttons are still LB / RB.
        let d = default_bindings();
        assert_eq!(eval_buttons(&d, &[], MB_X1, Seat::None, false, true, false, false, false), LEFT_SHOULDER);
        assert_eq!(eval_buttons(&d, &[], MB_X2, Seat::None, false, true, false, false, false), RIGHT_SHOULDER);
    }

    #[test]
    fn raw_input_retarget_and_capture_ownership_policies() {
        // Null HWND never triggers registration; initial non-null HWND does.
        assert!(!needs_raw_input_registration(0, 0, false));
        assert!(!needs_raw_input_registration(0, 0, true));
        assert!(!needs_raw_input_registration(0x1000, 0, true));
        assert!(needs_raw_input_registration(0, 0x1000, false));
        assert!(needs_raw_input_registration(0, 0x1000, true));

        // Same HWND never re-registers even with `force_retarget = true`.
        assert!(!needs_raw_input_registration(0x1000, 0x1000, false));
        assert!(!needs_raw_input_registration(0x1000, 0x1000, true));

        // Distinct HWND only retargets when `force_retarget = true`.
        assert!(!needs_raw_input_registration(0x1000, 0x2000, false));
        assert!(needs_raw_input_registration(0x1000, 0x2000, true));

        // Active capture ownership requires `captured == true`, non-null HWND, and exact match.
        assert!(!active_capture_matches(false, 0, 0));
        assert!(!active_capture_matches(false, 0x2000, 0x2000));
        assert!(!active_capture_matches(true, 0, 0));
        assert!(!active_capture_matches(true, 0, 0x1000));
        assert!(!active_capture_matches(true, 0x2000, 0));
        assert!(active_capture_matches(true, 0x2000, 0x2000));
        assert!(!active_capture_matches(true, 0x2000, 0x1000));

        // Window focus ownership rejects null HWNDs and falls back to RAW_INPUT_HWND when released for F10/map.
        assert!(!owns_window_focus(0, 0, 0));
        assert!(!owns_window_focus(0x2000, 0x2000, 0));
        assert!(owns_window_focus(0x2000, 0x1000, 0x2000));
        assert!(!owns_window_focus(0x2000, 0x1000, 0x1000));
        assert!(owns_window_focus(0, 0, 0x1000));
        assert!(owns_window_focus(0, 0x2000, 0x2000));
        assert!(!owns_window_focus(0, 0x2000, 0x1000));
    }

    #[cfg(windows)]
    struct MockOsGuard;

    #[cfg(windows)]
    impl MockOsGuard {
        fn install() -> Self {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(MockOsState {
                register_result: true,
                register_hook: None,
                raw_mouse_delta: None,
                ops: Vec::new(),
                thread_cursor_counts: HashMap::new(),
                foreground: 0,
                ensure_visible_cursor_calls: 0,
                last_cursor_hand: false,
            });
            Self
        }

        fn take_ensure_visible_cursor_calls() -> usize {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_mut()
                .map(|mock| std::mem::take(&mut mock.ensure_visible_cursor_calls))
                .unwrap_or(0)
        }

        fn last_cursor_hand() -> bool {
            let guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().is_some_and(|mock| mock.last_cursor_hand)
        }

        fn set_foreground(hwnd: usize) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.foreground = hwnd;
            }
        }

        fn set_register_result(ok: bool) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.register_result = ok;
            }
        }

        fn set_register_hook(hook: Option<RegisterHook>) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.register_hook = hook;
            }
        }

        fn set_raw_mouse_delta(delta: Option<(i32, i32)>) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.raw_mouse_delta = delta;
            }
        }

        fn take_ops() -> Vec<MockOsOp> {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_mut()
                .map(|mock| std::mem::take(&mut mock.ops))
                .unwrap_or_default()
        }

        fn thread_cursor_counts(tid: std::thread::ThreadId) -> (usize, usize) {
            let guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|mock| mock.thread_cursor_counts.get(&tid).copied())
                .unwrap_or((0, 0))
        }
    }

    #[cfg(windows)]
    impl Drop for MockOsGuard {
        fn drop(&mut self) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
    }

    #[cfg(windows)]
    struct CaptureStateReset {
        prev_presenter_handler: Option<larp_gpu::WindowMessageHandler>,
        install_presenter: bool,
        captured: bool,
        raw_input_hwnd: usize,
        capture_hwnd: usize,
        thread_hidden_by_hwnd: usize,
        mnk_live_enabled: bool,
        rebind_capturing: bool,
        rebind_mouse_held: u32,
        rebind_mouse_vk: u8,
        map_released: bool,
        focus_released: bool,
        menu_open: bool,
        menu_from_pad: bool,
        menu_hover_interactive: bool,
        menu_cursor_synced: bool,
        menu_mouse_moved: bool,
        menu_was_open: bool,
        menu_capture: u8,
        mouse_buttons: u32,
        right_stick_mouse_active: bool,
        was_wheel_open: bool,
        wheel_phone_back: bool,
        drag_range_bits: u32,
        minigame_stick: Option<(f32, f32)>,
        wheel_phone: WheelPhone,
        raw_motion: u64,
        wheel_accum: i32,
        toggle_prev: u64,
        toggle_latched: u64,
        last_toggle_seat: u8,
        native_runtime_active: bool,
        overlay_guard_installed: bool,
        native_pad_unlock: bool,
        native_manual_unlock: bool,
        tk_suspend_state: u8,
    }

    #[cfg(windows)]
    impl CaptureStateReset {
        fn save_and_reset(install_presenter: bool) -> Self {
            let _ = mnk_enabled();
            let prev_presenter_handler = if install_presenter {
                larp_gpu::on_presenter_message(Some(handle_window_message))
            } else {
                None
            };
            let saved = Self {
                prev_presenter_handler,
                install_presenter,
                captured: CAPTURED.load(Ordering::Relaxed),
                raw_input_hwnd: raw_input_hwnd(),
                capture_hwnd: CAPTURE_HWND.load(Ordering::Relaxed),
                thread_hidden_by_hwnd: thread_hidden_by_hwnd(),
                mnk_live_enabled: MNK_LIVE_ENABLED.load(Ordering::Relaxed),
                rebind_capturing: REBIND_CAPTURING.load(Ordering::Relaxed),
                rebind_mouse_held: REBIND_MOUSE_HELD.load(Ordering::Relaxed),
                rebind_mouse_vk: REBIND_MOUSE_VK.load(Ordering::Relaxed),
                map_released: MAP_RELEASED.load(Ordering::Relaxed),
                focus_released: FOCUS_RELEASED.load(Ordering::Relaxed),
                menu_open: crate::settings::is_open(),
                menu_from_pad: crate::settings::menu_from_pad(),
                menu_hover_interactive: crate::settings::menu_hover_interactive(),
                menu_cursor_synced: MENU_CURSOR_SYNCED.load(Ordering::Relaxed),
                menu_mouse_moved: MENU_MOUSE_MOVED.load(Ordering::Relaxed),
                menu_was_open: MENU_WAS_OPEN.load(Ordering::Relaxed),
                menu_capture: MENU_CAPTURE.load(Ordering::Relaxed),
                mouse_buttons: MOUSE_BUTTONS.load(Ordering::Relaxed),
                right_stick_mouse_active: RIGHT_STICK_MOUSE_ACTIVE.load(Ordering::Relaxed),
                was_wheel_open: WAS_WHEEL_OPEN.load(Ordering::Relaxed),
                wheel_phone_back: WHEEL_PHONE_BACK.load(Ordering::Relaxed),
                drag_range_bits: DRAG_RANGE_BITS.load(Ordering::Relaxed),
                minigame_stick: *MINIGAME_STICK.lock().unwrap_or_else(|e| e.into_inner()),
                wheel_phone: *WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner()),
                raw_motion: RAW_MOTION.load(Ordering::Relaxed),
                wheel_accum: WHEEL_ACCUM.load(Ordering::Relaxed),
                toggle_prev: TOGGLE_PREV.load(Ordering::Relaxed),
                toggle_latched: TOGGLE_LATCHED.load(Ordering::Relaxed),
                last_toggle_seat: LAST_TOGGLE_SEAT.load(Ordering::Relaxed),
                native_runtime_active: NATIVE_RUNTIME_ACTIVE.load(Ordering::Acquire),
                overlay_guard_installed: OVERLAY_GUARD_INSTALLED.load(Ordering::Acquire),
                native_pad_unlock: NATIVE_PAD_UNLOCK.load(Ordering::Relaxed),
                native_manual_unlock: NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed),
                tk_suspend_state: TK_SUSPEND_STATE.load(Ordering::Acquire),
            };
            NATIVE_RUNTIME_ACTIVE.store(false, Ordering::Release);
            OVERLAY_GUARD_INSTALLED.store(false, Ordering::Release);
            NATIVE_PAD_UNLOCK.store(false, Ordering::Relaxed);
            NATIVE_MANUAL_UNLOCK.store(false, Ordering::Relaxed);
            TK_SUSPEND_STATE.store(TkSuspend::Active as u8, Ordering::Release);
            MNK_LIVE_ENABLED.store(true, Ordering::Relaxed);
            REBIND_CAPTURING.store(false, Ordering::Relaxed);
            REBIND_MOUSE_HELD.store(0, Ordering::Relaxed);
            REBIND_MOUSE_VK.store(0, Ordering::Relaxed);
            MAP_RELEASED.store(false, Ordering::Relaxed);
            FOCUS_RELEASED.store(false, Ordering::Relaxed);
            PAD_RELEASED.store(false, Ordering::Relaxed);
            PAD_RELEASE_POS.store(0, Ordering::Relaxed);
            PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
            crate::settings::set_menu_open_for_test(false);
            crate::settings::set_menu_from_pad_for_test(false);
            crate::settings::set_menu_hover_interactive_for_test(false);
            MENU_CURSOR_SYNCED.store(false, Ordering::Relaxed);
            MENU_MOUSE_MOVED.store(false, Ordering::Relaxed);
            MENU_WAS_OPEN.store(false, Ordering::Relaxed);
            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
            CAPTURED.store(false, Ordering::Relaxed);
            *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            CAPTURE_HWND.store(0, Ordering::Relaxed);
            set_thread_hidden_by_hwnd_for_test(0);
            MOUSE_BUTTONS.store(0, Ordering::Relaxed);
            MOUSE_PRESSED.store(0, Ordering::Relaxed);
            RIGHT_STICK_MOUSE_ACTIVE.store(false, Ordering::Relaxed);
            WAS_WHEEL_OPEN.store(false, Ordering::Relaxed);
            WHEEL_PHONE_BACK.store(true, Ordering::Relaxed);
            DRAG_RANGE_BITS.store(0, Ordering::Relaxed);
            *MINIGAME_STICK.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner()) = WheelPhone::default();
            RAW_MOTION.store(0, Ordering::Relaxed);
            WHEEL_ACCUM.store(0, Ordering::Relaxed);
            WHEEL_GAP.store(false, Ordering::Relaxed);
            TOGGLE_PREV.store(0, Ordering::Relaxed);
            TOGGLE_LATCHED.store(0, Ordering::Relaxed);
            LAST_TOGGLE_SEAT.store(0, Ordering::Relaxed);
            saved
        }
    }

    #[cfg(windows)]
    impl Drop for CaptureStateReset {
        fn drop(&mut self) {
            if self.install_presenter {
                let _ = larp_gpu::on_presenter_message(self.prev_presenter_handler);
            }
            CAPTURED.store(self.captured, Ordering::Relaxed);
            *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner()) = self.raw_input_hwnd;
            CAPTURE_HWND.store(self.capture_hwnd, Ordering::Relaxed);
            set_thread_hidden_by_hwnd_for_test(self.thread_hidden_by_hwnd);
            MNK_LIVE_ENABLED.store(self.mnk_live_enabled, Ordering::Relaxed);
            REBIND_CAPTURING.store(self.rebind_capturing, Ordering::Relaxed);
            REBIND_MOUSE_HELD.store(self.rebind_mouse_held, Ordering::Relaxed);
            REBIND_MOUSE_VK.store(self.rebind_mouse_vk, Ordering::Relaxed);
            MAP_RELEASED.store(self.map_released, Ordering::Relaxed);
            FOCUS_RELEASED.store(self.focus_released, Ordering::Relaxed);
            PAD_RELEASED.store(false, Ordering::Relaxed);
            PAD_RELEASE_POS.store(0, Ordering::Relaxed);
            PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
            crate::settings::set_menu_open_for_test(self.menu_open);
            crate::settings::set_menu_from_pad_for_test(self.menu_from_pad);
            crate::settings::set_menu_hover_interactive_for_test(self.menu_hover_interactive);
            MENU_CURSOR_SYNCED.store(self.menu_cursor_synced, Ordering::Relaxed);
            MENU_MOUSE_MOVED.store(self.menu_mouse_moved, Ordering::Relaxed);
            MENU_WAS_OPEN.store(self.menu_was_open, Ordering::Relaxed);
            MENU_CAPTURE.store(self.menu_capture, Ordering::Relaxed);
            MOUSE_BUTTONS.store(self.mouse_buttons, Ordering::Relaxed);
            MOUSE_PRESSED.store(0, Ordering::Relaxed);
            RIGHT_STICK_MOUSE_ACTIVE.store(self.right_stick_mouse_active, Ordering::Relaxed);
            WAS_WHEEL_OPEN.store(self.was_wheel_open, Ordering::Relaxed);
            WHEEL_PHONE_BACK.store(self.wheel_phone_back, Ordering::Relaxed);
            DRAG_RANGE_BITS.store(self.drag_range_bits, Ordering::Relaxed);
            *MINIGAME_STICK.lock().unwrap_or_else(|e| e.into_inner()) = self.minigame_stick;
            *WHEEL_PHONE.lock().unwrap_or_else(|e| e.into_inner()) = self.wheel_phone;
            RAW_MOTION.store(self.raw_motion, Ordering::Relaxed);
            WHEEL_ACCUM.store(self.wheel_accum, Ordering::Relaxed);
            WHEEL_GAP.store(false, Ordering::Relaxed);
            TOGGLE_PREV.store(self.toggle_prev, Ordering::Relaxed);
            TOGGLE_LATCHED.store(self.toggle_latched, Ordering::Relaxed);
            LAST_TOGGLE_SEAT.store(self.last_toggle_seat, Ordering::Relaxed);
            NATIVE_RUNTIME_ACTIVE.store(self.native_runtime_active, Ordering::Release);
            OVERLAY_GUARD_INSTALLED.store(self.overlay_guard_installed, Ordering::Release);
            NATIVE_PAD_UNLOCK.store(self.native_pad_unlock, Ordering::Relaxed);
            NATIVE_MANUAL_UNLOCK.store(self.native_manual_unlock, Ordering::Relaxed);
            TK_SUSPEND_STATE.store(self.tk_suspend_state, Ordering::Release);
        }
    }

    #[test]
    fn controls_candidates_add_the_data_folder_last_and_each_place_once() {
        let bin = PathBuf::from("/larp/bin/controls.ini");
        let got = controls_candidates(
            vec![
                PathBuf::from("/larp/controls.ini"),
                bin.clone(),
                bin.clone(),
            ],
            std::path::Path::new("/data/7952987A/settings.ini"),
        );
        assert_eq!(
            got,
            vec![
                PathBuf::from("/larp/controls.ini"),
                bin,
                PathBuf::from("/data/7952987A/controls.ini"),
            ]
        );
    }

    #[test]
    fn controls_candidates_take_a_folder_once_whatever_its_case_or_slashes() {
        let got = controls_candidates(
            vec![
                PathBuf::from(r"C:\Games\Larp\controls.ini"),
                PathBuf::from(r"c:\games\larp\CONTROLS.INI"),
                PathBuf::from("c:/Games/Larp/controls.ini"),
            ],
            std::path::Path::new(r"C:\GAMES\LARP\settings.ini"),
        );
        // The first spelling met is the one kept.
        assert_eq!(got, vec![PathBuf::from(r"C:\Games\Larp\controls.ini")]);
    }

    #[test]
    fn first_controls_takes_the_first_readable_file_even_when_empty() {
        let root = std::env::temp_dir().join(format!("larp-controls-first-{}", std::process::id()));
        let (high, data) = (root.join("larp"), root.join("data").join("7952987A"));
        std::fs::create_dir_all(&high).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let missing = root.join("bin").join("controls.ini");
        std::fs::write(data.join("controls.ini"), "sensitivity=2.5\n").unwrap();

        // Only the title's data folder has one: it is loaded, its keys read.
        let order = [
            missing.clone(),
            high.join("controls.ini"),
            data.join("controls.ini"),
        ];
        let (found, tried) = first_controls(&order);
        let (path, text) = found.unwrap();
        assert_eq!(path, data.join("controls.ini"));
        assert_eq!(
            parse_ini_text(&text).get("sensitivity").map(String::as_str),
            Some("2.5")
        );
        assert_eq!(tried.len(), 3);

        // An empty file earlier in the order wins: loaded (no warning), no keys.
        std::fs::write(high.join("controls.ini"), "").unwrap();
        let (found, tried) = first_controls(&order);
        let (path, text) = found.unwrap();
        assert_eq!(path, high.join("controls.ini"));
        assert!(parse_ini_text(&text).is_empty());
        assert_eq!(tried.len(), 2);

        // None anywhere: nothing loaded, every place tried.
        let none = [missing.clone(), root.join("nowhere").join("controls.ini")];
        assert_eq!(
            first_controls(&none),
            (None, none.iter().map(|p| p.display().to_string()).collect())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn controls_candidates_skip_a_settings_file_with_no_folder() {
        let got = controls_candidates(
            vec![PathBuf::from("controls.ini")],
            std::path::Path::new("settings.ini"),
        );
        assert_eq!(got, vec![PathBuf::from("controls.ini")]);
    }

    #[cfg(windows)]
    #[test]
    fn syskeydown_f10_releases_mouse_capture_without_releasing_on_other_syskeys() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1001;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        assert!(set_capture(hwnd, true));

        // Non-F10 system key (VK_MENU / Alt) must leave capture intact.
        assert!(!handle_window_message(hwnd, wm::WM_SYSKEYDOWN, 0x12, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // Windows delivers F10 via WM_SYSKEYDOWN: releases capture and arms handoff.
        assert!(!handle_window_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);

        // Mouse motion before the 8 ms poll thread opens the menu must not re-capture early.
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());

        // Once the menu opens, the handoff promotes to MENU_CAP_OPEN while staying released.
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);

        // Closing the menu by any route restores mouse capture on the next mouse event.
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // If capture was already off before F10 (e.g. F6), opening/closing does not hijack it.
        assert!(!set_capture(hwnd, false));
        assert!(!handle_window_message(hwnd, wm::WM_KEYDOWN, 0x79, 0));
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());

        // Losing focus while the menu is open cancels pending re-capture.
        assert!(set_capture(hwnd, true));
        assert!(!handle_window_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
    }

    #[cfg(windows)]
    #[test]
    fn presenter_hwnd_captures_retargets_raw_input_and_handles_f10_focus_and_teardown() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(true);

        const TITLE_RAW: usize = 0x1001;
        const PRESENTER_RAW: usize = 0x2002;
        const NEXT_PRESENTER_RAW: usize = 0x3003;
        let title_hwnd = TITLE_RAW as windows_sys::Win32::Foundation::HWND;
        let presenter_hwnd = PRESENTER_RAW as windows_sys::Win32::Foundation::HWND;
        let next_presenter_hwnd = NEXT_PRESENTER_RAW as windows_sys::Win32::Foundation::HWND;

        // (a) Initial title HWND registration (plus failed registration does not latch).
        MockOsGuard::set_register_result(false);
        assert!(!handle_window_message(title_hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(raw_input_hwnd(), 0);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::RegisterRaw(TITLE_RAW)]);

        MockOsGuard::set_register_result(true);
        assert!(!handle_window_message(title_hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(raw_input_hwnd(), TITLE_RAW);
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::RegisterRaw(TITLE_RAW)]);

        // Passive mouse move on presenter does not steal Raw Input before focus/click.
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), TITLE_RAW);
        assert!(MockOsGuard::take_ops().is_empty());

        // (b) Clicking PRESENTER_HWND captures on PRESENTER_HWND and retargets Raw Input.
        assert!(larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        assert_eq!(raw_input_hwnd(), PRESENTER_RAW);
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![
                MockOsOp::RegisterRaw(PRESENTER_RAW),
                MockOsOp::ClipCenter(PRESENTER_RAW),
                MockOsOp::HideCursor,
            ]
        );

        // Subsequent click while captured on PRESENTER_HWND records MB_LEFT without re-capturing.
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert_ne!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONUP,
            0,
            0,
        ));
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert!(MockOsGuard::take_ops().is_empty());

        // (c) Background TITLE_HWND focus loss, deactivation, resize, or teardown must NOT
        // release PRESENTER_HWND's capture or wipe PRESENTER_HWND's Raw Input target.
        assert!(!handle_window_message(title_hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_window_message(title_hwnd, wm::WM_ACTIVATE, 0, 0));
        assert!(!handle_window_message(title_hwnd, wm::WM_SIZE, 0, 0));
        assert!(!handle_window_message(title_hwnd, wm::WM_DESTROY, 0, 0));
        assert!(!handle_window_message(title_hwnd, wm::WM_NCDESTROY, 0, 0));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        assert_eq!(raw_input_hwnd(), PRESENTER_RAW);
        assert!(MockOsGuard::take_ops().is_empty());

        // (d) VK_F10 (WM_SYSKEYDOWN) on PRESENTER_HWND releases and re-acquires after menu close.
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_SYSKEYDOWN,
            0x79,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(raw_input_hwnd(), PRESENTER_RAW);
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );

        crate::settings::set_menu_open_for_test(true);
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);

        // Background TITLE_HWND focus loss while F10 menu is open on PRESENTER_HWND must
        // preserve MENU_CAPTURE, and a stray TITLE_HWND mouse move after close cannot
        // steal recapture from PRESENTER_HWND.
        assert!(!handle_window_message(title_hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_window_message(title_hwnd, wm::WM_ACTIVATE, 0, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);

        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_window_message(title_hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        assert!(MockOsGuard::take_ops().is_empty());

        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::ClipCenter(PRESENTER_RAW), MockOsOp::HideCursor]
        );

        // (e) WM_KILLFOCUS on PRESENTER_HWND releases capture.
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_KILLFOCUS,
            0,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );

        // (f) WM_DESTROY / WM_NCDESTROY on PRESENTER_HWND releases capture AND clears
        // RAW_INPUT_HWND to 0 so a new presenter HWND re-registers cleanly.
        assert!(larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        let _ = MockOsGuard::take_ops();

        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_DESTROY,
            0,
            0,
        ));
        assert!(!larp_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_NCDESTROY,
            0,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(raw_input_hwnd(), 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );

        assert!(!larp_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), NEXT_PRESENTER_RAW);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(NEXT_PRESENTER_RAW)]
        );

        // WM_SETFOCUS retargets Raw Input, and clicking a new foreground window on the
        // same thread hands off cursor hide ownership without double-hiding.
        assert!(handle_window_message(title_hwnd, wm::WM_LBUTTONDOWN, 1, 0));
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), TITLE_RAW);
        assert_eq!(raw_input_hwnd(), TITLE_RAW);
        let _ = MockOsGuard::take_ops();

        assert!(!larp_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_SETFOCUS,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), NEXT_PRESENTER_RAW);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(NEXT_PRESENTER_RAW)]
        );

        assert!(larp_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), NEXT_PRESENTER_RAW);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::ClipCenter(NEXT_PRESENTER_RAW)]
        );

        // WM_DESTROY clears RAW_INPUT_HWND even when MNK is temporarily disabled.
        MNK_LIVE_ENABLED.store(false, Ordering::Relaxed);
        assert!(!larp_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_DESTROY,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn per_thread_cursor_balances_across_thread_transfer_release_and_same_thread_retarget() {
        use std::sync::mpsc::sync_channel;
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_A: usize = 0x1101;
        const HWND_B: usize = 0x2202;

        enum Step {
            Capture(usize),
            Message(usize, u32),
            Release(usize),
            Quit,
        }

        std::thread::scope(|scope| {
            let (cmd_a_tx, cmd_a_rx) = sync_channel::<Step>(0);
            let (ack_a_tx, ack_a_rx) = sync_channel::<usize>(0);
            let (cmd_b_tx, cmd_b_rx) = sync_channel::<Step>(0);
            let (ack_b_tx, ack_b_rx) = sync_channel::<usize>(0);

            let handle_a = scope.spawn(move || {
                while let Ok(step) = cmd_a_rx.recv() {
                    match step {
                        Step::Capture(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(handle_window_message(h, wm::WM_LBUTTONDOWN, 1, 0));
                        }
                        Step::Message(raw, msg) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            let _ = handle_window_message(h, msg, 0, 0);
                        }
                        Step::Release(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(!set_capture(h, false));
                        }
                        Step::Quit => break,
                    }
                    ack_a_tx.send(thread_hidden_by_hwnd()).unwrap();
                }
            });

            let handle_b = scope.spawn(move || {
                while let Ok(step) = cmd_b_rx.recv() {
                    match step {
                        Step::Capture(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(handle_window_message(h, wm::WM_LBUTTONDOWN, 1, 0));
                        }
                        Step::Message(raw, msg) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            let _ = handle_window_message(h, msg, 0, 0);
                        }
                        Step::Release(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(!set_capture(h, false));
                        }
                        Step::Quit => break,
                    }
                    ack_b_tx.send(thread_hidden_by_hwnd()).unwrap();
                }
            });

            let tid_a = handle_a.thread().id();
            let tid_b = handle_b.thread().id();

            // 1. Thread A acquires capture for hwnd_a (hides cursor once on A).
            cmd_a_tx.send(Step::Capture(HWND_A)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), HWND_A);
            assert!(owns_capture(HWND_A));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (1, 0));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (0, 0));
            let _ = MockOsGuard::take_ops();

            // 2. Thread B transfers capture to hwnd_b: hides cursor once on B and posts WM_NULL to hwnd_a.
            cmd_b_tx.send(Step::Capture(HWND_B)).unwrap();
            assert_eq!(ack_b_rx.recv().unwrap(), HWND_B);
            assert!(owns_capture(HWND_B));
            assert!(!owns_capture(HWND_A));
            assert_eq!(
                MockOsGuard::take_ops(),
                vec![
                    MockOsOp::RegisterRaw(HWND_B),
                    MockOsOp::ClipCenter(HWND_B),
                    MockOsOp::HideCursor,
                    MockOsOp::PostCursorSync(HWND_A),
                ]
            );
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (1, 0));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 0));

            // 3. Thread A processes WM_NULL and reconciles ShowCursor back to balanced (1 == 1).
            cmd_a_tx.send(Step::Message(HWND_A, wm::WM_NULL)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), 0);
            assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::ShowCursor]);
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (1, 1));
            assert!(owns_capture(HWND_B));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 0));

            // 4. Thread B releases capture on focus loss and balances ShowCursor back to (1 == 1).
            cmd_b_tx.send(Step::Message(HWND_B, wm::WM_KILLFOCUS)).unwrap();
            assert_eq!(ack_b_rx.recv().unwrap(), 0);
            assert!(!mouse_captured());
            assert_eq!(
                MockOsGuard::take_ops(),
                vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
            );
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 1));

            // 5. Cross-thread release: Thread A captures hwnd_a, Thread B releases hwnd_a,
            //    emitting PostCursorSync(HWND_A) without corrupting B's ShowCursor count.
            cmd_a_tx.send(Step::Capture(HWND_A)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), HWND_A);
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (2, 1));
            let _ = MockOsGuard::take_ops();

            cmd_b_tx.send(Step::Release(HWND_A)).unwrap();
            assert_eq!(ack_b_rx.recv().unwrap(), 0);
            assert!(!mouse_captured());
            assert_eq!(
                MockOsGuard::take_ops(),
                vec![MockOsOp::Unclip, MockOsOp::PostCursorSync(HWND_A)]
            );
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 1));

            cmd_a_tx.send(Step::Message(HWND_A, wm::WM_NULL)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), 0);
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (2, 2));

            cmd_a_tx.send(Step::Quit).unwrap();
            cmd_b_tx.send(Step::Quit).unwrap();
        });

        // 6. Same-thread transfer hwnd_a -> hwnd_b does NOT double-hide and does NOT unhide
        //    on stray messages for hwnd_a while hwnd_b holds capture.
        let tid_main = std::thread::current().id();
        let hwnd_a = HWND_A as windows_sys::Win32::Foundation::HWND;
        let hwnd_b = HWND_B as windows_sys::Win32::Foundation::HWND;
        let _ = MockOsGuard::take_ops();

        assert!(handle_window_message(hwnd_a, wm::WM_LBUTTONDOWN, 1, 0));
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 0));
        let _ = MockOsGuard::take_ops();

        assert!(handle_window_message(hwnd_b, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(owns_capture(HWND_B));
        assert!(!owns_capture(HWND_A));
        assert_eq!(thread_hidden_by_hwnd(), HWND_B);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 0));
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(HWND_B), MockOsOp::ClipCenter(HWND_B)]
        );

        // Stray messages on hwnd_a on the same thread must not unhide hwnd_b's cursor.
        assert!(!handle_window_message(hwnd_a, wm::WM_NULL, 0, 0));
        assert!(!handle_window_message(hwnd_a, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_window_message(hwnd_a, wm::WM_KILLFOCUS, 0, 0));
        assert!(owns_capture(HWND_B));
        assert_eq!(thread_hidden_by_hwnd(), HWND_B);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 0));
        assert!(MockOsGuard::take_ops().is_empty());

        assert!(!handle_window_message(hwnd_b, wm::WM_KILLFOCUS, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(thread_hidden_by_hwnd(), 0);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 1));
    }

    #[cfg(windows)]
    #[test]
    fn raw_input_hwnd_serializes_concurrent_registrations_and_teardowns() {
        use std::sync::Barrier;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let overlap_violations = Arc::new(AtomicUsize::new(0));
        let call_seq = Arc::new(AtomicUsize::new(0));
        let os_registered = Arc::new(AtomicUsize::new(0));

        {
            let in_flight = Arc::clone(&in_flight);
            let max_in_flight = Arc::clone(&max_in_flight);
            let overlap_violations = Arc::clone(&overlap_violations);
            let call_seq = Arc::clone(&call_seq);
            let os_registered = Arc::clone(&os_registered);
            MockOsGuard::set_register_hook(Some(Arc::new(move |hwnd| {
                let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max_in_flight.fetch_max(active, Ordering::SeqCst);
                if active != 1 {
                    overlap_violations.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::yield_now();
                let seq = call_seq.fetch_add(1, Ordering::SeqCst);
                let ok = (seq + hwnd) % 3 != 1;
                if ok {
                    os_registered.store(hwnd, Ordering::SeqCst);
                }
                in_flight.fetch_sub(1, Ordering::SeqCst);
                ok
            })));
        }

        // Null HWND never enters OS registration or mutates tracked state.
        assert!(!register_raw_mouse_for(0));
        assert!(!clear_raw_input_hwnd(0));
        assert_eq!(call_seq.load(Ordering::SeqCst), 0);

        const HWNDS: [usize; 4] = [0x4101, 0x4202, 0x4303, 0x4404];
        let barrier = Barrier::new(HWNDS.len());

        // Phase 1: concurrent register_raw_mouse_for + clear_raw_input_hwnd across 4 threads.
        std::thread::scope(|scope| {
            for (idx, &my_hwnd) in HWNDS.iter().enumerate() {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for step in 0..96usize {
                        let candidate = HWNDS[(idx + step) % HWNDS.len()];
                        if step % 3 == 2 {
                            let _ = clear_raw_input_hwnd(candidate);
                        } else {
                            let _ = register_raw_mouse_for(my_hwnd);
                        }
                    }
                });
            }
        });

        assert_eq!(overlap_violations.load(Ordering::SeqCst), 0);
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
        let tracked_after_mixed = raw_input_hwnd();
        assert!(
            tracked_after_mixed == 0
                || tracked_after_mixed == os_registered.load(Ordering::SeqCst)
        );

        // Phase 2: concurrent register_raw_mouse_for without clears must converge to the
        // exact last successful OS registration target.
        std::thread::scope(|scope| {
            for &my_hwnd in &HWNDS {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..64 {
                        let _ = register_raw_mouse_for(my_hwnd);
                    }
                });
            }
        });

        assert_eq!(overlap_violations.load(Ordering::SeqCst), 0);
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
        let final_os_target = os_registered.load(Ordering::SeqCst);
        assert_ne!(final_os_target, 0);
        assert_eq!(raw_input_hwnd(), final_os_target);

        // Phase 3: clearing a non-owning HWND preserves the tracked target; clearing the
        // active target resets it to 0.
        let non_owner = HWNDS
            .into_iter()
            .find(|&h| h != final_os_target)
            .unwrap();
        assert!(!clear_raw_input_hwnd(non_owner));
        assert_eq!(raw_input_hwnd(), final_os_target);
        assert!(clear_raw_input_hwnd(final_os_target));
        assert_eq!(raw_input_hwnd(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn failed_raw_input_retarget_preserves_prior_capture_and_wm_input_ignores_non_owner() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_A: usize = 0x5101;
        const HWND_B: usize = 0x5202;
        let hwnd_a = HWND_A as windows_sys::Win32::Foundation::HWND;
        let hwnd_b = HWND_B as windows_sys::Win32::Foundation::HWND;

        // hwnd_a acquires capture cleanly.
        assert!(handle_window_message(hwnd_a, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(mouse_captured());
        assert!(owns_capture(HWND_A));
        assert!(!owns_capture(HWND_B));
        assert_eq!(raw_input_hwnd(), HWND_A);
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        let _ = MockOsGuard::take_ops();

        // Simulate RegisterRawInputDevices failing when attempting to transfer to hwnd_b.
        MockOsGuard::set_register_result(false);
        assert!(!set_capture(std::ptr::null_mut(), true));
        assert!(!set_capture(hwnd_b, true));
        // WM_LBUTTONDOWN on hwnd_b must NOT swallow the click or latch MB_LEFT on failure.
        assert!(!handle_window_message(hwnd_b, wm::WM_LBUTTONDOWN, 1, 0));

        assert!(mouse_captured());
        assert!(owns_capture(HWND_A));
        assert!(!owns_capture(HWND_B));
        assert_eq!(capture_hwnd(), HWND_A);
        assert_eq!(raw_input_hwnd(), HWND_A);
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(HWND_B), MockOsOp::RegisterRaw(HWND_B)]
        );

        // WM_INPUT arriving on non-owner hwnd_b (or null HWND) is ignored while hwnd_a owns capture.
        MockOsGuard::set_raw_mouse_delta(Some((18, -11)));
        RAW_MOTION.store(0, Ordering::Relaxed);

        assert!(!handle_window_message(hwnd_b, wm::WM_INPUT, 0, 0xCAFE));
        assert!(!handle_window_message(
            std::ptr::null_mut(),
            wm::WM_INPUT,
            0,
            0xCAFE,
        ));
        assert_eq!(pending_motion(), (0, 0));

        // WM_INPUT arriving on owning hwnd_a accumulates relative motion normally.
        assert!(!handle_window_message(hwnd_a, wm::WM_INPUT, 0, 0xCAFE));
        assert_eq!(pending_motion(), (18, -11));

        // Also verify uncaptured click when RegisterRawInputDevices fails falls through unhandled.
        assert!(!set_capture(hwnd_a, false));
        let _ = MockOsGuard::take_ops();
        assert!(!handle_window_message(hwnd_b, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(!mouse_captured());
        assert_eq!(capture_hwnd(), 0);
        assert_eq!(thread_hidden_by_hwnd(), 0);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::RegisterRaw(HWND_B)]);
    }

    #[cfg(windows)]
    #[test]
    fn disabled_mnk_releases_capture_only_for_owning_hwnd() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_A: usize = 0x6101;
        const HWND_B: usize = 0x6202;
        let hwnd_a = HWND_A as windows_sys::Win32::Foundation::HWND;
        let hwnd_b = HWND_B as windows_sys::Win32::Foundation::HWND;

        assert!(handle_window_message(hwnd_a, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(owns_capture(HWND_A));
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        let _ = MockOsGuard::take_ops();

        // Disable KB+M live: messages on non-owning hwnd_b must NOT drop hwnd_a's capture.
        MNK_LIVE_ENABLED.store(false, Ordering::Relaxed);
        assert!(!mnk_enabled());

        assert!(!handle_window_message(hwnd_b, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_window_message(hwnd_b, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_window_message(hwnd_b, wm::WM_ACTIVATE, 0, 0));
        assert!(mouse_captured());
        assert!(owns_capture(HWND_A));
        assert_eq!(capture_hwnd(), HWND_A);
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        assert!(MockOsGuard::take_ops().is_empty());

        // A message on owning hwnd_a releases capture cleanly.
        assert!(!handle_window_message(hwnd_a, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert!(!owns_capture(HWND_A));
        assert_eq!(capture_hwnd(), 0);
        assert_eq!(thread_hidden_by_hwnd(), 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );
    }

    #[test]
    fn flight_claimed_mouse_trigger_and_ijkl_do_not_bleed_into_throttle_or_camera() {
        let map = parse_ini_text(
            "flight_throttle_up = W\n\
             flight_pitch_down = I\n\
             flight_pitch_up = K\n\
             flight_roll_left = A, J\n\
             flight_roll_right = D, L\n\
             flight_yaw_left = X\n\
             flight_fire = SPACE, MOUSE1\n",
        );
        let cfg = build_bindings(&map);

        // On foot: LMB still drives RT via the hard fallback, and shoot_key (X) drives RT.
        assert_eq!(trigger_for_seat(&[], MB_LEFT, &cfg.right_trigger_vks, MB_LEFT, 0x01, false, &cfg.flight), 1.0);
        assert_eq!(trigger_for_seat(&[ks(b'X')], 0, &cfg.right_trigger_vks, MB_LEFT, 0x01, false, &cfg.flight), 1.0);

        // Flying: LMB claimed by flight_fire and X claimed by flight_yaw_left do not bleed into RT,
        // while unclaimed RMB still drives LT.
        assert_eq!(trigger_for_seat(&[], MB_LEFT, &cfg.right_trigger_vks, MB_LEFT, 0x01, true, &cfg.flight), 0.0);
        assert_eq!(trigger_for_seat(&[ks(b'X')], 0, &cfg.right_trigger_vks, MB_LEFT, 0x01, true, &cfg.flight), 0.0);
        assert_eq!(trigger_for_seat(&[], MB_RIGHT, &cfg.left_trigger_vks, MB_RIGHT, 0x02, true, &cfg.flight), 1.0);

        // I/J/K/L drive the right-stick fallback on foot, but not while claimed by flight keys.
        assert_eq!(ijkl_right_stick(&[ks(b'I')], false, &cfg.flight), (0.0, 1.0));
        assert_eq!(ijkl_right_stick(&[ks(b'I')], true, &cfg.flight), (0.0, 0.0));
        assert_eq!(ijkl_right_stick(&[ks(b'J')], true, &cfg.flight), (0.0, 0.0));
        assert_eq!(ijkl_right_stick(&[ks(b'K')], true, &cfg.flight), (0.0, 0.0));
        assert_eq!(ijkl_right_stick(&[ks(b'L')], true, &cfg.flight), (0.0, 0.0));
    }

    #[test]
    fn radial_wheel_holds_sector_when_mouse_rests_and_never_snaps_to_center() {
        let mut slot = None;
        let range = radial_wheel_range(1.0);

        let (out, closed) = advance_radial_wheel(&mut slot, true, 0.0, 0.0, range);
        assert_eq!(out, Some((0.0, 0.0)));
        assert!(!closed);

        let (out, _) = advance_radial_wheel(&mut slot, true, 10.0, -5.0, range);
        assert_eq!(out, Some((0.0, 0.0)));

        let (out, _) = advance_radial_wheel(&mut slot, true, 120.0, -120.0, range);
        let (rx, ry) = out.expect("active wheel stick");
        assert!(rx > 0.5 && ry > 0.5, "expected NE sector, got ({rx}, {ry})");
        let len = rx.hypot(ry);
        assert!(len >= RADIAL_WHEEL_STICK_MIN && len <= 1.001, "len={len}");

        for _ in 0..50 {
            let (held, closed) = advance_radial_wheel(&mut slot, true, 0.0, 0.0, range);
            assert_eq!(held, Some((rx, ry)));
            assert!(!closed);
        }

        let (out, closed) = advance_radial_wheel(&mut slot, false, 0.0, 0.0, range);
        assert_eq!(out, None);
        assert!(closed);
        assert_eq!(slot, None);
        let (out, closed) = advance_radial_wheel(&mut slot, false, 0.0, 0.0, range);
        assert_eq!(out, None);
        assert!(!closed);
    }

    #[test]
    fn radial_wheel_circular_sweep_glides_through_all_four_quadrants() {
        let mut slot = None;
        let range = radial_wheel_range(1.0);

        let (out, _) = advance_radial_wheel(&mut slot, true, range, 0.0, range);
        let (rx, ry) = out.unwrap();
        assert!(rx > 0.95 && ry.abs() < 0.05, "East: ({rx}, {ry})");

        let (out, _) = advance_radial_wheel(&mut slot, true, -range, -range, range);
        let (rx, ry) = out.unwrap();
        assert!(rx.abs() < 0.05 && ry > 0.95, "North: ({rx}, {ry})");

        let (out, _) = advance_radial_wheel(&mut slot, true, -range, range, range);
        let (rx, ry) = out.unwrap();
        assert!(rx < -0.95 && ry.abs() < 0.05, "West: ({rx}, {ry})");

        let (out, _) = advance_radial_wheel(&mut slot, true, range, range, range);
        let (rx, ry) = out.unwrap();
        assert!(rx.abs() < 0.05 && ry < -0.95, "South: ({rx}, {ry})");
    }

    #[test]
    fn radial_wheel_range_scales_inversely_with_sensitivity_and_clamps() {
        assert!((radial_wheel_range(1.0) - RADIAL_WHEEL_BASE_COUNTS).abs() < 0.01);
        assert!(radial_wheel_range(2.0) < radial_wheel_range(1.0));
        assert!(radial_wheel_range(0.5) > radial_wheel_range(1.0));
        assert!(radial_wheel_range(100.0) >= 35.0);
        assert!(radial_wheel_range(0.01) <= 500.0);
    }

    #[test]
    fn radial_wheel_selector_yields_to_flight_mouse_and_rs_mouse_override() {
        assert!(radial_wheel_selector_active(true, true, false, false, false, false, false));
        assert!(!radial_wheel_selector_active(true, true, false, false, false, true, false));
        assert!(!radial_wheel_selector_active(true, true, false, false, false, false, true));
        assert!(!radial_wheel_selector_active(false, true, false, false, false, false, false));
        assert!(!radial_wheel_selector_active(true, false, false, false, false, false, false));
        assert!(!radial_wheel_selector_active(true, true, true, false, false, false, false));
    }

    #[test]
    fn radial_wheel_inactive_fast_path_skips_mutex_and_clears_once_on_close() {
        let _test_guard = MOUSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_radial_wheel();
        assert!(!RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));

        let clear_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
        {
            let _held = RADIAL_WHEEL.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(poll_radial_wheel(false, clear_gen, 12.0, -8.0), (None, false));
        }

        let (stick, closed) = poll_radial_wheel(true, clear_gen, 100.0, 0.0);
        assert!(stick.is_some());
        assert!(!closed);
        assert!(RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));

        assert_eq!(poll_radial_wheel(false, clear_gen, 0.0, 0.0), (None, true));
        assert!(!RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));

        {
            let _held = RADIAL_WHEEL.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(poll_radial_wheel(false, clear_gen, 0.0, 0.0), (None, false));
        }
    }

    #[test]
    fn radial_wheel_concurrent_clear_prevents_stale_poll_resurrection() {
        use std::sync::{Arc, Barrier};

        let _test_guard = MOUSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_radial_wheel();
        let stale_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);

        let paused_before_lock = Arc::new(Barrier::new(2));
        let cleared = Arc::new(Barrier::new(2));
        let paused_worker = Arc::clone(&paused_before_lock);
        let cleared_worker = Arc::clone(&cleared);

        let worker = std::thread::spawn(move || {
            poll_radial_wheel_with_hook(true, stale_gen, 120.0, 0.0, || {
                paused_worker.wait();
                cleared_worker.wait();
            })
        });

        paused_before_lock.wait();
        clear_radial_wheel();
        cleared.wait();

        let (stick, just_closed) = worker.join().expect("poller thread panicked");
        assert_eq!((stick, just_closed), (None, false));
        assert!(!RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));
        assert!(RADIAL_WHEEL.lock().unwrap_or_else(|e| e.into_inner()).is_none());

        let fresh_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
        let (stick, closed) = poll_radial_wheel(true, fresh_gen, 120.0, 0.0);
        assert!(stick.is_some());
        assert!(!closed);
        assert!(RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));
        clear_radial_wheel();
    }

    #[test]
    fn smooth_steering_ramps_releases_and_counter_steers() {
        assert_eq!(parse_smooth_steering_ms("0"), None);
        assert_eq!(parse_smooth_steering_ms("off"), None);
        assert_eq!(parse_smooth_steering_ms("1"), Some(DEFAULT_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("180"), Some(180.0));
        assert_eq!(parse_smooth_steering_ms("5"), Some(MIN_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("9999"), Some(MAX_STEERING_RAMP_MS));

        let mut s = SteerState::default();
        let first = step_smooth_steering(&mut s, 1.0, 1_000_000, 120.0);
        assert!(first > DRAG_DEAD_ZONE && first < 0.45);
        let mut prev = first;
        let mut t = 1_000_000;
        for _ in 0..35 {
            t += 16_000;
            let cur = step_smooth_steering(&mut s, 1.0, t, 120.0);
            assert!(cur >= prev && cur <= 1.0);
            prev = cur;
        }
        assert!(prev > 0.98);

        let mut cs = SteerState { raw: 0.85, last_us: 1_000_000 };
        let mut t2 = 1_000_000;
        let mut out = 1.0;
        for _ in 0..5 {
            t2 += 16_000;
            out = step_smooth_steering(&mut cs, -1.0, t2, 120.0);
        }
        assert!(out < 0.0);
    }

    #[test]
    fn each_wheel_notch_is_a_press_of_its_own_and_raw_packets_stay_coherent() {
        let _guard = MOUSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        discard_motion();
        WHEEL_ACCUM.store(3 * 120, Ordering::Relaxed);
        let polls: Vec<i32> = (0..7).map(|_| wheel_press()).collect();
        assert_eq!(polls, [120, 0, 120, 0, 120, 0, 0]);
        discard_motion();

        RAW_MOTION.store(0, Ordering::Relaxed);
        add_raw_motion(18, -11);
        add_raw_motion(-3, 5);
        assert_eq!(take_raw_motion(), (15, -6));
        assert_eq!(take_raw_motion(), (0, 0));

        assert!(clip_check_due(1_000_000, 0, false));
        assert!(!clip_check_due(1_000_000 + CLIP_CHECK_US - 1, 1_000_000, false));
        assert!(clip_check_due(1_000_000 + CLIP_CHECK_US, 1_000_000, false));
        assert_eq!(client_centre(0, 0, 2560, 1440), Some((1280, 720)));
        assert_eq!(client_centre(0, 0, 0, 0), None);
    }

    #[test]
    fn two_stick_drag_moves_newest_and_reset_control_restores_single_key() {
        let mut d = DragSticks::default();
        let (left, right) = advance_drags(&mut d, true, false, 400.0, 0.0, 400.0, false);
        assert!(left.is_some_and(|l| (l.0 - 1.0).abs() < 1e-5) && right.is_none());
        let (left, right) = advance_drags(&mut d, true, true, -400.0, 0.0, 400.0, false);
        assert!(left.is_some_and(|l| (l.0 - 1.0).abs() < 1e-5));
        assert!(right.is_some_and(|r| (r.0 + 1.0).abs() < 1e-5));

        let mut text = "sprint = Ctrl\njump = M\n".to_owned();
        let mut entries = parse_ini_text(&text);
        let meta = CONTROLS.iter().find(|m| m.key == "sprint").unwrap();
        default_binding(&mut text, &mut entries, meta);
        let classic = Profile::Classic.preset().iter().find(|p| p.0 == "sprint").map(|p| p.1);
        assert_eq!(parse_ini_text(&text).get("sprint").map(String::as_str), classic);
        assert_eq!(entries.get("jump").map(String::as_str), Some("M"));
    }

    #[test]
    fn native_hold_lmb_mouse_flight_steers_without_stray_throttle_and_respects_custom_binds() {
        let classic = build_bindings(&preset_entries(Profile::Classic));
        // Free mouse in pilot seat (LMB not held, flight_mouse toggle off): free camera look.
        assert_eq!(pilot_mouse_flight(true, true, false, false, 0, &classic), (false, false));
        // Holding LMB in pilot seat activates hold-to-steer pitch/roll AND suppresses stray RT throttle.
        assert_eq!(pilot_mouse_flight(true, true, false, false, MB_LEFT, &classic), (true, true));
        // With LMB suppressed, RT is 0 unless W (throttle_up) is held.
        assert_eq!(
            trigger_for_seat(&[], MB_LEFT & !MB_LEFT, &classic.right_trigger_vks, MB_LEFT, 0x01, true, &classic.flight),
            0.0
        );
        // Full-time F10 flight_mouse toggle still steers without holding LMB.
        assert_eq!(pilot_mouse_flight(true, true, false, true, 0, &classic), (true, false));
        // If user explicitly bound Mouse1 to flight_fire, LMB stays fire (not hijacked for mouse steer).
        let custom_fire = build_bindings(&parse_ini_text("flight_fire = MOUSE1, SPACE\n"));
        assert_eq!(pilot_mouse_flight(true, true, false, false, MB_LEFT, &custom_fire), (false, false));
        // Not flying or on world map: never steals mouse.
        assert_eq!(pilot_mouse_flight(false, true, false, false, MB_LEFT, &classic), (false, false));
        assert_eq!(pilot_mouse_flight(true, true, true, false, MB_LEFT, &classic), (false, false));
    }

    #[cfg(windows)]
    #[test]
    fn controller_takeover_seamlessly_recaptures_on_deliberate_mouse_move_and_cancels_on_blur() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_RAW: usize = 0x7101;
        let hwnd = HWND_RAW as windows_sys::Win32::Foundation::HWND;
        let pack_xy = |x: i16, y: i16| -> isize { ((y as u16 as usize) << 16 | (x as u16 as usize)) as isize };

        // Start in captured KB+M gameplay.
        assert!(handle_window_message(hwnd, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(mouse_captured());

        // Controller takes over: capture releases and arms PAD_RELEASED for seamless return.
        release_capture();
        assert!(!mouse_captured());
        assert!(PAD_RELEASED.load(Ordering::Relaxed));
        assert!(PAD_HIDES_CURSOR.load(Ordering::Relaxed));

        // First WM_MOUSEMOVE sets baseline; tiny 2 px desk bump must NOT recapture.
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, pack_xy(500, 400)));
        assert!(!mouse_captured());
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, pack_xy(501, 401)));
        assert!(!mouse_captured());

        // Deliberate mouse sweep (>= 12 px) once pad is idle automatically recaptures cleanly.
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, pack_xy(520, 405)));
        assert!(mouse_captured());
        assert!(!PAD_RELEASED.load(Ordering::Relaxed));

        // Alt-Tab / focus loss cancels PAD_RELEASED so hovering an unfocused window never steals focus.
        release_capture();
        assert!(PAD_RELEASED.load(Ordering::Relaxed));
        assert!(!handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!PAD_RELEASED.load(Ordering::Relaxed));
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, pack_xy(100, 100)));
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, pack_xy(300, 300)));
        assert!(!mouse_captured());
    }

    #[cfg(windows)]
    #[test]
    fn closed_map_menu_or_refocus_takes_the_mouse_back_without_a_mouse_move() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1003;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        let retaken_by_the_poll = || {
            let _ = MockOsGuard::take_ops();
            retake_after_release();
            assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
            assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
            assert!(mouse_captured());
            let _ = MockOsGuard::take_ops();
            retake_after_release();
            assert_eq!(MockOsGuard::take_ops(), vec![]);
        };

        // The map let the mouse go; it has closed since, without nudging the mouse.
        assert!(set_capture(hwnd, true));
        set_capture(hwnd, false);
        MAP_RELEASED.store(true, Ordering::Relaxed);
        retaken_by_the_poll();
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        // F10 menu opened and closed without an intervening mouse move.
        assert!(!handle_window_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        retake_after_release();
        assert!(!MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
        crate::settings::set_menu_open_for_test(false);
        retaken_by_the_poll();
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // Alt-tab away and back: not while another window is in front.
        assert!(!handle_window_message(hwnd, wm::WM_ACTIVATE, 0, 0));
        assert!(!handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!mouse_captured());
        MockOsGuard::set_foreground(0x2222);
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        // Nor for a map let-go left pending while another window is in front.
        MAP_RELEASED.store(true, Ordering::Relaxed);
        for _ in 0..3 {
            retake_after_release();
        }
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        MockOsGuard::set_foreground(TEST_RAW);
        retaken_by_the_poll();
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        // Let go with F6 (the player's choice): a later refocus leaves it let go.
        assert!(handle_window_message(hwnd, wm::WM_KEYDOWN, 0x75, 0));
        assert!(!mouse_captured());
        assert!(!handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
    }

    #[cfg(windows)]
    #[test]
    fn f10_open_and_close_without_window_message_still_retakes_capture() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1005;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));

        // Windows delivers F10 via WM_SYSKEYDOWN: releases capture and leaves MENU_CAP_F10_PENDING.
        assert!(!handle_window_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);

        // Before the 8 ms poll opens the menu, neither the poll nor a stray WM_NULL recaptures.
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());

        // Settings menu opens and closes with no intervening window messages.
        crate::settings::set_menu_open_for_test(true);
        retake_after_release();
        assert!(!MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        crate::settings::set_menu_open_for_test(false);

        // Next poll nudges with WM_NULL, which recaptures cleanly.
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
    }

    #[cfg(windows)]
    #[test]
    fn a_retake_nudge_in_flight_loses_to_focus_loss_f10_pad_takeover_and_mnk_off() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1004;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        let nudged_after_map_let_go = || {
            MAP_RELEASED.store(true, Ordering::Relaxed);
            let _ = MockOsGuard::take_ops();
            retake_after_release();
            assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        };
        assert!(set_capture(hwnd, true));
        set_capture(hwnd, false);

        // Focus moves to another window between the nudge and its arrival: no capture.
        nudged_after_map_let_go();
        MockOsGuard::set_foreground(0x2222);
        assert!(!handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        MockOsGuard::set_foreground(TEST_RAW);
        FOCUS_RELEASED.store(false, Ordering::Relaxed);

        // F10 opens between the nudge and its arrival: no capture, and the let-go
        // waits for the menu to close.
        nudged_after_map_let_go();
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        crate::settings::set_menu_open_for_test(false);
        MAP_RELEASED.store(false, Ordering::Relaxed);
        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);

        // Controller takes over between the nudge and its arrival: no capture, and
        // PAD_HIDES_CURSOR suppresses further nudges until mouse motion takes back over.
        nudged_after_map_let_go();
        release_capture();
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        PAD_HIDES_CURSOR.store(false, Ordering::Relaxed);
        PAD_RELEASED.store(false, Ordering::Relaxed);

        // Mouse & Keyboard turned off between the nudge and its arrival: no capture,
        // and the poll stops nudging while it stays off.
        nudged_after_map_let_go();
        MNK_LIVE_ENABLED.store(false, Ordering::Relaxed);
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
    }

    #[test]
    fn wheel_and_oem102_round_trip_and_claims_work() {
        for vk in [VK_WHEEL_UP, VK_WHEEL_DOWN, 0xE2] {
            let name = vk_name(vk);
            assert_eq!(parse_vk(&name), Some(vk), "round-trip failed for {name}");
        }
        assert_eq!(vk_short_label(VK_WHEEL_UP), "WHL↑");
        assert_eq!(vk_short_label(VK_WHEEL_DOWN), "WHL↓");
        assert_eq!(vk_short_label(0xE2), "\\|");

        let cfg = build_bindings(&parse_ini_text("weapon_wheel = WheelUp\n"));
        assert!(cfg.claims_vk(VK_WHEEL_UP));
        assert!(!cfg.claims_vk(VK_WHEEL_DOWN));
        assert_eq!(eval_buttons(&cfg, &[], MB_WHEEL_UP, Seat::None, false, false, false, false, false), LEFT_SHOULDER);
    }

    #[test]
    fn slot_pair_editing_and_scope_conflict_rules() {
        assert_eq!(parse_two_vks("W, Up, W"), [Some(b'W'), Some(0x26)]);
        assert_eq!(parse_two_vks("none"), [None, None]);

        let mut live = LiveStore {
            path: PathBuf::from("test_controls.ini"),
            raw_text: String::new(),
            entries: HashMap::new(),
            bindings: Arc::new(default_bindings()),
            sens: 1.0,
            invert_y: false,
            wheel_invert: false,
            vehicle_auto_center: AutoCenterMode::Auto,
            keyboard_driving: true,
            smooth_steering_ms: None,
            flight_mouse: false,
            lmb_melee: true,
            walk_scale: DEFAULT_WALK_SCALE,
            enabled: true,
            profile: Profile::Classic,
        };
        let jump = CONTROLS.iter().find(|m| m.key == "jump").unwrap();
        let sprint = CONTROLS.iter().find(|m| m.key == "sprint").unwrap();

        set_slot_in_store(&mut live, jump, BindSlot::Primary, Some(b'J'));
        set_slot_in_store(&mut live, jump, BindSlot::Secondary, Some(b'K'));
        assert_eq!(
            resolve_slot_pair_in_entries(&live.entries, &live.bindings.walk_vks, jump),
            [Some(b'J'), Some(b'K')]
        );
        // Clearing Primary promotes Secondary into Primary.
        set_slot_in_store(&mut live, jump, BindSlot::Primary, None);
        assert_eq!(
            resolve_slot_pair_in_entries(&live.entries, &live.bindings.walk_vks, jump),
            [Some(b'K'), None]
        );
        // Clearing remaining slot sets "none".
        set_slot_in_store(&mut live, jump, BindSlot::Primary, None);
        assert_eq!(
            resolve_slot_pair_in_entries(&live.entries, &live.bindings.walk_vks, jump),
            [None, None]
        );
        assert_eq!(live.entries.get("jump").map(String::as_str), Some("none"));

        // Conflicts stay within the same BindScope: Global conflicts with Global,
        // whereas Driving handbrake on Space does NOT conflict with Global sprint.
        set_slot_in_store(&mut live, sprint, BindSlot::Primary, Some(0x20));
        let global_hits = find_conflicts_in_entries(
            &live.entries,
            &live.bindings.walk_vks,
            "jump",
            BindScope::Global,
            0x20,
        );
        assert!(global_hits.contains(&("sprint", BindSlot::Primary)));
        let driving_hits = find_conflicts_in_entries(
            &live.entries,
            &live.bindings.walk_vks,
            "handbrake",
            BindScope::Driving,
            0x20,
        );
        assert!(driving_hits.is_empty());
    }

    #[test]
    fn driving_override_keys_free_movement_and_lean_defaults() {
        let cfg = build_bindings(&parse_ini_text(
            "veh_gas = Up\nveh_brake = Down\nveh_lean_fwd = K\nveh_lean_back = J\nsprint = Shift\n",
        ));
        // Custom lean override frees Shift to fire Sprint while driving!
        let keys = [ks(b'K'), ks(0xA0)];
        let mut buttons = eval_buttons(&cfg, &keys, 0, Seat::Driver, false, false, false, false, false);
        assert_ne!(buttons & A, 0, "Shift should act as A once veh_lean_fwd overrides it");
        let (mut lt, mut rt, mut ly) = (0.0, 0.0, 0.0);
        apply_driving_overrides(&cfg, &keys, 0, Seat::Driver, false, false, false, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!(ly, 1.0);

        // W/S no longer accelerate/brake once veh_gas/veh_brake are customized.
        let ws = [ks(b'W')];
        apply_driving_overrides(&cfg, &ws, 0, Seat::Driver, false, false, false, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!(rt, 0.0);
        let up = [ks(0x26)];
        apply_driving_overrides(&cfg, &up, 0, Seat::Driver, false, false, false, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!(rt, 1.0);
    }

    #[test]
    fn toggle_mask_and_analog_triggers_evaluate_and_reset_cleanly() {
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = build_bindings(&parse_ini_text("toggle_aim_key = 1\nanalog_lt = 40\nanalog_rt = 5\n"));
        assert_ne!(cfg.toggle_mask, 0);
        assert!((cfg.analog_lt - 0.4).abs() < 1e-4);
        assert!((cfg.analog_rt - 0.1).abs() < 1e-4, "analog_rt must clamp up to 10%");

        let mask = 1u64 << 0;
        let (active1, p1, l1) = step_toggle_mask(mask, mask, 0, 0);
        assert_eq!((active1, p1, l1), (mask, mask, mask));
        // Released after first press: stays latched active.
        let (active2, p2, l2) = step_toggle_mask(0, mask, p1, l1);
        assert_eq!((active2, p2, l2), (mask, 0, mask));
        // Second press unlatches (effective drops once released).
        let (_, p3, l3) = step_toggle_mask(mask, mask, p2, l2);
        assert_eq!((p3, l3), (mask, 0));

        TOGGLE_PREV.store(mask, Ordering::Relaxed);
        TOGGLE_LATCHED.store(mask, Ordering::Relaxed);
        LAST_TOGGLE_SEAT.store(2, Ordering::Relaxed);
        discard_motion();
        assert_eq!(TOGGLE_PREV.load(Ordering::Relaxed), 0);
        assert_eq!(TOGGLE_LATCHED.load(Ordering::Relaxed), 0);
        assert_eq!(LAST_TOGGLE_SEAT.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn find_truekeys_in_names_matches_dll_or_asi() {
        assert_eq!(find_truekeys_in_names(&["other.dll", "truekeys.ini"]), None);
        assert_eq!(
            find_truekeys_in_names(&["foo.dll", "TrueKeys.asi"]),
            Some("TrueKeys.asi".to_owned())
        );
        assert_eq!(
            find_truekeys_in_names(&["larp_truekeys.dll"]),
            Some("larp_truekeys.dll".to_owned())
        );
    }

    #[cfg(windows)]
    #[test]
    fn menu_open_pointer_and_rebind_routing_respects_c3() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1005;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);

        assert!(set_capture(hwnd, true));
        crate::settings::set_menu_open_for_test(true);
        // Opening menu drops capture and records MENU_CAP_OPEN without recapture on pointer input.
        assert!(handle_window_message(hwnd, wm::WM_LBUTTONDOWN, 1, 0x0064_0064));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        assert!(any_rebind_mouse_held());

        assert!(!handle_window_message(hwnd, wm::WM_LBUTTONUP, 0, 0x0064_0064));
        assert!(!any_rebind_mouse_held());

        // Rebind capture captures LMB and WheelUp without setting CAPTURED.
        set_capturing_rebind(true);
        assert!(handle_window_message(hwnd, wm::WM_LBUTTONDOWN, 1, 0x0190_0190));
        assert_eq!(take_rebind_mouse_vk(), Some(0x01));
        assert!(handle_window_message(hwnd, wm::WM_MOUSEWHEEL, 120usize << 16, 0x0100_0100));
        assert_eq!(take_rebind_mouse_vk(), Some(VK_WHEEL_UP));
        assert!(!mouse_captured());

        // Focus loss clears REBIND_MOUSE_HELD.
        assert!(!handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!any_rebind_mouse_held());

        // Works even when MnK toggle is off (gamepad active while user clicks F10).
        MNK_LIVE_ENABLED.store(false, Ordering::Relaxed);
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0x0050_0050));
        assert!(handle_window_message(hwnd, wm::WM_LBUTTONDOWN, 1, 0x0050_0050));
        assert!(!mouse_captured());
    }

    #[cfg(windows)]
    #[test]
    fn f10_os_cursor_visibility_and_c3_guard() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1005;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner()) = TEST_RAW;

        // 1. KB+M opens F10: WM_SETCURSOR (HTCLIENT) returns true and restores IDC_ARROW,
        //    even when mnk_enabled is false.
        crate::settings::set_menu_open_for_test(true);
        crate::settings::set_menu_from_pad_for_test(false);
        MNK_LIVE_ENABLED.store(false, Ordering::Relaxed);
        assert!(!handle_window_message(hwnd, wm::WM_SETCURSOR, TEST_RAW, wm::HTCAPTION as isize));
        assert!(handle_window_message(hwnd, wm::WM_SETCURSOR, TEST_RAW, wm::HTCLIENT as isize));
        assert_eq!(MockOsGuard::take_ensure_visible_cursor_calls(), 1);
        assert!(!MockOsGuard::last_cursor_hand());
        assert!(MENU_CURSOR_SYNCED.load(Ordering::Relaxed));

        // 2. Interactive hover switches to IDC_HAND.
        crate::settings::set_menu_hover_interactive_for_test(true);
        assert!(handle_window_message(hwnd, wm::WM_SETCURSOR, TEST_RAW, wm::HTCLIENT as isize));
        assert_eq!(MockOsGuard::take_ensure_visible_cursor_calls(), 1);
        assert!(MockOsGuard::last_cursor_hand());

        // 3. Pad-opened F10 respects C3 (no OS cursor shown until mouse actually moves).
        MNK_LIVE_ENABLED.store(true, Ordering::Relaxed);
        MENU_CURSOR_SYNCED.store(false, Ordering::Relaxed);
        MENU_MOUSE_MOVED.store(false, Ordering::Relaxed);
        crate::settings::set_menu_from_pad_for_test(true);
        crate::settings::set_menu_hover_interactive_for_test(false);
        assert!(handle_window_message(hwnd, wm::WM_SETCURSOR, TEST_RAW, wm::HTCLIENT as isize));
        assert_eq!(MockOsGuard::take_ensure_visible_cursor_calls(), 0);
        assert!(!MENU_CURSOR_SYNCED.load(Ordering::Relaxed));

        // Moving the mouse while F10 is open unlocks and restores cursor visibility.
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0x0040_0040));
        assert!(MENU_MOUSE_MOVED.load(Ordering::Relaxed));
        assert!(MENU_CURSOR_SYNCED.load(Ordering::Relaxed));
        assert_eq!(MockOsGuard::take_ensure_visible_cursor_calls(), 1);

        // 4. Opening F10 while MAP_RELEASED is true nudges one cursor sync if not yet synced.
        crate::settings::set_menu_from_pad_for_test(false);
        MENU_WAS_OPEN.store(false, Ordering::Relaxed);
        MENU_CURSOR_SYNCED.store(false, Ordering::Relaxed);
        MAP_RELEASED.store(true, Ordering::Relaxed);
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert!(MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
    }

    #[test]
    fn auto_minigame_and_positional_right_stick() {
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _reset = CaptureStateReset::save_and_reset(false);

        assert!(auto_minigame_stick_active(true, true, false, false, false, true, false, false, false, false));
        assert!(auto_minigame_stick_active(true, true, false, false, false, true, false, false, true, true));
        assert!(!auto_minigame_stick_active(false, true, false, false, false, true, false, false, false, false));
        assert!(!auto_minigame_stick_active(true, true, false, false, false, true, false, false, true, false));
        assert!(!auto_minigame_stick_active(true, true, false, false, true, true, false, false, false, true));
        assert!(!auto_minigame_stick_active(true, true, false, false, false, true, true, false, false, false));
        assert!(!auto_minigame_stick_active(true, true, false, false, false, true, false, true, false, false));

        // Dynamic drag range scales inversely with look sensitivity when unset.
        DRAG_RANGE_BITS.store(0, Ordering::Relaxed);
        assert!((drag_range_for(1.0) - 200.0).abs() < 1e-4);
        assert!((drag_range_for(2.0) - 100.0).abs() < 1e-4);
        assert!((drag_range_for(0.2) - 600.0).abs() < 1e-4);
        DRAG_RANGE_BITS.store(350.0f32.to_bits(), Ordering::Relaxed);
        assert!((drag_range_for(2.0) - 350.0).abs() < 1e-4);

        // Positional minigame stick holds direction without 40 ms velocity decay.
        let mut slot = None;
        let p = advance_minigame_stick(&mut slot, true, 120.0, 0.0, 200.0, false).unwrap();
        assert!(p.0 > 0.5 && p.1 == 0.0);
        let held = advance_minigame_stick(&mut slot, true, 0.0, 0.0, 200.0, false).unwrap();
        assert_eq!(held, p, "right stick direction must hold steady on zero mouse delta");
        // invert_y flips upward mouse delta cleanly.
        let mut inv_slot = None;
        let inv = advance_minigame_stick(&mut inv_slot, true, 0.0, -200.0, 200.0, true).unwrap();
        assert!(inv.1 < -0.9);
        assert_eq!(advance_minigame_stick(&mut slot, false, 0.0, 0.0, 200.0, false), None);

        // Hotwire / minigame inside vehicle keeps W/S on left_y without LT/RT or RB interference.
        let cfg = default_bindings();
        let keys = [ks(b'W')];
        let mut buttons = eval_buttons(&cfg, &keys, MB_LEFT, Seat::Driver, false, true, false, false, true);
        let (mut lt, mut rt, mut ly) = (0.0, 0.0, 1.0);
        apply_driving_overrides(&cfg, &keys, MB_LEFT, Seat::Driver, false, false, false, true, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!((lt, rt, ly), (0.0, 0.0, 1.0));
        assert_eq!(buttons & RIGHT_SHOULDER, 0);
    }

    #[test]
    fn wheel_phone_bike_lean_tab_q_headlights_and_dpad_guards() {
        // 1. WheelPhone state machine: opens on UP, survives foot->bike entry, yields for 30s
        //    and 2s B-back grace (extending on repeat B), clears on exit / wheel / script cam.
        let mut wp = WheelPhone::default();
        assert!(!wp.step(1_000, true, false, false, 0));
        assert!(wp.step(2_000, true, false, false, UP)); // open on foot
        assert!(wp.step(3_000, true, true, false, 0)); // mounted bike while open
        // 29 s idle still active if nav activity refreshes timer:
        assert!(wp.step(29_000_000, true, true, false, DOWN));
        assert!(wp.step(58_000_000, true, true, false, 0));
        // 30 s with no activity expires:
        assert!(!wp.step(59_000_000, true, true, false, 0));

        // B-back grace (2s, extendable on repeat B):
        assert!(wp.step(60_000_000, true, true, false, UP));
        assert!(wp.step(61_000_000, true, true, false, B)); // pressing B starts 2s grace
        assert!(wp.step(62_500_000, true, true, false, 0));
        assert!(wp.step(62_900_000, true, true, false, B)); // 2nd B extends grace
        assert!(wp.step(64_000_000, true, true, false, 0));
        assert!(!wp.step(65_000_000, true, true, false, 0)); // grace elapsed

        // Exiting vehicle clears phone immediately:
        assert!(wp.step(66_000_000, true, true, false, UP));
        assert!(!wp.step(67_000_000, true, false, false, 0));

        // 2. Seat::BikeDriver yields Ctrl lean to B when phone_open is true.
        let classic = build_bindings(&preset_entries(Profile::Classic));
        let ctrl = [ks(0x11)];
        let b_lean = eval_buttons(&classic, &ctrl, 0, Seat::BikeDriver, false, false, false, false, false);
        assert_eq!(b_lean & B, 0, "Bike lean suppresses Ctrl when phone closed");
        let b_phone = eval_buttons(&classic, &ctrl, 0, Seat::BikeDriver, false, false, false, true, false);
        assert_ne!(b_phone & B, 0, "Phone open yields Ctrl back to B on bike");
        let (mut buttons, mut lt, mut rt, mut ly) = (b_phone, 0.0, 0.0, 0.0);
        apply_driving_overrides(&classic, &[ks(0x10)], 0, Seat::BikeDriver, false, false, true, false, &mut buttons, &mut lt, &mut rt, &mut ly);
        assert_eq!(ly, 0.0);

        // 3. Tab + Q in vehicle switches wheel panel (LB + RB), while Q alone is radio (LEFT).
        let tab_q = [ks(0x09), ks(b'Q')];
        assert_eq!(eval_buttons(&classic, &tab_q, 0, Seat::Driver, false, false, false, false, false), LEFT_SHOULDER | RIGHT_SHOULDER);
        assert_eq!(eval_buttons(&classic, &[ks(b'Q')], 0, Seat::Driver, false, false, false, false, false), LEFT);

        // 4. PadLayout switching / headlights resolution.
        let modern_h = build_bindings(&parse_ini_text("profile = modern\njump = C\nsprint = D\nheadlights = H\n"));
        let classic_h = build_bindings(&parse_ini_text("profile = classic\njump = C\nsprint = D\ncrouch = V\nreload = G\nheadlights = H\n"));
        assert_eq!(eval_buttons(&modern_h, &[ks(b'H')], 0, Seat::Driver, false, false, false, false, false), X);
        assert_eq!(eval_buttons(&classic_h, &[ks(b'H')], 0, Seat::Driver, false, false, false, false, false), B);
        let mut custom_text = "profile = modern\njump = C\nsprint = D\nheadlights = H\n".to_owned();
        let mut custom_entries = parse_ini_text(&custom_text);
        apply_profile_to(&mut custom_text, &mut custom_entries, Profile::Custom);
        assert_eq!(custom_entries.get("pad_layout").map(String::as_str), Some("classic"));
        assert_eq!(build_bindings(&custom_entries).pad_layout, PadLayout::Classic);

        // 5. Hardcoded 1..4 D-pad keys yield when user binds them.
        let rebound_num = build_bindings(&parse_ini_text("jump = 1\n"));
        assert_eq!(eval_buttons(&rebound_num, &[ks(b'1')], 0, Seat::None, false, false, false, false, false), X);
        assert_eq!(eval_buttons(&rebound_num, &[ks(b'2')], 0, Seat::None, false, false, false, false, false), DOWN);

        // 6. veh_gas = Mouse1 does not also press RB in driving.
        let mut lmb_gas = default_bindings();
        lmb_gas.veh_gas_vks = vec![0x01];
        let (mut gbtn, mut glt, mut grt, mut gly) = (0, 0.0, 0.0, 0.0);
        apply_driving_overrides(&lmb_gas, &[], MB_LEFT, Seat::Driver, false, false, false, false, &mut gbtn, &mut glt, &mut grt, &mut gly);
        assert_eq!(grt, 1.0);
        assert_eq!(gbtn & RIGHT_SHOULDER, 0);

        // 7. vk_overridden_while_driving allows Global toggles in cars for non-overridden keys
        //    (e.g. Ctrl in Seat::Driver) while skipping overridden handbrake Space.
        assert!(!vk_overridden_while_driving(&classic, Seat::Driver, false, 0x11));
        assert!(vk_overridden_while_driving(&classic, Seat::Driver, false, 0x20));
        assert!(vk_overridden_while_driving(&classic, Seat::BikeDriver, false, 0x11));
    }

    #[test]
    fn desired_tk_suspend_prioritizes_overlay_over_trainer_unlock() {
        assert_eq!(desired_tk_suspend(false, true, true, true, true), TkSuspend::Active);
        assert_eq!(desired_tk_suspend(true, false, false, false, false), TkSuspend::Active);
        assert_eq!(desired_tk_suspend(true, false, false, true, false), TkSuspend::MenuLoop);
        assert_eq!(desired_tk_suspend(true, false, false, false, true), TkSuspend::MenuLoop);
        assert_eq!(desired_tk_suspend(true, true, false, false, false), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, false, true, false, false), TkSuspend::Full);
        assert_eq!(desired_tk_suspend(true, true, false, true, true), TkSuspend::Full);
    }

    #[cfg(windows)]
    #[test]
    fn native_controls_f10_f6_and_controller_unlock_suspend_external_lock() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x7301;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner()) = TEST_RAW;
        MockOsGuard::set_foreground(TEST_RAW);
        set_native_controls_active(true);

        // 1. Controller input releases native lock even when `CAPTURED == false`.
        release_capture();
        assert!(NATIVE_PAD_UNLOCK.load(Ordering::Relaxed));
        assert!(PAD_HIDES_CURSOR.load(Ordering::Relaxed));
        assert!(MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));

        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert_eq!(
            TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)),
            TkSuspend::MenuLoop
        );

        // Moving the mouse while playing on controller reveals the cursor for trainers
        // without stealing capture back or clearing NATIVE_PAD_UNLOCK.
        let _ = MockOsGuard::take_ensure_visible_cursor_calls();
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0x0010_0010));
        assert!(!handle_window_message(hwnd, wm::WM_MOUSEMOVE, 0, 0x0040_0040));
        assert!(!PAD_HIDES_CURSOR.load(Ordering::Relaxed));
        assert!(NATIVE_PAD_UNLOCK.load(Ordering::Relaxed));
        assert!(!CAPTURED.load(Ordering::Relaxed));
        assert_eq!(MockOsGuard::take_ensure_visible_cursor_calls(), 1);
        assert!(!handle_window_message(hwnd, wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!CAPTURED.load(Ordering::Relaxed));

        // 2. Pressing F6 clears the unlock back to Active, then pressing F6 again sets manual unlock.
        assert!(handle_window_message(hwnd, wm::WM_KEYDOWN, 0x75, 0));
        assert!(!NATIVE_PAD_UNLOCK.load(Ordering::Relaxed));
        assert!(!NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed));
        assert_eq!(
            TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)),
            TkSuspend::Active
        );

        let _ = MockOsGuard::take_ops();
        let _ = MockOsGuard::take_ensure_visible_cursor_calls();
        assert!(handle_window_message(hwnd, wm::WM_KEYDOWN, 0x75, 0));
        assert!(NATIVE_MANUAL_UNLOCK.load(Ordering::Relaxed));
        assert_eq!(
            TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)),
            TkSuspend::MenuLoop
        );
        assert!(MockOsGuard::take_ops().contains(&MockOsOp::Unclip));
        assert_eq!(MockOsGuard::take_ensure_visible_cursor_calls(), 1);

        // Toggle F6 off before checking F10 open/close sync.
        assert!(handle_window_message(hwnd, wm::WM_KEYDOWN, 0x75, 0));
        assert_eq!(
            TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)),
            TkSuspend::Active
        );

        // 3. Opening and closing F10 with CAPTURED == false nudges WM_NULL and transitions Full <-> Active.
        crate::settings::set_menu_open_for_test(true);
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert!(MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert_eq!(
            TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)),
            TkSuspend::Full
        );
        assert!(MENU_CURSOR_SYNCED.load(Ordering::Relaxed));

        // Second poll while F10 stays open does not spam redundant WM_NULL nudges.
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert!(!MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));

        crate::settings::set_menu_open_for_test(false);
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert!(MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
        assert!(!handle_window_message(hwnd, wm::WM_NULL, 0, 0));
        assert_eq!(
            TkSuspend::from_u8(TK_SUSPEND_STATE.load(Ordering::Acquire)),
            TkSuspend::Active
        );

        // 4. Synthetic WM_KILLFOCUS while IN_SYNTHETIC_TK_MSG is set is swallowed cleanly without clearing capture.
        CAPTURED.store(true, Ordering::Relaxed);
        CAPTURE_HWND.store(TEST_RAW, Ordering::Relaxed);
        PAD_RELEASED.store(true, Ordering::Relaxed);
        let swallowed = IN_SYNTHETIC_TK_MSG.with(|cell| {
            let prev = cell.get();
            cell.set(true);
            let handled = handle_window_message(hwnd, wm::WM_KILLFOCUS, 0, 0);
            cell.set(prev);
            handled
        });
        assert!(swallowed);
        assert!(CAPTURED.load(Ordering::Relaxed));
        assert!(PAD_RELEASED.load(Ordering::Relaxed));
    }
}

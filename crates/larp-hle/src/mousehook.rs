//! Direct 1:1 mouse camera (`LARP_MOUSE_CAMERA=direct`, default on when MnK is
//! active), for build 1.0.2.1 (RVAs from the preferred base `0x140000000`). Set
//! `LARP_MOUSE_CAMERA=stick` (or `0`/`off`) to restore emulated right-stick
//! camera control (`gameinput::mouse`).
//!
//! Ported from Darner (`crates/darner-hle/src/mousehook.rs`, GPL-3.0,
//! TrustNo1, git.gtahub.st/trustno1/Darner): the look hook and the radial
//! wheel check.
//!
//! Hooks `look_pull` (`0x140e4e3d0`), the one consumer that fills the
//! `LookInputBlock` `(dHeading, dPitch)` radian deltas for both of the
//! title's look cameras. When it returns, the raw mouse motion since the last
//! call, times the sensitivity and the title's own zoom scale (`[block +
//! 0x30]`, `[block + 0x34]`), is added to the deltas `[block + 0x00]`
//! (heading) and `[block + 0x04]` (pitch): no stick, no dead zone, no
//! smoothing, no acceleration. While the weapon / radio wheel is open, or
//! the title has not asked for the camera lately (menus, the map), the mouse
//! goes to the right stick as before. Nothing is hooked unless the hook's
//! prologue matches that build's bytes.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;

const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c; // joaat("hud_quick_select"): weapon / equipment / radio wheel
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2; // joaat("pause_menu")
const HUD_SHOP_MENU: u32 = 0x4ce0_2008; // joaat("shop_menu")

/// Radians per mouse count at `sensitivity = 1.0` (Darner's default).
const DEFAULT_CAMERA_SENS: f32 = 0.0015;
/// The camera counts as live while the title asked for it this recently.
const LIVE_US: u64 = 100_000;
/// A second look camera that asks within this time gets the same motion.
const BLEND_US: u64 = 1_500;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

/// The mapped title image once its build-1.0.2.1 prologue matched (0: not matched).
/// Populated whenever MnK is enabled so HUD/wheel queries work under both
/// `LARP_MOUSE_CAMERA=direct` and `LARP_MOUSE_CAMERA=stick` (#3890).
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The image, once the look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Cached radial-wheel flag refreshed on the 8 ms poll so `look_returned` avoids
/// walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// `(block, when, dx, dy)` of the last hand-out, for the second camera.
static BLEND_LATCH: Mutex<(usize, u64, f32, f32)> = Mutex::new((0, 0, 0.0, 0.0));
/// The thread that last dispatched the captured window's raw input ([`thread_key`]; 0: none yet):
/// only its message pump dates the motion.
static INPUT_THREAD: AtomicUsize = AtomicUsize::new(0);

/// A value of this thread's own, not 0.
fn thread_key() -> usize {
    thread_local! {
        static KEY: u8 = const { 0 };
    }
    KEY.with(|key| std::ptr::from_ref(key) as usize)
}

/// The thread that dispatches the captured window's raw input found its message queue empty
/// (`PeekMessageA` returned nothing): the motion its messages brought since the pump before is
/// dated by this moment. The motion and its date change together, under the lock the camera's
/// ask takes, so an ask never sees one without the other.
pub fn pump_done() {
    if BASE.load(Ordering::Relaxed) != 0
        && (INPUT_THREAD.load(Ordering::Relaxed) == thread_key()
            || crate::modules::gameinput::raw_mouse_active())
        && even_on()
    {
        EVEN.lock().unwrap_or_else(|e| e.into_inner()).pump(now_us());
    }
}
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no" | "stick" | "emulated"),
    }
}

/// Direct 1:1 mouse camera is installed unless locked to pad mode or opted out via
/// `LARP_MOUSE_CAMERA=stick|0|off|false|emulated`; live F10 MnK toggles gate it dynamically.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    mouse::controls_mode() != mouse::ControlsMode::Pad
        && parse_direct_camera(std::env::var("LARP_MOUSE_CAMERA").ok().as_deref())
});
/// Radians per count at `sensitivity = 1.0` (`LARP_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("LARP_MOUSE_CAMERA_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.00005..=0.05).contains(v))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});
/// Extra multiplier while the title reports a non-hipfire zoom scale
/// (`LARP_MOUSE_CAMERA_AIM_SENS`, default `1.0`). Applied after normalizing
/// the block's zoom fields so ADS/scope feel can be tuned without touching hipfire.
static AIM_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("LARP_MOUSE_CAMERA_AIM_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.05..=4.0).contains(v))
        .unwrap_or(1.0)
});

/// Turns the title's look-block zoom fields into a mouse scale factor.
///
/// Values in `(0, 1]` are treated as FOV/hipfire ratios (already screen-constant).
/// Values in `(1, 50]` are treated as magnification and inverted (`1/z`), so a
/// 3x scope no longer triples world rotation. Out-of-range / non-finite -> `1.0`.
fn normalize_zoom_scale(z: f32) -> f32 {
    if !z.is_finite() {
        return 1.0;
    }
    if (0.02..=1.0).contains(&z) {
        z
    } else if (1.0..=50.0).contains(&z) {
        if (z - 1.0).abs() < f32::EPSILON {
            1.0
        } else {
            1.0 / z
        }
    } else {
        1.0
    }
}

/// Hipfire uses the raw scale; when zoomed, also apply [`AIM_SENS`].
fn zoom_mouse_scale(z: f32) -> f32 {
    let scale = normalize_zoom_scale(z);
    if (scale - 1.0).abs() < 0.02 {
        1.0
    } else {
        scale * *AIM_SENS
    }
}

thread_local! {
    /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The mapped image's size, from its headers.
fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    if rva.saturating_add(n) > image_size(base) {
        return Vec::new();
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

/// Whether the direct 1:1 mouse camera hook is installed (`LARP_MOUSE_CAMERA=direct`).
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Refreshes the cached radial-wheel state from the 8 ms input poll thread.
pub fn refresh_radial_wheel_cache() -> bool {
    let open = is_radial_wheel_active();
    RADIAL_WHEEL_CACHED.store(open, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    open
}

fn cached_radial_wheel_active() -> bool {
    let last = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 && mouse::mnk_enabled() {
        INPUT_THREAD.store(thread_key(), Ordering::Relaxed);
        EVEN.lock().unwrap_or_else(|e| e.into_inner()).add(dx, dy);
    }
}

/// Raw mouse motion from the dedicated 1000-Hz Raw Input thread: records `(dx, dy)`
/// and immediately stamps the arrival time under a single `EVEN` lock so packets
/// never wait for the title's once-per-frame `PeekMessage` pump.
pub fn add_raw_motion_dated(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 && mouse::mnk_enabled() {
        let mut even = EVEN.lock().unwrap_or_else(|e| e.into_inner());
        even.add(dx, dy);
        if even_on() {
            even.pump_dated(now_us(), MAX_HID_SPAN_US);
        }
    }
}

/// Drops motion not yet given to the camera (the mouse was let go). Under the lock every other
/// change of the motion takes: nothing from before it is left in anybody's hands.
pub fn clear_motion() {
    clear_blend_latch();
    EVEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Whether the mouse turns the camera directly now: the hook is in, MnK is active,
/// the title asked for the camera lately, and no weapon / radio wheel is open.
/// Otherwise the mouse goes to the right stick.
pub fn camera_live() -> bool {
    if BASE.load(Ordering::Relaxed) == 0
        || !mouse::mnk_enabled()
        || !crate::modules::gameinput::maps_keys()
        || mouse::right_stick_mouse_active()
    {
        return false;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    last != 0 && now_us().saturating_sub(last) < LIVE_US && !cached_radial_wheel_active()
}

const LOOK_RECENT_US: u64 = 120_000;

fn look_called_recently_at(now: u64, last: u64) -> bool {
    last != 0 && now.saturating_sub(last) < LOOK_RECENT_US
}

/// True while the title's camera update (`look_pull`) was invoked within 120 ms.
/// Unlike [`camera_live`], this remains true during radial wheel / positional stick
/// holds as long as the title continues polling camera look.
pub fn look_recently_called() -> bool {
    if BASE.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    let recent = look_called_recently_at(now_us(), last);
    static LAST_LOGGED: AtomicU8 = AtomicU8::new(2);
    if crate::vehicle::playing() {
        let code = u8::from(recent);
        if LAST_LOGGED.swap(code, Ordering::Relaxed) != code {
            tracing::info!(
                look_recent = recent,
                "mousehook: look_pull cadence changed"
            );
        }
    } else {
        LAST_LOGGED.store(2, Ordering::Relaxed);
    }
    recent
}

/// How strongly the even hand-out's clock is pulled to where it should be, per ask.
const EVEN_PULL: f64 = 0.125;
/// How fast the even hand-out's delay shrinks again, in ask intervals per ask.
const EVEN_DELAY_DECAY: f64 = 0.02;
/// An ask interval this many times the smoothed one is a hitch, not the asks' pace.
const EVEN_LONG: f64 = 1.75;
/// Behind its place by this many ask intervals, the hand-out catches up at once.
const EVEN_BEHIND: f64 = 0.75;
/// Maximum arrival span (us) attributed to a single 1000-Hz HID packet (125 Hz floor).
const MAX_HID_SPAN_US: f64 = 8_000.0;

/// The mouse motion not yet given to the camera, and its even hand-out
/// (`LARP_MOUSE_CAMERA_EVEN=1`; off unless asked for).
#[derive(Clone, Default)]
struct Even {
    /// Motion that messages brought and no finished pump has dated yet (counts).
    pending: (i32, i32),
    /// Motion by when it arrived: `(from, to, dx, dy)`, microseconds and counts.
    lumps: VecDeque<(f64, f64, f32, f32)>,
    /// When a pump last emptied the queue (0: never seen): the motion up to it is in `lumps`.
    pumped: u64,
    /// The last ask (0: none yet).
    last_ask: u64,
    /// The mouse time handed out so far; never past `pumped`.
    tau: f64,
    /// The asks' interval, smoothed.
    step: f64,
    /// How far behind the ask the hand-out runs.
    delay: f64,
    /// Motion was waiting for its pump at the last ask and no pump has ended since.
    waiting: bool,
    /// True once packets have arrived via the dedicated 1000-Hz dated raw-input path.
    raw_dated: bool,
}

impl Even {
    /// A message brought motion.
    fn add(&mut self, dx: i32, dy: i32) {
        self.pending = (self.pending.0.saturating_add(dx), self.pending.1.saturating_add(dy));
    }

    fn pump_with_max_span(&mut self, now: u64, max_span_us: f64) {
        let mut to = (now.max(self.pumped + 1)) as f64;
        let floor_t = self.tau.max(self.pumped as f64);
        if to < floor_t + 1.0 {
            to = floor_t + 1.0;
        }
        let (dx, dy) = std::mem::take(&mut self.pending);
        if self.last_ask == 0 || (to as u64).saturating_sub(self.last_ask) >= LIVE_US {
            self.lumps.clear();
        } else if (dx, dy) != (0, 0) {
            let from = floor_t.max(to - max_span_us).min(to - 1.0);
            self.lumps.push_back((from, to, dx as f32, dy as f32));
        }
        self.pumped = to as u64;
        self.waiting = false;
    }

    /// The pump at `now` emptied the queue: what its messages brought came since the pump before.
    /// Motion gathered while the camera was not asked for (menus, the map) is dropped.
    fn pump(&mut self, now: u64) {
        let max_span = (4.0 * self.step).max(1.0);
        self.pump_with_max_span(now, max_span);
    }

    /// Immediate dating from the 1000-Hz Raw Input thread: bounds a packet's span
    /// to `max_span_us` so a stationary pause never smears the next flick across 4 frames.
    fn pump_dated(&mut self, now: u64, max_span_us: f64) {
        self.raw_dated = true;
        self.pump_with_max_span(now, max_span_us.max(1.0));
    }

    /// Drops the motion not yet handed out.
    fn clear(&mut self) {
        self.pending = (0, 0);
        self.lumps.clear();
    }

    /// An ask at `now` with the mouse let go: no motion is kept, and the camera counts as asked
    /// for, so the first ask with the mouse captured again is handed what came since.
    fn rest(&mut self, now: u64) {
        self.clear();
        self.last_ask = now;
    }

    /// All the motion not yet handed out.
    fn whole(&mut self) -> (f32, f32) {
        let (x, y) = std::mem::take(&mut self.pending);
        let (mut x, mut y) = (x as f32, y as f32);
        for (from, to, dx, dy) in self.lumps.drain(..) {
            let share = ((to - from.max(self.tau)) / (to - from)).clamp(0.0, 1.0) as f32;
            x += dx * share;
            y += dy * share;
        }
        (x, y)
    }

    /// The motion for the ask at `now` (microseconds). Motion gathered while the camera was not
    /// asked for (menus, the map) is dropped, so the view does not jump afterwards.
    fn take(&mut self, now: u64) -> (f32, f32) {
        if self.last_ask == 0 || now.saturating_sub(self.last_ask) >= LIVE_US {
            let tau = self.pumped.min(now) as f64;
            let raw_dated = self.raw_dated;
            *self = Even { pumped: self.pumped, last_ask: now, tau, step: self.step, raw_dated, ..Default::default() };
            return (0.0, 0.0);
        }
        let interval = now.saturating_sub(self.last_ask) as f64;
        let long = self.step != 0.0 && interval > EVEN_LONG * self.step;
        self.step = if self.step == 0.0 {
            interval
        } else {
            self.step + (interval.min(EVEN_LONG * self.step) - self.step) / 8.0
        };
        self.last_ask = now;
        let dated_up_to = if self.raw_dated && self.pending == (0, 0) {
            now.max(self.pumped)
        } else {
            self.pumped
        };
        if dated_up_to == 0 || now.saturating_sub(dated_up_to) >= LIVE_US || self.waiting {
            return self.whole();
        }
        let pumped = dated_up_to.min(now);
        let decayed = self.delay - self.step * EVEN_DELAY_DECAY;
        self.delay = if long { decayed.max(0.0) } else { ((now - pumped) as f64).min(2.0 * self.step).max(decayed) };
        let target = now as f64 - self.delay;
        let ahead = self.tau + self.step;
        let mut tau = ahead + (target - ahead) * EVEN_PULL;
        if long {
            tau = pumped as f64;
        } else if target - ahead > EVEN_BEHIND * self.step || (target - tau).abs() > 4.0 * self.step {
            tau = target;
        }
        let tau = tau.min(pumped as f64).max(self.tau);
        let (mut x, mut y) = (0.0, 0.0);
        for &(from, to, dx, dy) in &self.lumps {
            let (a, b) = (from.max(self.tau), to.min(tau));
            if b > a {
                let share = ((b - a) / (to - from)) as f32;
                x += dx * share;
                y += dy * share;
            }
        }
        while self.lumps.front().is_some_and(|lump| lump.1 <= tau) {
            self.lumps.pop_front();
        }
        self.tau = tau;
        self.waiting = self.pending != (0, 0);
        (x, y)
    }
}

fn even_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn even_on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = even_asked(std::env::var("LARP_MOUSE_CAMERA_EVEN").ok().as_deref());
        tracing::info!(on, "mouse camera: motion is handed out on an even clock (LARP_MOUSE_CAMERA_EVEN)");
        on
    });
    *ON
}

static EVEN: LazyLock<Mutex<Even>> = LazyLock::new(|| Mutex::new(Even::default()));

fn clear_blend_latch() {
    *BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = (0, 0, 0.0, 0.0);
}

/// The motion for this ask; repeated for the second camera that asks within [`BLEND_US`].
/// Motion gathered while the camera was not asked for (menus, the map) is dropped, so the view
/// does not jump afterwards.
fn take_motion(block: usize) -> (f32, f32) {
    let now = now_us();
    LAST_LOOK_US.store(now, Ordering::Relaxed);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
        return (last_dx, last_dy);
    }
    let (dx, dy) = EVEN.lock().unwrap_or_else(|e| e.into_inner()).take(now);
    *latch = (block, now, dx, dy);
    (dx, dy)
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the mouse look hook (mousehook)");
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    if !mouse::mouse_captured()
        || !mouse::mnk_enabled()
        || !crate::modules::gameinput::maps_keys()
    {
        let now = now_us();
        clear_blend_latch();
        EVEN.lock().unwrap_or_else(|e| e.into_inner()).rest(now);
        LAST_LOOK_US.store(now, Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active() || mouse::right_stick_mouse_active() {
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        clear_motion();
        return;
    }
    let (dx, dy) = take_motion(block as usize);
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        static LOGGED_FIRST_AIM: AtomicBool = AtomicBool::new(false);
        if !LOGGED_FIRST_AIM.load(Ordering::Relaxed) && !LOGGED_FIRST_AIM.swap(true, Ordering::Relaxed) {
            tracing::info!(
                even = even_on(),
                aim_sens = *AIM_SENS,
                "mousehook: direct 1:1 camera delivering raw motion (PR #3706 even-clock + PR #1290 zoom-scale)"
            );
        }
        let base = BASE.load(Ordering::Relaxed);
        let sens = *CAMERA_SENS * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        // SAFETY: `block` is the live `LookInputBlock` whose callee just
        // filled `+0x00..+0x38`; `base + ENGINE_TIME_MS` lies inside mapped `.data`.
        unsafe {
            let zoom_x = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
            let zoom_y = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
            let sx = zoom_mouse_scale(zoom_x);
            let sy = zoom_mouse_scale(zoom_y);
            // Z up, right handed: the mouse right (+dx) turns clockwise
            // (-heading), the mouse up (-dy) raises the pitch.
            let dh = -dx * sens * sx;
            let dp = if invert_y { dy } else { -dy } * sens * sy;
            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            heading_ptr.write_unaligned(if cur_h.is_finite() { cur_h + dh } else { dh });
            pitch_ptr.write_unaligned(if cur_p.is_finite() { cur_p + dp } else { dp });
            // The block's "looked lately" fields, as a stick that moved.
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// Whether the HUD component `hash` is shown, from the HUD manager's sorted
/// table (`count` entries at `entries`).
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Returns the verified build-1.0.2.1 title image base for read-only HUD queries,
/// independent of whether the direct look hook (`BASE`) is installed.
fn hud_query_base() -> usize {
    IMAGE_BASE.load(Ordering::Acquire)
}

/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    let base = hud_query_base();
    if base == 0 {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
            {
                return false;
            }
            return hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
        }
    }
    false
}

/// Places the look hook when `LARP_MOUSE_CAMERA=direct` and the image is
/// build 1.0.2.1 (its hook's prologue matches).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if !mouse::mnk_enabled() {
        return;
    }
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        if *WANTED {
            tracing::warn!(
                ?found,
                "mouse camera: the title's look function differs (another build?): the mouse stays on the right stick"
            );
        }
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);
    if !*WANTED {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no direct camera (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
            radians_per_count = *CAMERA_SENS,
            "mouse camera: direct 1:1 camera hook installed (LARP_MOUSE_CAMERA=direct)"
        ),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "mouse camera: hook not placed; the mouse stays on the right stick");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Even, LIVE_US, even_asked, normalize_zoom_scale, parse_direct_camera};

    const RATE: f64 = 2.0;
    fn run(asks: &[u64], pumps: &[u64]) -> (Vec<f32>, Vec<f32>) {
        let mut even = Even::default();
        let (mut out, mut plain) = (Vec::new(), Vec::new());
        let (mut next, mut brought, mut fed) = (0, 0i32, 0u64);
        for &ask in asks {
            while next < pumps.len() && pumps[next] <= ask {
                let upto = (pumps[next] as f64 * RATE / 1000.0) as u64;
                even.add((upto - fed) as i32, 0);
                even.pump(pumps[next]);
                brought += (upto - fed) as i32;
                fed = upto;
                next += 1;
            }
            out.push(even.take(ask).0);
            plain.push(brought as f32);
            brought = 0;
        }
        (out, plain)
    }

    #[test]
    fn a_steady_hand_turns_the_camera_evenly_when_the_pump_wanders() {
        let wander = [20_000u64, 27_000, 22_000, 28_000, 21_000, 25_000, 28_000, 20_000];
        let asks: Vec<u64> = (1..=200u64).map(|i| 1_000_000 + i * 30_000).collect();
        let pumps: Vec<u64> = asks.iter().enumerate().map(|(i, a)| a - wander[i % wander.len()]).collect();
        let (even, plain) = run(&asks, &pumps);
        let settled = &even[40..];
        let mean = settled.iter().sum::<f32>() / settled.len() as f32;
        assert!((mean - 60.0).abs() < 1.0, "an ask's interval of motion each ask: {mean}");
        for v in settled {
            assert!((v - mean).abs() < 0.05 * mean, "even hand-out: {v} of {mean}");
        }
        let rough = plain[40..].iter().filter(|v| (**v - 60.0).abs() > 6.0).count();
        assert!(rough > 80, "the plain hand-out is uneven here: {rough}");
    }

    #[test]
    fn a_pump_that_slips_behind_its_ask_does_not_stop_the_camera() {
        let asks: Vec<u64> = (1..=200u64).map(|i| 1_000_000 + i * 30_000).collect();
        let pumps: Vec<u64> =
            asks.iter().enumerate().map(|(i, a)| if i % 10 == 5 { a + 1_000 } else { a - 26_000 }).collect();
        let (even, plain) = run(&asks, &pumps);
        assert!(plain[40..].iter().any(|v| *v == 0.0), "the plain hand-out hands such an ask nothing");
        assert!(plain[40..].iter().any(|v| *v > 100.0), "and the next one twice as much");
        for v in &even[40..] {
            assert!((v - 60.0).abs() < 9.0, "even hand-out: {v}");
        }
    }

    #[test]
    fn an_ask_in_the_middle_of_a_pump_sees_neither_its_date_nor_its_motion() {
        let mut even = Even::default();
        let mut at = 1_000_000u64;
        let mut handed = Vec::new();
        let mut fed = (at as f64 * RATE / 1000.0) as i64;
        let mut brings = |pump: u64| {
            let upto = (pump as f64 * RATE / 1000.0) as i64;
            let counts = (upto - fed) as i32;
            fed = upto;
            counts
        };
        for i in 0..200u64 {
            at += 30_000;
            if i % 4 == 3 {
                let counts = brings(at + 300);
                even.add(counts * 2 / 5, 0);
                let before = even.clone();
                let mut without = before.clone();
                without.pending = (0, 0);
                let got = even.take(at);
                assert_eq!(got, without.take(at), "ask {i}");
                assert_eq!(even.pumped, before.pumped, "ask {i}: the pump is not dated before it ends");
                assert_eq!(even.pending, before.pending, "ask {i}: its motion waits for the pump's end");
                handed.push(got.0);
                even.add(counts - counts * 2 / 5, 0);
                even.pump(at + 300);
            } else {
                even.add(brings(at - 26_000), 0);
                even.pump(at - 26_000);
                handed.push(even.take(at).0);
            }
        }
        for (i, v) in handed.iter().enumerate().skip(60) {
            assert!((v - 60.0).abs() < 9.0, "ask {i}: {v}");
        }
    }

    #[test]
    fn a_hitch_turns_the_camera_by_its_whole_time_and_leaves_no_lag() {
        let mut asks = Vec::new();
        let mut at = 1_000_000u64;
        for i in 0..160 {
            at += if i == 100 { 80_000 } else { 30_000 };
            asks.push(at);
        }
        let pumps: Vec<u64> =
            asks.iter().enumerate().map(|(i, a)| if i == 100 { a - 76_000 } else { a - 26_000 }).collect();
        let (even, plain) = run(&asks, &pumps);
        assert!((plain[101] - 160.0).abs() < 2.0);
        let around: f32 = even[100..102].iter().sum();
        assert!((around - 220.0).abs() < 12.0);
        for v in &even[102..] {
            assert!((v - 60.0).abs() < 6.0);
        }
    }

    #[test]
    fn no_motion_is_lost_or_made() {
        let wander = [20_000u64, 27_000, 22_000, 28_000, 21_000, 25_000, 28_000, 20_000];
        let asks: Vec<u64> = (1..=120u64).map(|i| 1_000_000 + i * 30_000).collect();
        let pumps: Vec<u64> = asks.iter().take(100).enumerate().map(|(i, a)| a - wander[i % wander.len()]).collect();
        let mut even = Even::default();
        let (mut handed, mut given) = (0.0f64, 0i64);
        let mut next = 0;
        for (i, &ask) in asks.iter().enumerate() {
            let mut brought = 0;
            while next < pumps.len() && pumps[next] <= ask {
                even.add(50, 0);
                even.pump(pumps[next]);
                brought += 50;
                next += 1;
            }
            if next == pumps.len() && i >= 100 {
                even.pump(ask - 25_000);
            }
            let (x, _) = even.take(ask);
            if i > 0 {
                given += i64::from(brought);
                handed += f64::from(x);
            }
        }
        assert!((handed - given as f64).abs() < 0.5, "handed {handed} of {given}");
    }

    #[test]
    fn motion_gathered_while_the_camera_was_not_asked_for_is_dropped() {
        let mut even = Even::default();
        even.add(500, 500);
        even.pump(990_000);
        assert_eq!(even.take(1_000_000), (0.0, 0.0));
        for ask in [1_030_000, 1_060_000] {
            even.add(60, 0);
            even.pump(ask - 10_000);
            let _ = even.take(ask);
        }
        let later = 1_060_000 + LIVE_US + 1;
        even.add(5_000, 5_000);
        even.pump(later - 40_000);
        even.add(5_000, 5_000);
        even.pump(later - 5_000);
        even.add(77, 77);
        assert_eq!(even.take(later), (0.0, 0.0));
        even.add(60, 0);
        even.pump(later + 25_000);
        let (x, y) = even.take(later + 30_000);
        assert!(x <= 60.0 && y == 0.0);
    }

    #[test]
    fn a_reset_leaves_nothing_from_before_it_for_later_asks() {
        let mut even = Even::default();
        let mut at = 1_000_000u64;
        for _ in 0..40 {
            at += 30_000;
            even.add(60, -60);
            even.pump(at - 26_000);
            let _ = even.take(at);
        }
        even.add(60, -60);
        even.pump(at + 4_000);
        even.add(31, -31);
        assert!(!even.lumps.is_empty() && even.pending != (0, 0));
        even.clear();
        even.pump(at + 4_300);
        let mut handed = (0.0, 0.0);
        for i in 0..40 {
            at += 30_000;
            if i >= 10 {
                even.add(60, -60);
            }
            even.pump(at - 26_000);
            let (x, y) = even.take(at);
            assert!(i >= 10 || (x, y) == (0.0, 0.0));
            handed = (handed.0 + x, handed.1 + y);
        }
        assert!(handed.0 <= 1_800.0 && handed.0 > 1_700.0);
        assert_eq!(handed.0, -handed.1);
    }

    #[test]
    fn the_first_ask_with_the_mouse_captured_again_is_handed_its_motion() {
        let mut even = Even::default();
        let mut at = 1_000_000u64;
        for _ in 0..40 {
            at += 30_000;
            even.add(60, 0);
            even.pump(at - 26_000);
            let _ = even.take(at);
        }
        even.add(60, 0);
        for _ in 0..33 {
            at += 30_000;
            even.rest(at);
        }
        at += 30_000;
        even.add(12, 3);
        assert_eq!(even.take(at), (12.0, 3.0));
        let mut handed = Vec::new();
        for _ in 0..60 {
            at += 30_000;
            even.add(60, 0);
            even.pump(at - 26_000);
            handed.push(even.take(at).0);
        }
        for v in &handed[20..] {
            assert!((v - 60.0).abs() < 3.0);
        }
    }

    #[test]
    fn the_even_hand_out_is_off_unless_asked_for() {
        assert!(!even_asked(None));
        assert!(!even_asked(Some("")));
        assert!(!even_asked(Some("0")));
        assert!(!even_asked(Some("on")));
        assert!(even_asked(Some("1")));
        assert!(even_asked(Some(" 1 ")));
    }

    #[test]
    fn without_a_pump_to_date_it_motion_is_handed_out_whole() {
        let mut even = Even::default();
        even.add(7, 7);
        assert_eq!(even.take(1_000_000), (0.0, 0.0));
        even.add(40, -8);
        assert_eq!(even.take(1_030_000), (40.0, -8.0));
        assert_eq!(even.take(1_060_000), (0.0, 0.0));
        even.add(-3, 2);
        even.add(-3, 2);
        assert_eq!(even.take(1_090_000), (-6.0, 4.0));
    }

    #[test]
    fn motion_no_pump_dates_waits_one_ask_at_most() {
        let mut even = Even::default();
        let mut at = 1_000_000u64;
        let mut handed = Vec::new();
        for i in 0..50 {
            at += 30_000;
            even.add(60, 0);
            if i < 40 {
                even.pump(at - 26_000);
            }
            handed.push(even.take(at).0);
        }
        assert_eq!(&handed[36..40], &[60.0; 4]);
        assert_eq!(&handed[40..46], &[0.0, 120.0, 60.0, 60.0, 60.0, 60.0]);
        let mut again = Vec::new();
        for _ in 0..40 {
            at += 30_000;
            even.add(60, 0);
            even.pump(at - 26_000);
            again.push(even.take(at).0);
        }
        let kept = even.whole().0;
        let total: f32 = handed.iter().chain(&again).skip(1).sum();
        assert!((total + kept - 89.0 * 60.0).abs() < 0.5);
        for v in &again[20..] {
            assert!((v - 60.0).abs() < 3.0);
        }
    }

    #[test]
    fn pumps_on_either_side_of_the_ask_in_turn_still_turn_the_camera_evenly() {
        let slip = [-1_500i64, 1_200, -800, 2_000, 900, -2_500, 1_500, -600, -1_000, 700];
        let asks: Vec<u64> = (1..=300u64).map(|i| 1_000_000 + i * 30_000).collect();
        let pumps: Vec<u64> =
            asks.iter().enumerate().map(|(i, a)| (*a as i64 + slip[i % slip.len()]) as u64).collect();
        let (even, plain) = run(&asks, &pumps);
        let none = plain[60..].iter().filter(|v| **v == 0.0).count();
        assert!(none > 40);
        for v in &even[60..] {
            assert!((v - 60.0).abs() < 9.0);
        }
    }

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn zoom_scale_keeps_fov_ratios_and_inverts_magnification() {
        assert!((normalize_zoom_scale(1.0) - 1.0).abs() < f32::EPSILON);
        assert!((normalize_zoom_scale(0.25) - 0.25).abs() < f32::EPSILON);
        assert!((normalize_zoom_scale(4.0) - 0.25).abs() < 1e-6);
        assert!((normalize_zoom_scale(3.0) - (1.0 / 3.0)).abs() < 1e-6);
        assert!((normalize_zoom_scale(0.0) - 1.0).abs() < f32::EPSILON);
        assert!((normalize_zoom_scale(100.0) - 1.0).abs() < f32::EPSILON);
        assert!((normalize_zoom_scale(f32::NAN) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn pump_dated_avoids_idle_smear_and_delay_ratchet_and_conserves_motion() {
        let mut even = Even::default();
        let mut t = 1_000_000u64;
        assert_eq!(even.take(t), (0.0, 0.0));
        // Establish 28 ms (~35 fps) cadence with one initial raw packet.
        for _ in 0..4 {
            t += 14_000;
            even.add(5, 0);
            even.pump_dated(t, super::MAX_HID_SPAN_US);
            t += 14_000;
            let _ = even.take(t);
        }
        // Sit stationary for 150 ms (< LIVE_US) while asks continue at ~28 ms intervals.
        for _ in 0..5 {
            t += 28_000;
            assert_eq!(even.take(t), (0.0, 0.0));
        }
        assert!(
            even.delay < 5_000.0,
            "1000-Hz idle asks must not ratchet delay up to 2 * step: delay={}",
            even.delay
        );
        // Immediate flick after stationary pause must deliver full counts on the very next ask
        // (zero 4 * step = 112 ms smear and zero lost counts behind tau).
        t += 10_000;
        even.add(42, -12);
        even.pump_dated(t, super::MAX_HID_SPAN_US);
        let span = even.lumps.back().map_or(0.0, |l| l.1 - l.0);
        assert!(span <= super::MAX_HID_SPAN_US && span >= 1.0, "span={span}");
        t += 18_000;
        let (dx, dy) = even.take(t);
        let (rem_x, rem_y) = even.whole();
        assert!((dx + rem_x - 42.0).abs() < 1e-3 && (dy + rem_y + 12.0).abs() < 1e-3);
        assert!((dx - 42.0).abs() < 1e-3 && (dy + 12.0).abs() < 1e-3, "got ({dx}, {dy})");
    }

    #[test]
    fn clear_motion_resets_blend_latch() {
        *super::BLEND_LATCH.lock().unwrap() = (0x1234, 999, 15.0, -7.0);
        super::clear_motion();
        assert_eq!(*super::BLEND_LATCH.lock().unwrap(), (0, 0, 0.0, 0.0));
    }

    static BASE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn radial_wheel_hud_query_base_is_independent_of_direct_hook() {
        let _guard = BASE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_base = super::BASE.swap(0, std::sync::atomic::Ordering::AcqRel);
        let prev_img = super::IMAGE_BASE.swap(0x14000_0000, std::sync::atomic::Ordering::AcqRel);
        assert_eq!(super::hud_query_base(), 0x14000_0000);
        assert!(!super::active(), "direct look hook must still report inactive when BASE == 0");
        assert!(!super::camera_live(), "direct camera must remain inactive when BASE == 0");
        super::IMAGE_BASE.store(prev_img, std::sync::atomic::Ordering::Release);
        super::BASE.store(prev_base, std::sync::atomic::Ordering::Release);
    }

    #[test]
    fn look_recently_called_tracks_recency_without_camera_live() {
        use std::sync::atomic::Ordering;
        let _guard = BASE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_base = super::BASE.swap(0, Ordering::AcqRel);
        let prev_last = super::LAST_LOOK_US.swap(0, Ordering::AcqRel);

        assert!(!super::look_recently_called());
        super::BASE.store(0x14000_1000, Ordering::Release);
        super::LAST_LOOK_US.store(super::now_us(), Ordering::Release);
        assert!(super::look_recently_called());

        assert!(!super::look_called_recently_at(500_000, 0));
        assert!(super::look_called_recently_at(500_000, 450_000));
        assert!(!super::look_called_recently_at(500_000, 500_000 - super::LOOK_RECENT_US));
        assert!(!super::look_called_recently_at(500_000, 300_000));

        super::LAST_LOOK_US.store(prev_last, Ordering::Release);
        super::BASE.store(prev_base, Ordering::Release);
    }
}

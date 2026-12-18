//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

pub mod mip_limits;

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Final spin-wait margin before a frame-wait deadline (`1.5 ms`), absorbing
/// Windows `sleep()` timer overshoot (~0.5–1.5 ms) for smooth 30/40/60 FPS cap
/// frame pacing.
const SPIN_MARGIN: Duration = Duration::from_micros(1500);

/// Minimum draws completed between two origin events to classify the title as
/// actively rendering gameplay (menus/loading screens run 1–204 draws/frame;
/// gameplay interiors/exteriors run 1,500–12,000+ draws/frame).
const GAMEPLAY_MIN_DRAWS: u64 = 250;
/// Consecutive low-draw frames required before reverting from unlocked gameplay
/// back to the 30 FPS menu cap (prevents 1–3 frame hiccups from flickering the cap).
const MENU_HYSTERESIS_FRAMES: u32 = 4;

/// Target frame interval while the game window is minimized (~20 FPS power saver:
/// cuts GPU/CPU wattage while staying well under Streamline's 100 ms reset).
const MINIMIZED_FRAME_INTERVAL: Duration = Duration::from_millis(50);

/// Default frame-rate cap while in the Main Menu, Loading screens, Pipeline Warmup,
/// or native Pause Menu (`Start`/`ESC`): cuts idle GPU & CPU power and thermals
/// without slowing down background shader/pipeline workers and keeps the World Map
/// and gameplay at full speed.
const DEFAULT_MENU_FPS_CAP: u32 = 30;

fn parse_bg_throttle(val: Option<&str>) -> bool {
    !val.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether the minimized-window background power saver is enabled (`LARP_BG_THROTTLE`, default `1`).
#[inline]
fn bg_throttle_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_bg_throttle(std::env::var("LARP_BG_THROTTLE").ok().as_deref()))
}

/// Parses `LARP_MENU_FPS_CAP` (default `30`; `0`/`off`/`false`/`no` disables;
/// `1`/`on`/`true`/`yes` selects `30`; numeric values clamp to `15..=240`).
fn parse_menu_fps_cap(val: Option<&str>) -> Option<u32> {
    let Some(raw) = val else {
        return Some(DEFAULT_MENU_FPS_CAP);
    };
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || matches!(s.as_str(), "1" | "on" | "true" | "yes") {
        return Some(DEFAULT_MENU_FPS_CAP);
    }
    if matches!(s.as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    match s.parse::<u32>() {
        Ok(0) => None,
        Ok(fps) => Some(fps.clamp(15, 240)),
        Err(_) => Some(DEFAULT_MENU_FPS_CAP),
    }
}

#[inline]
fn menu_fps_cap() -> Option<u32> {
    static CAP_FPS: OnceLock<Option<u32>> = OnceLock::new();
    *CAP_FPS.get_or_init(|| parse_menu_fps_cap(std::env::var("LARP_MENU_FPS_CAP").ok().as_deref()))
}

#[inline]
fn menu_fps_cap_interval() -> Option<Duration> {
    menu_fps_cap().map(|fps| Duration::from_nanos(1_000_000_000 / u64::from(fps)))
}

fn parse_unlock_frame_wait(val: Option<&str>) -> bool {
    !val.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether blocking non-origin frame waits (`FLIP` / `VBLANK`) skip the console
/// clock sleep during active gameplay when uncapped (`LARP_UNLOCK_FRAME_WAIT`,
/// default `1`). Menus and loading screens remain capped to 30 FPS.
#[inline]
fn unlock_frame_wait_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_unlock_frame_wait(std::env::var("LARP_UNLOCK_FRAME_WAIT").ok().as_deref()))
}

/// Effective base render-frame interval for a displayed `cap_fps` limit when
/// Frame Generation inserts `generated_each` extra frames per title frame
/// (`0` = FG off -> 1x, `1` = 2x, `2` = 3x, `3` = 4x).
/// Returns `None` when `cap_fps == 0` (Default / Unlimited).
fn effective_gameplay_cap_interval(cap_fps: u32, generated_each: u32) -> Option<Duration> {
    if cap_fps == 0 {
        return None;
    }
    let mult = u64::from(generated_each.saturating_add(1));
    let interval_ns = 1_000_000_000u64.saturating_mul(mult) / u64::from(cap_fps);
    Some(Duration::from_nanos(interval_ns.max(1)))
}

/// Resolves the gameplay FPS cap for the current UI state (`0` while the World Map is open
/// so map panning/zooming never stalls under a gameplay cap or FG base-rate split).
#[inline]
fn gameplay_cap_for_state(active_cap: u32, map_open: bool) -> u32 {
    if map_open {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!("frame::wait: bypassing gameplay FPS cap while World Map is open");
        });
        0
    } else {
        active_cap
    }
}

/// Active display-FPS cap in gameplay (`0` = Default / Unlimited).
static CAP: AtomicU32 = AtomicU32::new(0);
static INTERVAL_NS: AtomicU64 = AtomicU64::new(16_667_000);
static DRAWN_AT_ORIGIN: AtomicU64 = AtomicU64::new(0);
static LOW_DRAW_STREAK: AtomicU32 = AtomicU32::new(MENU_HYSTERESIS_FRAMES);
static IN_GAME: AtomicBool = AtomicBool::new(false);
static PAUSE_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
static MAP_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_WAKE_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_MENU_WAKE_NS: AtomicU64 = AtomicU64::new(0);
static LAST_GAMEPLAY_WAKE_NS: AtomicU64 = AtomicU64::new(0);
static LAST_CAP_LOGGED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn menu_epoch_ns() -> u64 {
    let epoch = MENU_WAKE_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

/// Computes the absolute nanosecond wake target for gameplay display-FPS capping.
/// Never stalls frame 1 (`prev_wake_ns == 0`) and NEVER adds a full extra `cap_ns`
/// penalty sleep after a slow/hitched frame.
#[inline]
fn compute_gameplay_target_ns(now_ns: u64, prev_wake_ns: u64, cap_ns: u64) -> u64 {
    if prev_wake_ns == 0 {
        return now_ns;
    }
    let next = prev_wake_ns.saturating_add(cap_ns);
    if now_ns >= next {
        now_ns
    } else {
        next
    }
}

/// Computes the absolute nanosecond wake target for the menu/loading FPS cap so
/// frame render time + sleep time equals the exact target interval (e.g. 33.33 ms = 30.0 FPS).
#[inline]
fn compute_menu_target_ns(now_ns: u64, prev_wake_ns: u64, cap_ns: u64) -> u64 {
    if prev_wake_ns != 0 && now_ns.saturating_sub(prev_wake_ns) < cap_ns.saturating_mul(2) {
        prev_wake_ns.saturating_add(cap_ns)
    } else {
        now_ns.saturating_add(cap_ns)
    }
}

/// Pure predicate deciding whether the 30 FPS menu/loading/warmup power saver
/// should engage:
/// - **World Map (`map_active`)**: NEVER capped (stays smooth at 60+ FPS).
/// - **Pause Menu (`pause_menu`)**, **Main Menu / Loading (`!in_game`)**, or
///   **Shader/Pipeline Warmup (`holding_input`)**: capped to `LARP_MENU_FPS_CAP`.
/// - **Active Gameplay (`in_game && !pause_menu && !holding_input`)**: uncapped / user cap.
#[inline]
fn should_cap_menu_fps(pause_menu: bool, map_active: bool, in_game: bool, holding_input: bool) -> bool {
    !map_active && (pause_menu || !in_game || holding_input)
}

#[inline]
fn menu_cap_active_now() -> bool {
    should_cap_menu_fps(
        PAUSE_MENU_ACTIVE.load(Ordering::Relaxed),
        MAP_ACTIVE.load(Ordering::Relaxed),
        IN_GAME.load(Ordering::Relaxed),
        crate::pipeline::holding_input(),
    )
}

/// Updates whether the title's native Pause Menu (`Start`/`ESC`) or World Map is
/// currently open (`larp-hle` calls this on every input poll for both KB+M and pads).
#[inline]
pub fn set_ui_state(pause_menu: bool, map_active: bool) {
    PAUSE_MENU_ACTIVE.store(pause_menu, Ordering::Relaxed);
    MAP_ACTIVE.store(map_active, Ordering::Relaxed);
    if map_active || (!pause_menu && IN_GAME.load(Ordering::Relaxed)) {
        LAST_MENU_WAKE_NS.store(0, Ordering::Relaxed);
    }
}

/// Whether the title is actively rendering 3D gameplay (`>= GAMEPLAY_MIN_DRAWS` per frame).
#[inline]
#[allow(dead_code)]
pub(crate) fn in_gameplay() -> bool {
    IN_GAME.load(Ordering::Relaxed)
}

fn note_origin_draws(now_drawn: u64) -> bool {
    let prev = DRAWN_AT_ORIGIN.swap(now_drawn, Ordering::Relaxed);
    let delta = now_drawn.saturating_sub(prev);
    if delta >= GAMEPLAY_MIN_DRAWS {
        LOW_DRAW_STREAK.store(0, Ordering::Relaxed);
        IN_GAME.store(true, Ordering::Relaxed);
        true
    } else {
        let streak = LOW_DRAW_STREAK.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if streak >= MENU_HYSTERESIS_FRAMES {
            IN_GAME.store(false, Ordering::Relaxed);
            false
        } else {
            IN_GAME.load(Ordering::Relaxed)
        }
    }
}

/// Splits a wait duration into `(coarse_sleep, spin_tail)`: sleeps up to
/// [`SPIN_MARGIN`] before the deadline and spins the remaining tail.
fn sleep_spin_split(wait: Duration) -> (Duration, Duration) {
    if wait.is_zero() {
        return (Duration::ZERO, Duration::ZERO);
    }
    if wait > SPIN_MARGIN {
        (wait - SPIN_MARGIN, SPIN_MARGIN)
    } else {
        (Duration::ZERO, wait)
    }
}

/// Measure actual blocking against the original target, including coarse overshoot.
fn wait_until(deadline: Instant, mut now: impl FnMut() -> Instant, sleep: impl FnOnce(Duration)) -> (Duration, Duration) {
    let began = now();
    let (coarse, _) = sleep_spin_split(deadline.saturating_duration_since(began));
    if !coarse.is_zero() {
        sleep(coarse);
    }
    let mut end = began;
    if end < deadline {
        end = now();
        while end < deadline {
            std::hint::spin_loop();
            end = now();
        }
    }
    (end.saturating_duration_since(began), end.saturating_duration_since(deadline))
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

// Change the cap and restart the clock under the same lock. A concurrent
// SetFrameIntervalX must not restore an interval chosen before an F10 edit.
#[derive(Default)]
struct FrameClock {
    timer: Option<Clock>,
    configured_fps: Option<u32>,
    live: Option<(Duration, u64)>,
    mip_sample: Option<mip_limits::Sample>,
}

static CLOCK: Mutex<FrameClock> = Mutex::new(FrameClock {
    timer: None,
    configured_fps: None,
    live: None,
    mip_sample: None,
});
static FRAME: AtomicU64 = AtomicU64::new(0);

/// Remember the effective setting at boot without starting the title's clock.
pub fn configure_fps(fps: Option<u32>) {
    let cap = fps.unwrap_or(0);
    if CAP.swap(cap, Ordering::Relaxed) != cap {
        LAST_GAMEPLAY_WAKE_NS.store(0, Ordering::Relaxed);
        LAST_CAP_LOGGED.store(0, Ordering::Relaxed);
    }
    clock().configured_fps = fps;
}

/// Apply a live F10 cap immediately, including the title's commit window.
pub fn apply_live_fps(fps: Option<u32>) {
    let cap = fps.unwrap_or(0);
    if CAP.swap(cap, Ordering::Relaxed) != cap {
        LAST_GAMEPLAY_WAKE_NS.store(0, Ordering::Relaxed);
        LAST_CAP_LOGGED.store(0, Ordering::Relaxed);
    }
    clock().apply(fps, None, current());
}

/// Returning to the title's own value still needs the brief commit
/// protection, but must not leave a configured cap behind.
#[allow(dead_code)]
pub fn restore_title_fps(fps: Option<u32>) {
    CAP.store(0, Ordering::Relaxed);
    LAST_GAMEPLAY_WAKE_NS.store(0, Ordering::Relaxed);
    LAST_CAP_LOGGED.store(0, Ordering::Relaxed);
    clock().apply(None, fps, current());
}

impl FrameClock {
    fn apply(&mut self, configured: Option<u32>, title: Option<u32>, frame: u64) {
        self.configured_fps = configured;
        if configured == Some(0) {
            self.live = None;
            self.restart(SIXTIETH);
            static LOGGED_UNCAPPED: AtomicBool = AtomicBool::new(false);
            if !LOGGED_UNCAPPED.swap(true, Ordering::Relaxed) {
                tracing::info!("frame interval: uncapped FPS mode active (frame waits unpaced)");
            }
            return;
        }
        let Some(fps) = configured.or(title).filter(|&f| f > 0) else {
            self.live = None;
            return;
        };
        let us = (1_000_000u64 + u64::from(fps) / 2) / u64::from(fps);
        let interval = Duration::from_micros(us);
        // The title reads the previous value just before committing the
        // changed settings block. Absorb stale requests for four frames (#219).
        self.live = Some((interval, frame.saturating_add(4)));
        self.restart(interval);
        tracing::info!(fps, ?interval, "frame interval: applied live frame_rate setting");
    }

    fn restart(&mut self, interval: Duration) {
        // A new interval starts from now, after the last tick handed out.
        let first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
        INTERVAL_NS.store(interval.as_nanos().clamp(1, u128::from(u64::MAX)) as u64, Ordering::Relaxed);
        self.timer = Some(Clock { start: Instant::now(), interval, first });
    }

    fn effective_interval_us(&self, asked_us: u32, frame: u64) -> Duration {
        if let Some((interval, until)) = self.live && frame <= until {
            return interval;
        }
        // In Unlimited mode (`Some(0)`), the title receives `video.frameRateLimit = 1000`
        // so `fwTimer::min_dt = 1 ms` (no >60 FPS speedup) and asks for `1000 us` here.
        // Keep `INTERVAL_NS` at `SIXTIETH` so `limit >= interval_hint` poll detection is unchanged.
        if self.configured_fps == Some(0) {
            return SIXTIETH;
        }
        if let Some(fps) = self.configured_fps && fps > 60 {
            let us = (1_000_000u64 + u64::from(fps) / 2) / u64::from(fps);
            return Duration::from_micros(us);
        }
        // Adapted from @Anon0ne's #1073. Series S can request 60 Hz for a
        // configured 40 FPS at boot and on later display commits (#1023).
        match asked_us {
            16_667 if self.configured_fps == Some(40) => Duration::from_micros(25_000),
            0 => SIXTIETH,
            us => Duration::from_micros(u64::from(us)),
        }
    }
}

fn clock() -> std::sync::MutexGuard<'static, FrameClock> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let interval = {
        let mut clock = clock();
        let interval = clock.effective_interval_us(length, current());
        clock.restart(interval);
        interval
    };
    tracing::info!(?interval, asked_us = length, "frame interval: asked by the title");
    S_OK
}

#[cfg(feature = "replay")]
fn unpaced() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| {
        let active = std::env::var("LARP_REPLAY_UNPACED").as_deref() == Ok("1");
        if active {
            tracing::warn!("CPU diagnostic: bypassing blocking frame-event waits, title simulation unchanged");
        }
        active
    })
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

#[derive(Debug)]
struct Plan {
    tick: u64,
    poll: bool,
    hr: HRESULT,
    target: Duration,
    planned: Duration,
}

fn plan(elapsed: Duration, interval: Duration, first: u64, last: u64, limit: Duration, replay: bool) -> Option<Plan> {
    let period = interval.as_nanos().max(1);
    let poll = limit < interval;
    let after = last.checked_add(1)?;
    let next = first.checked_add(u64::try_from(elapsed.as_nanos() / period).ok()?)?.checked_add(1)?.max(after);
    let at = u128::from(next - first).checked_mul(period)?;
    let remaining = at.saturating_sub(elapsed.as_nanos());
    let (tick, hr, planned) = if limit.as_nanos() >= remaining && next > after {
        (next - 1, S_OK, Duration::ZERO)
    } else if replay && !poll {
        (next, S_OK, Duration::ZERO)
    } else if remaining > limit.as_nanos() {
        (next, TIMEOUT, limit)
    } else {
        (next, S_OK, Duration::from_nanos(u64::try_from(remaining).ok()?))
    };
    Some(Plan { tick, poll, hr, target: elapsed.checked_add(planned)?, planned })
}

fn issues_token(kind: u32, hr: HRESULT, flags: u32) -> bool {
    kind == ORIGIN && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0)
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let interval_hint = Duration::from_nanos(INTERVAL_NS.load(Ordering::Relaxed)).min(SIXTIETH);
    let minimized = bg_throttle_on() && crate::host::window_minimized();

    // 1. Minimized background power saver (~20 FPS in 10 ms slices so restore wakes fast).
    if !origin && limit >= interval_hint && minimized {
        let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
        static MIN_HB: AtomicBool = AtomicBool::new(false);
        if !MIN_HB.load(Ordering::Relaxed) && !MIN_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                "frame: minimized background power saver active (~20 FPS while minimized, LARP_BG_THROTTLE=0 to disable)"
            );
        }
        let target = MINIMIZED_FRAME_INTERVAL.min(limit);
        let started = Instant::now();
        while started.elapsed() < target && crate::host::window_minimized() {
            let rem = target.saturating_sub(started.elapsed());
            std::thread::sleep(rem.min(Duration::from_millis(10)));
        }
        let wait_us = started.elapsed().as_micros() as u64;
        crate::framewaits::slept(wait_us);
        crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, wait_us);
        return S_OK;
    }

    // 2. Main Menu / Loading / Pipeline Warmup / native ESC Pause Menu (NOT World Map):
    //    cap blocking flip/vblank waits to 30 FPS (`LARP_MENU_FPS_CAP`, default 30; 0 disables)
    //    in 4 ms slices so GPU/CPU stay cool and exiting the menu wakes immediately.
    if !origin
        && limit >= interval_hint
        && menu_cap_active_now()
        && let Some(cap_interval) = menu_fps_cap_interval()
    {
        let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
        static MENU_CAP_HB: AtomicBool = AtomicBool::new(false);
        if !MENU_CAP_HB.load(Ordering::Relaxed) && !MENU_CAP_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                fps = menu_fps_cap().unwrap_or(0),
                interval_ms = format_args!("{:.2}", cap_interval.as_secs_f64() * 1000.0),
                "frame: menu / loading / pipeline-warmup power saver active (World Map stays uncapped; LARP_MENU_FPS_CAP=0 to disable)"
            );
        }
        let cap_ns = cap_interval.as_nanos().clamp(1, u128::from(u64::MAX)) as u64;
        let started = Instant::now();
        let now_ns = menu_epoch_ns();
        let prev_ns = LAST_MENU_WAKE_NS.load(Ordering::Relaxed);
        let target_ns = compute_menu_target_ns(now_ns, prev_ns, cap_ns);
        let max_sleep = limit.min(cap_interval);
        let mut reached_target = false;
        while started.elapsed() < max_sleep
            && menu_cap_active_now()
            && !crate::host::window_minimized()
        {
            let cur_ns = menu_epoch_ns();
            if cur_ns >= target_ns {
                reached_target = true;
                break;
            }
            let rem = Duration::from_nanos(target_ns.saturating_sub(cur_ns))
                .min(max_sleep.saturating_sub(started.elapsed()));
            if rem.is_zero() {
                reached_target = true;
                break;
            }
            std::thread::sleep(rem.min(Duration::from_millis(4)));
        }
        let wake_ns = menu_epoch_ns();
        let anchor_ns = if reached_target && wake_ns.saturating_sub(target_ns) < cap_ns {
            target_ns
        } else {
            wake_ns
        };
        LAST_MENU_WAKE_NS.store(anchor_ns, Ordering::Relaxed);
        let wait_us = started.elapsed().as_micros() as u64;
        crate::framewaits::slept(wait_us);
        crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, wait_us);
        return S_OK;
    }

    // 3. Active gameplay (>= 250 draws/frame) or World Map:
    //    - Explicit display FPS cap (`CAP > 0`, e.g. 30/40/60/90/120/144/165/240):
    //      drift-free hybrid pacer scaled by active Frame Generation (`generated_each + 1`).
    //    - Unlimited (`CAP == 0`, Default/Uncapped) or World Map: skip blocking wait
    //      completely when `LARP_UNLOCK_FRAME_WAIT=1` (default) for full PC frame rates.
    let active_cap = CAP.load(Ordering::Relaxed);
    let map_open = MAP_ACTIVE.load(Ordering::Relaxed);
    let gameplay_cap = gameplay_cap_for_state(active_cap, map_open);
    if !origin && limit >= interval_hint && (IN_GAME.load(Ordering::Relaxed) || map_open) {
        let fg_gen = crate::dlssfg::generated_each();
        if let Some(cap_interval) = effective_gameplay_cap_interval(gameplay_cap, fg_gen) {
            let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
            let fg_mult = fg_gen.saturating_add(1);
            let tag = (u64::from(active_cap) << 8) | u64::from(fg_mult);
            if LAST_CAP_LOGGED.swap(tag, Ordering::Relaxed) != tag {
                tracing::info!(
                    cap_fps = active_cap,
                    fg_mult,
                    base_interval_ms = format_args!("{:.2}", cap_interval.as_secs_f64() * 1000.0),
                    "frame (v88): display FPS cap pacing active (FG-aware hybrid pacer)"
                );
            }
            let cap_ns = cap_interval.as_nanos().clamp(1, u128::from(u64::MAX)) as u64;
            let started = Instant::now();
            let now_ns = menu_epoch_ns();
            let prev_ns = LAST_GAMEPLAY_WAKE_NS.load(Ordering::Relaxed);
            let target_ns = compute_gameplay_target_ns(now_ns, prev_ns, cap_ns);
            let max_sleep = limit.min(cap_interval);
            let mut reached_target = now_ns >= target_ns;
            while !reached_target && started.elapsed() < max_sleep && !crate::host::window_minimized() {
                let cur_ns = menu_epoch_ns();
                if cur_ns >= target_ns {
                    reached_target = true;
                    break;
                }
                let rem_ns = target_ns.saturating_sub(cur_ns);
                let rem = Duration::from_nanos(rem_ns).min(max_sleep.saturating_sub(started.elapsed()));
                if rem.is_zero() {
                    reached_target = true;
                    break;
                }
                if rem > Duration::from_millis(2) {
                    std::thread::sleep((rem - Duration::from_millis(2)).min(Duration::from_millis(4)));
                } else {
                    std::thread::yield_now();
                }
            }
            let wake_ns = menu_epoch_ns();
            let anchor_ns = if reached_target && wake_ns.saturating_sub(target_ns) < cap_ns {
                target_ns
            } else {
                wake_ns
            };
            LAST_GAMEPLAY_WAKE_NS.store(anchor_ns, Ordering::Relaxed);
            let wait_us = started.elapsed().as_micros() as u64;
            crate::framewaits::slept(wait_us);
            crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, wait_us);
            return S_OK;
        }
        if unlock_frame_wait_on() {
            let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
            if LAST_CAP_LOGGED.swap(u64::MAX, Ordering::Relaxed) != u64::MAX {
                tracing::info!(
                    "frame: unlocked gameplay frame::wait active (LARP_UNLOCK_FRAME_WAIT=1, Default/Unlimited cap)"
                );
            }
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::PaceWaits, 1);
            }
            return S_OK;
        }
    }

    let (start, elapsed, interval, first, previous, uncapped) = {
        let mut clock = clock();
        let now = Instant::now();
        let uncapped = clock.configured_fps == Some(0);
        let c = clock.timer.get_or_insert(Clock { start: now, interval: SIXTIETH, first: 0 });
        (c.start, now.saturating_duration_since(c.start), c.interval, c.first, last(kind).load(Ordering::Relaxed), uncapped)
    };
    #[cfg(feature = "replay")]
    let replay = unpaced() || uncapped;
    #[cfg(not(feature = "replay"))]
    let replay = uncapped;
    let Plan { tick, poll, mut hr, target, planned } = plan(elapsed, interval, first, previous, limit, replay)
        .unwrap_or(Plan { tick: previous, poll: limit < interval, hr: TIMEOUT, target: elapsed, planned: Duration::ZERO });
    let _timed = crate::framewaits::call(if poll {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    let (blocked, _late) = if planned.is_zero() {
        (Duration::ZERO, Duration::ZERO)
    } else if let Some(deadline) = start.checked_add(target) {
        wait_until(deadline, Instant::now, std::thread::sleep)
    } else {
        hr = TIMEOUT;
        (Duration::ZERO, Duration::ZERO)
    };
    if hr == S_OK {
        last(kind).fetch_max(tick, Ordering::Relaxed);
    }
    let wait_us = blocked.as_micros() as u64;
    crate::framewaits::slept(wait_us);
    crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, wait_us);
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait_us);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if issues_token(kind, hr, flags) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        note_origin_draws(crate::draw::drawn());
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        mip_limits::frame();
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        planned_us = planned.as_micros() as u64,
        blocked_us = wait_us,
        late_us = _late.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_survive_preemption_and_coarse_overshoot() {
        let epoch = Instant::now();
        let us = Duration::from_micros;
        for (limit, delay, blocked, hr) in [
            (16000, 0, 8000, S_OK), (16000, 2000, 6000, S_OK), (16000, 6900, 1100, S_OK),
            (16000, 10000, 0, S_OK), (3000, 1000, 2000, TIMEOUT), (3000, 9000, 0, TIMEOUT),
            (8000, 0, 8000, S_OK),
        ] {
            let p = plan(us(8000), us(16000), 0, 0, us(limit), false).unwrap();
            assert_eq!(p.hr, hr);
            let now = std::cell::Cell::new(epoch + us(8000 + delay));
            let (actual, late) = wait_until(epoch + p.target, || {
                let t = now.get();
                now.set(t + us(1));
                t
            }, |d| now.set(now.get() + d));
            assert_eq!(actual, us(blocked));
            assert_eq!(late, us(delay).saturating_sub(p.planned));
        }
        let time = std::cell::Cell::new(epoch);
        assert_eq!(wait_until(epoch + us(8000), || time.get(), |d| time.set(epoch + d + us(2000))),
            (us(8500), us(500)));
    }

    #[test]
    fn polls_catch_up_replay_and_tokens() {
        let ms = Duration::from_millis;
        let check = |t, last, limit, replay| {
            let p = plan(ms(t), ms(10), 0, last, ms(limit), replay).unwrap();
            (p.tick, p.hr, p.poll, p.planned)
        };
        assert_eq!(check(19, 0, 0, true), (2, TIMEOUT, true, ms(0)));
        assert_eq!(check(19, 0, 1, false), (1, S_OK, true, ms(0)));
        assert_eq!(check(97, 0, 10, true), (9, S_OK, false, ms(0)));
        assert_eq!(check(1, 2, 10, false), (3, TIMEOUT, false, ms(10)));
        assert_eq!(check(1, 2, 10, true), (3, S_OK, false, ms(0)));
        assert_eq!(check(1, 2, 29, false), (3, S_OK, false, ms(29)));
        assert!(issues_token(ORIGIN, S_OK, 0));
        assert!(!issues_token(ORIGIN, TIMEOUT, 0));
        assert!(issues_token(ORIGIN, TIMEOUT, TOKEN_ON_TIMEOUT));
        assert!(!issues_token(1, S_OK, TOKEN_ON_TIMEOUT));
        assert!(plan(ms(1), ms(1), u64::MAX, 0, ms(1), false).is_none());
        assert!(plan(ms(1), ms(1), 0, u64::MAX, ms(1), false).is_none());
    }

    #[test]
    fn caps_stay_on_the_original_phase() {
        for hz in [30, 40, 60, 120, 240] {
            let interval = Duration::from_micros((1_000_000 + hz / 2) / hz);
            for i in 0..500 {
                let p = plan(interval * i + Duration::from_micros(300), interval, 12, 12 + u64::from(i), interval, false).unwrap();
                assert_eq!((p.hr, p.target, p.tick), (S_OK, interval * (i + 1), 13 + u64::from(i)));
            }
        }
    }

    #[test]
    fn sleep_spin_split_keeps_zero_overhead_and_caps_spin_tail_at_1500us() {
        assert_eq!(sleep_spin_split(Duration::ZERO), (Duration::ZERO, Duration::ZERO));
        assert_eq!(
            sleep_spin_split(Duration::from_micros(500)),
            (Duration::ZERO, Duration::from_micros(500))
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(1500)),
            (Duration::ZERO, Duration::from_micros(1500))
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(1501)),
            (Duration::from_micros(1), Duration::from_micros(1500))
        );
        assert_eq!(
            sleep_spin_split(SIXTIETH),
            (Duration::from_micros(16_667 - 1500), Duration::from_micros(1500))
        );

    }

    #[test]
    fn live_fps_override_absorbs_stale_title_set_interval_during_commit() {
        let mut clock = FrameClock::default();
        clock.apply(Some(60), None, 100);
        assert_eq!(clock.effective_interval_us(33_333, 100), SIXTIETH);
        clock.apply(Some(30), None, 100);
        assert_eq!(clock.effective_interval_us(16_667, 104), Duration::from_micros(33_333));
        assert_eq!(clock.effective_interval_us(25_000, 105), Duration::from_millis(25));
    }

    #[test]
    fn configured_40_corrects_only_the_reported_interval_at_boot_and_later() {
        let clock = FrameClock { configured_fps: Some(40), ..Default::default() };
        assert!(clock.timer.is_none());
        assert_eq!(clock.effective_interval_us(16_667, 0), Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(0, 1), SIXTIETH);
        for us in [8_333, 16_666, 20_000, 25_000, 33_333, 50_000] {
            assert_eq!(clock.effective_interval_us(us, 100), Duration::from_micros(u64::from(us)));
        }
        assert_eq!(clock.effective_interval_us(16_667, 200), Duration::from_millis(25));
        for configured_fps in [None, Some(0), Some(20), Some(30), Some(45), Some(60)] {
            let clock = FrameClock { configured_fps, ..Default::default() };
            assert_eq!(clock.effective_interval_us(16_667, 0), SIXTIETH);
        }
        // Unlimited (`Some(0)`) keeps `SIXTIETH` hint even when the title asks `1000 us` (1000 FPS clock).
        let unlimited = FrameClock { configured_fps: Some(0), ..Default::default() };
        assert_eq!(unlimited.effective_interval_us(1_000, 10), SIXTIETH);
    }

    #[test]
    fn live_40_survives_display_commits_until_changed_or_cleared() {
        let mut clock = FrameClock::default();
        clock.apply(Some(40), None, 100);
        assert_eq!(clock.timer.as_ref().unwrap().interval, Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(33_333, 104), Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(33_333, 105), Duration::from_micros(33_333));
        assert_eq!(clock.effective_interval_us(16_667, 200), Duration::from_millis(25));
        clock.apply(Some(60), None, 201);
        assert_eq!(clock.effective_interval_us(25_000, 201), SIXTIETH);
        assert_eq!(clock.effective_interval_us(16_667, 300), SIXTIETH);
        clock.apply(Some(40), None, 301);
        clock.apply(None, None, 302);
        assert_eq!(clock.effective_interval_us(16_667, 302), SIXTIETH);
        clock.apply(Some(40), None, 303);
        clock.apply(None, Some(40), 304);
        assert_eq!(clock.effective_interval_us(16_667, 304), Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(16_667, 309), SIXTIETH);
    }

    #[test]
    fn bg_throttle_and_unlock_frame_wait_default_on_and_honor_opt_out() {
        assert!(parse_bg_throttle(None));
        assert!(parse_bg_throttle(Some("1")));
        assert!(!parse_bg_throttle(Some("0")));
        assert!(!parse_bg_throttle(Some("off")));
        assert!(parse_unlock_frame_wait(None));
        assert!(parse_unlock_frame_wait(Some("true")));
        assert!(!parse_unlock_frame_wait(Some("0")));
        assert!(!parse_unlock_frame_wait(Some("no")));
    }

    #[test]
    fn menu_cap_predicate_covers_menus_loading_and_warmup_but_never_world_map_or_gameplay() {
        assert!(!should_cap_menu_fps(false, false, true, false));
        assert!(!should_cap_menu_fps(false, true, true, false));
        assert!(!should_cap_menu_fps(true, true, true, false));
        assert!(!should_cap_menu_fps(false, true, false, false));
        assert!(should_cap_menu_fps(true, false, true, false));
        assert!(should_cap_menu_fps(false, false, false, false));
        assert!(should_cap_menu_fps(false, false, true, true));
        assert_eq!(parse_menu_fps_cap(None), Some(30));
        assert_eq!(parse_menu_fps_cap(Some("0")), None);
        assert_eq!(parse_menu_fps_cap(Some("45")), Some(45));
    }

    #[test]
    fn gameplay_display_cap_accounts_for_fg_multiplier_and_world_map_bypass() {
        assert_eq!(effective_gameplay_cap_interval(0, 0), None);
        assert_eq!(effective_gameplay_cap_interval(0, 1), None);
        assert_eq!(effective_gameplay_cap_interval(60, 0), Some(Duration::from_nanos(16_666_666)));
        assert_eq!(effective_gameplay_cap_interval(60, 1), Some(Duration::from_nanos(33_333_333)));
        assert_eq!(effective_gameplay_cap_interval(120, 1), Some(Duration::from_nanos(16_666_666)));
        assert_eq!(effective_gameplay_cap_interval(120, 2), Some(Duration::from_millis(25)));
        assert_eq!(effective_gameplay_cap_interval(gameplay_cap_for_state(60, true), 1), None);
        assert_eq!(compute_gameplay_target_ns(100_000_000, 0, 22_222_222), 100_000_000);
        assert_eq!(compute_gameplay_target_ns(112_000_000, 100_000_000, 22_222_222), 122_222_222);
        assert_eq!(compute_gameplay_target_ns(125_000_000, 100_000_000, 22_222_222), 125_000_000);
    }
}

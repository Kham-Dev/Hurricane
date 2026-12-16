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

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

/// Minimum draws completed between two origin events to classify the title as
/// actively rendering gameplay (menus/loading screens run 1-204 draws/frame;
/// gameplay interiors/exteriors run 1,500-12,000+ draws/frame).
const GAMEPLAY_MIN_DRAWS: u64 = 250;
/// Consecutive low-draw frames required before reverting from unlocked gameplay
/// back to the 60 Hz menu cap (prevents 1-3 frame hiccups from flickering the cap).
const MENU_HYSTERESIS_FRAMES: u32 = 4;

/// Target frame interval while the game window is minimized (~20 FPS power saver:
/// cuts GPU/CPU wattage by ~75–85% while staying well under Streamline's 100 ms reset
/// and keeping audio/watchdog happy).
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

/// Monotonic timestamp (ns since menu/pacer epoch) of the last gameplay FPS-cap wake.
static LAST_GAMEPLAY_WAKE_NS: AtomicU64 = AtomicU64::new(0);
/// Packed `(cap_fps << 8) | fg_mult` last logged by the gameplay display-FPS cap heartbeat.
static LAST_CAP_LOGGED: AtomicU64 = AtomicU64::new(0);

/// Effective base render-frame interval for a displayed `cap_fps` limit when
/// Frame Generation inserts `generated_each` extra frames per title frame
/// (`0` = FG off -> 1x, `1` = 2x, `2` = 3x, `3` = 4x).
/// Returns `None` when `cap_fps == 0` (Default / Unlimited).
fn effective_gameplay_cap_interval(cap_fps: u32, generated_each: u32) -> Option<Duration> {
    if cap_fps == 0 {
        return None;
    }
    let mult = u64::from(generated_each.saturating_add(1));
    let interval_ns = 1_000_000_000u64
        .saturating_mul(mult)
        / u64::from(cap_fps);
    Some(Duration::from_nanos(interval_ns.max(1)))
}

/// Whether blocking non-origin frame waits (`FLIP` / `VBLANK`) skip the console
/// 60 Hz `std::thread::sleep` during active gameplay (`LARP_UNLOCK_FRAME_WAIT`,
/// default `1`). Menus and loading screens remain capped at 60 Hz to prevent
/// coil whine / runaway spin; Reflex and DXGI `Present` pace gameplay on PC.
#[inline]
fn unlock_frame_wait_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_unlock_frame_wait(std::env::var("LARP_UNLOCK_FRAME_WAIT").ok().as_deref()))
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static INTERVAL_NS: AtomicU64 = AtomicU64::new(16_667_000);
/// The title's frame-rate cap as its settings last had it, in frames a
/// second (0: none seen, or no cap), and the interval the title last asked
/// for. Both are read and written only with the clock locked, so that a
/// change of one is never overwritten by what was computed before it (PR #3563).
static CAP: AtomicU32 = AtomicU32::new(0);
static ASKED_NS: AtomicU64 = AtomicU64::new(SIXTIETH.as_nanos() as u64);
static FRAME: AtomicU64 = AtomicU64::new(0);
static DRAWN_AT_ORIGIN: AtomicU64 = AtomicU64::new(0);
static LOW_DRAW_STREAK: AtomicU32 = AtomicU32::new(MENU_HYSTERESIS_FRAMES);
static IN_GAME: AtomicBool = AtomicBool::new(false);
static PAUSE_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
static MAP_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_WAKE_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_MENU_WAKE_NS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn menu_epoch_ns() -> u64 {
    let epoch = MENU_WAKE_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

/// Computes the absolute nanosecond wake target for gameplay display-FPS capping.
/// Never stalls frame 1 (`prev_wake_ns == 0`) and NEVER adds a full extra `cap_ns`
/// penalty sleep after a slow/hitched frame (`now_ns >= prev + cap_ns` wakes immediately
/// and re-anchors cleanly).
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

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The interval to pace by: the cap's where there is one, else `asked`.
/// After a change of the cap in a run, the title goes on asking for the
/// interval it had (#3556 / PR #3563).
fn paced(asked: Duration, cap: u32) -> Duration {
    match cap {
        0 => asked,
        fps => Duration::from_nanos(1_000_000_000 / u64::from(fps)),
    }
}

/// [`paced`] with what is kept; the caller holds the clock's lock.
fn current_interval() -> Duration {
    let asked = Duration::from_nanos(ASKED_NS.load(Ordering::Relaxed));
    paced(asked, CAP.load(Ordering::Relaxed))
}

/// The title's settings are about to be applied with this cap (PR #3563).
pub fn set_cap(fps: u32) {
    let mut clock = clock();
    if CAP.swap(fps, Ordering::Relaxed) == fps {
        return;
    }
    LAST_GAMEPLAY_WAKE_NS.store(0, Ordering::Relaxed);
    LAST_CAP_LOGGED.store(0, Ordering::Relaxed);
    let interval = current_interval();
    INTERVAL_NS.store(interval.as_nanos().clamp(1, u128::from(u64::MAX)) as u64, Ordering::Relaxed);
    if let Some(c) = clock.as_mut() {
        tracing::info!(fps, ?interval, "frame interval: the title's new live cap (PR #3563)");
        restart(c, interval);
    }
}

/// A new interval starts from now, after the last tick handed out.
fn restart(c: &mut Clock, interval: Duration) {
    c.first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
    c.start = Instant::now();
    c.interval = interval;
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
    let interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    tracing::info!(?interval, "frame interval: asked by the title");
    let mut clock = clock();
    ASKED_NS.store(interval.as_nanos().clamp(1, u128::from(u64::MAX)) as u64, Ordering::Relaxed);
    let interval = current_interval();
    INTERVAL_NS.store(interval.as_nanos().clamp(1, u128::from(u64::MAX)) as u64, Ordering::Relaxed);
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval,
        first: 0,
    });
    restart(c, interval);
    S_OK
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
#[inline]
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: current_interval(),
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval;
    let interval_ns = interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval_ns + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval_ns;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
        interval,
    )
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
    let interval_hint = Duration::from_nanos(INTERVAL_NS.load(Ordering::Relaxed));
    let minimized = bg_throttle_on() && crate::host::window_minimized();
    // While minimized to the taskbar, cap blocking flip/vblank waits to ~20 FPS (50 ms)
    // in 10 ms slices so GPU/CPU power & temps drop dramatically and restore wakes in <=10 ms.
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
        crate::framewaits::slept(started.elapsed().as_micros() as u64);
        return S_OK;
    }
    // While in the Main Menu, Loading screens, Pipeline Warmup, or native Pause
    // Menu (Start/ESC) — excluding the World Map — cap blocking flip/vblank waits
    // to 30 FPS (`LARP_MENU_FPS_CAP`, default 30; 0 to disable) in 4 ms wake slices
    // to save GPU/CPU power & thermals without slowing background shader workers.
    if !origin
        && limit >= interval_hint
        && menu_cap_active_now()
        && let Some(raw_menu_interval) = menu_fps_cap_interval()
    {
        let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
        let cap_interval = raw_menu_interval.max(interval_hint);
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
        // Anchor to `target_ns` when on schedule so 0.3 ms OS sleep overshoot does not drift 30.0 -> 29.7 FPS.
        let anchor_ns = if reached_target && wake_ns.saturating_sub(target_ns) < cap_ns {
            target_ns
        } else {
            wake_ns
        };
        LAST_MENU_WAKE_NS.store(anchor_ns, Ordering::Relaxed);
        crate::framewaits::slept(started.elapsed().as_micros() as u64);
        return S_OK;
    }
    // During active gameplay (>= 250 draws/frame):
    // - If the user explicitly set a Display FPS cap (`CAP > 0`, e.g. 30/40/45/60/90/120),
    //   enforce a drift-free hybrid (sleep + sub-ms spin) pacer scaled by active Frame
    //   Generation (`generated_each + 1`), so e.g. 60 FPS cap + 2x FSR/DLSS FG paces base
    //   renders at 30 FPS -> exact 60 displayed FPS, and 90/120 FPS caps work cleanly.
    // - If uncapped (`CAP == 0`, Default/Unlimited) and `LARP_UNLOCK_FRAME_WAIT=1`, skip
    //   the console 60 Hz wait completely for full PC frame rates.
    let active_cap = CAP.load(Ordering::Relaxed);
    let map_open = MAP_ACTIVE.load(Ordering::Relaxed);
    let gameplay_cap = gameplay_cap_for_state(active_cap, map_open);
    if !origin
        && limit >= interval_hint
        && (IN_GAME.load(Ordering::Relaxed) || map_open)
    {
        let fg_gen = if crate::slfg::live() {
            crate::slfg::shown_per_frame().saturating_sub(1)
        } else {
            crate::dlssfg::generated_each()
        };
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
                // Coarse OS sleep until ~2 ms left, then yield/spin for tight sub-ms accuracy.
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
            crate::framewaits::slept(started.elapsed().as_micros() as u64);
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
    let (mut tick, mut wait, interval) = next_tick(kind);
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < interval {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    if limit >= wait && tick > last(kind).load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    let hr = if wait > limit {
        if !limit.is_zero() {
            std::thread::sleep(limit);
        }
        TIMEOUT
    } else {
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        note_origin_draws(crate::draw::drawn());
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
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
        wait_us = wait.as_micros() as u64,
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
    fn bg_throttle_defaults_on_and_honors_opt_out() {
        assert!(parse_bg_throttle(None));
        assert!(parse_bg_throttle(Some("1")));
        assert!(parse_bg_throttle(Some("true")));
        assert!(!parse_bg_throttle(Some("0")));
        assert!(!parse_bg_throttle(Some("off")));
        assert!(!parse_bg_throttle(Some("FALSE")));
        assert!(!parse_bg_throttle(Some("no")));
    }

    #[test]
    fn unlock_frame_wait_defaults_on_and_honors_opt_out() {
        assert!(parse_unlock_frame_wait(None));
        assert!(parse_unlock_frame_wait(Some("1")));
        assert!(parse_unlock_frame_wait(Some("true")));
        assert!(!parse_unlock_frame_wait(Some("0")));
        assert!(!parse_unlock_frame_wait(Some("off")));
        assert!(!parse_unlock_frame_wait(Some("FALSE")));
        assert!(!parse_unlock_frame_wait(Some("no")));
    }

    #[test]
    fn origin_draw_tracking_enters_gameplay_immediately_and_uses_hysteresis_for_menus() {
        DRAWN_AT_ORIGIN.store(0, Ordering::Relaxed);
        LOW_DRAW_STREAK.store(MENU_HYSTERESIS_FRAMES, Ordering::Relaxed);
        IN_GAME.store(false, Ordering::Relaxed);

        // Menu frames (11 draws/frame) stay capped.
        assert!(!note_origin_draws(11));
        assert!(!note_origin_draws(22));

        // First gameplay frame unlocks immediately.
        assert!(note_origin_draws(1800));
        // Brief 1-3 low-draw hitch frames do not drop out of gameplay.
        assert!(note_origin_draws(1800));
        assert!(note_origin_draws(1810));
        assert!(note_origin_draws(1820));
        // Fourth consecutive low-draw frame (pause menu / loading) re-engages 60 Hz menu cap.
        assert!(!note_origin_draws(1830));
    }

    #[test]
    fn the_cap_paces_in_place_of_a_stale_interval() {
        let sixtieth = SIXTIETH;
        assert_eq!(paced(sixtieth, 30), Duration::from_nanos(33_333_333));
        assert_eq!(paced(sixtieth, 40), Duration::from_millis(25));
        assert_eq!(paced(sixtieth, 0), sixtieth);
    }

    #[test]
    fn the_clock_keeps_to_the_cap_and_to_the_title_without_one() {
        let interval = || clock().as_ref().map(|c| c.interval);
        set_cap(40);
        next_tick(ORIGIN);
        assert_eq!(interval(), Some(Duration::from_millis(25)));
        set_interval(std::ptr::null_mut(), std::ptr::null_mut(), 33_333, 0, 0);
        assert_eq!(interval(), Some(Duration::from_millis(25)));
        set_cap(0);
        assert_eq!(interval(), Some(Duration::from_micros(33_333)));
        *clock() = None;
    }

    #[test]
    fn menu_fps_cap_defaults_to_30_and_parses_overrides() {
        assert_eq!(parse_menu_fps_cap(None), Some(30));
        assert_eq!(parse_menu_fps_cap(Some("")), Some(30));
        assert_eq!(parse_menu_fps_cap(Some("1")), Some(30));
        assert_eq!(parse_menu_fps_cap(Some("true")), Some(30));
        assert_eq!(parse_menu_fps_cap(Some("0")), None);
        assert_eq!(parse_menu_fps_cap(Some("off")), None);
        assert_eq!(parse_menu_fps_cap(Some("FALSE")), None);
        assert_eq!(parse_menu_fps_cap(Some("no")), None);
        assert_eq!(parse_menu_fps_cap(Some("20")), Some(20));
        assert_eq!(parse_menu_fps_cap(Some("45")), Some(45));
        assert_eq!(parse_menu_fps_cap(Some("5")), Some(15));
        assert_eq!(parse_menu_fps_cap(Some("999")), Some(240));
        assert_eq!(parse_menu_fps_cap(Some("garbage")), Some(30));
    }

    #[test]
    fn menu_target_ns_anchors_to_previous_wake_and_resets_after_gap() {
        let cap_ns = 33_333_333u64;
        // First frame (prev = 0) paces one full interval from now.
        assert_eq!(compute_menu_target_ns(100_000_000, 0, cap_ns), 100_000_000 + cap_ns);
        // Normal frame taking 3 ms anchors to prev + cap_ns so total frame time = exact 33.33 ms.
        assert_eq!(compute_menu_target_ns(103_000_000, 100_000_000, cap_ns), 100_000_000 + cap_ns);
        // Long hitch (> 2x interval) resets cleanly instead of bursting catch-up frames.
        assert_eq!(compute_menu_target_ns(200_000_000, 100_000_000, cap_ns), 200_000_000 + cap_ns);
    }

    #[test]
    fn menu_cap_predicate_covers_menus_loading_and_warmup_but_never_world_map_or_gameplay() {
        // Active gameplay: uncapped
        assert!(!should_cap_menu_fps(false, false, true, false));
        // World Map: NEVER capped (even if draw count momentarily dips or pause flags overlap)
        assert!(!should_cap_menu_fps(false, true, true, false));
        assert!(!should_cap_menu_fps(true, true, true, false));
        assert!(!should_cap_menu_fps(false, true, false, false));
        // Native Pause Menu: capped
        assert!(should_cap_menu_fps(true, false, true, false));
        // Main Menu / Loading screens (!in_game): capped
        assert!(should_cap_menu_fps(false, false, false, false));
        // Shader / Pipeline warmup (holding_input): capped
        assert!(should_cap_menu_fps(false, false, true, true));
        assert!(should_cap_menu_fps(false, false, false, true));
    }

    #[test]
    fn gameplay_display_cap_accounts_for_frame_generation_multiplier() {
        // Default / Unlimited (0) returns None (uncapped).
        assert_eq!(effective_gameplay_cap_interval(0, 0), None);
        assert_eq!(effective_gameplay_cap_interval(0, 1), None);
        // FG off (generated_each = 0 -> 1x): exact display FPS interval.
        assert_eq!(effective_gameplay_cap_interval(60, 0), Some(Duration::from_nanos(16_666_666)));
        assert_eq!(effective_gameplay_cap_interval(90, 0), Some(Duration::from_nanos(11_111_111)));
        assert_eq!(effective_gameplay_cap_interval(120, 0), Some(Duration::from_nanos(8_333_333)));
        // 2x FG (FSR 2x / DLSS 2x -> generated_each = 1): paces base renders at cap / 2.
        assert_eq!(effective_gameplay_cap_interval(60, 1), Some(Duration::from_nanos(33_333_333)));
        assert_eq!(effective_gameplay_cap_interval(90, 1), Some(Duration::from_nanos(22_222_222)));
        assert_eq!(effective_gameplay_cap_interval(120, 1), Some(Duration::from_nanos(16_666_666)));
        // 3x / 4x MFG: paces base renders at cap / 3 and cap / 4.
        assert_eq!(effective_gameplay_cap_interval(120, 2), Some(Duration::from_millis(25)));
        assert_eq!(effective_gameplay_cap_interval(120, 3), Some(Duration::from_nanos(33_333_333)));
        assert_eq!(effective_gameplay_cap_interval(144, 1), Some(Duration::from_nanos(13_888_888)));
        assert_eq!(effective_gameplay_cap_interval(240, 1), Some(Duration::from_nanos(8_333_333)));
    }

    #[test]
    fn gameplay_target_ns_never_penalizes_first_or_late_frames() {
        let cap_ns = 22_222_222u64;
        // First frame (prev = 0): zero stall, anchor immediately.
        assert_eq!(compute_gameplay_target_ns(100_000_000, 0, cap_ns), 100_000_000);
        // Ahead of schedule (12 ms render < 22.22 ms budget): pace to exact prev + cap_ns.
        assert_eq!(compute_gameplay_target_ns(112_000_000, 100_000_000, cap_ns), 100_000_000 + cap_ns);
        // Slightly late (25 ms render > 22.22 ms budget): 0 ms sleep, wake now!
        assert_eq!(compute_gameplay_target_ns(125_000_000, 100_000_000, cap_ns), 125_000_000);
        // Very late after a hitch (130 ms > 2 * cap_ns): 0 ms sleep, NEVER add another full cap_ns!
        assert_eq!(compute_gameplay_target_ns(230_000_000, 100_000_000, cap_ns), 230_000_000);
    }

    #[test]
    fn world_map_bypasses_gameplay_and_fg_caps_while_menus_stay_30fps() {
        // Explicit 60 FPS cap with 2x FG normally halves base renders to 30 FPS;
        // when the World Map is open, gameplay cap must resolve to uncapped (None).
        assert_eq!(
            effective_gameplay_cap_interval(gameplay_cap_for_state(60, false), 1),
            Some(Duration::from_nanos(33_333_333))
        );
        assert_eq!(
            effective_gameplay_cap_interval(gameplay_cap_for_state(60, true), 1),
            None
        );
        assert_eq!(
            effective_gameplay_cap_interval(gameplay_cap_for_state(120, true), 0),
            None
        );
        // Pause and main menus keep the 30 FPS cap when the World Map is closed.
        assert!(!should_cap_menu_fps(false, true, true, false));
        assert!(should_cap_menu_fps(true, false, true, false));
        assert!(should_cap_menu_fps(false, false, false, false));
    }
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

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

fn parse_bg_throttle(val: Option<&str>) -> bool {
    !val.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether the minimized-window background power saver is enabled (`LARP_BG_THROTTLE`, default `1`).
#[inline]
fn bg_throttle_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_bg_throttle(std::env::var("LARP_BG_THROTTLE").ok().as_deref()))
}

fn parse_unlock_frame_wait(val: Option<&str>) -> bool {
    !val.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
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
    // During active gameplay (>= 250 draws/frame), skip the console 60 Hz
    // blocking flip/vblank sleep (`LARP_UNLOCK_FRAME_WAIT=1`) UNLESS the user
    // explicitly selected a sub-60 FPS cap (e.g. 30 or 40 FPS in F10 / launcher
    // for rock-solid Frame Generation pacing or lower temperatures).
    let active_cap = CAP.load(Ordering::Relaxed);
    let explicit_low_cap = active_cap > 0 && active_cap < 60;
    if !origin
        && !explicit_low_cap
        && limit >= interval_hint
        && unlock_frame_wait_on()
        && IN_GAME.load(Ordering::Relaxed)
    {
        let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
        static HEARTBEAT: AtomicBool = AtomicBool::new(false);
        if !HEARTBEAT.load(Ordering::Relaxed) && !HEARTBEAT.swap(true, Ordering::Relaxed) {
            tracing::info!(
                "frame: unlocked gameplay frame::wait active (LARP_UNLOCK_FRAME_WAIT=1, menus stay 60 Hz capped)"
            );
        }
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::PaceWaits, 1);
        }
        return S_OK;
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
}

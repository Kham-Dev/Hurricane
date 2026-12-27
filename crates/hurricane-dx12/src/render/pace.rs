//! When the engine's frames begin and its pictures may be shown (`docs/PC_RENDER.md`, "Pace").
//!
//! The engine tells its device how long a frame is to be and then waits for events: the beginning of the next frame, which it only looks at and
//! goes on without, and the turn of the screen's picture, for which it does wait before each present. That holds it to its rate. Here one clock
//! stands for all of them. It ticks once in the length of a frame, counted from its start, so that being late once does not add up; and an event
//! happens once a tick, so no two waits for the same one end on one tick.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::frames::FrameCap;

/// What a wait of the engine's is for: that one counts its frames.
const FRAME: u32 = 0;
/// The engine begins its frame although the wait's time was up.
const BEGINS_ANYWAY: u32 = 2;
/// The shortest frame the engine asks for (also the poll cadence while uncapped).
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Safe 120 FPS engine-clock ceiling for `FrameCap::Unlimited`, matching `0x660 = 120`
/// so menus and loading screens cannot spike to 200-450 FPS and trigger `fwTimer` fast-forward
/// while adding zero wait whenever real gameplay is <= 120 FPS.
const UNLIMITED_ENGINE_FLOOR: Duration = Duration::from_micros(8_333);
/// 60 FPS pacing floor while the full-screen World Map is open.
pub(super) const MAP_FLOOR: Duration = SIXTIETH;
/// 30 FPS pacing floor while the in-game Start / Pause menu is open.
pub(super) const PAUSE_MENU_FLOOR: Duration = Duration::from_micros(33_333);
/// Windows wakes a thread somewhat late: the end of a wait is not slept.
const AWAKE: Duration = Duration::from_micros(1500);
/// Floor on real (base) FPS when dividing a low Display FPS cap by an active 2x..6x FG multiplier.
const FG_BASE_FLOOR_FPS: u32 = 15;

fn interval_of(fps: u32) -> Duration {
    Duration::from_micros((1_000_000u64 + u64::from(fps) / 2) / u64::from(fps))
}

/// Base (title) frame interval needed to achieve `display_fps` displayed frames per second under an active
/// frame-generation multiplier `fg_mult` (`1` = off).
fn interval_for_display_cap(display_fps: u32, fg_mult: u32) -> Duration {
    let mult = fg_mult.max(1);
    if mult == 1 {
        return interval_of(display_fps);
    }
    let us = (1_000_000u64 * u64::from(mult) + u64::from(display_fps) / 2) / u64::from(display_fps);
    Duration::from_micros(us).min(interval_of(FG_BASE_FLOOR_FPS))
}

/// Effective pacing interval for `(asked, cap, fg_mult, menu_floor)`.
///
/// - `FrameCap::Unlimited`: preserves genuine slower title intervals (`asked > SIXTIETH`, e.g. 30 FPS
///   cutscenes/movies) and otherwise floors frame interval at `UNLIMITED_ENGINE_FLOOR` (120 FPS, matching
///   `0x660 = 120`) so loading screens/menus cannot fast-forward `fwTimer` while gameplay <= 120 FPS never waits.
/// - `FrameCap::Fps(n)`: enforces the display FPS cap divided by active FG multiplier (floored at 15 real FPS),
///   preserving slower title intervals (`asked > SIXTIETH`) when they exceed the cap.
/// - `menu_floor == Some(floor)`: floors interval at `PAUSE_MENU_FLOOR` (30 FPS on Start/Pause menu) or
///   `MAP_FLOOR` (60 FPS on World Map), preserving any slower user cap (e.g. 20 FPS -> 50 ms).
fn length(asked: Duration, cap: FrameCap, fg_mult: u32, menu_floor: Option<Duration>) -> Duration {
    let base = match cap {
        FrameCap::Unlimited => {
            if asked > SIXTIETH {
                asked
            } else {
                UNLIMITED_ENGINE_FLOOR
            }
        }
        FrameCap::Fps(fps) => {
            let target = interval_for_display_cap(fps.max(1), fg_mult);
            if asked > SIXTIETH { asked.max(target) } else { target }
        }
    };
    if let Some(floor) = menu_floor { base.max(floor) } else { base }
}

struct Clock {
    asked: Duration,
    /// Generation of `frames::limit` last observed, so live cap changes reset stale `asked`.
    cap_gen: u64,
    /// The length of a frame now, since when, and the tick that was then.
    every: Duration,
    since: Instant,
    first: u64,
    /// The tick the last wait for each event ended on.
    last: [u64; 3],
}

impl Clock {
    /// Frames are `every` long from `now` on.
    fn set(&mut self, every: Duration, now: Instant) {
        // (Ticks only count up; resetting `first`/`since` avoids built-up tick debt across mode switches.)
        let first = self.last.into_iter().max().unwrap_or(0);
        (self.every, self.since, self.first) = (every, now, first);
    }

    /// The tick a wait for `event` that begins `now` and lasts `limit` at the most is to end on, and how long that takes. (Longer than `limit`: its
    /// time is up first.)
    fn next(&self, event: usize, limit: Duration, now: Instant) -> (u64, Duration) {
        let (gone, every) = (now.saturating_duration_since(self.since).as_nanos(), self.every.as_nanos().max(1));
        let last = self.last[event];
        let tick = (self.first + (gone / every) as u64 + 1).max(last + 1);
        let left = Duration::from_nanos((u128::from(tick - self.first) * every).saturating_sub(gone) as u64);
        // What has happened since the last wait for it ended is not waited for again: a frame that took longer than a tick goes on at once. (Not
        // for a wait that only looks.)
        if limit >= left && tick > last + 1 {
            (tick - 1, Duration::ZERO)
        } else {
            (tick, left)
        }
    }
}

/// See the module.
pub(super) struct Pace {
    clock: Mutex<Clock>,
    /// The frame-rate mode/cap the player wants.
    cap: fn() -> FrameCap,
    /// Active frame-generation multiplier (`1` when off, `2..=6` when active).
    fg_mult: fn() -> u32,
    /// Optional UI pacing floor (Start/Pause 30 FPS or World Map 60 FPS) active right now.
    menu_floor: fn() -> Option<Duration>,
    /// Is told that a frame begins, with the length it should have, and says its number.
    begins: fn(Duration) -> u64,
    /// Waits that ended with their event, of them at once, and with their time; microseconds slept.
    counts: [AtomicU64; 4],
}

impl Pace {
    pub(super) fn new(cap: fn() -> FrameCap, fg_mult: fn() -> u32, menu_floor: fn() -> Option<Duration>, begins: fn(Duration) -> u64) -> Pace {
        let every = length(SIXTIETH, cap(), fg_mult(), menu_floor());
        let clock = Clock {
            asked: SIXTIETH,
            cap_gen: super::frames::cap_gen(),
            every,
            since: Instant::now(),
            first: 0,
            last: [0; 3],
        };
        Pace { clock: Mutex::new(clock), cap, fg_mult, menu_floor, begins, counts: Default::default() }
    }

    fn clock(&self) -> std::sync::MutexGuard<'_, Clock> {
        self.clock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The engine wants frames of so many microseconds (0: as it likes).
    pub(super) fn set(&self, microseconds: u32) {
        let raw_asked = if microseconds == 0 { SIXTIETH } else { Duration::from_micros(microseconds.into()) };
        // Absorb stale pre-change `33333/50000 us` echoes emitted right after a live F10 `frame_rate` edit.
        let asked = if super::frames::in_live_cap_window() && raw_asked > SIXTIETH { SIXTIETH } else { raw_asked };
        let cap = (self.cap)();
        let every = length(asked, cap, (self.fg_mult)(), (self.menu_floor)());
        {
            let mut c = self.clock();
            c.cap_gen = super::frames::cap_gen();
            c.asked = asked;
            if every != c.every {
                c.set(every, Instant::now());
            }
        }
        if matches!(cap, FrameCap::Unlimited) && every == UNLIMITED_ENGINE_FLOOR {
            tracing::info!("PC renderer: the engine wants a frame every {microseconds} microseconds; running unlimited (120 Hz clock ceiling)");
        } else {
            tracing::info!("PC renderer: the engine wants a frame every {microseconds} microseconds; it gets one every {every:?}");
        }
    }

    /// Waits for an event, `milliseconds` at the most. Whether it came, and the number of the frame that begins with it.
    pub(super) fn wait(&self, event: u32, milliseconds: u32, how: u32) -> (bool, Option<u64>) {
        let place = (event as usize).min(2);
        let limit = Duration::from_millis(milliseconds.into());
        let (tick, left, every) = {
            let mut c = self.clock();
            let now = Instant::now();
            let cap_gen = super::frames::cap_gen();
            if cap_gen != c.cap_gen {
                c.cap_gen = cap_gen;
                // Discard any stale pre-change `asked` (e.g. 50000 us from a previous 20 FPS cap).
                c.asked = SIXTIETH;
            }
            // (The player, active FG multiplier, or pause/map state may have changed.)
            let every = length(c.asked, (self.cap)(), (self.fg_mult)(), (self.menu_floor)());
            if every != c.every {
                c.set(every, now);
            }
            let (tick, left) = c.next(place, limit, now);
            (tick, left, every)
        };
        let came = left <= limit;
        let slept = left.min(limit);
        sleep(slept);
        if came {
            let mut c = self.clock();
            c.last[place] = c.last[place].max(tick);
        }
        let [with, at_once, without, time] = &self.counts;
        if came { with } else { without }.fetch_add(1, Relaxed);
        at_once.fetch_add((came && left.is_zero()).into(), Relaxed);
        time.fetch_add(slept.as_micros() as u64, Relaxed);
        let begins = event == FRAME && (came || how & BEGINS_ANYWAY != 0);
        (came, begins.then(|| (self.begins)(every)))
    }

    pub(super) fn line(&self) -> String {
        let (asked, every) = {
            let c = self.clock();
            (c.asked, c.every)
        };
        let [with, at_once, without, time] = self.counts.each_ref().map(|c| c.load(Relaxed));
        let mode = if matches!((self.cap)(), FrameCap::Unlimited) && every == UNLIMITED_ENGINE_FLOOR {
            "unlimited (120 Hz clock ceiling)".to_owned()
        } else {
            format!("a frame every {every:?}")
        };
        format!("pace: {mode} (the engine asks for {asked:?}); {with} waits for an event, {at_once} of them over at once, {without} that only looked; slept {} ms in all", time / 1000)
    }
}

fn sleep(time: Duration) {
    if time.is_zero() {
        return;
    }
    let until = Instant::now() + time;
    if let Some(most) = time.checked_sub(AWAKE) {
        std::thread::sleep(most);
    }
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_frame_is_as_long_as_the_engine_and_the_player_want() {
        let of = |us, cap, fg, floor| length(Duration::from_micros(us), cap, fg, floor).as_micros();
        // Unlimited floors gameplay/menus at 120 FPS (8333 us, matching 0x660=120) and preserves genuine 30 FPS cutscenes.
        assert_eq!(of(16_667, FrameCap::Unlimited, 1, None), 8_333);
        assert_eq!(of(8_333, FrameCap::Unlimited, 3, None), 8_333);
        assert_eq!(of(33_333, FrameCap::Unlimited, 3, None), 33_333);
        // Explicit caps apply directly and still preserve slower 30 FPS cutscenes when slower than the cap.
        assert_eq!(of(16_667, FrameCap::Fps(60), 1, None), 16_667);
        assert_eq!(of(16_667, FrameCap::Fps(120), 1, None), 8_333);
        assert_eq!(of(33_333, FrameCap::Fps(120), 1, None), 33_333);
        assert_eq!(of(16_667, FrameCap::Fps(20), 1, None), 50_000);
        // FG-aware display cap divides by active multiplier (floored at 15 real FPS).
        assert_eq!(of(16_667, FrameCap::Fps(120), 3, None), 25_000);
        assert_eq!(of(16_667, FrameCap::Fps(120), 2, None), 16_667);
        assert_eq!(of(16_667, FrameCap::Fps(30), 3, None), 66_667);
        // World Map caps at 60 FPS (16_667 us) across Unlimited/120 while preserving slower user caps.
        assert_eq!(of(16_667, FrameCap::Unlimited, 1, Some(MAP_FLOOR)), 16_667);
        assert_eq!(of(16_667, FrameCap::Fps(120), 1, Some(MAP_FLOOR)), 16_667);
        assert_eq!(of(16_667, FrameCap::Fps(30), 1, Some(MAP_FLOOR)), 33_333);
        // In-game Start/Pause menu caps at 30 FPS (33_333 us) across Unlimited/60/120 while preserving slower user caps.
        assert_eq!(of(16_667, FrameCap::Unlimited, 1, Some(PAUSE_MENU_FLOOR)), 33_333);
        assert_eq!(of(16_667, FrameCap::Fps(60), 1, Some(PAUSE_MENU_FLOOR)), 33_333);
        assert_eq!(of(16_667, FrameCap::Fps(120), 1, Some(PAUSE_MENU_FLOOR)), 33_333);
        assert_eq!(of(16_667, FrameCap::Fps(20), 1, Some(PAUSE_MENU_FLOOR)), 50_000);
    }

    #[test]
    fn an_event_happens_once_a_tick_and_lateness_does_not_add_up() {
        let start = Instant::now();
        let mut c = Clock { asked: SIXTIETH, cap_gen: 0, every: 10 * MS, since: start, first: 0, last: [0; 3] };
        let ever = 1000 * MS;
        assert_eq!(c.next(2, ever, start + 3 * MS), (1, 7 * MS));
        c.last[2] = 1;
        // Woken a little early: the next one is a tick later all the same. Another event has its own.
        assert_eq!(c.next(2, ever, start + 9 * MS), (2, 11 * MS));
        assert_eq!(c.next(0, ever, start + 9 * MS), (1, MS));
        // A little late: the wait is shorter by that.
        assert_eq!(c.next(2, ever, start + 12 * MS), (2, 8 * MS));
        // Late by more than a tick: over at once, on the tick that passed; and then in step again.
        assert_eq!(c.next(2, ever, start + 34 * MS), (3, Duration::ZERO));
        c.last[2] = 3;
        assert_eq!(c.next(2, ever, start + 34 * MS), (4, 6 * MS));
        // One that only looks finds nothing unless the tick is that near.
        assert_eq!(c.next(0, Duration::ZERO, start + 34 * MS), (4, 6 * MS));
        // Frames of another length count on from the last tick.
        c.set(20 * MS, start + 50 * MS);
        assert_eq!(c.next(2, ever, start + 55 * MS), (4, 15 * MS));
        assert_eq!(c.next(0, ever, start + 55 * MS), (3, Duration::ZERO));
    }

    #[test]
    fn unlimited_never_waits_below_120fps_and_caps_400fps_menus_with_zero_debt() {
        let start = Instant::now();
        let mut c = Clock { asked: SIXTIETH, cap_gen: 0, every: UNLIMITED_ENGINE_FLOOR, since: start, first: 0, last: [0; 3] };
        let ever = 1000 * MS;
        // 50 FPS gameplay (20 ms/frame): zero wait on every blocking flip.
        for i in 1..=10u64 {
            let now = start + Duration::from_millis(i * 20);
            let (tick, wait) = c.next(2, ever, now);
            assert_eq!(wait, Duration::ZERO);
            c.last[2] = tick;
        }
        // Switching to a 60 FPS cap resets tick anchor cleanly with zero debt.
        c.set(SIXTIETH, start + 200 * MS);
        assert_eq!(c.next(2, ever, start + 200 * MS).1, SIXTIETH);
        // Ultra-fast menu frame (2 ms after Unlimited start) waits to match the 120 Hz clock ceiling.
        c.set(UNLIMITED_ENGINE_FLOOR, start + 300 * MS);
        let (_, menu_wait) = c.next(2, ever, start + 302 * MS);
        assert!(menu_wait >= Duration::from_micros(6_000) && menu_wait <= UNLIMITED_ENGINE_FLOOR, "{menu_wait:?}");
    }

    #[test]
    fn a_frame_is_counted_where_it_begins() {
        static BEGAN: AtomicU64 = AtomicU64::new(0);
        let p = Pace::new(|| FrameCap::Fps(200), || 1, || None, |every| {
            assert_eq!(every, 5 * MS);
            BEGAN.fetch_add(1, Relaxed) + 1
        });
        p.set(16_667);
        // The engine's loop: it looks whether its frame may begin and begins it, and waits for the turn of the picture.
        let began = Instant::now();
        for n in 1..=10 {
            assert_eq!(p.wait(FRAME, 0, BEGINS_ANYWAY).1, Some(n));
            assert_eq!(p.wait(2, u32::MAX, 0), (true, None));
        }
        let took = began.elapsed();
        assert!(took >= 49 * MS && took < 90 * MS, "{took:?}");
        // One that only looks, and does not begin it.
        assert_eq!(p.wait(FRAME, 0, 0), (false, None));
        assert_eq!(BEGAN.load(Relaxed), 10);
        // And one that waits for it.
        assert_eq!(p.wait(FRAME, u32::MAX, 0), (true, Some(11)));
    }
}

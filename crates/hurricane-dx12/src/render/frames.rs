//! The engine's frames as the rest of the program counts them: which one it is at, how many a second the player wants at the most, whether the world
//! is drawn yet, and how fast they are shown.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{WaitOnAddress, WakeByAddressAll};

use super::slow::Slow;

/// Films, menus and the pictures while the game loads have a few hundred draws; the world has thousands.
const WORLD: u64 = 1000;
/// How often the log hears of the rate.
const SAID: Duration = Duration::from_secs(5);

/// Player frame-rate limit for the native renderer: uncapped (`Unlimited`) or an explicit display FPS cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameCap {
    Unlimited,
    Fps(u32),
}

/// Zero: unlimited (120 FPS engine-clock ceiling). Positive: explicit display FPS cap.
static CAP: AtomicU32 = AtomicU32::new(0);
/// Incremented whenever the player changes `frame_rate` so `Pace` discards stale pre-change `asked` values.
static CAP_GEN: AtomicU64 = AtomicU64::new(0);
/// Frame number through which stale `frames_every` commits from a live `frame_rate` edit are absorbed.
static LIVE_CAP_UNTIL: AtomicU64 = AtomicU64::new(0);
static BEGUN: AtomicU64 = AtomicU64::new(0);
static IN_THE_WORLD: AtomicBool = AtomicBool::new(false);
/// First presented frame included in the HUD's 1-minute `1% low` / frametime ring after
/// entering gameplay (excludes initial world-load / shader-compile stalls from pinning `1% 0`).
static WORLD_SINCE: AtomicU64 = AtomicU64::new(0);

/// Sets the frame-rate cap from here on (`Unlimited` or an explicit display FPS cap).
pub fn limit(cap: FrameCap) {
    let raw = match cap {
        FrameCap::Unlimited => 0,
        FrameCap::Fps(fps) => fps.clamp(1, 1000),
    };
    CAP.store(raw, Relaxed);
    CAP_GEN.fetch_add(1, Relaxed);
    let begun = BEGUN.load(Relaxed);
    if begun > 0 {
        LIVE_CAP_UNTIL.store(begun.saturating_add(6), Relaxed);
    }
}

pub(super) fn cap() -> FrameCap {
    match CAP.load(Relaxed) {
        0 => FrameCap::Unlimited,
        fps => FrameCap::Fps(fps),
    }
}

pub(super) fn cap_gen() -> u64 {
    CAP_GEN.load(Relaxed)
}

pub(super) fn in_live_cap_window() -> bool {
    let until = LIVE_CAP_UNTIL.load(Relaxed);
    until != 0 && BEGUN.load(Relaxed) <= until
}

/// Active display-to-base frame generation multiplier (`1` when FG is off, `2..=6` when active).
pub(super) fn active_fg_multiplier() -> u32 {
    crate::streamline::active_fg_ratio()
        .or_else(crate::fsrfg::active_fg_ratio)
        .map_or(1, |(ratio, _)| (ratio.round() as u32).clamp(1, 6))
}

/// Optional UI pacing floor for this frame: Start / Pause menu (30 FPS) or World Map (60 FPS)
/// (enabled by default; opt out via `LARP_PAUSE_FPS_CAP=0`).
pub(super) fn menu_cap_floor() -> Option<Duration> {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| {
        !std::env::var("LARP_PAUSE_FPS_CAP")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    });
    if !enabled || !world_drawn() {
        return None;
    }
    match hurricane_input::menu_fps_cap() {
        hurricane_input::MenuCap::Pause30 => {
            static PAUSE_HB: AtomicBool = AtomicBool::new(false);
            if !PAUSE_HB.load(Relaxed) && !PAUSE_HB.swap(true, Relaxed) {
                tracing::info!("PC renderer: Start/Pause menu 30 FPS cap active");
            }
            Some(super::pace::PAUSE_MENU_FLOOR)
        }
        hurricane_input::MenuCap::Map60 => {
            static MAP_HB: AtomicBool = AtomicBool::new(false);
            if !MAP_HB.load(Relaxed) && !MAP_HB.swap(true, Relaxed) {
                tracing::info!("PC renderer: World Map 60 FPS cap active");
            }
            Some(super::pace::MAP_FLOOR)
        }
        hurricane_input::MenuCap::None => None,
    }
}

/// The number of the frame the engine is at.
pub fn now() -> u64 {
    BEGUN.load(Relaxed)
}

/// The world has been drawn: the game is past its menus.
pub fn world_drawn() -> bool {
    IN_THE_WORLD.load(Relaxed)
}

/// A frame begins: its number.
pub(super) fn begins(_: Duration) -> u64 {
    crate::engine::draw_distance::frame();
    crate::engine::reflections::keep();
    crate::engine::rtultra::frame();
    crate::engine::texture_distance::frame();
    BEGUN.fetch_add(1, Relaxed) + 1
}

/// All draws since the start.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Total draws recorded since start (used by `cardawake`).
pub(super) fn total_draws() -> u64 {
    DRAWN.load(Relaxed)
}

/// A frame is over; `draws`: all since the start.
pub(super) fn ends(draws: u64) {
    let of_it = draws.saturating_sub(DRAWN.swap(draws, Relaxed));
    if of_it >= WORLD && !IN_THE_WORLD.swap(true, Relaxed) {
        WORLD_SINCE.store(SHOWN.all.load(Relaxed).saturating_add(2), Relaxed);
        if crate::panels::waiting::is_open() {
            crate::panels::waiting::over();
        }
    }
    super::cardawake::frame(of_it);
}

/// How many the window has shown.
pub(super) fn so_far() -> u64 {
    SHOWN.all.load(Relaxed)
}

/// Sleeps until it has shown more than `shown`, for `time` at the most; how many then (none: no more than that).
pub(super) fn next(shown: u64, time: Duration) -> Option<u64> {
    let until = Instant::now() + time;
    loop {
        let now = so_far();
        if now != shown {
            return Some(now);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        // (In whole milliseconds, and none would be no wait at all.)
        let left = (left.as_micros().div_ceil(1000)).min(1000) as u32;
        // SAFETY: the word, and what it was, for as long as the call takes. (It comes back at once if that is not what is there any more.)
        let _ = unsafe { WaitOnAddress(SHOWN.all.as_ptr().cast(), (&raw const shown).cast(), 8, Some(left)) };
    }
}

/// How long one takes lately (nought: nobody knows yet).
pub(super) fn usual() -> Duration {
    SHOWN.usual()
}

/// It shows another one.
pub(super) fn shown() {
    static RATE: Mutex<Option<Rate>> = Mutex::new(None);
    let (now, drawn) = (Instant::now(), DRAWN.load(Relaxed));
    let (past, slow) = {
        let mut rate = RATE.lock().unwrap_or_else(PoisonError::into_inner);
        let rate = rate.get_or_insert_with(|| Rate::from(now, Duration::ZERO, drawn));
        let (took, usual) = (now.saturating_duration_since(rate.last), SHOWN.usual());
        SHOWN.one(took);
        if world_drawn() {
            crate::engine::jobs::frame(took);
        }
        rate.slow.frame(so_far(), took, usual);
        let past = rate.one(now, drawn);
        let slow = if past.is_some() { rate.slow.told() } else { Vec::new() };
        (past, slow)
    };
    if super::card::is_amd() && !world_drawn() {
        tick_amd_startup_progress(now);
    }
    if let Some(past) = past {
        if let Some(notice) = larp_loader::script_guard_notice() {
            tracing::warn!("{notice}");
        }
        let memory = super::card::memory();
        tracing::info!("{past}{}", memory.map_or(String::new(), |memory| format!("; {}", super::card::memory_line(memory))));
        slow.iter().for_each(|long| tracing::info!("{long}"));
        let mut times: Vec<_> = SHOWN.back().take(past.frames as usize).map(ms).collect();
        crate::session::figures(&mut times, past.gone, past.draws, memory);
    }
}

fn ms(microseconds: u32) -> f32 {
    microseconds as f32 / 1000.0
}

#[derive(Default)]
struct AmdStartupUi {
    backlog_since: Option<Instant>,
    opened_by_us: bool,
    began: Option<Instant>,
    baseline_made: u64,
    last_update: Option<Instant>,
    skipped: bool,
}

/// Surfaces the "Preparing graphics programs" progress window during initial AMD grey-screen
/// startup compilation (when the engine queues hundreds of AMD-native shaders before the first
/// 3D world frame draws), instead of leaving the player staring at a silent grey screen.
fn tick_amd_startup_progress(now: Instant) {
    const SHOW_AFTER: Duration = Duration::from_secs(2);
    const UPDATE_EVERY: Duration = Duration::from_millis(200);
    const MIN_BACKLOG: u64 = 4;

    static UI: Mutex<Option<AmdStartupUi>> = Mutex::new(None);
    let mut guard = UI.lock().unwrap_or_else(PoisonError::into_inner);
    let st = guard.get_or_insert_with(AmdStartupUi::default);
    if st.skipped {
        return;
    }
    if st.last_update.is_some_and(|t| now.saturating_duration_since(t) < UPDATE_EVERY) {
        return;
    }
    st.last_update = Some(now);
    let (made, waiting) = super::pipeline_counts();
    if waiting < MIN_BACKLOG {
        st.backlog_since = None;
        if st.opened_by_us && waiting == 0 {
            st.opened_by_us = false;
            crate::panels::waiting::over();
        }
        return;
    }
    let since = *st.backlog_since.get_or_insert(now);
    if !st.opened_by_us && !crate::panels::waiting::is_open() {
        if now.saturating_duration_since(since) < SHOW_AFTER {
            return;
        }
        if crate::panels::waiting::open_topmost() {
            st.opened_by_us = true;
            st.began = Some(now);
            st.baseline_made = made;
            tracing::info!(
                made,
                waiting,
                "PC renderer: opened startup shader preparation window during AMD grey-screen backlog"
            );
        } else {
            return;
        }
    }
    if !st.opened_by_us {
        return;
    }
    let done_since = made.saturating_sub(st.baseline_made);
    let total = done_since.saturating_add(waiting).max(1);
    let part = (done_since as f32 / total as f32).clamp(0.0, 0.99);
    let left = st.began.and_then(|began| {
        let secs = now.saturating_duration_since(began).as_secs_f64();
        (done_since >= 4 && secs >= 1.5 && waiting > 0).then(|| {
            let rate = done_since as f64 / secs;
            Duration::from_secs_f64((waiting as f64 / rate).min(3600.0))
        })
    });
    crate::panels::waiting::at(part, left);
    match crate::panels::waiting::wish() {
        crate::panels::waiting::Wish::Wait => {}
        crate::panels::waiting::Wish::GoOn => {
            st.skipped = true;
            st.opened_by_us = false;
            crate::panels::waiting::over();
            tracing::info!("PC renderer: player dismissed startup AMD shader preparation window");
        }
        crate::panels::waiting::Wish::End => {
            st.opened_by_us = false;
            crate::panels::waiting::over();
            tracing::info!("the player closed the shader preparation window during AMD startup");
            crate::system::gone(0);
        }
    }
}

/// The frames the window has shown: how many, and how long the last of them took (microseconds), each in the place its number leaves over.
struct Shown {
    all: AtomicU64,
    took: [AtomicU32; 1 << 14],
}

static SHOWN: Shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };

impl Shown {
    /// One more. (One thread shows them.)
    fn one(&self, took: Duration) {
        let n = self.all.load(Relaxed);
        self.took[n as usize % self.took.len()].store(took.as_micros().try_into().unwrap_or(u32::MAX), Relaxed);
        self.all.store(n + 1, Relaxed);
        // SAFETY: only the address counts.
        unsafe { WakeByAddressAll(self.all.as_ptr().cast()) };
    }

    /// The one in the middle of the last ninety, by how long they took: a few long ones do not change that.
    fn usual(&self) -> Duration {
        let mut last = [0; 90];
        let n = self.back().zip(&mut last).map(|(took, to)| *to = took).count();
        if n < last.len() / 3 {
            return Duration::ZERO;
        }
        Duration::from_micros(u64::from(*last[..n].select_nth_unstable(n / 2).1))
    }

    /// How long they took, from the last one back. (The first is left out: nobody knows how long it took. So is the one whose place the next gets.)
    fn back(&self) -> impl Iterator<Item = u32> {
        let all = self.all.load(Relaxed);
        (all.saturating_sub(self.took.len() as u64 - 1).max(1)..all).rev().map(|n| self.took[n as usize % self.took.len()].load(Relaxed))
    }

    fn last_minute_from(&self, floor: u64) -> Vec<f32> {
        let all = self.all.load(Relaxed);
        let start = all.saturating_sub(self.took.len() as u64 - 1).max(floor.max(1));
        if start >= all {
            return Vec::new();
        }
        let mut gone = 0;
        let within = |&t: &u32| {
            let within = gone < 60_000_000u64;
            gone += u64::from(t);
            within
        };
        let mut times: Vec<_> = (start..all)
            .rev()
            .map(|n| self.took[n as usize % self.took.len()].load(Relaxed))
            .take_while(within)
            .map(ms)
            .collect();
        times.reverse();
        times
    }

    fn last_minute(&self) -> Vec<f32> {
        self.last_minute_from(WORLD_SINCE.load(Relaxed))
    }
}

/// How long the frames of the last minute took, in milliseconds, the oldest first. (Of very many the last.)
pub fn last_minute() -> Vec<f32> {
    SHOWN.last_minute()
}

/// How fast frames come.
struct Rate {
    since: Instant,
    last: Instant,
    /// The draws there had been when it began.
    drawn: u64,
    frames: u32,
    longest: Duration,
    /// How long one took in the time before (nought: nobody knows), and how many have taken more than twice that since: what a player feels.
    usual: Duration,
    long: u32,
    slow: Slow,
}

/// Some seconds of frames.
struct Past {
    frames: u32,
    gone: Duration,
    longest: Duration,
    long: u32,
    draws: u64,
}

impl std::fmt::Display for Past {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (each, longest) = (self.gone.as_secs_f64() / f64::from(self.frames), self.longest.as_secs_f64());
        write!(f, "{:.1} fps, {:.1} ms a frame, the longest {:.1} ms", 1.0 / each, each * 1000.0, longest * 1000.0)?;
        if self.long > 0 { write!(f, ", {} long", self.long) } else { Ok(()) }
    }
}

impl Rate {
    fn from(now: Instant, usual: Duration, drawn: u64) -> Rate {
        Rate { since: now, last: now, drawn, frames: 0, longest: Duration::ZERO, usual, long: 0, slow: Slow::default() }
    }

    /// Another frame, with so many draws since the start; what the last seconds were like, if it is time to say so.
    fn one(&mut self, now: Instant, drawn: u64) -> Option<Past> {
        let took = now.saturating_duration_since(self.last);
        // (The one it begins with took no time that anybody knows of.)
        self.frames += u32::from(now != self.since);
        self.last = now;
        self.longest = self.longest.max(took);
        self.long += u32::from(!self.usual.is_zero() && took > 2 * self.usual);
        let gone = now.saturating_duration_since(self.since);
        if gone < SAID || self.frames == 0 {
            return None;
        }
        let past = Past { frames: self.frames, gone, longest: self.longest, long: self.long, draws: drawn.saturating_sub(self.drawn) };
        *self = Rate { slow: std::mem::take(&mut self.slow), ..Rate::from(now, gone / past.frames, drawn) };
        Some(past)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_is_said_every_few_seconds_with_the_longest_frame() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut rate = Rate::from(start, Duration::ZERO, 700);
        // (Each frame has five draws.)
        let mut drawn = 700;
        let mut one = |rate: &mut Rate, now| {
            drawn += 5;
            rate.one(now, drawn).map(|past| (past.to_string(), past.frames, past.draws))
        };
        assert_eq!(one(&mut rate, start), None);
        // Twenty a second, one of them late. (Nobody knows yet what is usual.)
        let said: Vec<_> = (1..=97).map(|i| i * 50).chain([4990, 5000, 5050]).filter_map(|ms| one(&mut rate, at(ms))).collect();
        assert_eq!(said, [("19.8 fps, 50.5 ms a frame, the longest 140.0 ms".to_owned(), 99, 500)]);
        // The next count begins where that one ended, and knows what is usual.
        assert_eq!((rate.since, rate.frames, rate.usual), (at(5000), 1, Duration::from_millis(5000) / 99));
        let said: Vec<_> = [5140, 5200, 5310].into_iter().chain((7..=100).map(|i| 5010 + i * 50)).filter_map(|ms| one(&mut rate, at(ms))).collect();
        assert_eq!(said, [("19.6 fps, 51.1 ms a frame, the longest 110.0 ms, 1 long".to_owned(), 98, 490)]);
        assert_eq!(one(&mut rate, at(17000)), Some(("0.1 fps, 6990.0 ms a frame, the longest 6990.0 ms, 1 long".to_owned(), 1, 5)));
    }

    #[test]
    fn the_last_minute_is_kept_frame_by_frame() {
        let shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };
        let one = |ms| shown.one(Duration::from_millis(ms));
        assert!(shown.last_minute().is_empty());
        one(9000);
        assert!(shown.last_minute().is_empty(), "nobody knows how long the first took");
        [16, 17, 300].into_iter().for_each(one);
        assert_eq!(shown.last_minute(), [16.0, 17.0, 300.0]);
        // Seconds long each: no more of them than a minute has.
        (0..100).for_each(|_| one(7000));
        assert_eq!(shown.last_minute(), [7000.0; 9]);
        // Very fast ones: the last there is room for.
        (0..40_000).for_each(|i| one(1 + i / 39_999));
        let fast = shown.last_minute();
        assert_eq!((fast.len(), fast[0], fast[fast.len() - 1]), ((1 << 14) - 1, 1.0, 2.0));
    }

    #[test]
    fn world_since_floor_excludes_loading_stalls_from_last_minute() {
        let shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };
        let one = |ms| shown.one(Duration::from_millis(ms));
        one(100);
        one(269_684); // loading stall frame
        one(500); // transition frame
        let floor = shown.all.load(Relaxed);
        assert!(shown.last_minute_from(floor).is_empty());
        one(22);
        one(23);
        one(21);
        assert_eq!(shown.last_minute_from(floor), [22.0, 23.0, 21.0]);
    }

    #[test]
    fn what_is_usual_a_few_long_ones_do_not_change() {
        let shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };
        let some = |n, ms| (0..n).for_each(|_| shown.one(Duration::from_millis(ms)));
        some(30, 16);
        assert_eq!(shown.usual(), Duration::ZERO, "too few");
        some(1, 16);
        assert_eq!(shown.usual(), Duration::from_millis(16));
        some(20, 300);
        some(60, 17);
        assert_eq!(shown.usual(), Duration::from_millis(17));
        // It follows when they get longer for good.
        some(44, 40);
        assert_eq!(shown.usual(), Duration::from_millis(17));
        some(2, 40);
        assert_eq!(shown.usual(), Duration::from_millis(40));
    }

    #[test]
    fn who_waits_for_the_next_wakes_when_it_is_shown_or_late() {
        let shown = so_far();
        let began = Instant::now();
        assert_eq!(next(shown, Duration::from_millis(30)), None);
        assert!(began.elapsed() >= Duration::from_millis(30));
        let waits = std::thread::spawn(move || next(shown, Duration::from_secs(20)));
        std::thread::sleep(Duration::from_millis(20));
        SHOWN.one(Duration::from_millis(16));
        assert_eq!(waits.join().unwrap(), Some(shown + 1));
        assert_eq!(next(shown, Duration::ZERO), Some(shown + 1));
    }

    #[test]
    fn the_world_is_a_frame_of_many_draws() {
        for draws in [300, 900, 1899] {
            ends(draws);
            assert!(!world_drawn());
        }
        ends(2899);
        ends(2900);
        assert!(world_drawn());
        limit(FrameCap::Fps(75));
        assert_eq!(cap(), FrameCap::Fps(75));
        limit(FrameCap::Unlimited);
        assert_eq!(cap(), FrameCap::Unlimited);
    }
}

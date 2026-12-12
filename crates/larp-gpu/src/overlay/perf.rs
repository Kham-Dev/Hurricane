//! The performance panel, in a corner of the output: the title's frame rate and frame time over
//! the last second (with the rate frame generation presents at, while it runs, in brackets after
//! the title's) and a graph of the last frames' times, the same pair for the slowest hundredth and
//! thousandth of the last minute's frames and for its longest frame, how busy the card is and what
//! a frame copies, the process's and the card's memory (the card's as use / the limit of the kept
//! textures / budget), what of the card's memory each of the layer's pools holds
//! (`crate::hostmem`), and the host pipelines made and being made. F9 (`larp_hle`'s gameinput)
//! goes through its sizes: small (one line painted by [`super::painted`]: the rate, the frame time
//! and the 1 % low), medium (this panel, as text) and off. Shown from the start with
//! `LARP_PERF_OVERLAY` (`mini`, or `1` or `medium`). The settings menu, in the middle, shows
//! beside it.
//!
//! Hidden, a present reads one atomic here (and, at most every 50 ms, F9: [`poll_key`]). Shown, each of the title's frames at the host's present
//! notes its time ([`frame`]), and four times a second the panel is made anew from counts kept
//! elsewhere: atomics, the frame line's per-second figures ([`second`]) and the system's memory
//! queries; no lock of the submission path is taken.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

/// The panel's size: off, small or medium.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Off = 0,
    Small = 1,
    Medium = 2,
}

impl Size {
    pub fn of(n: u32) -> Size {
        match n % 3 {
            1 => Size::Small,
            2 => Size::Medium,
            _ => Size::Off,
        }
    }
}

/// Presses of F9 so far (the size is this modulo 3, [`Size::of`]), with the environment's start
/// size; [`UNREAD`] until the environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let start = match std::env::var("LARP_PERF_OVERLAY").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" => Size::Off,
        "mini" | "small" => Size::Small,
        _ => Size::Medium,
    };
    let _ = TOGGLES.compare_exchange(UNREAD, start as u32, Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// The panel's size now.
pub fn size() -> Size {
    Size::of(toggles())
}

/// Sources currently reporting F9 held: bit 0 = GetAsyncKeyState poll, bit 1 = WM_KEYDOWN.
/// Splitting the two sources guarantees F9 works even when a mod hook (e.g. ViceHook's
/// `blockGameInput`) zeroes `GetAsyncKeyState`, while never double-toggling when both fire.
const HELD_POLL: u8 = 1 << 0;
const HELD_WM: u8 = 1 << 1;
static HELD_BITS: AtomicU8 = AtomicU8::new(0);

/// Updates `mask` in `bits` and returns `true` only on the combined `0 -> non-zero` press edge.
fn update_held_bits(bits: &AtomicU8, mask: u8, held: bool) -> bool {
    let prev = if held {
        bits.fetch_or(mask, Ordering::AcqRel)
    } else {
        bits.fetch_and(!mask, Ordering::AcqRel)
    };
    held && prev == 0
}

/// F9 seen held or not by `GetAsyncKeyState` (gameinput or [`poll_key`]): a press shows the next size.
pub fn key(held: bool) {
    if update_held_bits(&HELD_BITS, HELD_POLL, held) {
        toggle();
    }
}

/// F9 seen via `WM_KEYDOWN` / `WM_KEYUP` / `WM_KILLFOCUS` directly on the game window.
/// Immune to process-wide `GetAsyncKeyState` detours while deduplicated against [`key`].
pub fn window_key(held: bool) {
    if held {
        static LOGGED_WM_F9: AtomicBool = AtomicBool::new(false);
        if !LOGGED_WM_F9.swap(true, Ordering::Relaxed) {
            tracing::info!("overlay: F9 handled via WM_KEYDOWN (immune to GetAsyncKeyState hooks)");
        }
    }
    if update_held_bits(&HELD_BITS, HELD_WM, held) {
        toggle();
    }
}

/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`]: the title does not
/// poll its input at every moment (at the start, while it loads), and a press then was lost. (A
/// press is held for longer than that, and the queries are system calls: not made at each present.)
fn poll_key() {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now - last < POLL_EVERY_MS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid() && GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid == std::process::id()
    };
    if ours {
        // SAFETY: as above.
        key(unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0);
    }
}

/// The time between two readings of F9 by [`poll_key`].
const POLL_EVERY_MS: u64 = 50;

/// The next size: small, medium, off, and small again.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a panel being made as it is hidden
    // is not shown after.
    let _sampler = sampler::lock();
    let now = Size::of(TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1));
    if now == Size::Off {
        super::hide_corner();
    }
    super::painted::sized(now);
}

/// Shows the panel at `size` from now on (the settings menu): as F9 would after enough presses.
pub fn set_size(size: Size) {
    let t = toggles();
    let _sampler = sampler::lock();
    let ahead = (size as u32 + 3 - t % 3) % 3;
    if ahead == 0 {
        return;
    }
    TOGGLES.store(t + ahead, Ordering::Release);
    if size == Size::Off {
        super::hide_corner();
    }
    super::painted::sized(size);
}

/// Frame generation now: frames shown for each of the title's (0: off), its name, whether it is
/// AMD's (one added to each), and whether Streamline presents the generated frames (our presents
/// then count only the title's).
pub(super) fn generation() -> (u32, &'static str, bool, bool) {
    if crate::slfg::live() {
        let n = crate::slfg::shown_per_frame();
        return if n > 1 { (n, "DLSS", false, true) } else { (0, "", false, true) };
    }
    match crate::dlssfg::running() {
        Some(g) => (
            crate::dlssfg::generated_each() + 1,
            g.name(),
            matches!(g, crate::dlssfg::Generator::Fsr | crate::dlssfg::Generator::Ditto),
            false,
        ),
        None => (0, "", false, false),
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), and the megabytes of title memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

/// The GPU busy share (%) from the last second, if available.
pub(super) fn busy_percent() -> Option<f32> {
    let v = f32::from_bits(BUSY.load(Ordering::Relaxed));
    v.is_finite().then_some(v)
}

/// Megabytes of title memory copied per frame over the last second, if available.
pub(super) fn copied_mb() -> Option<f32> {
    let v = f32::from_bits(COPIED.load(Ordering::Relaxed));
    v.is_finite().then_some(v)
}

pub(crate) use sampler::frame;

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame. Both F9
/// panels use the mean duration of the slowest fraction of title frames.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let one = count.div_ceil(100);
    let tenth = count.div_ceil(1000);
    let descending = |a: &f32, b: &f32| b.total_cmp(a);
    samples.select_nth_unstable_by(one - 1, descending);
    let tail = &mut samples[..one];
    tail.sort_unstable_by(descending);
    Some([tail.iter().sum::<f32>() / one as f32, tail[..tenth].iter().sum::<f32>() / tenth as f32, tail[0]])
}

#[cfg(test)]
#[test]
fn f9_two_source_dedup_survives_hooked_poll_without_double_toggle() {
    let bits = AtomicU8::new(0);

    // 1. WM_KEYDOWN arrives first, then GetAsyncKeyState poll sees it held -> 1 toggle.
    assert!(update_held_bits(&bits, HELD_WM, true));
    assert!(!update_held_bits(&bits, HELD_POLL, true));
    assert!(!update_held_bits(&bits, HELD_POLL, false));
    assert!(!update_held_bits(&bits, HELD_WM, false));
    assert_eq!(bits.load(Ordering::Relaxed), 0);

    // 2. GetAsyncKeyState poll arrives first, then WM_KEYDOWN -> 1 toggle.
    assert!(update_held_bits(&bits, HELD_POLL, true));
    assert!(!update_held_bits(&bits, HELD_WM, true));
    assert!(!update_held_bits(&bits, HELD_WM, false));
    assert!(!update_held_bits(&bits, HELD_POLL, false));
    assert_eq!(bits.load(Ordering::Relaxed), 0);

    // 3. Mod hook zeroes GetAsyncKeyState while WM_KEYDOWN fires, then unblocks while F9 still held -> 1 toggle.
    assert!(!update_held_bits(&bits, HELD_POLL, false));
    assert!(update_held_bits(&bits, HELD_WM, true));
    assert!(!update_held_bits(&bits, HELD_POLL, false));
    assert!(!update_held_bits(&bits, HELD_POLL, true));
    assert!(!update_held_bits(&bits, HELD_WM, false));
    assert!(!update_held_bits(&bits, HELD_POLL, false));
    assert_eq!(bits.load(Ordering::Relaxed), 0);

    // 4. Subsequent press fires cleanly again.
    assert!(update_held_bits(&bits, HELD_WM, true));
    // Focus loss (WM_KILLFOCUS) clears WM bit cleanly.
    assert!(!update_held_bits(&bits, HELD_WM, false));
    assert!(update_held_bits(&bits, HELD_POLL, true));
}

#[cfg(test)]
#[test]
fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
    for n in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
        let mut times: Vec<_> = (0..n).map(|i| (i * 37 % 53 + 5) as f32).collect();
        let got = frame_lows(times.iter().copied());
        if n < 100 {
            assert_eq!(got, None);
            continue;
        }
        times.sort_by(|a, b| b.total_cmp(a));
        let mean = |k: usize| times[..k].iter().sum::<f32>() / k as f32;
        assert_eq!(got, Some([mean(n.div_ceil(100)), mean(n.div_ceil(1000)), times[0]]));
    }
}

mod sampler {
    use std::sync::{Mutex, MutexGuard};

    use super::{Ordering, PRESENTS, Size, toggles};

    static GATE: Mutex<()> = Mutex::new(());

    pub(super) fn lock() -> MutexGuard<'static, ()> {
        GATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path). Both Small and Medium F9 panels are painted asynchronously on the
    /// background `larp-perf-panel` thread so the frame thread stays lock/query-free.
    pub(crate) fn frame() {
        super::poll_key();
        let size = Size::of(toggles());
        if size == Size::Off {
            return;
        }
        super::super::painted::frame(PRESENTS.load(Ordering::Relaxed));
    }
}

//! Counts save/load streaming-buffer timeouts in real time (at least the console's 3.33 s at
//! 30 FPS) rather than raw frame count, which shrinks to 0.4 s at 240 FPS and causes false
//! save failures under streaming load.
//!
//! `LARP_SAVE_WAIT=0` restores frame-counted timeouts.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const SWITCH: &str = "LARP_SAVE_WAIT";

const REQUEST: usize = 0x142_0E90;
const REQUEST_ENTRY: [u8; 5] = [0x41, 0x57, 0x41, 0x56, 0x56];
const REQUEST_END: (usize, [u8; 16]) = (
    0x142_0EEB,
    [0x8B, 0x05, 0x53, 0xE0, 0x79, 0x09, 0x01, 0xE8, 0x85, 0xED, 0x0F, 0x44, 0xC5, 0x89, 0x46, 0x04],
);
const GIVEN_UP: usize = 0x259_67D0;
const GIVEN_UP_ENTRY: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x20];
const GIVEN_UP_TEST: (usize, [u8; 11]) =
    (0x259_67E7, [0x8B, 0x05, 0x57, 0x87, 0x62, 0x08, 0x3B, 0x46, 0x04, 0x76, 0x0C]);
const FRAMES: usize = 0xABB_EF44;
const CONSOLE_FPS: u64 = 30;
const MOST: usize = 16;

fn console_ms(frames: u32) -> u64 {
    u64::from(frames) * 1000 / CONSOLE_FPS
}

struct Wait {
    handle: usize,
    last: u32,
    asked: Instant,
    least: Duration,
    said: bool,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Title,
    Wait(Option<Duration>),
}

struct Waits(Vec<Wait>);

impl Waits {
    fn asked(&mut self, handle: usize, last: u32, frames: u32, now: Instant) {
        self.0.retain(|w| w.handle != handle);
        if last == 0 || frames == 0 {
            return;
        }
        if self.0.len() >= MOST {
            self.0.remove(0);
        }
        let least = Duration::from_millis(console_ms(frames));
        self.0.push(Wait { handle, last, asked: now, least, said: false });
    }

    fn verdict(&mut self, handle: usize, last: u32, frame: u32, now: Instant) -> Verdict {
        let Some(wait) = self.0.iter_mut().find(|w| w.handle == handle && w.last == last) else {
            return Verdict::Title;
        };
        let waited = now.saturating_duration_since(wait.asked);
        if waited >= wait.least {
            return Verdict::Title;
        }
        let first = frame > last && !wait.said;
        wait.said |= first;
        Verdict::Wait(first.then_some(waited))
    }

    fn over(&mut self, handle: usize, last: u32, now: Instant) -> Option<Duration> {
        let at = self.0.iter().position(|w| w.handle == handle && w.last == last)?;
        Some(now.saturating_duration_since(self.0.swap_remove(at).asked))
    }
}

static WAITS: Mutex<Waits> = Mutex::new(Waits(Vec::new()));
static BASE: AtomicUsize = AtomicUsize::new(0);
static OWN_REQUEST: AtomicUsize = AtomicUsize::new(0);
static OWN_GIVEN_UP: AtomicUsize = AtomicUsize::new(0);

type Request = extern "system" fn(*mut u32, u64, u32, u32, u32) -> usize;
type GivenUp = extern "system" fn(*mut u32) -> u8;

extern "system" fn request(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) -> usize {
    // SAFETY: original verified function.
    let original: Request = unsafe { std::mem::transmute(OWN_REQUEST.load(Ordering::Acquire)) };
    let left = original(handle, bytes, kind, category, frames);
    if frames == 0 {
        return left;
    }
    // SAFETY: handle+4 was just written by `original`.
    let last = unsafe { handle.add(1).read() };
    WAITS.lock().unwrap_or_else(PoisonError::into_inner).asked(handle as usize, last, frames, Instant::now());
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(bytes, frames, at_least_ms = console_ms(frames), "save wait: tracking save buffer timeout in real time");
    }
    left
}

extern "system" fn given_up(handle: *mut u32) -> u8 {
    // SAFETY: original verified function.
    let original: GivenUp = unsafe { std::mem::transmute(OWN_GIVEN_UP.load(Ordering::Acquire)) };
    // SAFETY: caller's handle.
    let last = unsafe { handle.add(1).read() };
    if last == 0 {
        return original(handle);
    }
    // SAFETY: aligned title global frame counter.
    let frame = unsafe { (BASE.load(Relaxed).wrapping_add(FRAMES) as *const u32).read_volatile() };
    let verdict = if frame < last {
        Verdict::Title
    } else {
        WAITS.lock().unwrap_or_else(PoisonError::into_inner).verdict(handle as usize, last, frame, Instant::now())
    };
    if let Verdict::Wait(first) = verdict {
        if let Some(waited) = first {
            tracing::info!(
                waited_ms = waited.as_millis() as u64,
                "save wait: extending high-FPS save memory wait to match console duration ({SWITCH}=0 disables)"
            );
        }
        return 0;
    }
    let answer = original(handle);
    if answer != 0 {
        let waited = WAITS.lock().unwrap_or_else(PoisonError::into_inner).over(handle as usize, last, Instant::now());
        tracing::warn!(waited_ms = waited.map(|w| w.as_millis() as u64), "save wait: title gave up waiting for save memory");
    }
    answer
}

unsafe fn known(base: usize) -> bool {
    let same = |at: usize, code: &[u8]| {
        // SAFETY: mapped image code.
        unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == code }
    };
    same(REQUEST, &REQUEST_ENTRY)
        && same(REQUEST_END.0, &REQUEST_END.1)
        && same(GIVEN_UP, &GIVEN_UP_ENTRY)
        && same(GIVEN_UP_TEST.0, &GIVEN_UP_TEST.1)
}

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("save wait: disabled ({SWITCH}=0)");
        return Ok(());
    }
    // SAFETY: verified image bytes.
    if !unsafe { known(base) } {
        return Err("save wait code does not match expected bytes".into());
    }
    BASE.store(base, Relaxed);
    // SAFETY: verified function prologues with no RIP-relative operands.
    unsafe {
        larp_loader::detour(base + REQUEST, &REQUEST_ENTRY, &[], request as *const () as usize, &OWN_REQUEST)
            .and_then(|()| larp_loader::detour(base + GIVEN_UP, &GIVEN_UP_ENTRY, &[], given_up as *const () as usize, &OWN_GIVEN_UP))
    }
    .map_err(|e| format!("save wait detour: {e}"))?;
    tracing::info!("save wait: real-time save timeout guard installed ({SWITCH}=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HANDLE: usize = 0x1000;
    const ASKED: u32 = 100;

    fn gives_up_after(fps: u32) -> u64 {
        let zero = Instant::now();
        let mut waits = Waits(Vec::new());
        let last = 5_000 + ASKED;
        waits.asked(HANDLE, last, ASKED, zero);
        (1..100_000u32)
            .find_map(|n| {
                let ms = u64::from(n) * 1000 / u64::from(fps);
                let now = zero + Duration::from_millis(ms);
                let title = waits.verdict(HANDLE, last, 5_000 + n, now) == Verdict::Title;
                (title && 5_000 + n > last).then_some(ms)
            })
            .expect("given up")
    }

    #[test]
    fn high_fps_keeps_console_wait_duration() {
        for fps in [60, 120, 240] {
            let ms = gives_up_after(fps);
            assert!((3333..=3334 + 1000 / u64::from(fps)).contains(&ms), "{fps}: {ms}");
        }
        assert_eq!(gives_up_after(30), 101 * 1000 / 30);
    }

    #[test]
    fn frame_counter_rip_offsets_match() {
        for (at, code) in [(REQUEST_END.0, &REQUEST_END.1[..6]), (GIVEN_UP_TEST.0, &GIVEN_UP_TEST.1[..6])] {
            let away = i32::from_le_bytes([code[2], code[3], code[4], code[5]]);
            assert_eq!((at + 6).wrapping_add_signed(away as isize), FRAMES);
        }
    }
}

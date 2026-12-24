//! Short lock-free look-ahead on the simulation worker pools before sleeping.
//!
//! Hardware `xperf` traces showed the 13 simulation workers executing thousands
//! of ~20 us micro-jobs per frame and immediately calling `WaitForSingleObject`
//! whenever a queue briefly empties, forcing producers to cross into Ring 0 via
//! `SetEvent`. Keeping a worker marked active while peeking its primary and
//! fallback ring queues for a brief window (`LARP_JOB_LOOK`, default 30 us; `0`
//! disables) eliminates the majority of sleep/wake round-trips on the critical
//! path.

use std::arch::x86_64::{_mm_pause, _rdtsc};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const CALL_POP_JOB: usize = 0x0221_C25C;
const ORIGINAL_CALL: [u8; 5] = [0xE8, 0x8F, 0x17, 0xB8, 0x02];
const POP_JOB_TARGET: usize = 0x04D9_D9F0;

type PopJobFn = unsafe extern "system" fn(*const Pool) -> usize;

#[repr(C)]
struct Pool {
    _workers: usize,
    queues: *const Queue,
    _number: u32,
    count: u32,
    last: i32,
    _left: AtomicU32,
    runs: AtomicU32,
    _pad0: u32,
    _helped_by: *const Pool,
    second: *const Pool,
    _pad1: usize,
}
const _: () = assert!(size_of::<Pool>() == 0x40);

#[repr(C)]
struct Queue {
    put: AtomicU32,
    taken: AtomicU32,
    _places: [AtomicU32; 0x1800],
}
const _: () = assert!(size_of::<Queue>() == 0x6008);

impl Pool {
    #[inline]
    fn queues(&self) -> &[Queue] {
        if self.queues.is_null() || self.last < 0 {
            return &[];
        }
        // SAFETY: title allocates its pool ring queues once for process lifetime.
        unsafe { std::slice::from_raw_parts(self.queues, self.last as usize + 1) }
    }

    #[inline]
    fn has_pending(&self) -> bool {
        self.queues()
            .iter()
            .any(|q| q.put.load(Relaxed) != q.taken.load(Relaxed))
    }
}

struct Config {
    max_ticks: u64,
    max_workers: u32,
}

#[repr(align(128))]
struct PaddedU32(AtomicU32);

static TAKE_FN: AtomicUsize = AtomicUsize::new(0);
static CONFIG: OnceLock<Config> = OnceLock::new();
static LOOKING: PaddedU32 = PaddedU32(AtomicU32::new(0));
static FOUND: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn rdtsc() -> u64 {
    // SAFETY: x86_64 target always provides RDTSC.
    unsafe { _rdtsc() }
}

fn calibrate_ticks_per_us() -> u64 {
    let start = Instant::now();
    let t0 = rdtsc();
    while start.elapsed() < Duration::from_millis(2) {
        std::hint::spin_loop();
    }
    let dt_us = start.elapsed().as_secs_f64() * 1e6;
    let t1 = rdtsc();
    ((t1.saturating_sub(t0)) as f64 / dt_us.max(1.0)).max(1.0) as u64
}

fn parse_config(raw: Option<&str>) -> Option<(u32, u32)> {
    let raw = raw?.trim();
    if raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("false") || raw == "0" {
        return Some((0, 64));
    }
    let (us_str, workers_str) = match raw.split_once('x') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (raw, None),
    };
    let micros = us_str.parse::<u32>().ok().filter(|&m| m <= 1000)?;
    let workers = match workers_str {
        Some(w) => w.parse::<u32>().ok()?,
        None => 64,
    };
    Some((micros, workers))
}

unsafe extern "system" fn pop_with_lookahead(pool: *const Pool) -> usize {
    // SAFETY: `TAKE_FN` stores the verified original pop-job routine.
    let take: PopJobFn = unsafe { std::mem::transmute(TAKE_FN.load(Relaxed)) };
    // SAFETY: called directly from the verified title call site with a live `Pool`.
    let job = unsafe { take(pool) };
    if job != 0 || pool.is_null() {
        return job;
    }
    // SAFETY: checked non-null; points to title's persistent pool descriptor.
    let p = unsafe { &*pool };
    if p.count <= 1 {
        return 0;
    }
    let Some(cfg) = CONFIG.get() else {
        return 0;
    };
    if cfg.max_ticks == 0 {
        return 0;
    }
    let mut found = 0usize;
    if LOOKING.0.fetch_add(1, Relaxed) < cfg.max_workers {
        // SAFETY: title's secondary fallback pool pointer (or null).
        let second = unsafe { p.second.as_ref() };
        let start = rdtsc();
        loop {
            for from in [Some(p), second].into_iter().flatten() {
                if from.has_pending() {
                    // SAFETY: verified pop function.
                    found = unsafe { take(from) };
                    if found != 0 {
                        break;
                    }
                }
            }
            if found != 0
                || rdtsc().saturating_sub(start) >= cfg.max_ticks
                || p.runs.load(Relaxed) == 0
            {
                break;
            }
            for _ in 0..8 {
                _mm_pause();
            }
        }
        if found != 0 {
            let n = FOUND.fetch_add(1, Relaxed) + 1;
            if n == 1 || n == 100_000 || (n >= 1_000_000 && n % 1_000_000 == 0) {
                tracing::info!(
                    found = n,
                    missed = MISSED.load(Relaxed),
                    "joblook: worker look-ahead heartbeat"
                );
            }
        } else {
            MISSED.fetch_add(1, Relaxed);
        }
    }
    LOOKING.0.fetch_sub(1, Relaxed);
    found
}

/// # Safety
/// `base` must be the mapped title image matching `hash`, before title threads start.
pub(super) unsafe fn install(hash: &str, base: usize) {
    if hash != BUILD {
        return;
    }
    let raw = std::env::var("LARP_JOB_LOOK").ok();
    let (micros, max_workers) = match parse_config(raw.as_deref()) {
        Some(v) => v,
        None => {
            if let Some(bad) = &raw {
                tracing::warn!(raw = %bad, "joblook: invalid LARP_JOB_LOOK (expected microseconds[xworkers]); using default 30us");
            }
            (30, 64)
        }
    };
    if micros == 0 {
        tracing::info!("joblook: disabled via LARP_JOB_LOOK=0");
        return;
    }
    let ticks_per_us = calibrate_ticks_per_us();
    let _ = CONFIG.set(Config {
        max_ticks: u64::from(micros).saturating_mul(ticks_per_us),
        max_workers,
    });
    TAKE_FN.store(base + POP_JOB_TARGET, Release);
    // SAFETY: exact build hash and 5-byte call displacement verified by `call_site`.
    match unsafe {
        larp_loader::call_site(
            base + CALL_POP_JOB,
            &ORIGINAL_CALL,
            pop_with_lookahead as *const () as usize,
        )
    } {
        Ok(()) => {
            tracing::info!(
                micros,
                max_workers,
                ticks_per_us,
                "joblook: simulation worker look-ahead active (LARP_JOB_LOOK=0 disables)"
            );
        }
        Err(error) => {
            tracing::warn!(%error, "joblook: call site mismatch, left untouched");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_displacement_matches_pop_job_target() {
        assert_eq!(ORIGINAL_CALL[0], 0xE8);
        let rel = i32::from_le_bytes(ORIGINAL_CALL[1..].try_into().unwrap());
        assert_eq!((CALL_POP_JOB + 5).wrapping_add_signed(rel as isize), POP_JOB_TARGET);
    }

    #[test]
    fn parses_env_config() {
        assert_eq!(parse_config(Some("0")), Some((0, 64)));
        assert_eq!(parse_config(Some("off")), Some((0, 64)));
        assert_eq!(parse_config(Some("30")), Some((30, 64)));
        assert_eq!(parse_config(Some("25x8")), Some((25, 8)));
        assert_eq!(parse_config(Some("2000")), None);
        assert_eq!(parse_config(None), None);
    }
}

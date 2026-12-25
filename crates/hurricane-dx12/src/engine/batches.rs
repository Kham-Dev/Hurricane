//! Expands the engine's batch job pool for PC workloads.
//!
//! When work is split across jobs, a batch descriptor is allocated from a fixed pool
//! sized for console hardware where workers never contend with background apps.
//! Under heavy PC load or screen sharing/streaming, exhausting that pool aborts at `+0x8F67E7`.
//! Scaling the pool (`LARP_JOBPOOL_SCALE`, default 4x; 0/1/off disables) prevents exhaustion.
use std::sync::atomic::{AtomicUsize, Ordering::*};

/// Call site querying pool capacity and its target size-lookup function.
const ASKS: usize = 0x05AD_A160;
const CALL: [u8; 5] = [0xE8, 0xDB, 0x4D, 0x5F, 0xFF];
const SIZES: usize = 0x050C_EF40;
/// Identifier of the batch job descriptor pool.
const POOL: u32 = 0x2B86_8553;
/// Byte size of one batch descriptor.
const NOTE: u64 = 0x9660;

const USUAL: u32 = 4;
const MOST_TIMES: u32 = 64;
const MOST: u32 = 4096;

type Sizes = extern "system" fn(usize, u32, u32, u32) -> u32;
static ENGINES: AtomicUsize = AtomicUsize::new(0);

fn times(text: Option<&str>) -> Result<u32, String> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(USUAL);
    };
    if text.eq_ignore_ascii_case("off") {
        return Ok(1);
    }
    text.parse::<u32>()
        .map(|n| n.clamp(1, MOST_TIMES))
        .map_err(|_| format!("LARP_JOBPOOL_SCALE={text} is not a number in 0..={MOST_TIMES}; using {USUAL}"))
}

fn larger(notes: u32, times: u32) -> u32 {
    notes.saturating_mul(times).min(MOST).max(notes)
}

fn wanted() -> u32 {
    times(std::env::var("LARP_JOBPOOL_SCALE").ok().as_deref()).unwrap_or(USUAL)
}

extern "system" fn size(table: usize, buckets: u32, pool: u32, usual: u32) -> u32 {
    // SAFETY: calls the original size-lookup function with identical arguments.
    let engine: Sizes = unsafe { std::mem::transmute(ENGINES.load(Acquire)) };
    let its = engine(table, buckets, pool, usual);
    if pool != POOL {
        return its;
    }
    let ours = larger(its, wanted());
    tracing::info!(
        "the engine: room for {ours} batches of jobs at once instead of {its} ({:.1} MiB)",
        (u64::from(ours) * NOTE) as f64 / f64::from(1 << 20)
    );
    ours
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    match times(std::env::var("LARP_JOBPOOL_SCALE").ok().as_deref()) {
        Ok(1) => return Ok(()),
        Ok(_) => {}
        Err(why) => tracing::warn!("{why}"),
    }
    ENGINES.store(base + SIZES, Release);
    // SAFETY: by contract; our wrapper matches the callee signature.
    unsafe { larp_loader::call_site(base + ASKS, &CALL, size as *const () as usize) }
        .map_err(|e| format!("the engine: the room for batches at +{ASKS:#x}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_targets_the_pool_size_lookup() {
        let far = i32::from_le_bytes(CALL[1..].try_into().unwrap());
        assert_eq!((ASKS + CALL.len()).wrapping_add_signed(far as isize), SIZES);
    }

    #[test]
    fn scales_by_requested_multiplier() {
        assert_eq!([None, Some(""), Some("2"), Some(" 64 "), Some("900")].map(times), [4, 4, 2, 64, 64].map(Ok));
        assert_eq!([Some("0"), Some("1"), Some("OFF")].map(times), [1; 3].map(Ok));
        assert!(times(Some("many")).is_err() && times(Some("-2")).is_err());
        assert_eq!([larger(100, 4), larger(100, 1), larger(2000, 4), larger(5000, 4), larger(u32::MAX, 2)], [400, 100, 4096, 5000, u32::MAX]);
    }

    #[test]
    fn only_scales_the_batch_pool() {
        extern "system" fn engine(table: usize, buckets: u32, _pool: u32, usual: u32) -> u32 {
            assert_eq!((table, buckets), (0x1234, 7));
            usual + 99
        }
        ENGINES.store(engine as *const () as usize, Release);
        assert_eq!(size(0x1234, 7, POOL ^ 1, 1), 100);
        assert_eq!(size(0x1234, 7, POOL, 1), larger(100, wanted()));
    }
}

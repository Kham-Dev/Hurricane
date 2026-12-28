//! Expanded pools for active world objects (`3,000` vs `1,500`) and named engine entries (`60,000` vs `40,000`).
//!
//! Distant world objects use compact proxies and expand into the active-object pool as the camera
//! approaches; exhausting either pool terminates the engine immediately. Expanding both pools at
//! startup avoids pool-exhaustion crashes during heavy streaming and dense areas (~0.3 MiB extra).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

/// Call site where the engine queries its pool table for the active-object pool size.
const AT: usize = 0x05BB_10E0;
const ASKS: [u8; 5] = [0xE8, 0x5B, 0xDE, 0x51, 0xFF]; // call +0x50cef40
/// Active-object pool capacity (handle slot index has 17 bits).
const PLACES: u32 = 3000;

/// Call site where the engine queries its pool table for the named-entries pool size.
const NAMED_AT: usize = 0x05DC_1020;
const NAMED_ASKS: [u8; 5] = [0xE8, 0x1B, 0xDF, 0x30, 0xFF]; // call +0x50cef40
/// Named-entries pool capacity (handle slot index has 16 bits, `0xfffe` ends free list).
const NAMED_PLACES: u32 = 60_000;

/// Global pointers to both pools and their `count` / `used` field offsets.
const POOL: usize = 0x098F_1478;
const NAMED_POOL: usize = 0x098D_26A0;
const COUNT: usize = 0xC;
const USED: usize = 0x10;

static BASE: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicU32 = AtomicU32::new(0);
static EVER: AtomicU32 = AtomicU32::new(0);
static NAMED_EVER: AtomicU32 = AtomicU32::new(0);

/// Returns `(used, capacity)` for the pool at `base + pool`, or `None` before it is initialized.
///
/// # Safety
/// `base` is where the title image is mapped.
unsafe fn used(base: usize, pool: usize) -> Option<(u32, u32)> {
    // SAFETY: by contract; once initialized, the engine keeps both pool descriptors for the session.
    unsafe {
        let pool = (*((base + pool) as *const AtomicUsize)).load(Relaxed);
        let at = |field: usize| (*((pool + field) as *const AtomicU32)).load(Relaxed);
        (pool != 0).then(|| (at(USED), at(COUNT)))
    }
}

/// Samples current pool high-water marks once per frame.
pub(super) fn look() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: `base` was validated and stored by `install`.
    if let Some((used, _)) = unsafe { used(base, POOL) } {
        MOST.fetch_max(used, Relaxed);
        EVER.fetch_max(used, Relaxed);
    }
    // SAFETY: as above.
    if let Some((used, _)) = unsafe { used(base, NAMED_POOL) } {
        NAMED_EVER.fetch_max(used, Relaxed);
    }
}

/// Formats periodic pool utilization telemetry for the session log.
pub(crate) fn line() -> Option<String> {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return None;
    }
    // SAFETY: `base` was validated and stored by `install`.
    let (now, of) = unsafe { used(base, POOL) }?;
    let most = MOST.swap(0, Relaxed).max(now);
    // SAFETY: as above.
    let named = unsafe { used(base, NAMED_POOL) }.map_or_else(String::new, |(now, of)| format!("; named entries: {now} of {of}, peak {}", NAMED_EVER.load(Relaxed).max(now)));
    Some(format!("active world objects: {now} of {of}, recent peak {most}, session peak {}{named}", EVER.load(Relaxed).max(most)))
}

/// Encodes `mov eax, places`.
const fn says(places: u32) -> [u8; 5] {
    let n = places.to_le_bytes();
    [0xB8, n[0], n[1], n[2], n[3]]
}

/// # Safety
/// The title image is mapped at `base` and no engine thread is executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract; target call bytes are compared before patching.
    unsafe { super::change(base, AT, &ASKS, &says(PLACES), "active world object pool capacity") }?;
    // SAFETY: as above.
    unsafe { super::change(base, NAMED_AT, &NAMED_ASKS, &says(NAMED_PLACES), "named entries pool capacity") }?;
    BASE.store(base, Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn pool_capacity_patches_encode_cleanly() {
        assert_eq!(super::says(super::PLACES), [0xB8, 0xB8, 0x0B, 0, 0]);
        const { assert!(super::PLACES > 1500 && super::PLACES < 0x1_FFFE) };
        let by = i32::from_le_bytes(super::ASKS[1..].try_into().unwrap());
        assert_eq!((super::AT + 5).wrapping_add_signed(by as isize), 0x050C_EF40);
        assert_eq!(super::says(super::NAMED_PLACES), [0xB8, 0x60, 0xEA, 0, 0]);
        const { assert!(super::NAMED_PLACES > 40_000 && super::NAMED_PLACES < 0xFFFE) };
        let by = i32::from_le_bytes(super::NAMED_ASKS[1..].try_into().unwrap());
        assert_eq!((super::NAMED_AT + 5).wrapping_add_signed(by as isize), 0x050C_EF40);
    }

    #[test]
    fn pool_usage_is_read_from_descriptor() {
        let pool = [0u32, 0, 0x730, 3000, 1234, 0];
        let mut address = 0usize;
        // SAFETY: constructs a synthetic base matching `super::POOL`.
        let used = |address: &usize| unsafe { super::used((address as *const usize as usize).wrapping_sub(super::POOL), super::POOL) };
        assert_eq!(used(&address), None);
        address = pool.as_ptr() as usize;
        assert_eq!(used(&address), Some((1234, 3000)));
    }
}

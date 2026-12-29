//! Caps the frame-rate value reported to scripts when running uncapped (`+0x3e87e6e`).
//!
//! When no frame limit is set, the engine reports `1000` to scripts, causing script
//! frame timers to wait far longer than expected at real PC frame rates. Returning
//! `60` when the queried value exceeds `300` keeps script pacing accurate without
//! changing the actual renderer frame limit.
//! Disable with `LARP_SCRIPT_RATE=0`.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

const BLOCK: usize = 0x03e8_7e66;
const BLOCK_CODE: [u8; 22] = [
    0x48, 0x89, 0xF9, 0xE8, 0xD2, 0xCC, 0x17, 0xFC,
    0xE8, 0x5D, 0x77, 0x02, 0x00,
    0x48, 0x8B, 0x4E, 0x08,
    0x48, 0x98, 0x48, 0x89, 0x01,
];
const ASKS: usize = 0x03e8_7e6e;
const ASKS_CODE: [u8; 5] = [0xE8, 0x5D, 0x77, 0x02, 0x00];
const RATE: usize = 0x03ea_f5d0;
const RATE_CODE: [u8; 14] = [
    0x8B, 0x05, 0xD6, 0x8E, 0xA4, 0x05,
    0xC5, 0xFA, 0x10, 0x0D, 0x36, 0xA8, 0x2A, 0x02,
];

const HIGHEST_CAP: i32 = 300;
const REPORTED_UNCAPPED: i32 = 60;

static TITLE_RATE: AtomicUsize = AtomicUsize::new(0);

fn clamp_reported(asked: i32) -> i32 {
    if asked > HIGHEST_CAP { REPORTED_UNCAPPED } else { asked }
}

unsafe extern "system" fn reported_rate() -> i32 {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    // SAFETY: TITLE_RATE points at the byte-verified zero-arg engine getter.
    let asked = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn() -> i32>(TITLE_RATE.load(Relaxed))()
    };
    let clamped = clamp_reported(asked);
    if !LOGGED.swap(true, Relaxed) {
        tracing::info!("the engine: script frame-rate query reported {clamped} (engine had {asked})");
    }
    clamped
}

/// Installs the script frame-rate reporting clamp at `+0x3e87e6e`.
///
/// # Safety
/// The title image is mapped at `base` and no worker executes it yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_SCRIPT_RATE").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("the engine: script frame-rate clamp disabled (LARP_SCRIPT_RATE=0)");
        return Ok(());
    }
    // SAFETY: readable code pages inside the mapped title image.
    let matches = |at: usize, bytes: &[u8]| unsafe {
        std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes
    };
    if !matches(BLOCK, &BLOCK_CODE) || !matches(RATE, &RATE_CODE) {
        return Err("script frame-rate query bytes differ from expected".to_owned());
    }
    TITLE_RATE.store(base.wrapping_add(RATE), Relaxed);
    // SAFETY: direct call site verified verbatim above.
    unsafe {
        larp_loader::call_site(
            base.wrapping_add(ASKS),
            &ASKS_CODE,
            reported_rate as *const () as usize,
        )
        .map_err(|e| format!("script frame-rate call at +{ASKS:#x}: {e}"))?;
    }
    tracing::info!("the engine: script frame-rate clamp installed (+{ASKS:#x})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_target_matches_rate_getter() {
        let rel = i32::from_le_bytes(ASKS_CODE[1..].try_into().unwrap());
        assert_eq!((ASKS + 5).wrapping_add_signed(rel as isize), RATE);
        assert_eq!(BLOCK_CODE[ASKS - BLOCK..][..5], ASKS_CODE);
    }

    #[test]
    fn explicit_caps_pass_through_and_uncapped_reports_60() {
        assert_eq!(
            [0, 30, 40, 60, 120, 240, 300, 1000].map(clamp_reported),
            [0, 30, 40, 60, 120, 240, 300, 60]
        );
    }
}

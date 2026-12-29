//! Low-tier ray-tracing moving-object corner budget (`LARP_RT_ROOM`).
//!
//! At Low RT structure quality (level 0), the engine reserves room for
//! 1,048,576 moving-object corners per frame (`0x10_0000`), while Medium and
//! High reserve 3,145,728 (`0x30_0000`) and Ultra reserves 6,291,456
//! (`0x60_0000`). Cars and characters allocate their corners here every frame
//! via `TAKE_CORNERS`; the first object that does not fit fills the counter up
//! so later objects (including fallback proxies) are omitted from ray-traced
//! reflections until space returns.
//!
//! Bumping only level 0's corner count to Medium's 3,145,728 adds 40 MiB of
//! VRAM (`12 + 4 + 4 = 20` bytes per corner across the engine's buffers made
//! right after `SETUP`) while leaving Medium, High, Ultra, and all BVH pool
//! sizes untouched. `LARP_RT_ROOM=0` keeps the engine default.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const SETUP: usize = 0x0325_E740;
const CALL: usize = 0x00BF_B0D8;
const CALL_BYTES: [u8; 5] = [0xE8, 0x63, 0x36, 0x66, 0x02];
const _: () = assert!(CALL + 5 + 0x0266_3663 == SETUP);

/// Per-frame moving-object corner budget written by `SETUP`.
const CORNERS: usize = 0x0842_07DC;
/// Takes `(corners, geometries) -> whether there was room`.
const TAKE_CORNERS: usize = 0x0007_51C0;
/// Stock Low and Medium/High corner counts.
const LOW: u32 = 0x10_0000;
const MEDIUM: u32 = 0x30_0000;

/// Verified retail bytes covering both values `SETUP` writes, both buffer
/// allocations after `SETUP`, the allocator check, and its counter updates.
const CORNERS_CODE: &[(usize, &[u8])] = &[
    (0x0325_E759, &[0xC7, 0x05, 0x79, 0x20, 0x1C, 0x05, 0x00, 0x00, 0x10, 0x00]),
    (0x0325_E7D0, &[0xC7, 0x05, 0x02, 0x20, 0x1C, 0x05, 0x00, 0x00, 0x30, 0x00]),
    (0x00BF_B18E, &[0x8B, 0x15, 0x48, 0x56, 0x82, 0x07]),
    (0x00BF_B1FC, &[0x8B, 0x1D, 0xDA, 0x55, 0x82, 0x07]),
    (
        TAKE_CORNERS,
        &[
            0x03, 0x0D, 0x46, 0x87, 0x39, 0x08, 0x8B, 0x05, 0x10, 0xB6, 0x3A, 0x08, 0x39, 0xC1,
            0x76, 0x08, 0x89, 0x05, 0x36, 0x87, 0x39, 0x08,
        ],
    ),
    (0x04EE_032A, &[0x8B, 0x3D, 0xDC, 0xD5, 0x52, 0x03]),
    (0x04EE_03B0, &[0x03, 0x7E, 0x1C, 0x89, 0x3D, 0x53, 0xD5, 0x52, 0x03]),
];

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static FIRST_SETUP_LOGGED: AtomicBool = AtomicBool::new(false);

fn enabled(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return true;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "1" | "on" | "true" | "yes" => true,
        "0" | "off" | "false" | "no" | "stock" => false,
        _ => {
            tracing::warn!("RT corner room: ignoring unknown LARP_RT_ROOM={raw:?}; keeping enabled");
            true
        }
    }
}

/// Returns the moving-object corner room for `level`, given the engine's `own` value.
fn corners(level: u32, own: u32) -> u32 {
    if level == 0 && own == LOW { MEDIUM } else { own }
}

unsafe extern "system" fn setup(level: u32) {
    let base = IMAGE.load(Ordering::Acquire);
    // SAFETY: calls the original `SETUP` on its thread; the buffers are allocated right after.
    unsafe {
        let original: unsafe extern "system" fn(u32) = std::mem::transmute(base + SETUP);
        original(level);
        let room = (base + CORNERS) as *mut u32;
        let own = room.read();
        let now = corners(level, own);
        if now != own {
            room.write(now);
            tracing::info!(
                level,
                from = own,
                to = now,
                "the engine: RT corner room bumped at Low ({own} -> {now}, +40 MiB VRAM)"
            );
            FIRST_SETUP_LOGGED.store(true, Ordering::Relaxed);
        } else if !FIRST_SETUP_LOGGED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                level,
                corners = own,
                "the engine: RT corner room hook active (kept engine value)"
            );
        }
    }
}

/// Installs the Low-tier moving-object corner room hook at `CALL` unless `LARP_RT_ROOM=0`.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !enabled(std::env::var("LARP_RT_ROOM").ok().as_deref()) {
        tracing::info!("the engine: RT corner room kept at engine default (LARP_RT_ROOM=0)");
        return Ok(());
    }
    // SAFETY: `base` is the mapped retail image before any title code executes.
    let actual = unsafe { std::slice::from_raw_parts((base + CALL) as *const u8, CALL_BYTES.len()) };
    if actual != CALL_BYTES {
        return Err(format!("unexpected call bytes at +{CALL:#x}: {actual:02x?}"));
    }
    for &(rva, code) in CORNERS_CODE {
        // SAFETY: same mapped image guarantee.
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) };
        if got != code {
            return Err(format!("unexpected code at +{rva:#x}"));
        }
    }
    IMAGE.store(base, Ordering::Release);
    // SAFETY: verified call bytes and unstarted image; `call_site` handles >2 GiB trampolines.
    unsafe { larp_loader::call_site(base + CALL, &CALL_BYTES, setup as *const () as usize) }
        .map_err(|e| format!("hook at +{CALL:#x}: {e}"))?;
    tracing::info!("the engine: RT corner room ready (Low: {LOW} -> {MEDIUM}, LARP_RT_ROOM=0 for default)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_parses_default_and_overrides() {
        assert!(enabled(None));
        assert!(enabled(Some("")));
        assert!(enabled(Some("1")));
        assert!(enabled(Some("on")));
        assert!(enabled(Some("true")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("off")));
        assert!(!enabled(Some("false")));
        assert!(!enabled(Some("stock")));
        assert!(enabled(Some("bogus")));
    }

    #[test]
    fn low_alone_gets_mediums_room_for_corners() {
        assert_eq!([0, 1, 2, 3, 4].map(|level| corners(level, LOW)), [MEDIUM, LOW, LOW, LOW, LOW]);
        // Never alters unexpected or already larger engine values.
        assert_eq!([0, MEDIUM, 0x60_0000].map(|own| corners(0, own)), [0, MEDIUM, 0x60_0000]);
    }
}

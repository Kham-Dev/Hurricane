//! Native NPC/Ped and Vehicle population density multipliers, build 1.0.2.1 only
//! (`ped_density` / `LARP_PED_DENSITY`, `vehicle_density` / `LARP_VEHICLE_DENSITY`).
//!
//! No ViceHook or external `.asi` scripts required — changes apply live in the
//! F10 menu and from `settings.ini` / `Khamcity.exe`.
//!
//! Verified against `game_scarlett_master.exe` (Xbox Series 1.0.2.1, BLAKE3
//! `b99f876b74d4a77f`):
//! - `0x0062F310` (`CPedPopulation` per-frame multiplier resetter): resets
//!   `0x06DD5880..0x06DD589C` to `1.0f`; we also seed the scenario ped
//!   multiplier (`0x06DD588C`) to `ped_scale()` so scripts using `vminss`
//!   can still suppress scenario peds to `0.0` during missions.
//! - `0x04ED4F00` (ambient ped density getter): `[0x6DD5880] * [0x6DD5870]`.
//! - `0x000E9F40` (secondary ped density getter): `[0x6DD5884] * [0x6DD5878]`.
//! - `0x0513F300` (random traffic vehicle density getter): multiplies the
//!   title's per-frame/persistent vehicle factors and clamps with `vminss`,
//!   then we multiply the result by `vehicle_scale()` so values > 1.0 raise
//!   traffic above 100% while mission clears (`0.0`) remain `0.0`.
//! - `0x04F566A0` (parked vehicle density getter): same post-multiply by
//!   `vehicle_scale()`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use larp_loader::{detour, replace};

/// The first 16 hex digits of build 1.0.2.1's BLAKE3 hash.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

pub const MIN_SCALE: f32 = 0.0;
pub const MAX_SCALE: f32 = 2.0;

// Verified RVAs in `game_scarlett_master.exe` (build 1.0.2.1).
const RVA_PED_RESETTER: usize = 0x0062_F310;
const RVA_AMBIENT_PED_GETTER: usize = 0x04ED_4F00;
const RVA_PED_GETTER_2: usize = 0x000E_9F40;
const RVA_RANDOM_VEH_GETTER: usize = 0x0513_F300;
const RVA_PARKED_VEH_GETTER: usize = 0x04F5_66A0;

// Verified global float RVAs in `.data` / `.bss`.
const RVA_PED_BASE_MULT_0: usize = 0x06DD_5870;
const RVA_PED_BASE_MULT_1: usize = 0x06DD_5878;
const RVA_PED_FRAME_ARRAY: usize = 0x06DD_5880; // 8 floats: +0x00 ambient, +0x04 ped2, +0x0C scenario
const RVA_PED_FRAME_MULT_0: usize = 0x06DD_5880;
const RVA_PED_FRAME_MULT_1: usize = 0x06DD_5884;
const RVA_PED_SCENARIO_MULT: usize = 0x06DD_588C;

// Exact entry bytes verified on disk against `game_scarlett_master.exe` 1.0.2.1.
// `0x0062F310`: vbroadcastss ymm0, [0x5FC6ED8]; vmovups [0x6DD5880], ymm0 (17 bytes)
const PED_RESETTER_ENTRY: [u8; 17] = [
    0xC4, 0xE2, 0x7D, 0x18, 0x05, 0xBF, 0x7B, 0x99, 0x05,
    0xC5, 0xFC, 0x11, 0x05, 0x5F, 0x65, 0x7A, 0x06,
];
// `0x04ED4F00`: vmovss xmm0, [0x6DD5880]; vmulss xmm0, xmm0, [0x6DD5870]; ret (17 bytes)
const AMBIENT_PED_ENTRY: [u8; 17] = [
    0xC5, 0xFA, 0x10, 0x05, 0x78, 0x09, 0xF0, 0x01,
    0xC5, 0xFA, 0x59, 0x05, 0x60, 0x09, 0xF0, 0x01,
    0xC3,
];
// `0x000E9F40`: vmovss xmm0, [0x6DD5884]; vmulss xmm0, xmm0, [0x6DD5878]; ret (17 bytes)
const PED_GETTER2_ENTRY: [u8; 17] = [
    0xC5, 0xFA, 0x10, 0x05, 0x3C, 0xB9, 0xCE, 0x06,
    0xC5, 0xFA, 0x59, 0x05, 0x28, 0xB9, 0xCE, 0x06,
    0xC3,
];
// `0x0513F300`: vmovss xmm0, [0xA4A7D14] (8 bytes, RIP-rel disp32 at offset 4)
const RANDOM_VEH_ENTRY: [u8; 8] = [0xC5, 0xFA, 0x10, 0x05, 0x0C, 0x8A, 0x36, 0x05];
// `0x04F566A0`: vmovss xmm0, [0xA4A7D20] (8 bytes, RIP-rel disp32 at offset 4)
const PARKED_VEH_ENTRY: [u8; 8] = [0xC5, 0xFA, 0x10, 0x05, 0x78, 0x16, 0x55, 0x05];

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static PED_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static VEH_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static RANDOM_VEH_ORIG: AtomicUsize = AtomicUsize::new(0);
static PARKED_VEH_ORIG: AtomicUsize = AtomicUsize::new(0);
static PED_HOOKED: AtomicBool = AtomicBool::new(false);
static VEH_HOOKED: AtomicBool = AtomicBool::new(false);

// One-time diagnostic execution heartbeats (logged on first runtime call).
static HEARTBEAT_PED_RESET: AtomicBool = AtomicBool::new(false);
static HEARTBEAT_PED_GET: AtomicBool = AtomicBool::new(false);
static HEARTBEAT_VEH_GET: AtomicBool = AtomicBool::new(false);

fn sanitize_scale(scale: Option<f32>) -> f32 {
    match scale {
        Some(v) if v.is_finite() => v.clamp(MIN_SCALE, MAX_SCALE),
        _ => 1.0,
    }
}

fn apply_scale(raw: f32, scale: f32) -> f32 {
    if !raw.is_finite() {
        return raw;
    }
    raw * scale
}

/// Sets the live NPC / pedestrian density multiplier (`None` = 1.0 / 100%).
pub fn set_ped(scale: Option<f32>) {
    let clamped = sanitize_scale(scale);
    PED_SCALE_BITS.store(clamped.to_bits(), Ordering::Release);
}

/// Sets the live vehicle / traffic density multiplier (`None` = 1.0 / 100%).
pub fn set_vehicle(scale: Option<f32>) {
    let clamped = sanitize_scale(scale);
    VEH_SCALE_BITS.store(clamped.to_bits(), Ordering::Release);
}

pub fn ped_scale() -> f32 {
    f32::from_bits(PED_SCALE_BITS.load(Ordering::Acquire))
}

pub fn vehicle_scale() -> f32 {
    f32::from_bits(VEH_SCALE_BITS.load(Ordering::Acquire))
}

pub fn ped_status() -> String {
    if PED_HOOKED.load(Ordering::Acquire) {
        format!("live ({:.0}%)", ped_scale() * 100.0)
    } else {
        "build 1.0.2.1 only".to_owned()
    }
}

pub fn vehicle_status() -> String {
    if VEH_HOOKED.load(Ordering::Acquire) {
        format!("live ({:.0}%)", vehicle_scale() * 100.0)
    } else {
        "build 1.0.2.1 only".to_owned()
    }
}

unsafe extern "C" fn ped_reset_hook() {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    let scale = ped_scale();
    // SAFETY: `base` is the validated build 1.0.2.1 mapped image; original code
    // writes 8 f32s (`1.0f`) to `base + 0x06DD_5880` via `vmovups`.
    unsafe {
        let arr = (base + RVA_PED_FRAME_ARRAY) as *mut [f32; 8];
        arr.write_unaligned([1.0; 8]);
        let scenario = (base + RVA_PED_SCENARIO_MULT) as *mut f32;
        scenario.write_unaligned(scale);
    }
    if !HEARTBEAT_PED_RESET.load(Ordering::Relaxed) && !HEARTBEAT_PED_RESET.swap(true, Ordering::Relaxed) {
        tracing::info!(
            ped_scale = scale,
            "density: ped per-frame resetter hook heartbeat executed"
        );
    }
}

unsafe extern "C" fn ambient_ped_hook() -> f32 {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    // SAFETY: verified global f32 slots in build 1.0.2.1.
    let raw = unsafe {
        let frame = ((base + RVA_PED_FRAME_MULT_0) as *const f32).read_unaligned();
        let persist = ((base + RVA_PED_BASE_MULT_0) as *const f32).read_unaligned();
        frame * persist
    };
    let scale = ped_scale();
    let result = apply_scale(raw, scale);
    if !HEARTBEAT_PED_GET.load(Ordering::Relaxed) && !HEARTBEAT_PED_GET.swap(true, Ordering::Relaxed) {
        tracing::info!(
            raw,
            scale,
            result,
            "density: ambient ped density getter hook heartbeat executed"
        );
    }
    result
}

unsafe extern "C" fn ped_getter2_hook() -> f32 {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    // SAFETY: verified global f32 slots in build 1.0.2.1.
    let raw = unsafe {
        let frame = ((base + RVA_PED_FRAME_MULT_1) as *const f32).read_unaligned();
        let persist = ((base + RVA_PED_BASE_MULT_1) as *const f32).read_unaligned();
        frame * persist
    };
    apply_scale(raw, ped_scale())
}

unsafe extern "C" fn random_veh_hook() -> f32 {
    let orig_addr = RANDOM_VEH_ORIG.load(Ordering::Acquire);
    // SAFETY: `RANDOM_VEH_ORIG` is published by `detour::detour` before the entry jump.
    let orig: unsafe extern "C" fn() -> f32 = unsafe { std::mem::transmute(orig_addr) };
    let raw = unsafe { orig() };
    let scale = vehicle_scale();
    let result = apply_scale(raw, scale);
    if !HEARTBEAT_VEH_GET.load(Ordering::Relaxed) && !HEARTBEAT_VEH_GET.swap(true, Ordering::Relaxed) {
        tracing::info!(
            raw,
            scale,
            result,
            "density: vehicle density getter hook heartbeat executed"
        );
    }
    result
}

unsafe extern "C" fn parked_veh_hook() -> f32 {
    let orig_addr = PARKED_VEH_ORIG.load(Ordering::Acquire);
    // SAFETY: `PARKED_VEH_ORIG` is published by `detour::detour` before the entry jump.
    let orig: unsafe extern "C" fn() -> f32 = unsafe { std::mem::transmute(orig_addr) };
    let raw = unsafe { orig() };
    apply_scale(raw, vehicle_scale())
}

/// Installs the native NPC/Ped and Vehicle population density hooks for build
/// 1.0.2.1 (`blake3_hex`). Every entry sequence is byte-verified before patching.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("density: not build 1.0.2.1, ped_density and vehicle_density options stay inactive");
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);

    let mut ped_ok = 0u32;
    let mut veh_ok = 0u32;

    // SAFETY: verified function entry bytes and ABI for build 1.0.2.1 before title start.
    unsafe {
        match replace(base + RVA_PED_RESETTER, &PED_RESETTER_ENTRY, ped_reset_hook as *const () as usize) {
            Ok(()) => ped_ok += 1,
            Err(e) => tracing::warn!(error = %e, "density: ped resetter hook skipped"),
        }
        match replace(base + RVA_AMBIENT_PED_GETTER, &AMBIENT_PED_ENTRY, ambient_ped_hook as *const () as usize) {
            Ok(()) => ped_ok += 1,
            Err(e) => tracing::warn!(error = %e, "density: ambient ped getter hook skipped"),
        }
        match replace(base + RVA_PED_GETTER_2, &PED_GETTER2_ENTRY, ped_getter2_hook as *const () as usize) {
            Ok(()) => ped_ok += 1,
            Err(e) => tracing::warn!(error = %e, "density: ped getter 2 hook skipped"),
        }
        match detour(
            base + RVA_RANDOM_VEH_GETTER,
            &RANDOM_VEH_ENTRY,
            &[4],
            random_veh_hook as *const () as usize,
            &RANDOM_VEH_ORIG,
        ) {
            Ok(()) => veh_ok += 1,
            Err(e) => tracing::warn!(error = %e, "density: random vehicle getter hook skipped"),
        }
        match detour(
            base + RVA_PARKED_VEH_GETTER,
            &PARKED_VEH_ENTRY,
            &[4],
            parked_veh_hook as *const () as usize,
            &PARKED_VEH_ORIG,
        ) {
            Ok(()) => veh_ok += 1,
            Err(e) => tracing::warn!(error = %e, "density: parked vehicle getter hook skipped"),
        }
    }

    PED_HOOKED.store(ped_ok > 0, Ordering::Release);
    VEH_HOOKED.store(veh_ok > 0, Ordering::Release);
    tracing::info!(
        ped_hooks = ped_ok,
        vehicle_hooks = veh_ok,
        ped_scale = ped_scale(),
        vehicle_scale = vehicle_scale(),
        "density: population density hooks installed (F10 + settings.ini)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_scale_clamps_and_defaults_safely() {
        assert_eq!(sanitize_scale(None), 1.0);
        assert_eq!(sanitize_scale(Some(f32::NAN)), 1.0);
        assert_eq!(sanitize_scale(Some(f32::INFINITY)), 1.0);
        assert_eq!(sanitize_scale(Some(-0.5)), 0.0);
        assert_eq!(sanitize_scale(Some(0.0)), 0.0);
        assert_eq!(sanitize_scale(Some(0.5)), 0.5);
        assert_eq!(sanitize_scale(Some(1.0)), 1.0);
        assert_eq!(sanitize_scale(Some(1.5)), 1.5);
        assert_eq!(sanitize_scale(Some(2.0)), 2.0);
        assert_eq!(sanitize_scale(Some(5.0)), 2.0);
    }

    #[test]
    fn apply_scale_preserves_mission_zero_and_scales_above_one() {
        // Mission traffic/ped clear (0.0) stays 0.0 even when density is 200%.
        assert_eq!(apply_scale(0.0, 2.0), 0.0);
        assert_eq!(apply_scale(1.0, 0.0), 0.0);
        assert_eq!(apply_scale(1.0, 1.0), 1.0);
        assert_eq!(apply_scale(1.0, 1.5), 1.5);
        assert_eq!(apply_scale(1.0, 2.0), 2.0);
        assert_eq!(apply_scale(0.8, 0.5), 0.4);
        assert!(apply_scale(f32::NAN, 1.5).is_nan());
    }

    #[test]
    fn entry_byte_lengths_and_rip_offsets_fit_detour_limits() {
        // larp_loader::detour accepts 5..=19 bytes.
        for slice in [
            PED_RESETTER_ENTRY.as_slice(),
            AMBIENT_PED_ENTRY.as_slice(),
            PED_GETTER2_ENTRY.as_slice(),
            RANDOM_VEH_ENTRY.as_slice(),
            PARKED_VEH_ENTRY.as_slice(),
        ] {
            assert!((5..=19).contains(&slice.len()), "len {}", slice.len());
        }
        // Verify RIP-relative target math for the two detoured vehicle getters:
        let rand_disp = i32::from_le_bytes(RANDOM_VEH_ENTRY[4..8].try_into().unwrap());
        assert_eq!((RVA_RANDOM_VEH_GETTER + 8).wrapping_add_signed(rand_disp as isize), 0x0A4A_7D14);
        let park_disp = i32::from_le_bytes(PARKED_VEH_ENTRY[4..8].try_into().unwrap());
        assert_eq!((RVA_PARKED_VEH_GETTER + 8).wrapping_add_signed(park_disp as isize), 0x0A4A_7D20);
        // Verify RIP-relative target math for the two ped getters:
        let ped0_a = i32::from_le_bytes(AMBIENT_PED_ENTRY[4..8].try_into().unwrap());
        let ped0_b = i32::from_le_bytes(AMBIENT_PED_ENTRY[12..16].try_into().unwrap());
        assert_eq!((RVA_AMBIENT_PED_GETTER + 8).wrapping_add_signed(ped0_a as isize), RVA_PED_FRAME_MULT_0);
        assert_eq!((RVA_AMBIENT_PED_GETTER + 16).wrapping_add_signed(ped0_b as isize), RVA_PED_BASE_MULT_0);
        let ped1_a = i32::from_le_bytes(PED_GETTER2_ENTRY[4..8].try_into().unwrap());
        let ped1_b = i32::from_le_bytes(PED_GETTER2_ENTRY[12..16].try_into().unwrap());
        assert_eq!((RVA_PED_GETTER_2 + 8).wrapping_add_signed(ped1_a as isize), RVA_PED_FRAME_MULT_1);
        assert_eq!((RVA_PED_GETTER_2 + 16).wrapping_add_signed(ped1_b as isize), RVA_PED_BASE_MULT_1);
        // Verify RIP-relative target math for PedResetter:
        let one_disp = i32::from_le_bytes(PED_RESETTER_ENTRY[5..9].try_into().unwrap());
        let arr_disp = i32::from_le_bytes(PED_RESETTER_ENTRY[13..17].try_into().unwrap());
        assert_eq!((RVA_PED_RESETTER + 9).wrapping_add_signed(one_disp as isize), 0x05FC_6ED8);
        assert_eq!((RVA_PED_RESETTER + 17).wrapping_add_signed(arr_disp as isize), RVA_PED_FRAME_ARRAY);
    }
}

//! Traces car-paint reflections at full internal resolution instead of half resolution
//! when `full_reflections` (`LARP_FULL_REFLECTIONS=1`) is enabled.
//!
//! Includes a safety ceiling (`MOST_POINTS = 2960 * 1664`) on AMD GPUs so 4K native
//! sessions stay on half-size reflections and never hit a `0x887A0006` device hang.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use larp_loader::callhook::{self, Regs};

const ROWS: usize = 0x06B4_D760;
const ROW: usize = 0x100;
const HALVED: usize = 0x20;
const FINE: usize = 2;
const HAS: [u32; 3] = [1, 1, 1];
const GETS: [u32; 3] = [0, 1, 1];
/// Engine flag byte: `1` selects the half-res-only reflection path; `0` allows full-res solid layer.
const SWITCH: usize = 0x06B4_DF58;
const MAKES_NOW: usize = 0x0876_E10C;
const QUALITY: usize = 0x58;
const FREES: usize = 0x0358_D170;
const FREES_BEGINS: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const TEXTURES: usize = 0x0876_E640;
const SHARED: [usize; 6] = [0, 1, 2, 4, 5, 6];

/// Maximum internal pixel count safe for full-res solid reflections on AMD GPUs (2960 x 1664).
const MOST_POINTS: u64 = 2960 * 1664;

fn has_room(output: (u32, u32), part: f32) -> bool {
    let [w, h] = [output.0, output.1].map(|side| (f64::from(side) * f64::from(part.clamp(0.0, 1.0))).ceil() as u64);
    w * h <= MOST_POINTS
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static WHOLE: AtomicBool = AtomicBool::new(false);
static LAST: AtomicU32 = AtomicU32::new(0);

/// Invoked from [`super::reflection_tiles`] at the entry of `+0x1EEA9E0` before the engine
/// rebuilds reflection resources, composing cleanly on its single detour.
pub(super) fn before_makes(reset: usize) {
    if !ACTIVE.load(Acquire) || reset == 0 {
        return;
    }
    let base = BASE.load(Relaxed);
    // SAFETY: engine globals and function argument inspected at hook entry while MAKES_NOW == 1.
    unsafe {
        if ((base + MAKES_NOW) as *const u8).read() != 1 {
            return;
        }
        let quality = ((reset + QUALITY) as *const i32).read().clamp(0, 3) as usize;
        let halved = ((base + ROWS + quality * ROW + HALVED) as *const [u32; 3]).read();
        let whole = halved[0] == 0;
        if whole {
            ((base + SWITCH) as *mut u8).write_volatile(0);
        } else if WHOLE.load(Relaxed) {
            ((base + SWITCH) as *mut u8).write_volatile(1);
        }
        WHOLE.store(whole, Release);
        if LAST.swap(quality as u32 + 1, Relaxed) != quality as u32 + 1 {
            tracing::info!(
                "reflections: quality={quality} halved={halved:?} car_paint={}",
                if whole { "full" } else { "half" }
            );
        }
    }
}

/// Re-asserts the full-resolution switch each frame in case engine settings overwrite it.
pub(crate) fn keep() {
    if WHOLE.load(Acquire) {
        // SAFETY: engine byte; `WHOLE` is only set after `BASE` is initialized and validated.
        unsafe { ((BASE.load(Relaxed) + SWITCH) as *mut u8).write_volatile(0) };
    }
}

fn once(textures: &mut [u64; 16]) -> usize {
    let (traced, ends) = textures.split_at_mut(8);
    let shared = SHARED
        .into_iter()
        .filter(|&i| traced[i] != 0 && traced[i] == ends[i])
        .collect::<Vec<_>>();
    shared.iter().for_each(|&i| traced[i] = 0);
    shared.len()
}

unsafe extern "C" fn frees(_: *mut Regs) {
    // SAFETY: engine's reflection texture table, accessed synchronously on the freeing thread.
    once(unsafe { &mut *((BASE.load(Relaxed) + TEXTURES) as *mut [u64; 16]) });
}

fn bytes(numbers: [u32; 3]) -> [u8; 12] {
    let mut out = [0; 12];
    out.chunks_exact_mut(4)
        .zip(numbers)
        .for_each(|(to, n)| to.copy_from_slice(&n.to_le_bytes()));
    out
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !crate::settings::full_reflections() {
        return Ok(());
    }
    let (output, part) = (
        crate::settings::output().unwrap_or((3840, 2160)),
        crate::settings::drawn_part().unwrap_or(1.0),
    );
    if !has_room(output, part)
        && std::env::var_os("LARP_FULL_REFLECTIONS_ANY_SIZE").is_none_or(|v| v != "1")
    {
        tracing::warn!(
            "reflections: keeping half-resolution car reflections ({part:.2} of {output:?} exceeds safe full-res reflection budget)"
        );
        return Ok(());
    }
    // SAFETY: engine global byte validated before patching.
    if unsafe { ((base + SWITCH) as *const u8).read() } != 1 {
        return Err("the engine: reflection resize switch has unexpected initial byte".into());
    }
    BASE.store(base, Relaxed);
    // SAFETY: byte-checked hook and quality table patch before engine threads start.
    // `+0x1EEA9E0` is already detoured by `reflection_tiles`, which calls `before_makes`.
    unsafe {
        callhook::hook_entry(base + FREES, &FREES_BEGINS, frees)
            .map_err(|e| format!("the engine: reflection free hook: {e}"))?;
        super::change(base, ROWS + FINE * ROW + HALVED, &bytes(HAS), &bytes(GETS), "full reflection layer size")?;
    }
    ACTIVE.store(true, Release);
    tracing::info!("reflections: full-resolution car paint reflections active");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_textures_are_cleared_once() {
        let mut t = [0u64; 16];
        (t[0], t[8], t[1], t[9], t[3], t[11], t[6], t[14]) = (1, 1, 2, 3, 4, 4, 5, 5);
        assert_eq!(once(&mut t), 2);
        assert_eq!(t, [0, 2, 0, 4, 0, 0, 0, 0, 1, 3, 0, 4, 0, 0, 5, 0]);
        assert_eq!(once(&mut t), 0);
    }

    #[test]
    fn four_k_native_is_clamped_for_stability() {
        assert!(has_room((2560, 1440), 1.0));
        assert!(has_room((3840, 2160), 0.77));
        assert!(has_room((3840, 2160), 2.0 / 3.0));
        assert!(!has_room((3840, 2160), 1.0));
    }

    #[test]
    fn keep_and_before_makes_are_noops_when_inactive() {
        keep();
        before_makes(0);
        before_makes(0x1000);
    }
}

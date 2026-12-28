//! `LARP_RT_FAR_OBJECTS` (off by default; `1`: enabled): cars and people enter ray-traced
//! reflections from farther away (`1.0` degree instead of `1.5`–`2.0` degrees).
//!
//! The engine adds a moving object to the ray-traced scene once its radius fills a threshold
//! angle from the camera (2.0° at Low, 1.5° at Medium–Ultra; ~75–100 m for a car). Its fifth
//! internal tier uses 1.0° (~150 m for a car). This hook clamps only the two moving-object
//! slots in the angle table after the engine fills it on startup or quality change, leaving
//! static geometry angles, distances, and pool sizes untouched.
use std::sync::atomic::{AtomicUsize, Ordering::*};

const JUMP: usize = 0x5C1_364D;
const JUMP_CODE: [u8; 5] = [0xe9, 0x5e, 0x01, 0x00, 0x00];
const FILL: usize = 0x5C1_37B0;
const _: () = assert!(JUMP + 5 + 0x15e == FILL);
const SCENE: usize = 0x852_7DC8;
const TABLE: usize = 0x140;
/// Moving-object angle entries (near + far moving objects).
const MOVING: [usize; 2] = [9, 10];
/// Fifth-tier angle threshold in degrees.
const ANGLE: f32 = 1.0;

const GUARDS: &[(usize, &[u8])] = &[
    (JUMP, &JUMP_CODE),
    (FILL, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20]),
    (0x07B_5750, &[0x48, 0x8d, 0x81, 0x40, 0x01, 0x00, 0x00, 0xc3]),
    (0x326_208E, &[0xc5, 0x7a, 0x10, 0x86, 0xd4, 0x02, 0x00, 0x00]),
    (0x326_2126, &[0xc5, 0xfa, 0x10, 0x86, 0xd8, 0x02, 0x00, 0x00]),
];

static BASE: AtomicUsize = AtomicUsize::new(0);

fn enabled() -> bool {
    std::env::var("LARP_RT_FAR_OBJECTS").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn farther(own: f32) -> f32 {
    if own > ANGLE { ANGLE } else { own }
}

unsafe extern "system" fn fill(tier: u32) {
    let base = BASE.load(Acquire);
    // SAFETY: invokes the original angle-table builder on its own thread, then clamps only the two moving-object entries.
    unsafe {
        let original: unsafe extern "system" fn(u32) = std::mem::transmute(base + FILL);
        original(tier);
        let scene = ((base + SCENE) as *const usize).read();
        if scene == 0 {
            return;
        }
        for kind in MOVING {
            let at = (scene + TABLE + kind * 4) as *mut f32;
            at.write(farther(at.read()));
        }
    }
}

/// # Safety
/// The title image is mapped at `base` and no engine thread is executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    for &(rva, code) in GUARDS {
        // SAFETY: title image mapped at `base` for the full code section.
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) };
        if got != code {
            return Err(format!("other code at title+{rva:#x}"));
        }
    }
    BASE.store(base, Release);
    // SAFETY: tail-jump site validated against `JUMP_CODE`; `fill` matches the target signature.
    unsafe { larp_loader::jmp_site(base + JUMP, &JUMP_CODE, fill as *const () as usize) }.map_err(|e| e.to_string())?;
    tracing::info!("ray tracing: moving objects enter reflections from {ANGLE} degree on");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_nearer_than_the_engine_has_it() {
        assert_eq!([2.0, 1.5, 1.0, 0.5, 0.0].map(farther), [1.0, 1.0, 1.0, 0.5, 0.0]);
        assert!(farther(f32::NAN).is_nan());
    }
}

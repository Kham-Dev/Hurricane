//! How much of the scene the engine takes up while the player aims.
//!
//! What is loaded and drawn is chosen by distances that grow with the zoom, and by a margin on top of that for the first ten frames of aiming. So
//! each pull of the trigger brought in a lot at once, and letting go of it again, which showed as long frames. Here an aim over the shoulder leaves
//! the distances as they are, and so does the way back from its zoom. A scope (narrower than 35 degrees) has the engine's own.
//!
//! (Native DX12 aim-selection prefetch guard.) `LARP_SKIP_AIM_PREFETCH=0`: the engine's own distances.
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::time::Instant;

/// The engine's factor for a zoom (`fn(f32) -> f32`), and where the scene's choice asks for it.
const FACTOR: usize = 0x329_8360;
const ASKS: (usize, [u8; 5]) = (0x3E5_7405, [0xE8, 0x56, 0x0F, 0x44, 0xFF]);
/// Where it writes the margin of the first frames.
const MARGIN: (usize, [u8; 8]) = (0x3E5_7433, [0xC5, 0xFA, 0x11, 0x05, 0xCD, 0x23, 0xE1, 0x02]);
/// 1 while the player aims. (The engine reads it right behind that call.)
const AIMS: usize = 0x98D_7819;

const IDLE: u64 = 0;
const AIMING: u64 = u64::MAX;
// The native scale reached 1.0 after 374-382 ms in the three recorded exits.
// A paused or replaced camera must not keep the restriction indefinitely.
const MAX_RETURN_US: u64 = 400_000;

// The same camera runs on different workers. The single word is either a
// sentinel above or an absolute deadline. No timer can fire after re-aiming.
#[derive(Default)]
struct Selection(AtomicU64);

impl Selection {
    fn sample(&self, aim: u8, fov: f32, native: f32, now_us: u64) -> f32 {
        let mut old = self.0.load(Relaxed);
        loop {
            let next = if aim == 1 {
                AIMING
            } else if aim != 0
                || !fov.is_finite()
                || fov < 35.0
                || !native.is_finite()
                || native <= 1.0
            {
                IDLE
            } else if old == AIMING && fov < 40.0 {
                // Only the falling edge starts a window. The short zoom
                // releases as before. Crossing 40 on the way out is normal.
                now_us + MAX_RETURN_US
            } else if old != AIMING && now_us < old {
                old
            } else {
                IDLE
            };
            if old != next {
                if let Err(actual) = self.0.compare_exchange_weak(old, next, Relaxed, Relaxed) {
                    old = actual;
                    continue;
                }
            }
            return if next != IDLE && native > 1.0 {
                1.0
            } else {
                native
            };
        }
    }
}

fn scale(aim: u8, fov: f32, native: f32) -> f32 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static CAMERA: Selection = Selection(AtomicU64::new(IDLE));
    CAMERA.sample(aim, fov, native, START.elapsed().as_micros() as u64)
}

static BASE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn factor(fov: f32) -> f32 {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: put in place for the program mapped there, whose function and byte these are ([`install`]).
    let (native, aim) = unsafe {
        let engines: extern "system" fn(f32) -> f32 = std::mem::transmute(base + FACTOR);
        (engines(fov), ((base + AIMS) as *const u8).read_volatile())
    };
    scale(aim, fov, native)
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_SKIP_AIM_PREFETCH").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("the engine: aiming widens what it draws, as it was (LARP_SKIP_AIM_PREFETCH=0)");
        return Ok(());
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: by contract; the bytes are compared. The margin goes first: if the call does not fit, it comes back.
    unsafe {
        super::change(base, MARGIN.0, &MARGIN.1, &[0x90; 8], "the margin for aiming")?;
        if let Err(why) = larp_loader::call_site(base + ASKS.0, &ASKS.1, factor as *const () as usize) {
            super::change(base, MARGIN.0, &[0x90; 8], &MARGIN.1, "the margin for aiming")?;
            return Err(format!("the engine: the distances for aiming at +{:#x}: {why}", ASKS.0));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_and_short_zoom_keep_previous_behavior() {
        let s = Selection::default();
        for native in [1.0, 1.0382345, 1.1380424, 1.3116765, 1.8683966, 4.0] {
            assert_eq!(s.sample(0, 43.60, native, 0), native);
            assert_eq!(s.sample(1, 43.60, native, 1), 1.0);
            assert_eq!(s.sample(0, 43.60, native, 2), native);
            assert_eq!(s.sample(2, 43.60, native, 3), native);
        }
        assert_eq!(s.sample(1, 35.05, 0.9, 4), 0.9);
    }

    #[test]
    fn returns_as_soon_as_native_scale_recovers() {
        let s = Selection::default();
        assert_eq!(s.sample(0, 35.05, 1.312, 0), 1.312);
        assert_eq!(s.sample(1, 35.05, 1.312, 1), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 2), 1.0);
        assert_eq!(s.sample(0, 40.15, 1.134, 266_002), 1.0);
        assert_eq!(s.sample(0, 44.78, 1.005, 360_002), 1.0);
        assert_eq!(s.sample(0, 45.99, 1.0, 382_002), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 390_002), 1.312);
    }

    #[test]
    fn reaim_cancels_and_only_a_new_release_restarts_the_clock() {
        let s = Selection::default();
        s.sample(1, 35.05, 1.312, 0);
        assert_eq!(s.sample(0, 35.05, 1.312, 10_000), 1.0);
        assert_eq!(s.sample(1, 38.03, 1.202, 210_000), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 310_000), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 410_000), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 709_999), 1.0);
        assert_eq!(s.sample(0, 35.05, 1.312, 710_000), 1.312);
        assert_eq!(s.sample(0, 35.05, 1.312, 720_000), 1.312);
    }

    #[test]
    fn other_views_do_not_start_a_hold() {
        for fov in [20.0, 34.9, 40.0, 43.60, f32::NAN] {
            let s = Selection::default();
            s.sample(1, fov, 1.31, 0);
            assert_eq!(s.sample(0, fov, 1.31, 1), 1.31);
        }
    }
}

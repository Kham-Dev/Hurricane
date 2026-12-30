//! Preserves the player's draw distance scale across world-LOD initialization (`START`)
//! and notifies `model_detail` immediately after the engine resets its LOD factor table.
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Mutex, PoisonError};

use larp_game::hooks::{Function, Hooks};

/// Initializes the engine's world LOD factors (`sub rsp, 28h; vbroadcastss xmm0, [1.0]`).
const START: Function = Function {
    rva: 0x1DF_5040,
    entry: &[0x48, 0x83, 0xEC, 0x28, 0xC4, 0xE2, 0x79, 0x18, 0x05, 0x8B, 0x1E, 0x1D, 0x04],
    rip_relative: &[9],
};
/// `0` leaves `START` unhooked and relies on per-frame restoration only.
const AT_START: &str = "LARP_DRAW_DISTANCE_AT_START";

struct Scale {
    at: AtomicUsize,
    wanted: AtomicU32,
    held: Mutex<(u32, u32)>,
}

static SCALE: Scale = Scale::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Sets the player's requested draw distance scale (`None` restores the engine's own).
pub(crate) fn set(scale: Option<f64>) {
    SCALE.set(scale);
}

/// Computes whether to write `want` or restore `own` given the live value `now` and last written `put`.
fn step(want: u32, now: u32, put: u32, own: u32) -> (Option<u32>, u32) {
    let ours = now == put || (now == want && own != 0);
    let own = if now != 0 && !ours { now } else { own };
    if want != 0 {
        ((now != want).then_some(want), own)
    } else {
        ((put != 0 && now == put && own != 0 && own != now).then_some(own), own)
    }
}

impl Scale {
    const fn new() -> Self {
        Self { at: AtomicUsize::new(0), wanted: AtomicU32::new(0), held: Mutex::new((0, 0)) }
    }

    fn set(&self, scale: Option<f64>) {
        let bits = scale.filter(|v| *v > 0.0).map_or(0, |v| (v as f32).to_bits());
        self.wanted.store(bits, Relaxed);
    }

    fn hold(&self) {
        let at = self.at.load(Acquire);
        if at == 0 {
            return;
        }
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let (want, (put, own)) = (self.wanted.load(Relaxed), *held);
        if want == 0 && put == 0 {
            return;
        }
        // SAFETY: aligned 32-bit float field owned by the engine.
        let scale = unsafe { AtomicU32::from_ptr(at as *mut u32) };
        let now = scale.load(Relaxed);
        let (write, own) = step(want, now, put, own);
        if let Some(back) = write {
            scale.store(back, Relaxed);
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 8 {
                tracing::info!("the engine: draw distance scale set to {} (was {})", f32::from_bits(back), f32::from_bits(now));
            }
        }
        *held = (want, own);
    }
}

pub(crate) fn frame() {
    SCALE.hold();
}

extern "system" fn started() {
    // SAFETY: verified engine function taking no arguments.
    let original: extern "system" fn() = unsafe { std::mem::transmute(ORIGINAL.load(Acquire)) };
    original();
    SCALE.hold();
    super::model_detail::started();
}

/// Returns whether the `START` hook is active so `model_detail` can update the world table on init.
///
/// # Safety
/// The verified image is mapped at `base` and idle.
pub(super) unsafe fn install(base: usize, hooks: &Hooks) -> Result<bool, String> {
    let at = super::known(hooks.settings.as_ref().map(|m| m.world_lod), "the scale of its distances")?;
    SCALE.at.store(base + at, Release);
    if !super::enabled(AT_START) {
        tracing::info!("the engine: draw distance scale applied from first frame ({AT_START}=0)");
        return Ok(false);
    }
    // SAFETY: verified entry signature, idle image.
    if let Err(why) = unsafe { super::before(base, &START, started as *const () as usize, &ORIGINAL, "the start of its distances") } {
        tracing::warn!("{why}; draw distance scale applied from first frame");
        return Ok(false);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: u32 = 1f32.to_bits();

    #[test]
    fn ours_stays_and_the_engines_comes_back() {
        let (one, two, half) = (ONE, 2f32.to_bits(), 0.5f32.to_bits());
        assert_eq!(step(two, one, 0, 0), (Some(two), one));
        assert_eq!(step(two, two, two, one), (None, one));
        assert_eq!(step(two, one, two, one), (Some(two), one));
        assert_eq!(step(half, two, two, one), (Some(half), one));
        assert_eq!(step(0, half, half, one), (Some(one), one));
        assert_eq!(step(two, 0, 0, 0), (Some(two), 0));
        assert_eq!(step(0, two, two, 0), (None, 0));
    }

    #[test]
    fn ours_out_of_the_engines_settings_is_not_taken_for_its_own() {
        let (one, two, half) = (ONE, 2f32.to_bits(), 0.5f32.to_bits());
        assert_eq!(step(half, half, two, one), (None, one));
        assert_eq!(step(0, half, half, one), (Some(one), one));
        assert_eq!(step(one, one, 0, 0), (None, one));
        assert_eq!(step(half, one, one, one), (Some(half), one));
    }

    fn scale_at(first: f32) -> (Scale, &'static AtomicU32) {
        let number: &'static AtomicU32 = Box::leak(Box::new(AtomicU32::new(first.to_bits())));
        let scale = Scale::new();
        scale.at.store(number.as_ptr() as usize, Release);
        (scale, number)
    }

    #[test]
    fn a_frame_puts_it_there() {
        let (scale, number) = scale_at(1.0);
        scale.set(Some(1.5));
        scale.hold();
        assert_eq!(f32::from_bits(number.load(Relaxed)), 1.5);
        scale.set(None);
        scale.hold();
        assert_eq!(f32::from_bits(number.load(Relaxed)), 1.0);
    }

    #[test]
    fn nothing_chosen_leaves_the_engines_alone() {
        let (scale, number) = scale_at(1.25);
        for none in [None, Some(0.0), Some(-1.0), Some(f64::NAN)] {
            scale.set(none);
            scale.hold();
            assert_eq!(f32::from_bits(number.load(Relaxed)), 1.25);
        }
        let nowhere = Scale::new();
        nowhere.set(Some(0.7));
        nowhere.hold();
    }

    static THERE: Scale = Scale::new();
    static WAS: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn there_started() {
        // SAFETY: stand-in code below takes no arguments.
        let original: extern "system" fn() = unsafe { std::mem::transmute(WAS.load(Acquire)) };
        original();
        THERE.hold();
    }

    #[test]
    fn the_saved_distance_is_there_as_the_levels_of_detail_start() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let at = super::super::places().unwrap().settings.as_ref().unwrap().world_lod;
        let one = START.rva + START.entry.len() + 0x41D_1E8B;
        assert_eq!(one, 0x5FC_6ED8);
        // SAFETY: private executable allocation for test stub only.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), at + 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(base, 0);
            ((base + one) as *mut f32).write(1.0);
            let mut code = START.entry.to_vec();
            code.extend([0xC5, 0xF8, 0x11, 0x05]);
            let next = START.rva + code.len() + 4;
            code.extend(((at - next) as i32).to_le_bytes());
            code.extend([0x48, 0x83, 0xC4, 0x28, 0xC3]);
            std::ptr::copy_nonoverlapping(code.as_ptr(), (base + START.rva) as *mut u8, code.len());
            THERE.at.store(base + at, Release);
            super::super::before(base, &START, there_started as *const () as usize, &WAS, "the start of its distances").unwrap();
            let start: extern "system" fn() = std::mem::transmute(base + START.rva);
            let four = || std::array::from_fn::<f32, 4, _>(|i| ((base + at) as *const f32).add(i).read_volatile());
            start();
            assert_eq!(four(), [1.0; 4]);
            THERE.set(Some(0.7));
            for _ in 0..2 {
                start();
                assert_eq!(four(), [0.7, 1.0, 1.0, 1.0]);
            }
            THERE.set(None);
            THERE.hold();
            assert_eq!(four(), [1.0; 4]);
        }
    }

    #[test]
    fn another_program_is_left_as_it_is() {
        let mut code = [0x90u8; 32];
        let before = code;
        let original = AtomicUsize::new(0);
        let f = Function { rva: 0, ..START };
        // SAFETY: local buffer, not executed.
        assert!(unsafe { super::super::before(code.as_mut_ptr() as usize, &f, there_started as *const () as usize, &original, "") }.is_err());
        assert_eq!((code, original.load(Relaxed)), (before, 0));
    }
}

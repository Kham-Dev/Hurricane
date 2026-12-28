//! Extends sun shadow cascade reach up to 3.0× (`sun_shadow_distance`, default `1.0` = engine stock).
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

use larp_game::hooks::Function;

const LAYS_OUT: Function = Function { rva: 0x0097_DB60, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] };
const ENDS: usize = 0x084D_DB44;
const MOST: f32 = 3.0;
const ROOM: f32 = 0.7;

static ASKED: AtomicU32 = AtomicU32::new(0x3F80_0000);
static AS_IT_WAS: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Sets sun shadow cascade reach multiplier (`1.0..=3.0`; `None` restores `1.0`).
pub(crate) fn set(times: Option<f64>) {
    let times = times.map_or(1.0, |t| t as f32);
    ASKED.store(if times.is_finite() { times.clamp(1.0, MOST) } else { 1.0 }.to_bits(), Release);
}

fn reaching(its: [f32; 4], times: f32) -> [f32; 4] {
    let [first, second, third, fourth] = its;
    if !(times > 1.0 && 0.0 < first && first < second && second < third && third <= fourth && fourth.is_finite()) {
        return its;
    }
    let room = (second * times / ROOM).min(fourth * ROOM).max(third);
    let far = (second * times).min(room * ROOM).max(second);
    [first * (far / second), far, room, fourth]
}

extern "system" fn lays_out(shadows: usize, view: usize, c: u64, d: u64) -> u64 {
    let ends = (BASE.load(Acquire) + ENDS) as *mut [f32; 4];
    // SAFETY: cascade split floats written for this frame on the calling render thread.
    let its = unsafe { ends.read() };
    let ours = reaching(its, f32::from_bits(ASKED.load(Acquire)));
    unsafe {
        ends.write(ours);
        let original = std::mem::transmute::<usize, extern "system" fn(usize, usize, u64, u64) -> u64>(AS_IT_WAS.load(Acquire));
        let result = original(shadows, view, c, d);
        ends.write(its);
        result
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    BASE.store(base, Release);
    // SAFETY: byte-checked detour before title threads start.
    unsafe { super::before(base, &LAYS_OUT, lays_out as *const () as usize, &AS_IT_WAS, "sun shadow cascade reach") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascades_scale_without_crossing_outer_bounds() {
        let its = [4.0, 20.0, 100.0, 440.0];
        assert_eq!(reaching(its, 1.0), its);
        assert_eq!(reaching(its, 2.0), [8.0, 40.0, 100.0, 440.0]);
        let most = reaching(its, MOST);
        assert!(most.is_sorted() && (most[1] - 60.0).abs() < 0.01 && most[3] == 440.0);
        assert_eq!(reaching([4.0, 90.0, 100.0, 110.0], 3.0), [4.0, 90.0, 100.0, 110.0]);
    }
}

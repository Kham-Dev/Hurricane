//! Prefetches entities about to set up materials for the distant-entity simulation pass.

use super::seen::Seen;
use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::mem::MaybeUninit;

const SEEN: usize = 64;
const STATES: usize = 128;
const LIT: usize = 0x650_0c90;

/// The argument of the title's materials job: a run of its list of seen entities.
#[repr(C)]
pub(super) struct Span {
    first: *const Seen,
    count: u32,
}

impl Span {
    pub(super) fn entities(&self) -> (*const Seen, u32) {
        (self.first, self.count)
    }
}

unsafe fn read<T: Copy>(at: usize) -> T {
    // SAFETY: a field of a live object of the title's, by the callers' contract.
    unsafe { (at as *const T).read_unaligned() }
}

fn fetch(at: usize) {
    // SAFETY: a prefetch faults on no address.
    unsafe { _mm_prefetch::<_MM_HINT_T0>(at as *const i8) };
}

unsafe fn used(model: usize) -> u32 {
    unsafe { read::<u32>(model + 0x10) >> 22 & ((1 << read::<u32>(model + 4).min(9)) - 1) }
}

/// # Safety
/// At most 64 entities of the title's that live through this frame, each with a model.
pub(super) unsafe fn materials_ahead(base: usize, entities: &[usize]) {
    let mut models = [const { MaybeUninit::<(usize, usize)>::uninit() }; SEEN];
    let mut states = [const { MaybeUninit::<(usize, usize)>::uninit() }; STATES];
    unsafe {
        let mut left = 0;
        for &entity in entities.iter().take(SEEN) {
            let model = read::<usize>(entity + 0x28);
            if model != 0 {
                let model = model + 0x18;
                fetch(model);
                models[left].write((entity, model));
                left += 1;
            }
        }
        let models = models[..left].assume_init_ref();
        for &(_, model) in models {
            if used(model) != 0 {
                fetch(read(model + 8));
            }
        }
        left = 0;
        for &(entity, model) in models {
            let mut used = used(model);
            while used != 0 && left < STATES {
                let list = read::<usize>(model + 8);
                let state = read::<usize>(list + used.trailing_zeros() as usize * 8);
                used &= used - 1;
                if state != 0 {
                    fetch(state);
                    states[left].write((entity, state));
                    left += 1;
                }
            }
        }
        for &(entity, state) in states[..left].assume_init_ref() {
            if read::<usize>(state) == base + LIT {
                fetch(state + 0x54);
                fetch(state + 0x70);
                fetch(read::<usize>(entity + 0x20) + 0x5c);
            }
        }
    }
}

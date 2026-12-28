//! Preserves the second reflection tile list's own buffers and views across GI quality changes.
//!
//! When reflection resources are rebuilt after a quality change (+0x1eea9e0), full-resolution GI
//! needs only one tile list and points the second list's slots at the first list's buffers and views.
//! Switching back to a lower GI quality then rebuilt the second list from the first list's shared
//! objects, breaking reflections into squares until restart. Before setup runs, restore the second
//! list's saved objects whenever its slots alias the first list.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::*};

use larp_game::hooks::{Hooks, ReflectionTiles};

type Slots = [AtomicUsize; ReflectionTiles::KINDS];

/// The engine's function that rebuilds reflection tile resources.
static SETUP: AtomicUsize = AtomicUsize::new(0);
/// Addresses of the first and second list's slots: buffers, then views.
static AT: OnceLock<[(usize, usize); 2]> = OnceLock::new();
/// Saved second-list objects while its slots alias the first list.
static OWN: [Slots; 2] = [const { [const { AtomicUsize::new(0) }; ReflectionTiles::KINDS] }; 2];

/// Runs `setup` with every slot of `second` that aliases `first` restored to its saved object (or 0).
/// Any non-zero object `setup` overwrites with an alias of `first` is saved into `own`. Returns how
/// many slots were shared before `setup`.
fn with_own(lists: &[(&Slots, &Slots, &Slots)], setup: impl FnOnce()) -> usize {
    let each = || lists.iter().flat_map(|&(first, second, own)| first.iter().zip(second).zip(own));
    let shares = |a: &AtomicUsize, b: &AtomicUsize| {
        let object = b.load(Relaxed);
        object != 0 && object == a.load(Relaxed)
    };
    let mut shared = 0;
    for ((a, b), own) in each() {
        if shares(a, b) {
            b.store(own.swap(0, Relaxed), Relaxed);
            shared += 1;
        }
    }
    let before: Vec<usize> = each().map(|((_, b), _)| b.load(Relaxed)).collect();
    setup();
    for (((a, b), own), before) in each().zip(before) {
        if before != 0 && shares(a, b) {
            own.store(before, Relaxed);
        }
    }
    shared
}

extern "system" fn made(reset: usize) {
    super::reflections::before_makes(reset);
    super::rtultra::on_sr_reset();
    // SAFETY: the detoured engine function with its original signature.
    let engines: extern "system" fn(usize) = unsafe { std::mem::transmute(SETUP.load(Acquire)) };
    let Some(at) = AT.get() else { return engines(reset) };
    // SAFETY: static arrays of `KINDS` adjacent pointers written only by this function on this thread.
    let slots = |address: usize| unsafe { &*(address as *const Slots) };
    let lists = [0, 1].map(|i| (slots(at[i].0), slots(at[i].1), &OWN[i]));
    let shared = with_own(&lists, || engines(reset));
    if shared != 0 {
        tracing::info!("the engine: {shared} slots of the reflections' second list of tiles got their own objects back");
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the reflections' lists of tiles";
    let tiles = super::known(hooks.reflection_tiles.as_ref(), WHAT)?;
    AT.set(tiles.slots.map(|(first, second)| (base + first, base + second))).map_err(|_| format!("the engine: {WHAT} are changed already"))?;
    // SAFETY: by contract; the function takes one pointer and returns void.
    unsafe { super::before(base, &tiles.setup, made as *const () as usize, &SETUP, WHAT) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots() -> Slots {
        [const { AtomicUsize::new(0) }; ReflectionTiles::KINDS]
    }

    fn values(of: &Slots) -> [usize; ReflectionTiles::KINDS] {
        of.each_ref().map(|v| v.load(Relaxed))
    }

    fn engine(first: &Slots, second: &Slots, full: bool, next: &AtomicUsize) {
        for (a, b) in first.iter().zip(second) {
            for slot in [a, b] {
                if slot.load(Relaxed) == 0 && !(full && std::ptr::eq(slot, b)) {
                    slot.store(next.fetch_add(0x10, Relaxed), Relaxed);
                }
            }
            if full {
                b.store(a.load(Relaxed), Relaxed);
            }
        }
    }

    #[test]
    fn the_second_list_keeps_its_own_over_a_quality_that_needs_one() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let run = |full| with_own(&[(&first, &second, &own)], || engine(&first, &second, full, &next));
        assert_eq!(run(false), 0);
        let (a, b) = (values(&first), values(&second));
        assert!(a.iter().all(|v| !b.contains(v)));
        for _ in 0..3 {
            assert_eq!(run(true), 0);
            assert_eq!((values(&second), values(&own)), (a, b));
            assert_eq!(run(true), 3);
            assert_eq!((values(&second), values(&own)), (a, b));
            assert_eq!(run(false), 3);
            assert_eq!((values(&first), values(&second), values(&own)), (a, b, [0; 3]));
        }
        assert_eq!(next.load(Relaxed), 0x100 + 6 * 0x10);
    }

    #[test]
    fn a_start_at_the_finest_quality_gets_a_second_list_after_it() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let run = |full| with_own(&[(&first, &second, &own)], || engine(&first, &second, full, &next));
        assert_eq!(run(true), 0);
        assert_eq!(run(false), 3);
        assert!(values(&first).iter().zip(values(&second)).all(|(a, b)| *a != b));
    }

    #[test]
    fn the_slots_lie_apart() {
        let tiles = super::super::places().unwrap().reflection_tiles.as_ref().expect("this build's");
        let mut all = tiles.slots.map(|(a, b)| [a, b]).concat();
        all.sort_unstable();
        assert!(all.iter().all(|at| at % 8 == 0));
        assert!(all.windows(2).all(|w| w[1] - w[0] >= ReflectionTiles::KINDS * 8));
    }
}

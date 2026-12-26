use super::{TITLE, call, place, read, same};
use crate::engine::fast_simulation::patch::ReplaceError;
use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::cell::RefCell;
use std::sync::OnceLock;

const LIST_END: usize = 0x957_f170;
const NEW_END: usize = 0x76b_8fa8;
const STARTS: usize = 0x957_f178;
const LAST: usize = 0x957_f180;
const KINDS: usize = 28;
const MANY: usize = 1 << 16;
const AHEAD: usize = 24;

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Seen {
    entity: *const u8,
    pub(super) distance: f32,
    flags: u32,
    fade: u64,
    views: u64,
}

const _: () = assert!(size_of::<Seen>() == 32);

impl Seen {
    pub(super) fn entity(&self) -> Option<*const u8> {
        (self.flags & 1 != 0 && !self.entity.is_null()).then_some(self.entity)
    }

    pub(super) fn shown(&self, views: u64) -> bool {
        self.fade >> 8 & views != 0
    }

    pub(super) fn asked(&self) -> bool {
        self.views >> 48 & 1 != 0
    }

    unsafe fn kind(&self) -> usize {
        let sorted = |entity: &*const u8| unsafe {
            !read::<*const u8>(*entity, 0x28).is_null() && read::<u8>(*entity, 0x95) & 1 != 0
        };
        match self.entity().filter(sorted) {
            Some(_) => usize::from((self.flags >> 18) as u8),
            None => KINDS,
        }
    }
}

type Sort = unsafe extern "win64" fn();

static SORT: OnceLock<Sort> = OnceLock::new();
/// Cached result of verifying `0x547_be70..0x547_c10a` before `scene_queue::room()` relocates its displacements.
static PRE_RELOC_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    static PLACES: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// Verifies the stock bytes of `0x547_be70..0x547_c10a` before `scene_queue::room()` rewrites
/// its draw-queue displacements.
pub(crate) unsafe fn verify_before_reloc(base: usize) {
    let ok = unsafe {
        same(
            base,
            0x547_be70,
            0x547_c10a,
            "5df9fdf55e6aa02e506b5e1f7fa8201b06f56ecacda8435a9da51cbcdb1f8772",
        )
    };
    PRE_RELOC_OK.store(ok, std::sync::atomic::Ordering::Release);
}

unsafe fn listed<'a>(base: usize) -> Option<&'a mut [Seen]> {
    unsafe {
        let mut end = ((base + NEW_END) as *const usize).read();
        if end == 0 {
            end = ((base + LIST_END) as *const usize).read();
        }
        let first = crate::engine::scene_queue::addr(base);
        let count = end.wrapping_sub(first) / size_of::<Seen>();
        (2..=MANY)
            .contains(&count)
            .then(|| std::slice::from_raw_parts_mut(first as *mut Seen, count))
    }
}

fn settle(seen: &mut [Seen], places: &mut [u16]) {
    for i in 0..seen.len() {
        let mut to = usize::from(std::mem::replace(&mut places[i], i as u16));
        if to == i {
            continue;
        }
        let mut held = seen[i];
        while to != i {
            std::mem::swap(&mut held, &mut seen[to]);
            to = usize::from(std::mem::replace(&mut places[to], to as u16));
        }
        seen[i] = held;
    }
}

unsafe fn arrange(base: usize, places: &mut Vec<u16>) -> bool {
    let global = |at: usize| (base + at) as *mut usize;
    unsafe {
        let Some(seen) = listed(base) else {
            return false;
        };
        places.clear();
        let mut sizes = [0u32; KINDS + 1];
        for (i, at) in seen.iter().enumerate() {
            if let Some(entity) = seen.get(i + AHEAD).and_then(Seen::entity) {
                _mm_prefetch::<_MM_HINT_T0>(entity.wrapping_add(0x28).cast());
                _mm_prefetch::<_MM_HINT_T0>(entity.wrapping_add(0x95).cast());
            }
            let kind = at.kind();
            let Some(size) = sizes.get_mut(kind) else {
                return false;
            };
            *size += 1;
            places.push(kind as u16);
        }
        let mut starts = [0u32; KINDS + 1];
        let mut next = 0;
        for (start, size) in starts.iter_mut().zip(sizes) {
            *start = next;
            next += size;
        }
        let mut next = starts;
        for place in &mut *places {
            let next = &mut next[usize::from(*place)];
            *place = *next as u16;
            *next += 1;
        }
        settle(seen, places);
        let kept = starts[KINDS] as usize;
        global(LIST_END).write(seen.as_ptr().add(kept).addr());
        if kept != 0 {
            let table = global(STARTS).read() as *mut u32;
            let lowest = sizes.iter().position(|size| *size != 0).unwrap_or(0);
            for (kind, start) in starts.iter().enumerate().take(KINDS).skip(lowest + 1) {
                table.add(kind).write(*start);
            }
            let last = table.add(KINDS - 1).read() as usize;
            global(LAST).write(seen.as_ptr().add(last).addr());
        }
        true
    }
}

unsafe extern "win64" fn sort() {
    let title = TITLE.get().unwrap();
    unsafe {
        if !PLACES.with_borrow_mut(|places| arrange(title.base, places)) {
            SORT.get().unwrap()();
        }
    }
}

pub(super) unsafe fn install(base: usize) -> Result<(), ReplaceError> {
    const TARGET: usize = 0x547_be70;
    let same = |start, end, expected| unsafe { same(base, start, end, expected) };
    let first_ok = PRE_RELOC_OK.load(std::sync::atomic::Ordering::Acquire)
        || same(
            TARGET,
            0x547_c10a,
            "5df9fdf55e6aa02e506b5e1f7fa8201b06f56ecacda8435a9da51cbcdb1f8772",
        );
    let known = first_ok
        && same(
            0x547_c110,
            0x547_cb65,
            "52ae5aa949b969c8007b7c516274b335050d937db4d8d2244ed5493179fc942e",
        )
        && same(
            0xb5_f960,
            0xb5_f985,
            "b13151034884843b848c96c5b876130ae852b3e02cbd08cd9ed0dd03526e713b",
        );
    if !known {
        tracing::warn!("seen entities: keeping the title's own");
        return Ok(());
    }
    let title = unsafe { std::mem::transmute::<usize, Sort>(base + TARGET) };
    if SORT.set(title).is_err() {
        return Ok(());
    }
    let with = sort as *const () as usize;
    place(
        "seen entities",
        &[call(base, "seen_entities", 0xb5_f964, TARGET, with)],
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_goes_to_its_place_once() {
        let entry = |flags| Seen { entity: std::ptr::null(), distance: 0.0, flags, fade: 0, views: 0 };
        let mut seen: Vec<Seen> = (0..6).map(entry).collect();
        let to = [3u16, 0, 5, 1, 4, 2];
        let mut places = to.to_vec();
        settle(&mut seen, &mut places);
        for (was, &to) in to.iter().enumerate() {
            assert_eq!(seen[usize::from(to)].flags, was as u32);
        }
    }
}

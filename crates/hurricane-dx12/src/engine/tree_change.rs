//! Keeps an imposter visible behind a newly streamed tree during fade-in and passes individual
//! per-instance fades through prop batches (`LARP_TREE_CHANGE=0` disables).
//!
//! In retail 1.0.2.1, the far imposter is suppressed as soon as a near tree has any non-zero
//! opacity, and the prop batch builder discards per-instance CPU opacity (`+0x4F13A50`). This
//! delays imposter suppression across the 12-frame ramp and preserves per-instance CPU fades via
//! the batch shader's distance/bitmask path.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

use super::{image, patch_pair::SavedPatch};

const SWITCH: &str = "LARP_TREE_CHANGE";
static BASE: AtomicUsize = AtomicUsize::new(0);

const FRAME: usize = 0x077a_e494;
const VIEW: usize = 0x09c3_b740;
const LOOKUP: usize = 0x0529_0f80;
const ROW_COUNT: usize = 0x0767_65a4;
const ROWS: usize = 0x0767_65a8;
const BUCKETS: usize = 0x0767_65b0;
const MAP: usize = 0x0767_65b8;

const REGISTER_GROUP: usize = 0x0529_1600;
const INIT_SINGLE: usize = 0x0526_fd50;
const SINGLE_SLOT: usize = 0x0620_8230;
const LINK: usize = 0x0512_5910;
const LINK_AT_DISTANCE: usize = 0x0026_4080;
const REPORT: usize = 0x04e6_9e70;
const WRITE: usize = 0x04f1_48c0;
const ALLOC: usize = 0x04e3_33d0;

mod entity {
    pub const ARCHETYPE: usize = 0x20;
    pub const PARENT: usize = 0x80;
    pub const END: usize = 0x88;
    pub const CHILDREN: usize = 0x8c;
    pub const OPACITY: usize = 0x90;
    pub const READY: usize = 0x95;
    pub const LEVEL: usize = 0x96;
    pub const MEMBER_END: usize = 0xe8;
}

mod batch {
    pub const FRAME: usize = 0x10;
    pub const COUNT: usize = 0x228;
    pub const SHORT_FADE: usize = 0x2d0;
    pub const LIST: usize = 0x2f0;
    pub const WORDS: usize = 0x2f8;
    pub const BITS: usize = 0x2fc;
    pub const FLAGS: usize = 0x33c;
    pub const NEXT_COUNT: usize = 0x358;
}

type Ptr = *const u8;

#[inline]
unsafe fn field<T: Copy>(record: Ptr, offset: usize) -> T {
    unsafe { record.add(offset).cast::<T>().read_unaligned() }
}

fn late(radius: f32) -> u32 {
    if radius.is_finite() {
        (radius - 8.0).clamp(0.0, 40.0).ceil() as u32
    } else {
        0
    }
}

unsafe fn near_tree(base: usize, object: Ptr) -> Option<(Ptr, f32)> {
    // SAFETY: reads verified entity, archetype, and model table entries.
    unsafe {
        if field::<u8>(object, entity::LEVEL) & 15 != 0 {
            return None;
        }
        let kind = field::<Ptr>(object, entity::ARCHETYPE);
        if kind.is_null() {
            return None;
        }
        let handle = field::<u32>(kind, 0x5c);
        let rows = field::<Ptr>(base as Ptr, ROWS);
        let count = field::<u32>(base as Ptr, ROW_COUNT);
        if handle & 0x3f_ffff == 0x3f_ffff
            || rows.is_null()
            || !(1..=0xffff).contains(&count)
            || !field::<u32>(base as Ptr, BUCKETS).is_power_of_two()
            || field::<Ptr>(base as Ptr, MAP).is_null()
        {
            return None;
        }
        let lookup: unsafe extern "system" fn(u32) -> u32 = std::mem::transmute(base + LOOKUP);
        let id = lookup(handle);
        if id >= count {
            return None;
        }
        let row = rows.add(id as usize * 0xe0);
        let begins = field::<f32>(row, 0x58);
        if field::<u8>(row, 0x24) == 0 || !(0.0..=4000.0).contains(&begins) {
            return None;
        }
        Some((kind, begins))
    }
}

fn length([x, y, z]: [f32; 3], [a, b, c]: [f32; 3]) -> f32 {
    let (x, y, z) = (x - a, y - b, z - c);
    (x * x + y * y + z * z).sqrt()
}

unsafe fn extend(object: *mut u8, grouped: bool, begins: f32, radius: f32) {
    // SAFETY: only the constructing thread accesses this entity.
    unsafe {
        let end = object.add(entity::END).cast::<u16>();
        let outer = u32::from(end.read_unaligned());
        let old = if grouped { field(object, entity::MEMBER_END) } else { outer };
        let new = old.max(begins.ceil() as u32).saturating_add(late(radius));
        if new != old {
            let extra = (new - old).min(u32::from(u16::MAX) - outer);
            end.write_unaligned((outer + extra) as u16);
            if grouped {
                object.add(entity::MEMBER_END).cast::<u32>().write_unaligned(old + extra);
            }
        }
    }
}

unsafe fn born(base: usize, object: *mut u8, grouped: Option<bool>) {
    // SAFETY: initialized, unpublished entity and its model bounds.
    unsafe {
        let Some((kind, begins)) = near_tree(base, object) else {
            let slot = slot(object);
            let old = slot.load(Relaxed);
            if unpack(object, old).is_some() {
                let _ = slot.compare_exchange(old, 0, Relaxed, Relaxed);
            }
            return;
        };
        if let Some(grouped) = grouped {
            let radius = length(field(kind, 0x30), field(kind, 0x40)) * 0.5;
            extend(object, grouped, begins, radius);
        }
        let young = Young { fading: false, since: frame(base) };
        slot(object).store(pack(object, young), Relaxed);
    }
}

/// Group, single, and link hook addresses once installed, so `tree_quality` can compose over them.
pub(super) fn hooks(base: usize) -> Option<[usize; 3]> {
    (base != 0 && BASE.load(Acquire) == base).then(|| {
        [
            register_group as *const () as usize,
            init_single as *const () as usize,
            link as *const () as usize,
        ]
    })
}

/// Called by `tree_quality` after extending a tree entity's distance.
///
/// # Safety
/// `object` is an initialized, unpublished entity of the image at `base`.
pub(super) unsafe fn track(base: usize, object: *mut u8) {
    if base != 0 && BASE.load(Acquire) == base {
        // SAFETY: by contract.
        unsafe { born(base, object, None) };
    }
}

unsafe extern "system" fn register_group(group: *mut u8) {
    let base = BASE.load(Acquire);
    // SAFETY: verified hook entry before group registration.
    unsafe {
        born(base, group, Some(true));
        let original: unsafe extern "system" fn(*mut u8) = std::mem::transmute(base + REGISTER_GROUP);
        original(group);
    }
}

type Init = unsafe extern "system" fn(*mut u8, Ptr, Ptr, u32, usize);

unsafe extern "system" fn init_single(object: *mut u8, from: Ptr, map: Ptr, index: u32, extra: usize) {
    let base = BASE.load(Acquire);
    // SAFETY: both retail callers share this signature.
    unsafe {
        let original: Init = std::mem::transmute(base + INIT_SINGLE);
        original(object, from, map, index, extra);
        born(base, object, Some(false));
    }
}

unsafe extern "system" fn link(object: *mut u8, record: Ptr, parent: *mut u8, limit: u8) {
    let base = BASE.load(Acquire);
    // SAFETY: verified call forwarding to retail link functions.
    unsafe {
        let filed = field::<f32>(record, 0x60);
        let current = if object.is_null() { 0.0 } else { f32::from(field::<u16>(object, entity::END)) };
        if !parent.is_null() && filed > 0.0 && current > filed && near_tree(base, object).is_some() {
            let at: unsafe extern "system" fn(*mut u8, f32, *mut u8, u16) = std::mem::transmute(base + LINK_AT_DISTANCE);
            at(object, current, parent, field(record, 0x5e));
        } else {
            let original: unsafe extern "system" fn(*mut u8, Ptr, *mut u8, u8) = std::mem::transmute(base + LINK);
            original(object, record, parent, if object.is_null() { 0 } else { limit });
        }
    }
}

const STEPS: u16 = 12;
const GRACE: u16 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Young {
    fading: bool,
    since: u16,
}

impl Young {
    fn next(self, now: u16, ready: bool, opacity: u8) -> Option<Self> {
        let age = now.wrapping_sub(self.since);
        if self.fading {
            (age <= STEPS).then_some(self)
        } else if !ready {
            Some(Self { fading: false, since: now })
        } else if age <= GRACE && opacity != 0 {
            Some(Self { fading: true, since: now })
        } else {
            None
        }
    }

    fn part(self, now: u16) -> Option<f32> {
        let age = now.wrapping_sub(self.since);
        let step = match self.fading {
            true if age <= STEPS => (age + 1).min(STEPS),
            false if age <= GRACE => 1,
            _ => return None,
        };
        Some(0.5 * f32::from(step) / f32::from(STEPS))
    }
}

const SLOTS: usize = 1 << 13;
static YOUNG: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

fn slot(object: Ptr) -> &'static AtomicU64 {
    let hash = (object as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    &YOUNG[(hash >> (64 - SLOTS.trailing_zeros())) as usize]
}

fn pack(object: Ptr, young: Young) -> u64 {
    (object as u64) << 17 | u64::from(young.fading) << 16 | u64::from(young.since)
}

fn unpack(object: Ptr, word: u64) -> Option<Young> {
    (word != 0 && word >> 17 == object as u64).then_some(Young {
        fading: word & (1 << 16) != 0,
        since: word as u16,
    })
}

unsafe fn frame(base: usize) -> u16 {
    // SAFETY: aligned 32-bit retail frame counter.
    unsafe { AtomicU32::from_ptr((base + FRAME) as *mut u32) }.load(Relaxed) as u16
}

type Report = unsafe extern "system" fn(*mut u8, *const [u64; 2], u64, u32, u8);

unsafe extern "system" fn report(object: *mut u8, seen: *const [u64; 2], mask: u64, all: u32, always: u8) {
    let base = BASE.load(Acquire);
    let slot = slot(object);
    let old = slot.load(Relaxed);
    // SAFETY: caller owns this entity and supplies its 16-byte visibility record.
    unsafe {
        let original: Report = std::mem::transmute(base + REPORT);
        if let Some(young) = unpack(object, old) {
            let opacity = object.add(entity::OPACITY);
            let saved = opacity.read();
            let next = young.next(frame(base), object.add(entity::READY).read() & 1 != 0, saved);
            let word = next.map_or(0, |y| pack(object, y));
            if (old == word || slot.compare_exchange(old, word, Relaxed, Relaxed).is_ok())
                && next.is_some_and(|y| y.fading)
            {
                let [first, second] = seen.read_unaligned();
                opacity.write(0);
                original(object, &[first & !0xff, second], mask, all, always);
                opacity.write(saved);
                return;
            }
        }
        original(object, seen, mask, all, always);
    }
}

const WRITTEN: usize = 0x3c;
const LONG: f32 = 10_000.0;

fn written(distance: f32, opacity: f32) -> u16 {
    let bits = (distance - opacity * LONG).to_bits();
    let sign = (bits >> 16) as u16 & 0x8000;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    match exp {
        ..=0 => sign,
        1..=30 => sign | (exp as u16) << 10 | ((bits >> 13) as u16 & 0x3ff),
        _ => sign | 0x7bff,
    }
}

type Alloc = unsafe extern "system" fn(u32, u32, u32, u32) -> *mut u32;

unsafe fn mark(batch: *mut u8, fresh: bool, number: u32, alloc: Alloc) -> bool {
    // SAFETY: `batch` is exclusively held by the calling batch worker.
    unsafe {
        let count = field::<u32>(batch, if fresh { batch::NEXT_COUNT } else { batch::COUNT });
        if number >= count || count > 1 << 16 {
            return false;
        }
        let words = count.div_ceil(32);
        let list = batch.add(batch::LIST).cast::<*mut u32>();
        let mut bits = list.read();
        if bits.is_null() {
            bits = alloc(words * 4, 4, 1, 1);
            if bits.is_null() {
                return false;
            }
            bits.write_bytes(0, words as usize);
            list.write(bits);
            batch.add(batch::WORDS).cast::<u32>().write(words);
            batch.add(batch::BITS).cast::<u32>().write(words * 32);
        } else if field::<u32>(batch, batch::WORDS) < words || field::<u32>(batch, batch::BITS) < count {
            return false;
        }
        let word = bits.add(number as usize / 32);
        word.write(word.read() | (1 << (number % 32)));
        true
    }
}

#[unsafe(naked)]
unsafe extern "system" fn writes() {
    core::arch::naked_asm!(
        "mov r9, rsi",
        "mov [rsp + 0x28], r12d",
        "mov [rsp + 0x30], ebx",
        "jmp {}",
        sym write
    )
}

unsafe extern "system" fn write(flags: u64, instance: *mut u8, object: Ptr, batch: *mut u8, number: u32, now: u32) {
    let base = BASE.load(Acquire);
    // SAFETY: verified call site forwarding instance, entity, and batch worker registers.
    unsafe {
        let original: unsafe extern "system" fn(u64, *mut u8, Ptr) = std::mem::transmute(base + WRITE);
        original(flags, instance, object);
        if *batch.add(batch::FLAGS) & 6 != 0 {
            return;
        }
        let fresh = field::<u32>(batch, batch::FRAME) != now;
        let list = batch.add(batch::LIST).cast::<*mut u32>();
        if fresh && !list.read().is_null() {
            list.write(std::ptr::null_mut());
            batch.add(batch::WORDS).cast::<u32>().write(0);
            batch.add(batch::BITS).cast::<u32>().write(0);
        }
        let cpu = *object.add(entity::OPACITY);
        if cpu == 0 || *batch.add(batch::SHORT_FADE) & 2 != 0 || field::<u16>(object, entity::CHILDREN) != 0 {
            return;
        }
        let coming = if field::<Ptr>(object, entity::PARENT).is_null() {
            None
        } else {
            unpack(object, slot(object).load(Relaxed)).and_then(|y| y.part(now as u16))
        };
        let opacity = (f32::from(cpu) / 255.0).min(coming.unwrap_or(1.0));
        if opacity >= 0.5 {
            return;
        }
        let view = field::<Ptr>(base as Ptr, VIEW);
        if view.is_null() {
            return;
        }
        let position = [12, 28, 44].map(|at| field(instance, at));
        let distance = length(position, field(view, 0x20));
        let alloc: Alloc = std::mem::transmute(base + ALLOC);
        if distance.is_finite() && mark(batch, fresh, number, alloc) {
            instance.add(WRITTEN).cast::<u16>().write_unaligned(written(distance, opacity));
        }
    }
}

const GUARDS: &[(usize, &[u8])] = &[
    (LOOKUP, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x8b, 0x05, 0x24, 0x56, 0x3e, 0x02]),
    (
        REGISTER_GROUP,
        &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83,
            0xec, 0x78,
        ],
    ),
    (0x0529_068e, &[0x66, 0x89, 0x8e, 0x88, 0, 0, 0]),
    (0x0529_06bc, &[0x89, 0x8e, 0xe8, 0, 0, 0]),
    (0x0529_0a8a, &[0x48, 0x89, 0xf1]),
    (0x0529_162e, &[0xf6, 0x81, 0x96, 0, 0, 0, 0x0f]),
    (0x0529_1772, &[0x41, 0x80, 0x7f, 0x24, 0, 0x74, 0xb0]),
    (0x04e6_721f, &[0xc5, 0xfa, 0x10, 0x71, 0x58]),
    (INIT_SINGLE, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28]),
    (0x0526_fda2, &[0x66, 0x41, 0x89, 0x8e, 0x96, 0, 0, 0]),
    (0x0526_fdaa, &[0x66, 0x41, 0x89, 0x86, 0x88, 0, 0, 0]),
    (0x023d_0d26, &[0x4c, 0x89, 0xfa, 0x49, 0x89, 0xc0]),
    (
        LINK,
        &[
            0x45, 0x84, 0xc9, 0x75, 0x0f, 0xc5, 0xfa, 0x10, 0x4a, 0x60, 0x44, 0x0f, 0xb7, 0x4a,
            0x5e, 0xe9, 0x5c, 0xe7, 0x13, 0xfb,
        ],
    ),
    (
        LINK_AT_DISTANCE,
        &[0x48, 0x85, 0xc9, 0x0f, 0x84, 0x40, 0x01, 0, 0, 0x0f, 0xb7, 0x81, 0x96, 0, 0, 0],
    ),
    (0x0026_40e9, &[0x66, 0x44, 0x89, 0x91, 0x88, 0, 0, 0]),
    (0x04ee_1290, &[0x8b, 0x05, 0xfe, 0xd1, 0x8c, 0x02, 0xc3]),
    (0x04f3_9425, &[0x48, 0x8b, 0x35, 0x14, 0x23, 0xd0, 0x04]),
    (0x04e6_9df5, &[0x48, 0x8b, 0x0f]),
    (0x04e6_9e00, &[0x48, 0x8d, 0x57, 0x10]),
    (
        REPORT,
        &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20,
            0x0f, 0xb6,
        ],
    ),
    (0x04e6_9fb2, &[0xf6, 0x81, 0x95, 0, 0, 0, 1]),
    (0x04e6_9fbb, &[0x80, 0xb9, 0x90, 0, 0, 0, 0]),
    (WRITE, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x0f, 0xba, 0xe1, 0x33]),
    (
        ALLOC,
        &[
            0x48, 0x83, 0xec, 0x28, 0x4c, 0x89, 0xc0, 0x41, 0x89, 0xd0, 0x44, 0x89, 0x4c, 0x24,
            0x20, 0x31,
        ],
    ),
    (0x04f1_3a85, &[0x44, 0x89, 0xc3, 0x48, 0x89, 0xce]),
    (0x04f1_3bad, &[0x45, 0x0f, 0xb7, 0x64, 0x24, 0x04]),
    (0x04f1_3cc3, &[0x4c, 0x89, 0xfa, 0x49, 0x89, 0xf8]),
    (0x04f1_3d6e, &[0x44, 0x89, 0xe0, 0xc1, 0xe0, 0x06]),
    (0x04f1_4101, &[0x48, 0x89, 0x86, 0xf0, 0x02, 0, 0]),
    (0x04f1_4349, &[0xc6, 0x86, 0x21, 0x01, 0, 0, 0xff]),
    (0x04f1_4381, &[0x8b, 0x8e, 0x58, 0x03, 0, 0, 0x89, 0x8e, 0x28, 0x02, 0, 0]),
    (0x0617_2274, &LONG.to_le_bytes()),
];

fn calls() -> [(usize, [u8; 5], usize); 5] {
    let call = |at: usize, target: usize, hook: *const ()| {
        let [a, b, c, d] = (target as i32 - at as i32 - 5).to_le_bytes();
        (at, [0xe8, a, b, c, d], hook as usize)
    };
    [
        call(0x0529_0a8d, REGISTER_GROUP, register_group as *const ()),
        call(0x00a5_de36, INIT_SINGLE, init_single as *const ()),
        call(0x023d_0d35, LINK, link as *const ()),
        call(0x04e6_9e11, REPORT, report as *const ()),
        call(0x04f1_3cec, WRITE, writes as *const ()),
    ]
}

fn mismatch(base: usize) -> Option<usize> {
    let calls = calls();
    GUARDS
        .iter()
        .copied()
        .chain(calls.iter().map(|(rva, old, _)| (*rva, &old[..])))
        .chain([(SINGLE_SLOT, &(base + INIT_SINGLE).to_le_bytes()[..])])
        .find(|(at, old)| !image::matches(base, *at, old))
        .map(|(at, _)| at)
}

unsafe fn apply(base: usize) -> Result<bool, String> {
    let calls = calls();
    let mut done = 0;
    let result = (|| {
        for (at, old, hook) in &calls {
            unsafe { larp_loader::call_site(base + at, old, *hook) }?;
            done += 1;
        }
        let old = (base + INIT_SINGLE).to_le_bytes();
        let new = (init_single as *const () as usize).to_le_bytes();
        unsafe { larp_loader::patch(base + SINGLE_SLOT, &old, &new) }
    })();
    if let Err(error) = result {
        for (at, old, _) in calls[..done].iter().rev() {
            let saved = SavedPatch { addr: base + at, orig: old.to_vec() };
            unsafe { saved.restore() }.map_err(|why| format!("tree changes: {error}, rollback failed: {why}"))?;
        }
        tracing::warn!("tree changes: {error}, keeping original transitions");
        return Ok(false);
    }
    BASE.store(base, Release);
    Ok(true)
}

/// # Safety
/// The title of build `hash` is mapped at `base` and no title thread is running.
pub(super) unsafe fn install(hash: &str, base: usize) -> Result<(), String> {
    if !super::enabled(SWITCH) || hash != image::BUILD {
        return Ok(());
    }
    if let Some(at) = mismatch(base) {
        tracing::warn!("tree changes: unexpected bytes at title+{at:#x}, keeping original transitions");
        return Ok(());
    }
    // SAFETY: all sites and call signatures checked in the idle retail image.
    if unsafe { apply(base) }? {
        tracing::info!("trees: delayed imposter handoff, individual prop fades and large-tree overlap ({SWITCH})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn young_ramping_and_packing_round_trip() {
        let obj = 0x2_0000_1230usize as Ptr;
        let y = Young { fading: false, since: 100 };
        assert_eq!(unpack(obj, pack(obj, y)), Some(y));
        assert_eq!(unpack(0x2_0000_1240usize as Ptr, pack(obj, y)), None);
        let f = y.next(102, true, 128).unwrap();
        assert!(f.fading && f.since == 102);
        assert!(f.part(102).unwrap() > 0.0 && f.part(102 + STEPS).unwrap() <= 0.5);
        assert!(f.next(102 + STEPS + 1, true, 255).is_none());
    }
}

//! `LARP_RT_STEADY_OBJECTS` (on unless `0`): prevents objects at the angular-size culling boundary
//! of ray-traced reflections from popping out and back in due to idle camera sway.
//!
//! Objects already in the RT scene stay until their angular size drops below `STAY` (moving
//! actors/vehicles) or `STAY_STILL` (static props) of the engine threshold; entering still requires
//! the full stock threshold so nothing enters earlier or farther away.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

use super::image;

const TEST: usize = 0x55A_B4F0;
const CALLS: [(usize, [u8; 5]); 2] = [
    (0x0A_8AE7, [0xe8, 0x04, 0x2a, 0x50, 0x05]),
    (0x0A_8B7C, [0xe8, 0x6f, 0x29, 0x50, 0x05]),
];
const FRAME: usize = 0x77A_E494;

const SCAN_GIVEN: usize = 0x78;
const SCAN_TASK: usize = 0xA8;
const SCAN_PHASE: usize = 0x1330;
const PHASE_BIT: usize = 0x718;
const PHASE_ANGLES: usize = 0x7A0;
const KIND_BITS: usize = 0x28;
const RADII: usize = 0x68;
const LEFT_OUT: usize = 0xB0;
const PLACES: usize = 0xC0;
const NUMBERS: usize = 0xB8;
const CONTAINER: usize = 0x1E0;
const OBJECTS: usize = 0x1E8;
const FIRST: usize = 0x1EC;
const CONTAINER_FORM: usize = 0x28;
const CONTAINER_OBJECTS: usize = 0x50;
const CONTAINER_ENTRIES: usize = 0x08;
const ENTRY: usize = 0x50;

const KIND_BIT: u32 = 12;
const KIND_MASK: u32 = 0x7FF_F000;
const KINDS: usize = KIND_MASK.count_ones() as usize;
const MOVING: [usize; 2] = [1, 4];

const STAY: f32 = 0.85;
const STAY_STILL: f32 = 0.92;
const FAR_FROM_IT: f32 = 1.15;
const LONG_GONE: f32 = 0.8;
const MOMENT: u64 = 8;

const GUARDS: &[(usize, &[u8])] = &[
    (
        TEST,
        &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81,
            0xec, 0x78, 0x01, 0x00, 0x00,
        ],
    ),
    (0x55A_B5BF, &[0x8a, 0x80, 0x18, 0x07, 0x00, 0x00]),
    (0x55A_B600, &[0x48, 0x8b, 0x87, 0xb0, 0x00, 0x00, 0x00]),
    (0x55A_B61F, &[0x4c, 0x8b, 0x47, 0x28]),
    (
        0x55A_B73B,
        &[
            0xc5, 0x7a, 0x10, 0xa4, 0x8a, 0xa0, 0x07, 0x00, 0x00, 0x48, 0x8b, 0x4f, 0x68, 0x48,
            0x8b, 0x97, 0xc0, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x10, 0x34, 0x81, 0x48, 0x8b, 0x44,
            0x24, 0x48, 0x48, 0x8b, 0x4c, 0x24, 0x38, 0x8b, 0x04, 0x82, 0xc5, 0xfa, 0x10, 0x0c,
            0x81,
        ],
    ),
    (0x009_75F9, &[0x49, 0x8b, 0x74, 0x24, 0x68]),
    (0x009_76B0, &[0x49, 0x8b, 0xbc, 0x24, 0xc0, 0x00, 0x00, 0x00]),
    (0x0A_5DD8, &[0x4d, 0x8b, 0x85, 0x90, 0x00, 0x00, 0x00]),
    (0x9_6FE9, &[0x48, 0x89, 0x8c, 0x24, 0xa8, 0x00, 0x00, 0x00]),
    (0x9_6FF4, &[0x4c, 0x89, 0x6c, 0x24, 0x78]),
    (0xA_8AD1, &[0x48, 0x8b, 0x8c, 0x24, 0x30, 0x13, 0x00, 0x00]),
    (0xA_8B1F, &[0x48, 0x8b, 0xbc, 0x24, 0x30, 0x13, 0x00, 0x00]),
    (0x4F2_B9BE, &[0x44, 0x8b, 0x87, 0xe8, 0x01, 0x00, 0x00]),
    (0x4F2_C0D5, &[0x4c, 0x8b, 0x87, 0xe0, 0x01, 0x00, 0x00]),
    (0x4F2_C834, &[0xf6, 0x41, 0x28, 0x01]),
    (0x4F2_C83A, &[0x44, 0x8b, 0x87, 0xec, 0x01, 0x00, 0x00]),
    (0x4F2_C849, &[0x48, 0x83, 0xc1, 0x50]),
    (0x4F2_E340, &[0x89, 0xd0, 0x48, 0x8b, 0x04, 0xc1, 0xc3]),
    (0x4F2_C885, &[0x8b, 0x87, 0xec, 0x01, 0x00, 0x00]),
    (0x4F2_C896, &[0x48, 0x8d, 0x04, 0x80, 0x48, 0xc1, 0xe0, 0x04, 0x48, 0x03, 0x41, 0x08]),
    (
        0x4F2_EA40,
        &[
            0x89, 0xd0, 0x48, 0x8d, 0x04, 0x80, 0x48, 0xc1, 0xe0, 0x04, 0x48, 0x8b, 0x04, 0x01,
            0xc3,
        ],
    ),
    (0x4F2_DCBD, &[0x49, 0x8b, 0x86, 0xb8, 0x00, 0x00, 0x00]),
    (0x4F2_E67A, &[0x48, 0x8b, 0x83, 0xb8, 0x00, 0x00, 0x00]),
    (0x267_86C9, &[0xff, 0x05, 0xc5, 0x5d, 0x13, 0x05]),
    (0x0B4_A348, &[0x66, 0xc7, 0x81, 0x9a, 0x00, 0x00, 0x00, 0x01, 0x00]),
    (0x0F3_DF05, &[0x66, 0xc7, 0x86, 0x9a, 0x00, 0x00, 0x00, 0x04, 0x00]),
    (0x0A1_EEB5, &[0x80, 0x8e, 0x0d, 0x07, 0x00, 0x00, 0x10]),
    (
        0x0A1_EF43,
        &[0xc5, 0xfa, 0x10, 0x57, 0x10, 0xc5, 0xea, 0x59, 0x15, 0xf0, 0x9f, 0x12, 0x0a],
    ),
    (0x0A1_EF5D, &[0xc5, 0xfa, 0x11, 0x96, 0xb0, 0x07, 0x00, 0x00]),
];

const SETS: usize = 2048;
const WAYS: usize = 4;
const FRAME_BITS: u32 = 14;
const FRAMES: u64 = (1 << FRAME_BITS) - 1;

struct Memory([AtomicU64; SETS * WAYS]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Who(u64);

impl Who {
    fn new(object: usize, call: usize, phase_bit: u32) -> Self {
        let whose = (object as u64 >> 4) << 7 | (call as u64 & 1) << 6 | u64::from(phase_bit & 63);
        Self(whose << FRAME_BITS)
    }

    fn set(self) -> usize {
        let mut mixed = self.0 ^ self.0 >> 33;
        mixed = mixed.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        mixed ^= mixed >> 33;
        mixed = mixed.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        (mixed ^ mixed >> 33) as usize % SETS
    }
}

fn age(entry: u64, now: u64) -> u64 {
    now.wrapping_sub(entry) & FRAMES
}

impl Memory {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; SETS * WAYS])
    }

    fn places(&self, who: Who) -> &[AtomicU64] {
        &self.0[who.set() * WAYS..][..WAYS]
    }

    fn was_there(&self, who: Who, now: u64) -> bool {
        self.places(who)
            .iter()
            .map(|place| place.load(Relaxed))
            .any(|entry| entry & !FRAMES == who.0 && age(entry, now) <= MOMENT)
    }

    fn is_gone(&self, who: Who) {
        for place in self.places(who) {
            let entry = place.load(Relaxed);
            if entry & !FRAMES == who.0 {
                let _ = place.compare_exchange(entry, 0, Relaxed, Relaxed);
            }
        }
    }

    fn is_there(&self, who: Who, now: u64) {
        let new = who.0 | now & FRAMES;
        let mut oldest: Option<(&AtomicU64, u64)> = None;
        for place in self.places(who) {
            let entry = place.load(Relaxed);
            if entry & !FRAMES == who.0 {
                return place.store(new, Relaxed);
            }
            let older = |than: u64| than != 0 && (entry == 0 || age(entry, now) > age(than, now));
            if oldest.is_none_or(|(_, than)| older(than)) {
                oldest = Some((place, entry));
            }
        }
        if let Some((place, entry)) = oldest {
            let _ = place.compare_exchange(entry, new, Relaxed, Relaxed);
        }
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static MEMORY: Memory = Memory::new();
static HELD: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
struct Edges {
    stay: f32,
    far_from_it: f32,
    long_gone: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum At {
    Elsewhere,
    TheEdge,
    Below,
}

impl Edges {
    fn new(kind: usize, angle: f32) -> Self {
        let of = |share: f32| (angle * share).clamp(0.0, 80.0).to_radians().tan();
        if MOVING.contains(&kind) {
            return Self { stay: of(STAY), far_from_it: f32::INFINITY, long_gone: 0.0 };
        }
        Self {
            stay: of(STAY_STILL),
            far_from_it: of(FAR_FROM_IT),
            long_gone: of(STAY_STILL * LONG_GONE),
        }
    }

    fn at(self, radius: f32, distance: f32) -> At {
        let large = |edge: f32| radius >= distance * edge;
        if radius <= 0.0 || !large(self.long_gone) || large(self.far_from_it) {
            At::Elsewhere
        } else if large(self.stay) {
            At::TheEdge
        } else {
            At::Below
        }
    }
}

type Test = unsafe extern "system" fn(usize, usize, *const f32, i32);

#[unsafe(naked)]
unsafe extern "system" fn from_the_camera(_: usize, _: usize, _: *const f32, _: i32) {
    core::arch::naked_asm!("lea rcx, [rsp + 8]", "jmp {to}", to = sym with_distances)
}

#[unsafe(naked)]
unsafe extern "system" fn through_the_openings(_: usize, _: usize, _: *const f32, _: i32) {
    core::arch::naked_asm!("lea rcx, [rsp + 8]", "jmp {to}", to = sym with_ways)
}

unsafe extern "system" fn with_distances(scan: usize, batch: usize, distances: *const f32, groups: i32) {
    // SAFETY: forwards the scan frame and engine arguments.
    unsafe { test(0, scan, batch, distances, groups) }
}

unsafe extern "system" fn with_ways(scan: usize, batch: usize, distances: *const f32, groups: i32) {
    // SAFETY: forwards the scan frame and engine arguments.
    unsafe { test(1, scan, batch, distances, groups) }
}

unsafe fn test(call: usize, scan: usize, batch: usize, distances: *const f32, groups: i32) {
    let base = BASE.load(Acquire);
    // SAFETY: calls the original test function with verified pointers and reads the frame counter.
    unsafe {
        let engines: Test = std::mem::transmute(base + TEST);
        let phase = ((scan + SCAN_PHASE) as *const usize).read();
        let now = u64::from(((base + FRAME) as *const u32).read_volatile());
        let lists = Lists::of(scan, batch, distances, groups);
        hold(&MEMORY, call, now, lists, || engines(phase, batch, distances, groups));
    }
}

struct Lists {
    entries: usize,
    phase_bit: u32,
    angles: *const f32,
    kinds: *const u32,
    radii: *const f32,
    left_out: *mut u64,
    places: *const u32,
    distances: *const f32,
    numbers: *const u32,
    objects: usize,
    first: usize,
    apart: usize,
}

impl Lists {
    unsafe fn of(scan: usize, batch: usize, distances: *const f32, groups: i32) -> Option<Self> {
        let entries = usize::try_from(groups).ok().filter(|groups| *groups > 0)? * 4;
        // SAFETY: reads verified engine scan stack frame and batch structures.
        unsafe {
            let at = |of: usize, field: usize| {
                let there = of != 0;
                there.then(|| ((of + field) as *const usize).read()).filter(|to| *to != 0)
            };
            let (phase, given, task) = (at(scan, SCAN_PHASE)?, at(scan, SCAN_GIVEN)?, at(scan, SCAN_TASK)?);
            let container = at(task, CONTAINER)?;
            let (objects, apart) = if ((container + CONTAINER_FORM) as *const u8).read() & 1 != 0 {
                (at(container, CONTAINER_OBJECTS)?, size_of::<usize>())
            } else {
                (at(container, CONTAINER_ENTRIES)?, ENTRY)
            };
            Some(Self {
                entries,
                phase_bit: u32::from(((phase + PHASE_BIT) as *const u8).read()) & 63,
                angles: (phase + PHASE_ANGLES) as *const f32,
                kinds: at(batch, KIND_BITS)? as *const u32,
                radii: at(batch, RADII)? as *const f32,
                left_out: at(batch, LEFT_OUT)? as *mut u64,
                places: at(batch, PLACES)? as *const u32,
                distances: (!distances.is_null()).then_some(distances)?,
                numbers: at(given, NUMBERS)? as *const u32,
                objects: ((task + OBJECTS) as *const u32).read() as usize,
                first: objects + ((task + FIRST) as *const u32).read() as usize * apart,
                apart,
            })
        }
    }

    unsafe fn is_out(&self, i: usize) -> bool {
        // SAFETY: `i < self.entries`.
        unsafe { self.left_out.add(i).read() & 1 << self.phase_bit != 0 }
    }

    unsafe fn kind(&self, i: usize) -> Option<usize> {
        // SAFETY: `i < self.entries`.
        unsafe {
            if self.is_out(i) {
                return None;
            }
            let kinds = (self.kinds.add(i).read() & KIND_MASK) >> KIND_BIT;
            kinds.checked_ilog2().map(|kind| kind as usize)
        }
    }

    unsafe fn at(&self, i: usize, edges: Edges) -> At {
        // SAFETY: `i < self.entries`.
        unsafe {
            let place = self.places.add(i).read() as usize;
            if place >= self.objects {
                return At::Elsewhere;
            }
            edges.at(self.radii.add(i).read(), self.distances.add(place).read())
        }
    }

    unsafe fn who(&self, i: usize, call: usize) -> Option<Who> {
        // SAFETY: `i < self.entries`; bounds-checked against `self.objects`.
        unsafe {
            let known = |of: u32| Some(of as usize).filter(|of| *of < self.objects);
            let place = known(self.places.add(i).read())?;
            let number = known(self.numbers.add(place).read())?;
            let object = ((self.first + number * self.apart) as *const usize).read();
            (object != 0).then(|| Who::new(object, call, self.phase_bit))
        }
    }
}

unsafe fn hold(memory: &Memory, call: usize, now: u64, lists: Option<Lists>, engines: impl FnOnce()) {
    const MOST: usize = 128;
    let Some(lists) = lists else { return engines() };
    let mut of_kinds = [None; KINDS];
    let (mut edge, mut n) = ([(0usize, Who(0), false); MOST], 0);
    // SAFETY: `lists` is exclusively owned by the calling visibility scan thread.
    unsafe {
        for i in 0..lists.entries {
            let Some(kind) = lists.kind(i) else { continue };
            let edges = *of_kinds[kind].get_or_insert_with(|| Edges::new(kind, lists.angles.add(kind).read()));
            let at = lists.at(i, edges);
            if at == At::Elsewhere {
                continue;
            }
            let Some(who) = lists.who(i, call) else {
                continue;
            };
            if at == At::Below {
                memory.is_gone(who);
            } else if n < MOST {
                edge[n] = (i, who, memory.was_there(who, now));
                n += 1;
            }
        }
        engines();
        for &(i, who, was_there) in &edge[..n] {
            if lists.is_out(i) {
                if !was_there {
                    continue;
                }
                let place = lists.left_out.add(i);
                place.write(place.read() & !(1 << lists.phase_bit));
                let held = HELD.fetch_add(1, Relaxed) + 1;
                if held.is_power_of_two() {
                    tracing::info!(held, "ray tracing: held boundary reflection object via hysteresis");
                }
            }
            memory.is_there(who, now);
        }
    }
}

/// # Safety
/// The verified image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(hash: &str, base: usize) {
    if hash != image::BUILD || !super::enabled("LARP_RT_STEADY_OBJECTS") {
        return;
    }
    let calls = CALLS.iter().map(|(rva, code)| (*rva, &code[..]));
    if let Some((rva, _)) = GUARDS.iter().copied().chain(calls).find(|(rva, code)| !image::matches(base, *rva, code)) {
        tracing::warn!("ray tracing: steady reflection objects skipped (unexpected bytes at title+{rva:#x})");
        return;
    }
    BASE.store(base, Release);
    let ours = [from_the_camera as *const () as usize, through_the_openings as *const () as usize];
    for ((rva, code), ours) in CALLS.iter().zip(ours) {
        // SAFETY: verified call sites in idle image.
        if let Err(why) = unsafe { larp_loader::call_site(base + rva, code, ours) } {
            tracing::warn!("ray tracing: steady reflection objects failed at title+{rva:#x}: {why}");
            return;
        }
    }
    tracing::info!("ray tracing: steady reflection boundary hysteresis active");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_a_moment_ago_and_no_longer() {
        let (memory, who) = (Memory::new(), Who::new(0x1_4000_1230, 0, 5));
        assert!(!memory.was_there(who, 0));
        memory.is_there(who, 100);
        assert!(memory.was_there(who, 100) && memory.was_there(who, 100 + MOMENT));
        assert!(!memory.was_there(who, 101 + MOMENT));
        memory.is_there(who, FRAMES);
        assert!(memory.was_there(who, FRAMES + 1 + 3));
        assert!(!memory.was_there(who, FRAMES + 1 + MOMENT));
        memory.is_there(who, 200);
        memory.is_gone(who);
        assert!(!memory.was_there(who, 200));
    }

    #[test]
    fn stays_down_to_its_share_of_the_angle() {
        let car = |distance| Edges::new(4, 3.0).at(2.3, distance);
        assert_eq!([1.0, 38.0, 44.5, 51.5].map(car), [At::TheEdge; 4]);
        assert_eq!([52.0, 60.0, 400.0].map(car), [At::Below; 3]);
        let post = |distance| Edges::new(2, 1.5).at(0.618, distance);
        assert_eq!([20.7, 23.5, 23.7, 25.6].map(post), [At::TheEdge; 4]);
        assert_eq!([25.8, 32.0].map(post), [At::Below; 2]);
        assert_eq!([0.0, 20.0, 33.0].map(post), [At::Elsewhere; 3]);
    }
}

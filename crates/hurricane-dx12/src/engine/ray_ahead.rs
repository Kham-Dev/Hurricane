//! Multi-stage pointer-chain prefetcher in front of the RT scene collector (`0x326_1FD0`).
//!
//! Each frame with ray tracing enabled, a recording job walks thousands of scene entries across
//! 4-level dependent pointer chains (`entry -> entity -> model -> structure -> has_one`, plus
//! `parts -> stand` for characters and vehicles). Prefetching blocks of 12 entries per pointer
//! level overlaps DRAM misses before the engine executes the exact same reads.
//!
//! Default ON unless `LARP_RAY_AHEAD=0` (or `off`/`false`/`no`).
use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;

use crate::title::get;

/// Target function `fn(scene)` and its single call site inside the RT recording phase.
const GATHERS: usize = 0x326_1FD0;
const CALL: (usize, [u8; 5]) = (0x16E_FAB6, [0xE8, 0x15, 0x25, 0xB7, 0x01]);
const FRAME: usize = 0x77A_E494;

/// Scene entry lists: `(list_ptr_offset, count_offset)`, traversed in this order.
const LISTS: [[usize; 2]; 2] = [[0xB0, 0xAC], [0xA0, 0x9C]];
const ENTRY: usize = 24;
const TOO_MANY: u32 = 1 << 16;

// Entity fields read during collection.
const MODEL: usize = 0x8;
const SEEN: usize = 0x10;
const NUMBER: usize = 0xC0;
const KIND: usize = 0x138;
const PARTS_IN: usize = 0x298;
const PARTS_BEHIND: usize = 0x220;
const PARTS_BIT: (usize, u8) = (0x33D, 0x10);
const STAND: usize = 0x90;
const STRUCTURE: usize = 0x50;
const HAS_ONE: usize = 0x31;

/// Entries prefetched per round (matches hardware memory-level parallelism).
const BLOCK: usize = 12;

fn reads_model(kind: u8) -> bool {
    !matches!(kind, 0x0 | 0x1 | 0x8 | 0xD | 0x10 | 0x15 | 0x19)
}

#[inline(always)]
fn ask(at: usize) {
    // SAFETY: `PREFETCHT0` ignores unmapped addresses and causes no side effects.
    unsafe { _mm_prefetch::<_MM_HINT_T0>(at as *const i8) }
}

/// Prefetches dependent pointer chains for a block of neighboring scene entries.
///
/// # Safety
/// `things` contains pointers from a scene list the engine immediately traverses on this thread.
#[inline]
unsafe fn block(things: &mut [usize], frame: u32) {
    let mut model = [0usize; BLOCK];
    let mut parts = [0usize; BLOCK];
    for &t in things.iter() {
        for line in [0, NUMBER, KIND] {
            ask(t.wrapping_add(line));
        }
    }
    // SAFETY: mirrors the exact guarded reads performed by `GATHERS` immediately afterward.
    unsafe {
        for (n, t) in things.iter_mut().enumerate() {
            if *t == 0 || get::<u32>(*t + SEEN) != frame || get::<u32>(*t + NUMBER) == u32::MAX {
                *t = 0;
                continue;
            }
            let kind = get::<u8>(*t + KIND);
            if reads_model(kind) {
                model[n] = get(*t + MODEL);
                ask(model[n]);
                ask(model[n].wrapping_add(STRUCTURE));
            }
            if matches!(kind, 0x6 | 0x1B) {
                parts[n] = *t;
                for line in [PARTS_IN, PARTS_BEHIND, PARTS_BIT.0] {
                    ask(*t + line);
                }
            }
        }
        for n in 0..things.len() {
            if model[n] != 0 {
                model[n] = get(model[n] + STRUCTURE);
                ask(model[n]);
            }
            if parts[n] != 0 {
                let t = parts[n];
                let behind = get::<u8>(t + PARTS_BIT.0) & PARTS_BIT.1 == 0;
                parts[n] = if behind { get(t + PARTS_BEHIND) } else { 0 };
                ask(if behind { parts[n].wrapping_add(STAND) } else { get(t + PARTS_IN) });
            }
        }
        for n in 0..things.len() {
            if model[n] != 0 {
                model[n] = get(model[n]);
                ask(model[n]);
            }
            if parts[n] != 0 {
                ask(get(parts[n] + STAND));
            }
        }
        for &on in model[..things.len()].iter().filter(|&&on| on != 0) {
            ask(get::<usize>(on).wrapping_add(HAS_ONE));
        }
    }
}

/// Walks both scene lists ahead of the engine collector.
///
/// # Safety
/// `scene` is the live collector scene about to be traversed on this thread.
unsafe fn go_ahead(scene: usize, frame: u32) -> u64 {
    let mut entries = 0;
    for [list, count] in LISTS {
        // SAFETY: scene list header fields.
        let (list, count) = unsafe { (get::<usize>(scene + list), get::<u32>(scene + count)) };
        if list == 0 || count > TOO_MANY {
            continue;
        }
        entries += u64::from(count);
        for first in (0..count as usize).step_by(BLOCK) {
            let len = BLOCK.min(count as usize - first);
            // SAFETY: entries within bounds of the active scene list.
            let mut things: [usize; BLOCK] = std::array::from_fn(|n| if n < len { unsafe { get(list + (first + n) * ENTRY) } } else { 0 });
            // SAFETY: same thread immediately calls `GATHERS` on these exact entries.
            unsafe { block(&mut things[..len], frame) };
        }
    }
    entries
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static HEARTBEAT: AtomicBool = AtomicBool::new(false);
static DIAG_CALLS: AtomicU64 = AtomicU64::new(0);
static DIAG_ENTRIES: AtomicU64 = AtomicU64::new(0);
static DIAG_AHEAD_US: AtomicU64 = AtomicU64::new(0);
static DIAG_ENGINE_US: AtomicU64 = AtomicU64::new(0);

pub(super) fn active() -> bool {
    ACTIVE.load(Relaxed)
}

fn wanted() -> bool {
    !std::env::var("LARP_RAY_AHEAD")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

unsafe extern "system" fn gathers(scene: usize) -> usize {
    let base = BASE.load(Acquire);
    let diag = super::frame_diag::enabled();
    let t0 = diag.then(Instant::now);
    // SAFETY: live scene and active frame index immediately before `GATHERS`.
    let entries = unsafe { go_ahead(scene, get(base + FRAME)) };
    if !HEARTBEAT.swap(true, Relaxed) {
        tracing::info!(entries, "the engine: ray_ahead active at runtime for 0x3261fd0");
    }
    let ahead = t0.map(|t| t.elapsed());
    // SAFETY: forwards original call target and argument unchanged.
    let answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(base + GATHERS)(scene) };
    if let (Some(t), Some(a)) = (t0, ahead) {
        let total = t.elapsed();
        let calls = DIAG_CALLS.fetch_add(1, Relaxed) + 1;
        DIAG_ENTRIES.fetch_add(entries, Relaxed);
        DIAG_AHEAD_US.fetch_add(a.as_micros() as u64, Relaxed);
        DIAG_ENGINE_US.fetch_add(total.saturating_sub(a).as_micros() as u64, Relaxed);
        if calls % 600 == 0 {
            let n = calls as f64;
            let avg_e = DIAG_ENTRIES.swap(0, Relaxed) as f64 / 600.0;
            let avg_a = DIAG_AHEAD_US.swap(0, Relaxed) as f64 / 600_000.0;
            let avg_g = DIAG_ENGINE_US.swap(0, Relaxed) as f64 / 600_000.0;
            let _ = n;
            tracing::info!("ray_ahead (600 calls): entries={avg_e:.0} prefetch={avg_a:.2}ms gather={avg_g:.2}ms");
        }
    }
    answer
}

/// Installs the prefetch hook in front of `0x326_1FD0`.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !wanted() {
        tracing::info!("the engine: ray_ahead disabled (LARP_RAY_AHEAD=0)");
        return Ok(());
    }
    BASE.store(base, Release);
    // SAFETY: verified 5-byte `E8` call site before title threads begin.
    unsafe { larp_loader::call_site(base + CALL.0, &CALL.1, gathers as *const () as usize) }
        .map_err(|e| format!("ray_ahead at +{:#x}: {e}", CALL.0))?;
    ACTIVE.store(true, Release);
    tracing::info!("the engine: ray_ahead active for 0x3261fd0 (LARP_RAY_AHEAD=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_is_of_the_function_named() {
        let away = i32::from_le_bytes(CALL.1[1..].try_into().unwrap());
        assert_eq!((CALL.1[0], (CALL.0 + 5).wrapping_add_signed(away as isize)), (0xE8, GATHERS));
    }

    fn room(words: &[(usize, u64)]) -> usize {
        let mut all = vec![0u64; 0x80];
        for &(at, word) in words {
            // SAFETY: within local leaked fixture buffer.
            unsafe { all.as_mut_ptr().cast::<u8>().add(at).cast::<u64>().write_unaligned(word) };
        }
        all.leak().as_ptr() as usize
    }

    #[test]
    fn nothing_is_read_that_the_engine_does_not_read() {
        const NOW: u32 = 9;
        const NEVER: u64 = 0x18;
        let end = room(&[]) as u64;
        let way = room(&[(0, room(&[(0, end)]) as u64)]) as u64;
        let model = |to: u64| room(&[(STRUCTURE, to)]) as u64;
        let thing = |seen: u32, number: u32, kind: u8, fields: &[(usize, u64)]| {
            let mut all = vec![(SEEN, u64::from(seen)), (NUMBER, u64::from(number)), (KIND, u64::from(kind))];
            all.extend_from_slice(fields);
            room(&all)
        };
        let mut things = [
            0,
            thing(NOW - 1, 1, 2, &[(MODEL, NEVER)]),
            thing(NOW, u32::MAX, 2, &[(MODEL, NEVER)]),
            thing(NOW, 1, 0xD, &[(MODEL, NEVER)]),
            thing(NOW, 1, 2, &[(MODEL, 0)]),
            thing(NOW, 1, 2, &[(MODEL, model(0))]),
            thing(NOW, 1, 2, &[(MODEL, model(room(&[(0, 0)]) as u64))]),
            thing(NOW, 1, 2, &[(MODEL, model(way))]),
            thing(NOW, 1, 6, &[(MODEL, model(way)), (PARTS_BIT.0, 0), (PARTS_BEHIND, 0)]),
            thing(NOW, 1, 6, &[(MODEL, model(way)), (PARTS_BIT.0, 0), (PARTS_BEHIND, room(&[(STAND, end)]) as u64)]),
            thing(NOW, 1, 0x1B, &[(MODEL, model(way)), (PARTS_BIT.0, u64::from(PARTS_BIT.1)), (PARTS_BEHIND, NEVER), (PARTS_IN, end)]),
        ];
        // SAFETY: fixture pointers stay live for the test.
        unsafe { block(&mut things, NOW) };
    }
}

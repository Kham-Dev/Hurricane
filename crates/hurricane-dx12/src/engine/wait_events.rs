//! Replaces the engine's 40-event and 16-table-lock bitmask pools to fix two engine bugs:
//!
//! 1. Clearing slot 31 sign-extends a 32-bit rotated mask (`0x7FFF_FFFF`), permanently clearing
//!    slots 32..=39 for the rest of the process lifetime.
//! 2. When all slots are in use, `tzcnt(0) = 64` returns an out-of-bounds address past the pool,
//!    causing deadlocks or corrupting slot 0 on release.
//!
//! Spillover slots are allocated on demand and reused safely.
//! `LARP_WAIT_EVENTS=0` disables the replacement.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

use windows_sys::Win32::System::Threading::CreateEventW;

const SWITCH: &str = "LARP_WAIT_EVENTS";

#[derive(Debug, Clone, Copy)]
struct BitPools {
    events: BitPool,
    locks: BitPool,
}

#[derive(Debug, Clone, Copy)]
struct BitPool {
    take: (usize, &'static [u8]),
    give: (usize, &'static [u8]),
    mask: usize,
    first: usize,
    stride: usize,
    count: usize,
}

#[rustfmt::skip]
const POOLS: BitPools = BitPools {
    events: BitPool {
        take: (
            0x55D_43A0,
            &[
                0x48, 0x8B, 0x05, 0x59, 0x1B, 0xA1, 0x04, 0xF3, 0x48, 0x0F, 0xBC, 0xC8, 0xBA, 0xFE, 0xFF, 0xFF, 0xFF, 0xD3,
                0xC2, 0x48, 0x63, 0xD2, 0x48, 0x21, 0xC2, 0xF0, 0x48, 0x0F, 0xB1, 0x15, 0x3E, 0x1B, 0xA1, 0x04, 0x75, 0xE3,
                0x48, 0x8D, 0x05, 0xF5, 0x17, 0xA1, 0x04, 0x48, 0x8D, 0x04, 0xC8, 0xC3,
            ],
        ),
        give: (
            0x503_0CD0,
            &[
                0x48, 0x8D, 0x05, 0xE9, 0x4E, 0xFB, 0x04, 0x29, 0xC1, 0xB8, 0x01, 0x00, 0x00, 0x00, 0xC1, 0xE9, 0x03, 0xC4,
                0xE2, 0xF1, 0xF7, 0xC0, 0xF0, 0x48, 0x09, 0x05, 0x12, 0x52, 0xFB, 0x04, 0xC3,
            ],
        ),
        mask: 0x9FE_5F00,
        first: 0x9FE_5BC0,
        stride: 8,
        count: 40,
    },
    locks: BitPool {
        take: (
            0xAD_5DB0,
            &[
                0x48, 0x8B, 0x05, 0x51, 0x01, 0x51, 0x09, 0xF3, 0x48, 0x0F, 0xBC, 0xC8, 0xBA, 0xFE, 0xFF, 0xFF, 0xFF, 0xD3,
                0xC2, 0x48, 0x63, 0xD2, 0x48, 0x21, 0xC2, 0xF0, 0x48, 0x0F, 0xB1, 0x15, 0x36, 0x01, 0x51, 0x09, 0x75, 0xE3,
                0xC1, 0xE1, 0x05, 0x48, 0x8D, 0x05, 0xE2, 0xFD, 0x50, 0x09, 0x48, 0x8D, 0x84, 0x01, 0x40, 0x01, 0x00, 0x00,
                0xC3,
            ],
        ),
        give: (
            0x44_8320,
            &[
                0x48, 0x8D, 0x05, 0x99, 0xD8, 0xB9, 0x09, 0x29, 0xC1, 0xB8, 0x01, 0x00, 0x00, 0x00, 0x81, 0xC1, 0xC0, 0xFE,
                0xFF, 0xFF, 0xC1, 0xE9, 0x05, 0xC4, 0xE2, 0xF1, 0xF7, 0xC0, 0xF0, 0x48, 0x09, 0x05, 0xC4, 0xDB, 0xB9, 0x09,
                0xC3,
            ],
        ),
        mask: 0x9FE_5F08,
        first: 0x9FE_5D00,
        stride: 32,
        count: 16,
    },
};

#[repr(C, align(32))]
struct Own([AtomicU64; 4]);

#[derive(Clone, Copy)]
enum Fresh {
    Event,
    Lock,
}

struct Pool {
    what: &'static str,
    mask: usize,
    first: usize,
    stride: usize,
    count: usize,
    fresh: Fresh,
    lock: OnceLock<[u64; 4]>,
    own: Mutex<(Vec<usize>, Vec<usize>)>,
}

impl Pool {
    /// # Safety
    /// `mask` points to an aligned u64 owned exclusively by this pool and startup init;
    /// `first` covers `count` entries spaced `stride` bytes apart.
    unsafe fn new(what: &'static str, base: usize, p: &BitPool, fresh: Fresh) -> Self {
        Self {
            what,
            mask: base + p.mask,
            first: base + p.first,
            stride: p.stride,
            count: p.count,
            fresh,
            lock: OnceLock::new(),
            own: Mutex::default(),
        }
    }

    fn mask(&self) -> &AtomicU64 {
        // SAFETY: by `new`'s contract.
        unsafe { &*(self.mask as *const AtomicU64) }
    }

    fn own(&self) -> MutexGuard<'_, (Vec<usize>, Vec<usize>)> {
        self.own.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn take(&self) -> usize {
        let places = u64::MAX >> (64 - self.count);
        let taken = self.mask().fetch_update(Ordering::Acquire, Ordering::Relaxed, |free| {
            let free_here = free & places;
            (free_here != 0).then(|| free ^ (free_here & free_here.wrapping_neg()))
        });
        let at = match taken {
            Ok(free) => self.first + (free & places).trailing_zeros() as usize * self.stride,
            Err(_) => return self.take_own(),
        };
        if matches!(self.fresh, Fresh::Lock) {
            // SAFETY: exclusively owned slot; captures initial zeroed/template lock words once.
            self.lock.get_or_init(|| unsafe { (at as *const [u64; 4]).read() });
        }
        at
    }

    fn take_own(&self) -> usize {
        loop {
            if let Some(at) = self.own().1.pop() {
                return at;
            }
            if let Some(words) = self.words() {
                let at = std::ptr::from_ref(Box::leak(Box::new(Own(words.map(AtomicU64::new))))) as usize;
                let mut own = self.own();
                own.0.push(at);
                let made = own.0.len();
                drop(own);
                if made.is_power_of_two() {
                    tracing::info!(
                        "{}: all {} built-in slots busy, allocated {made} spillover slot(s) ({SWITCH})",
                        self.what,
                        self.count
                    );
                }
                return at;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            if self.mask().load(Ordering::Acquire) & (u64::MAX >> (64 - self.count)) != 0 {
                return self.take();
            }
        }
    }

    fn words(&self) -> Option<[u64; 4]> {
        match self.fresh {
            Fresh::Event => {
                // SAFETY: unnamed auto-reset Win32 event with default security.
                let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
                (!event.is_null()).then_some([event as u64, 0, 0, 0])
            }
            Fresh::Lock => self.lock.get().copied(),
        }
    }

    fn give(&self, at: usize) {
        let offset = at.wrapping_sub(self.first);
        if offset < self.count * self.stride {
            self.mask().fetch_or(1 << (offset / self.stride), Ordering::Release);
            return;
        }
        let mut own = self.own();
        if own.0.contains(&at) && !own.1.contains(&at) {
            own.1.push(at);
            return;
        }
        drop(own);
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::warn!("{}: ignored unknown slot release {at:#x} (logged once)", self.what));
    }
}

static EVENTS: OnceLock<Pool> = OnceLock::new();
static LOCKS: OnceLock<Pool> = OnceLock::new();
const PLACED: &str = "initialized before installing hooks";

extern "system" fn take_event() -> usize {
    EVENTS.get().expect(PLACED).take()
}
extern "system" fn give_event(at: usize) {
    EVENTS.get().expect(PLACED).give(at)
}
extern "system" fn take_lock() -> usize {
    LOCKS.get().expect(PLACED).take()
}
extern "system" fn give_lock(at: usize) {
    LOCKS.get().expect(PLACED).give(at)
}

/// # Safety
/// The program of this build is mapped at `base`, stays mapped, and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("wait events: disabled ({SWITCH}=0)");
        return Ok(());
    }
    let BitPools { events, locks } = POOLS;
    let functions = [
        (events.give, give_event as *const () as usize),
        (events.take, take_event as *const () as usize),
        (locks.give, give_lock as *const () as usize),
        (locks.take, take_lock as *const () as usize),
    ];
    for ((rva, code), _) in functions {
        // SAFETY: by contract, mapped code of the image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            return Err(format!("code at +{rva:#x} does not match expected bytes"));
        }
    }
    // SAFETY: pools belong to this verified image layout.
    let _ = unsafe { EVENTS.set(Pool::new("wait events", base, &events, Fresh::Event)) };
    // SAFETY: as above.
    let _ = unsafe { LOCKS.set(Pool::new("table locks", base, &locks, Fresh::Lock)) };
    for ((rva, code), hook) in functions {
        // SAFETY: full function bytes verified above; first instruction is 7 bytes.
        unsafe { larp_loader::replace(base + rva, &code[..7], hook) }
            .map_err(|e| format!("title+{rva:#x}: {e}"))?;
    }
    tracing::info!("wait events: replaced 40-event and 16-lock pools with spillover ({SWITCH}=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{SetEvent, WaitForSingleObject};

    fn pool(count: usize, stride: usize, fresh: Fresh) -> (Pool, usize) {
        let own = |i: usize| Own(std::array::from_fn(|w| AtomicU64::new((i * 4 + w) as u64)));
        let memory: &'static [Own] = Vec::leak((0..64).map(own).collect());
        let base = memory.as_ptr() as usize;
        memory[0].0[0].store(u64::MAX >> (64 - count), Ordering::Relaxed);
        let p = BitPool { take: (0, &[]), give: (0, &[]), mask: 0, first: 64, stride, count };
        // SAFETY: test-owned leaked slice.
        (unsafe { Pool::new("test", base, &p, fresh) }, base + 64)
    }

    #[test]
    fn slot_31_preserves_upper_slots_and_spillover_works() {
        let (pool, first) = pool(40, 8, Fresh::Event);
        let title: HashSet<usize> = (0..40).map(|_| pool.take()).collect();
        assert_eq!(pool.mask().load(Ordering::Relaxed), 0);
        pool.give(first + 35 * 8);
        pool.give(first + 31 * 8);
        assert_eq!((pool.take(), pool.take()), (first + 31 * 8, first + 35 * 8));
        let more = [pool.take(), pool.take()];
        assert!(more[0] != more[1] && more.iter().all(|at| !title.contains(at)));
        for at in more {
            // SAFETY: spillover event handle stored in first word.
            unsafe {
                let event = (at as *const usize).read() as _;
                assert_eq!(WaitForSingleObject(event, 0), WAIT_TIMEOUT);
                assert_ne!(SetEvent(event), 0);
                assert_eq!(WaitForSingleObject(event, 0), WAIT_OBJECT_0);
                assert_eq!(WaitForSingleObject(event, 0), WAIT_TIMEOUT);
            }
        }
        pool.give(more[0]);
        assert_eq!(pool.take(), more[0]);
    }

    #[test]
    fn lock_spillover_copies_template() {
        let (pool, first) = pool(16, 32, Fresh::Lock);
        // SAFETY: test-owned slots.
        let words = |at: usize| unsafe { (at as *const [u64; 4]).read() };
        let fresh = words(first);
        pool.mask().store(u64::MAX, Ordering::Relaxed);
        assert_eq!(pool.take(), first);
        // SAFETY: mutate active slot after template capture.
        unsafe { (first as *mut u64).write(77) };
        for place in 1..16 {
            assert_eq!(pool.take(), first + place * 32);
        }
        let ours = pool.take();
        assert_eq!(ours % 32, 0);
        assert_eq!(words(ours), fresh);
    }

    #[test]
    fn offsets_match_instruction_operands() {
        let t = POOLS;
        let names = |(rva, code): (usize, &[u8]), operand: usize, end: usize| {
            let d = i32::from_le_bytes(code[operand..operand + 4].try_into().unwrap());
            (rva + end).wrapping_add_signed(d as isize)
        };
        assert_eq!(names(t.events.take, 3, 7), t.events.mask);
        assert_eq!(names(t.events.take, 39, 43), t.events.first);
        assert_eq!(names(t.locks.take, 3, 7), t.locks.mask);
        assert_eq!(names(t.locks.take, 42, 46) + 0x140, t.locks.first);
        assert_eq!(names(t.events.give, 3, 7), t.events.first);
        assert_eq!(names(t.events.give, 26, 30), t.events.mask);
        assert_eq!(names(t.locks.give, 3, 7) + 0x140, t.locks.first);
        assert_eq!(names(t.locks.give, 32, 36), t.locks.mask);
    }
}

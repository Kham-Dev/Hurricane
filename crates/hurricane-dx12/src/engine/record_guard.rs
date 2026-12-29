//! Guards engine type-0x1A record sets against 16-bit capacity wraparound (`> 0xFFE0` bytes).
//!
//! When a record set grows past 64 KiB, its capacity truncates to `u16` and subsequent pushes write
//! ~64 KiB below the buffer base, corrupting the heap. Before a push crosses `NEAR`, kills the
//! oldest live records down to `KEEP` and invokes the title's own compaction pass.
//!
//! `LARP_RECORD_GUARD=0` disables the guard.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

const SWITCH: &str = "LARP_RECORD_GUARD";
const NEAR: u32 = 0xFF00;
const KEEP: u32 = 0x8000;
const PUSH: u32 = 0x30;
const LINE_EVERY_MS: u64 = 30_000;

#[derive(Clone, Copy)]
struct Code {
    rva: usize,
    bytes: &'static [u8],
}

#[derive(Clone, Copy)]
struct RecordSetGuard {
    pusher: Code,
    pusher_body: Code,
    pusher_call: Code,
    kill: Code,
    kill_clear: Code,
    kill_release: Code,
    compact: Code,
    grow_cap_store: Code,
    dedup_keep: Code,
    base_at: usize,
    count_at: usize,
    used_at: usize,
    cap_at: usize,
    record_size_at: usize,
    record_type_at: usize,
}

const SITE: RecordSetGuard = RecordSetGuard {
    pusher: Code { rva: 0x4E4_E010, bytes: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28] },
    pusher_body: Code {
        rva: 0x4E4_E019,
        bytes: &[
            0x4D, 0x89, 0xCE, 0x4C, 0x89, 0xC3, 0x41, 0xB0, 0x1A, 0x41, 0xB1, 0x20, 0x48, 0x89, 0xCE, 0xE8, 0x63, 0x4D, 0xF5, 0xFF,
        ],
    },
    pusher_call: Code { rva: 0x4E4_DF49, bytes: &[0xE8, 0xC2, 0x00, 0x00, 0x00] },
    kill: Code {
        rva: 0x4E4_E790,
        bytes: &[
            0x56, 0x48, 0x83, 0xEC, 0x20, 0x0F, 0xB7, 0x41, 0x0C, 0xA9, 0x00, 0x10, 0x00, 0x00, 0x75, 0x1A, 0x25, 0xFF, 0xEF, 0x00, 0x00,
        ],
    },
    kill_clear: Code {
        rva: 0x4E4_E7A5,
        bytes: &[0xC7, 0x41, 0x08, 0x00, 0x00, 0x00, 0x00, 0xC6, 0x41, 0x0F, 0x00, 0x66, 0x89, 0x41, 0x0C],
    },
    kill_release: Code { rva: 0x4E4_E7BA, bytes: &[0x48, 0x89, 0xCE, 0xE8, 0xDE, 0x34, 0xF8, 0xFF] },
    compact: Code {
        rva: 0x529_6600,
        bytes: &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x18],
    },
    grow_cap_store: Code { rva: 0x4DA_2EAC, bytes: &[0x49, 0x89, 0x5E, 0x08, 0x66, 0x41, 0x89, 0x7E, 0x28] },
    dedup_keep: Code { rva: 0x4E4_E59E, bytes: &[0x80, 0xFB, 0x1A, 0x74, 0xB8] },
    base_at: 8,
    count_at: 0x24,
    used_at: 0x26,
    cap_at: 0x28,
    record_size_at: 0xE,
    record_type_at: 0xF,
};

static BASE: OnceLock<usize> = OnceLock::new();
static PREVENTED: AtomicU64 = AtomicU64::new(0);
static KILLED: AtomicU64 = AtomicU64::new(0);
static BROKEN: AtomicU64 = AtomicU64::new(0);
static AFTER_BAD: AtomicU64 = AtomicU64::new(0);
static LAST_LINE: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();
static BROKEN_TOLD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

type TitleFn = unsafe extern "system" fn(u64);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Head {
    base: u64,
    count: u16,
    used: u16,
    cap: u16,
}

impl Head {
    fn from(t: &RecordSetGuard, b: &[u8; 0x30]) -> Head {
        let u16_at = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let mut base = [0; 8];
        base.copy_from_slice(&b[t.base_at..t.base_at + 8]);
        Head { base: u64::from_le_bytes(base), count: u16_at(t.count_at), used: u16_at(t.used_at), cap: u16_at(t.cap_at) }
    }
}

fn records(t: &RecordSetGuard, h: &Head, rd: impl Fn(u64) -> [u8; 16]) -> Option<Vec<(u64, u8, u8)>> {
    if h.cap == 0 || h.used > h.cap || h.base < 1 << 16 || h.base >= 1 << 47 || u32::from(h.count) * 0x10 > u32::from(h.used) {
        return None;
    }
    let end = h.base + u64::from(h.cap);
    let mut pos = end - u64::from(h.used);
    let mut v = Vec::with_capacity(usize::from(h.count));
    for _ in 0..h.count {
        if pos + 0x10 > end {
            return None;
        }
        let r = rd(pos);
        let (size, ty) = (r[t.record_size_at], r[t.record_type_at]);
        if size < 0x10 || ty > 0x24 || pos + u64::from(size) > end {
            return None;
        }
        v.push((pos, size, ty));
        pos += u64::from(size);
    }
    (pos == end).then_some(v)
}

fn live(recs: &[(u64, u8, u8)]) -> u32 {
    recs.iter().filter(|r| r.2 != 0).map(|r| u32::from(r.1)).sum()
}

fn oldest_to_kill(recs: &[(u64, u8, u8)], keep: u32) -> (Vec<u64>, u32) {
    let mut left = live(recs);
    let mut kill = Vec::new();
    for &(at, size, ty) in recs.iter().rev() {
        if left <= keep {
            break;
        }
        if ty != 0 {
            kill.push(at);
            left -= u32::from(size);
        }
    }
    (kill, left)
}

fn plan(t: &RecordSetGuard, h: &Head, rd: impl Fn(u64) -> [u8; 16]) -> Result<Option<Vec<u64>>, ()> {
    if u32::from(h.used) + PUSH <= NEAR {
        return Ok(None);
    }
    let recs = records(t, h, rd).ok_or(())?;
    if live(&recs) + PUSH <= NEAR {
        return Ok(None);
    }
    Ok(Some(oldest_to_kill(&recs, KEEP).0))
}

unsafe fn head(t: &RecordSetGuard, c: u64) -> Head {
    // SAFETY: caller ensures `c` is a live record set on this thread.
    Head::from(t, &unsafe { std::ptr::read_volatile(c as *const [u8; 0x30]) })
}

fn record_bytes(at: u64) -> [u8; 16] {
    // SAFETY: validated within `[base, base + cap)` by `records()`.
    unsafe { std::ptr::read_volatile(at as *const [u8; 16]) }
}

fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

unsafe extern "C" fn pushing(regs: *mut larp_loader::callhook::Regs) {
    if BUSY.try_with(Cell::get).unwrap_or(true) {
        return;
    }
    let Some(&base) = BASE.get() else {
        return;
    };
    // SAFETY: thunk passes saved register state.
    let c = unsafe { (*regs).rcx };
    if c == 0 || c & 7 != 0 || c >= 1 << 47 {
        return;
    }
    let t = &SITE;
    // SAFETY: live set pointer passed to the pusher on this thread.
    let h = unsafe { head(t, c) };
    let kill = match plan(t, &h, record_bytes) {
        Ok(Some(kill)) => kill,
        Ok(None) => return,
        Err(()) => {
            BROKEN.fetch_add(1, Relaxed);
            if BROKEN_TOLD.fetch_add(1, Relaxed) < 16 {
                tracing::warn!(
                    "record guard: set {c:#x} near 16-bit limit with inconsistent walk: count {} used {:#x} cap {:#x}",
                    h.count, h.used, h.cap
                );
            }
            return;
        }
    };
    let _ = BUSY.try_with(|b| b.set(true));
    // SAFETY: verified title `kill` and `compact` functions invoked on this thread's live set.
    unsafe {
        let kill_fn: TitleFn = std::mem::transmute(base + t.kill.rva);
        let compact_fn: TitleFn = std::mem::transmute(base + t.compact.rva);
        for &at in &kill {
            kill_fn(at);
        }
        compact_fn(c);
    }
    let _ = BUSY.try_with(|b| b.set(false));
    // SAFETY: as above.
    let after = unsafe { head(t, c) };
    let ok = records(t, &after, record_bytes).is_some() && u32::from(after.used) + PUSH <= NEAR;
    if !ok && AFTER_BAD.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            "record guard: set {c:#x} still inconsistent after compact: count {} used {:#x} cap {:#x}",
            after.count, after.used, after.cap
        );
    }
    let n = PREVENTED.fetch_add(1, Relaxed) + 1;
    let killed = KILLED.fetch_add(kill.len() as u64, Relaxed) + kill.len() as u64;
    let now = now_ms() + 1;
    let last = LAST_LINE.load(Relaxed);
    if (last == 0 || now >= last + LINE_EVERY_MS) && LAST_LINE.compare_exchange(last, now, Relaxed, Relaxed).is_ok() {
        tracing::warn!(
            "record guard: prevented {n} 16-bit record-set overflow(s) ({killed} oldest records dropped; broken {}, bad_after {})",
            BROKEN.load(Relaxed),
            AFTER_BAD.load(Relaxed),
        );
    }
}

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("record guard: disabled ({SWITCH}=0)");
        return Ok(());
    }
    let t = &SITE;
    for (what, code) in [
        ("pusher", t.pusher),
        ("pusher_body", t.pusher_body),
        ("pusher_call", t.pusher_call),
        ("kill", t.kill),
        ("kill_clear", t.kill_clear),
        ("kill_release", t.kill_release),
        ("compact", t.compact),
        ("grow_cap_store", t.grow_cap_store),
        ("dedup_keep", t.dedup_keep),
    ] {
        // SAFETY: mapped code of this verified image.
        if unsafe { std::slice::from_raw_parts((base + code.rva) as *const u8, code.bytes.len()) } != code.bytes {
            return Err(format!("{what} at +{:#x} does not match expected bytes", code.rva));
        }
    }
    let _ = BASE.set(base);
    let _ = START.get_or_init(Instant::now);
    // SAFETY: verified prologue with no RIP-relative operands.
    unsafe { larp_loader::callhook::hook_entry(base + t.pusher.rva, t.pusher.bytes, pushing) }
        .map_err(|e| format!("title+{:#x}: {e}", t.pusher.rva))?;
    tracing::info!("record guard: 16-bit type-0x1A record-set overflow guard installed ({SWITCH}=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(n: usize, cap: u16) -> (Vec<u8>, Head) {
        let mut buf = vec![0u8; usize::from(cap)];
        let used = n * 0x30;
        let start = usize::from(cap) - used;
        for i in 0..n {
            buf[start + i * 0x30 + 0xE] = 0x30;
            buf[start + i * 0x30 + 0xF] = 0x1A;
        }
        (buf, Head { base: 0x10_0000, count: n as u16, used: used as u16, cap })
    }

    fn rd(buf: &[u8], base: u64) -> impl Fn(u64) -> [u8; 16] + '_ {
        move |at| {
            let o = (at - base) as usize;
            buf[o..o + 16].try_into().unwrap()
        }
    }

    #[test]
    fn full_set_trims_oldest_half_and_respects_dead_records() {
        let (buf, h) = set(1364, 0xFFE0);
        let recs = records(&SITE, &h, rd(&buf, h.base)).unwrap();
        let kill = plan(&SITE, &h, rd(&buf, h.base)).unwrap().unwrap();
        let (_, left) = oldest_to_kill(&recs, KEEP);
        assert!(left <= KEEP && left + 0x30 > KEEP);
        assert_eq!(kill[0], recs.last().unwrap().0);

        let (mut buf2, h2) = set(1364, 0xFFE0);
        let start = 0xFFE0 - 1364 * 0x30;
        for i in 0..700 {
            buf2[start + i * 0x30 + 0xF] = 0;
        }
        assert_eq!(plan(&SITE, &h2, rd(&buf2, h2.base)), Ok(None));
    }
}

//! Exact written byte bounds for engine buffer unlocks where the caller knows how many entries
//! were filled from byte 0.
//!
//! When the engine unlocks a buffer it does not write `[begin, end]` into the lock record because
//! the console GPU reads CPU memory directly. For large scene and ray-tracing buffers sized for
//! worst-case counts, copying the entire buffer on every unlock thrashes the CPU L3 cache and PCIe
//! bus. These call-site hooks read the exact element count just before `UNLOCK` (`0x04E8_ABD0`)
//! and pass the tight byte length to [`super::buffers::Buffers::unlocked`].
//!
//! `LARP_PC_RENDER_WRITTEN=0`: fall back to full-buffer unlocks.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};

use crate::title::get;

/// Where the engine holds the written element count at each unlock call site.
#[derive(Clone, Copy)]
enum Count {
    /// Register `ebx`.
    Ebx,
    /// Low 16 bits of register `esi`.
    Si,
    /// 16-bit global at `base + rva`.
    Word(usize),
    /// 32-bit global at `base + rva`.
    Dword(usize),
}

/// Verified unlock call sites: `(call_rva, count_source, entry_bytes)`.
const CALLS: [(usize, Count, u64); 9] = [
    // Instance lists filtered by mask.
    (0x0007_58E3, Count::Ebx, 0x40),
    // Scene object indices corresponding to the instances above.
    (0x016E_FEFB, Count::Ebx, 2),
    // Dynamic transform entries for moving geometry structures.
    (0x016F_039B, Count::Dword(0x840_DCAC), 8),
    // Geometry metadata rows referenced by ray shaders.
    (ROWS, Count::Word(0x840_D918), ROW),
    // Four scene tables copied out of engine memory.
    (0x016F_053F, Count::Si, 0x44),
    (0x016F_0663, Count::Dword(0x840_644C), 0x30),
    (0x016F_0730, Count::Dword(0x840_645C), 4),
    (0x016F_0800, Count::Dword(0x840_6484), 0x14),
    (0x016F_1E54, Count::Dword(0x840_C804), 0xB0),
];

const ROWS: usize = 0x016F_0421;
const ROW: u64 = 0x74;
const UNLOCK: usize = 0x04E8_ABD0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static HITS: AtomicU64 = AtomicU64::new(0);
static SPARED_BYTES: AtomicU64 = AtomicU64::new(0);
static HEARTBEAT: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Written byte count for the unlock currently executing on this thread.
    static SAID: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Returns and clears the exact written byte count for the current thread's active unlock.
#[inline]
pub(super) fn said() -> Option<u64> {
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    SAID.take()
}

/// Records bytes avoided by clamping an unlock to its exact written count.
#[inline]
pub(super) fn spared(bytes: u64) {
    HITS.fetch_add(1, Relaxed);
    SPARED_BYTES.fetch_add(bytes, Relaxed);
    if !HEARTBEAT.swap(true, Relaxed) {
        tracing::info!("PC renderer: exact RT/scene buffer unlock bounds active at runtime");
    }
}

/// Periodic diagnostic summary appended to `buffers::line()`.
pub(super) fn line() -> Option<String> {
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    let hits = HITS.load(Relaxed);
    let mib = SPARED_BYTES.load(Relaxed) >> 20;
    Some(format!("exact_unlocks={hits}/{mib}MiB_spared"))
}

/// Computes the exact written byte length for a verified call site.
///
/// # Safety
/// The retail image is mapped at `base`.
unsafe fn bytes(call_rva: usize, base: usize, ebx: u32, esi: u32) -> Option<u64> {
    let &(_, count, entry) = CALLS.iter().find(|c| c.0 == call_rva)?;
    let count = match count {
        Count::Ebx => ebx,
        Count::Si => esi & 0xffff,
        // SAFETY: engine globals just updated by the calling thread prior to unlock.
        Count::Word(at) => unsafe { get::<u16>(base + at) }.into(),
        // SAFETY: engine globals just updated by the calling thread prior to unlock.
        Count::Dword(at) => unsafe { get::<u32>(base + at) },
    };
    Some(u64::from(count.max(1)) * entry)
}

#[unsafe(naked)]
unsafe extern "system" fn unlocks() {
    core::arch::naked_asm!(
        "mov edx, ebx",
        "mov r8d, esi",
        "mov r9, [rsp]",
        "jmp {f}",
        f = sym unlock
    )
}

unsafe extern "system" fn unlock(lock: usize, ebx: u32, esi: u32, back: usize) -> u64 {
    let base = BASE.load(Relaxed);
    let call_rva = back.wrapping_sub(base).wrapping_sub(5);
    // SAFETY: `call_rva` is one of the verified 5-byte `E8` call sites targeting `UNLOCK`.
    SAID.set(unsafe { bytes(call_rva, base, ebx, esi) });
    // SAFETY: forwards directly to the original unlock function with its original argument.
    let answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> u64>(base + UNLOCK)(lock) };
    SAID.set(None);
    answer
}

fn call_bytes(at: usize, to: usize) -> [u8; 5] {
    let away = (to.wrapping_sub(at + 5) as i32).to_le_bytes();
    [0xE8, away[0], away[1], away[2], away[3]]
}

/// Installs the 9 verified unlock call-site hooks.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_PC_RENDER_WRITTEN").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        tracing::info!("PC renderer: exact RT/scene buffer unlock bounds disabled (LARP_PC_RENDER_WRITTEN=0)");
        return Ok(());
    }
    BASE.store(base, Release);
    for (at, ..) in CALLS {
        let expected = call_bytes(at, UNLOCK);
        // SAFETY: mapped image before title threads start; `call_site` checks exact bytes.
        let got = unsafe { std::slice::from_raw_parts((base + at) as *const u8, 5) };
        if got != expected {
            return Err(format!("unlock bound site +{at:#x} differs: {got:02x?} != {expected:02x?}"));
        }
    }
    for (at, ..) in CALLS {
        // SAFETY: verified above; trampoline preserves ABI and forwards exact `lock` argument.
        unsafe { larp_loader::call_site(base + at, &call_bytes(at, UNLOCK), unlocks as *const () as usize) }
            .map_err(|e| format!("unlock bound hook at +{at:#x}: {e}"))?;
    }
    ACTIVE.store(true, Release);
    tracing::info!("PC renderer: exact RT/scene buffer unlock bounds active (9 sites, LARP_PC_RENDER_WRITTEN=0 disables)");
    Ok(())
}

#[cfg(test)]
pub(super) fn say(bytes: u64) {
    ACTIVE.store(true, Release);
    SAID.set(Some(bytes));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_encodings_match_unlock_target() {
        assert_eq!(call_bytes(0x0007_58E3, UNLOCK), [0xE8, 0xE8, 0x52, 0xE1, 0x04]);
        assert_eq!(call_bytes(0x016F_0421, UNLOCK), [0xE8, 0xAA, 0xA7, 0x79, 0x03]);
        assert_eq!(call_bytes(0x016F_1E54, UNLOCK), [0xE8, 0x77, 0x8D, 0x79, 0x03]);
    }

    #[test]
    fn counts_decode_from_registers_and_globals() {
        let variables = [7u32, 0x9_0003];
        let base = |at: usize| (variables.as_ptr() as usize).wrapping_sub(at);
        // SAFETY: local fixture array.
        unsafe {
            assert_eq!(bytes(0x0007_58E3, 0, 400, 1), Some(400 * 64));
            assert_eq!(bytes(0x016E_FEFB, 0, 0, 1), Some(2), "zero clamps to one entry");
            assert_eq!(bytes(0x016F_053F, 0, 1, 0x5_0002), Some(2 * 0x44));
            assert_eq!(bytes(0x016F_0663, base(0x840_644C), 1, 1), Some(7 * 0x30));
            assert_eq!(bytes(0x016F_0421, base(0x840_D918 - 4), 1, 1), Some(3 * 0x74), "16-bit count");
            assert_eq!(bytes(0x1234, 0, 1, 1), None);
        }
    }

    #[test]
    fn naked_trampoline_preserves_counts_and_return_address() {
        unsafe extern "system" fn sees(lock: usize, ebx: u32, esi: u32, back: usize) -> u64 {
            assert!(back != 0);
            lock as u64 + (u64::from(ebx) << 16) + (u64::from(esi) << 32)
        }
        #[unsafe(naked)]
        unsafe extern "system" fn over() {
            core::arch::naked_asm!("mov edx, ebx", "mov r8d, esi", "mov r9, [rsp]", "jmp {f}", f = sym sees)
        }
        #[unsafe(naked)]
        unsafe extern "system" fn calls(_lock: usize) -> u64 {
            core::arch::naked_asm!(
                "push rbx",
                "push rsi",
                "sub rsp, 0x28",
                "mov ebx, 2",
                "mov esi, 3",
                "call {f}",
                "add rsp, 0x28",
                "pop rsi",
                "pop rbx",
                "ret",
                f = sym over
            )
        }
        // SAFETY: self-contained test trampolines.
        assert_eq!(unsafe { calls(1) }, 1 + (2 << 16) + (3 << 32));
    }

    #[test]
    #[ignore = "needs HURRICANE_TEST_PROGRAM pointing to hurricane-native.exe"]
    fn retail_image_matches_all_nine_unlock_call_sites() {
        let path = std::env::var("HURRICANE_TEST_PROGRAM").expect("HURRICANE_TEST_PROGRAM must be set");
        let file = std::fs::read(path).unwrap();
        let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        let u16_at = |at: usize| u16::from_le_bytes(file[at..at + 2].try_into().unwrap()) as usize;
        let pe = u32_at(0x3c);
        let nsec = u16_at(pe + 6);
        let opt = u16_at(pe + 20);
        let rva_slice = |rva: usize, len: usize| -> &[u8] {
            for i in 0..nsec {
                let s = pe + 24 + opt + i * 40;
                let (vsz, vaddr, rsz, raddr) = (u32_at(s + 8), u32_at(s + 12), u32_at(s + 16), u32_at(s + 20));
                if vaddr <= rva && rva + len <= vaddr + vsz.max(rsz) {
                    let off = raddr + (rva - vaddr);
                    return &file[off..off + len];
                }
            }
            panic!("RVA {rva:#x} not found in image");
        };
        for (at, ..) in CALLS {
            assert_eq!(rva_slice(at, 5), call_bytes(at, UNLOCK), "mismatch at +{at:#x}");
        }
    }
}

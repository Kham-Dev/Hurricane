//! Eliminates global file-stream read lock (`+0x75E7600`) contention inside `+0x86F8E0`.
//!
//! Retail `+0x86F8E0` is the sole runtime lock/unlock user of `+0x75E7600` in
//! `.text` (`+0x247104F` is boot-time initialization; `+0x86F960` acquire and
//! `+0x86F9C9` release are the only runtime references). In `play.log`, that
//! single global lock causes up to `29.3 ms/fr` (`49.6 ms` max, ~160 hits/fr)
//! of thread contention during streaming bursts because it wraps blocking
//! `Seek + Seek + Read` I/O across shared handles on one global mutex.
//!
//! On cache misses (`entry[flag*8 + 8] == 0`), this detour:
//! 1. In default `Mode::Positional`, verifies when the device is the archive
//!    reader (`+0x62FD480`) backed strictly by nested archives / the local
//!    overlapped file device (`+0x62FC550`), and the handle's entry is
//!    uncompressed and unencrypted. For those entries it calls the stateless
//!    positional reader (`+0x1330C10` -> `ReadBulk` -> `FILE_FLAG_OVERLAPPED`
//!    `ReadFile`) completely lock-free without touching the handle's cursor.
//! 2. For any other device or compressed/encrypted entry (or when forced via
//!    `HURRICANE_IO_LOCK=handle|device`), eliminates the redundant first `Seek`
//!    and serializes `Seek + Read` on a 64-way striped `Mutex<()>` (`Mode::Handle`
//!    fallback by default; `HURRICANE_IO_LOCK=0` restores the stock path).
//! 3. Logs lock-free vs locked counts, unique `device` / `handle` counts,
//!    primary vtable RVA, and residual shard contention every 5 seconds.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const FUNC_RVA: usize = 0x0086_F8E0;
const FUNC_ENTRY: [u8; 12] = [
    0x41, 0x57, // push r15
    0x41, 0x56, // push r14
    0x56, // push rsi
    0x57, // push rdi
    0x55, // push rbp
    0x53, // push rbx
    0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
];

const VERIFIED_SITES: &[(usize, &[u8])] = &[
    (
        0x0086_F960,
        &[0x48, 0x8D, 0x0D, 0x99, 0x7C, 0xD7, 0x06, 0x48, 0x89, 0x07, 0xE8, 0xD1, 0x51, 0x79, 0xFF],
    ),
    (
        0x0086_F9C9,
        &[0x48, 0x8D, 0x0D, 0x30, 0x7C, 0xD7, 0x06, 0x48, 0x89, 0x06, 0xE8, 0xD8, 0xE0, 0x52, 0x04],
    ),
    (
        0x0086_FA4A,
        &[
            0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x00, 0x66, 0xFF,
            0x80, 0x80, 0x07, 0x00, 0x00,
        ],
    ),
];

const POSITIONAL_SITES: &[(usize, &[u8])] = &[
    (
        READ_POS_FN_RVA,
        &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x30],
    ),
    (
        IS_COMP_FN_RVA,
        &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0xDD, 0x16, 0xFB, 0x85, 0xC0, 0x0F],
    ),
    (
        FILE_SIZE_FN_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x01, 0x89, 0xD6, 0x48],
    ),
    (
        PACK_READBULK_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x4C, 0x8B, 0x59, 0x08, 0x48, 0x63],
    ),
    (
        LOCAL_READBULK_RVA,
        &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x31, 0xF6, 0x48, 0x83, 0xFA],
    ),
];

const TLS_INDEX_RVA: usize = 0x06E0_8B2C;
const TLS_INIT_FN_RVA: usize = 0x055D_B994;
const ALLOC_FN_RVA: usize = 0x0247_7C60;
const DECOMPRESS_FN_RVA: usize = 0x0511_89F0;

const PACK_VTBL_RVA: usize = 0x062F_D480;
const LOCAL_VTBL_RVA: usize = 0x062F_C550;
const PACK_READBULK_RVA: usize = 0x028C_D360;
const PACK_HAS_META_RVA: usize = 0x028C_E0A0;
const LOCAL_READBULK_RVA: usize = 0x00CD_D930;
const READ_POS_FN_RVA: usize = 0x0133_0C10;
const IS_COMP_FN_RVA: usize = 0x04F8_85C0;
const FILE_SIZE_FN_RVA: usize = 0x0133_1670;

const META_CHUNKED: u64 = 0xE0C1_2D7A_5D48_84C5;
const META_ENCRYPTED: u64 = 0x2860_30A3_58A7_89FB;
const MAX_PARENT_DEPTH: usize = 8;

const SHARDS: usize = 64;
const REPORT_MS: u64 = 5_000;
const TRACK_SLOTS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Device,
    Handle,
    Positional,
}

type ReadEntryFn = unsafe extern "system" fn(*mut usize, *const u8, *mut usize, u8) -> *mut usize;
type AllocFn = unsafe extern "system" fn(usize) -> usize;
type TlsInitFn = unsafe extern "system" fn();
type DecompressFn = unsafe extern "system" fn(usize, usize);
type SeekFn = unsafe extern "system" fn(usize, usize, u64, u32) -> u64;
type ReadFn = unsafe extern "system" fn(usize, usize, usize, u32) -> u32;
type IsCompressedFn = unsafe extern "system" fn(usize, u32) -> u8;
type HasMetaFn = unsafe extern "system" fn(usize, u64, u32) -> u8;
type FileSizeFn = unsafe extern "system" fn(usize, u32) -> u64;
type PositionalReadFn = unsafe extern "system" fn(usize, usize, u64, usize, u32) -> u32;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG: AtomicUsize = AtomicUsize::new(0);
static POSITIONAL_OK: AtomicBool = AtomicBool::new(false);
static HEARTBEAT: AtomicBool = AtomicBool::new(false);
static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);

static MISSES: AtomicU64 = AtomicU64::new(0);
static LOCKFREE: AtomicU64 = AtomicU64::new(0);
static LOCKED: AtomicU64 = AtomicU64::new(0);
static DECOMPRESSED: AtomicU64 = AtomicU64::new(0);
static CONTENDED: AtomicU64 = AtomicU64::new(0);
static WAIT_NS: AtomicU64 = AtomicU64::new(0);
static MAX_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static FIRST_VTBL_RVA: AtomicU64 = AtomicU64::new(0);
static READ_MISMATCH: AtomicU64 = AtomicU64::new(0);

static UNIQUE_DEVICES: [AtomicUsize; TRACK_SLOTS] = [const { AtomicUsize::new(0) }; TRACK_SLOTS];
static UNIQUE_HANDLES: [AtomicUsize; TRACK_SLOTS] = [const { AtomicUsize::new(0) }; TRACK_SLOTS];
static SHARD_LOCKS: [Mutex<()>; SHARDS] = [const { Mutex::new(()) }; SHARDS];

fn parse_mode(raw: Option<&str>) -> Mode {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "off" | "false" | "stock") => Mode::Off,
        Some("device") => Mode::Device,
        Some("handle" | "both") => Mode::Handle,
        _ => Mode::Positional,
    }
}

fn mode() -> Mode {
    static M: OnceLock<Mode> = OnceLock::new();
    *M.get_or_init(|| {
        let raw = std::env::var("HURRICANE_IO_LOCK")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("LARP_IO_LOCK").ok());
        parse_mode(raw.as_deref())
    })
}

#[inline]
fn shard_index(device: usize, handle: usize, m: Mode) -> usize {
    let mixed = match m {
        Mode::Device => device ^ (device >> 6) ^ (device >> 12),
        _ => device.wrapping_mul(0x9E37_79B9) ^ handle.wrapping_mul(0x85EB_CA6B),
    };
    (mixed ^ (mixed >> 16)) & (SHARDS - 1)
}

fn record_unique(table: &[AtomicUsize; TRACK_SLOTS], value: usize) {
    if value == 0 {
        return;
    }
    let start = ((value >> 4) ^ (value >> 12)) & (TRACK_SLOTS - 1);
    for off in 0..TRACK_SLOTS {
        let i = (start + off) & (TRACK_SLOTS - 1);
        let cur = table[i].load(Relaxed);
        if cur == value {
            return;
        }
        if cur == 0 && table[i].compare_exchange(0, value, Relaxed, Relaxed).is_ok() {
            return;
        }
    }
}

fn count_unique(table: &[AtomicUsize; TRACK_SLOTS]) -> usize {
    table.iter().filter(|s| s.load(Relaxed) != 0).count()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn maybe_report(m: Mode) {
    let now = now_ms();
    let last = LAST_REPORT_MS.load(Relaxed);
    if last == 0 {
        let _ = LAST_REPORT_MS.compare_exchange(0, now, Relaxed, Relaxed);
        return;
    }
    if now.saturating_sub(last) < REPORT_MS {
        return;
    }
    if LAST_REPORT_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let misses = MISSES.swap(0, Relaxed);
    if misses == 0 {
        return;
    }
    let lf = LOCKFREE.swap(0, Relaxed);
    let lk = LOCKED.swap(0, Relaxed);
    let decomp = DECOMPRESSED.swap(0, Relaxed);
    let contended = CONTENDED.swap(0, Relaxed);
    let wait_ms = WAIT_NS.swap(0, Relaxed) as f64 / 1_000_000.0;
    let max_ms = MAX_WAIT_NS.swap(0, Relaxed) as f64 / 1_000_000.0;
    let errs = READ_MISMATCH.swap(0, Relaxed);
    let udev = count_unique(&UNIQUE_DEVICES);
    let uhdl = count_unique(&UNIQUE_HANDLES);
    let vtbl = FIRST_VTBL_RVA.load(Relaxed);
    tracing::info!(
        "io_lock ({REPORT_MS}ms): mode={m:?} misses={misses} lockfree={lf} locked={lk} decomp={decomp} contended={contended} wait={wait_ms:.2}ms max={max_ms:.2}ms unique_dev={udev} unique_hdl={uhdl} vtbl=+{vtbl:#x} short_reads={errs}"
    );
}

/// Verifies that `device` is an archive reader (`+0x62FD480`) whose parent chain
/// terminates at the local overlapped file device (`+0x62FC550`), and that `handle`'s
/// entry is uncompressed, unencrypted, and covers `[target_off, target_off + size)`.
/// When verified, executes the stateless positional reader (`+0x1330C10`) lock-free.
///
/// # Safety
/// `device`, `vtbl`, and `handle` belong to a live read request from `+0x86F8E0`,
/// and `POSITIONAL_SITES` were verified against the mapped image at `base`.
#[inline]
unsafe fn try_positional_read(
    base: usize,
    device: usize,
    vtbl: usize,
    handle: usize,
    target_off: u64,
    buf: usize,
    size: u32,
) -> Option<u32> {
    if !POSITIONAL_OK.load(Relaxed) || handle == 0 || handle == usize::MAX {
        return None;
    }
    let pack_vtbl = base + PACK_VTBL_RVA;
    let local_vtbl = base + LOCAL_VTBL_RVA;
    if vtbl != pack_vtbl {
        return None;
    }

    // Walk parent archive chain down to the local overlapped file device.
    // SAFETY: each verified `+0x62FD480` instance stores its backing struct at `+0x08`
    // and its parent device pointer at `[backing + 0x10]` (`+0x28CD360` / `+0x1330C7B`).
    unsafe {
        let mut cur = device;
        let mut reached_local = false;
        for _ in 0..MAX_PARENT_DEPTH {
            let cur_vtbl = *(cur as *const usize);
            if cur_vtbl == local_vtbl {
                reached_local = true;
                break;
            }
            if cur_vtbl != pack_vtbl {
                return None;
            }
            let backing = *((cur + 0x08) as *const usize);
            if backing == 0 {
                return None;
            }
            cur = *((backing + 0x10) as *const usize);
            if cur == 0 {
                return None;
            }
        }
        if !reached_local {
            return None;
        }

        let entry_idx = *((handle + 0x10008) as *const u32);
        let is_comp: IsCompressedFn = std::mem::transmute(base + IS_COMP_FN_RVA);
        if is_comp(device, entry_idx) != 0 {
            return None;
        }
        let has_meta: HasMetaFn = std::mem::transmute(base + PACK_HAS_META_RVA);
        if has_meta(device, META_CHUNKED, entry_idx) != 0 || has_meta(device, META_ENCRYPTED, entry_idx) != 0 {
            return None;
        }
        let file_size_fn: FileSizeFn = std::mem::transmute(base + FILE_SIZE_FN_RVA);
        let file_size = file_size_fn(device, entry_idx);
        if target_off > file_size || u64::from(size) > file_size - target_off {
            return None;
        }

        let read_pos: PositionalReadFn = std::mem::transmute(base + READ_POS_FN_RVA);
        Some(read_pos(device, handle, target_off, buf, size))
    }
}

#[inline]
unsafe fn ensure_tls(base: usize) {
    // SAFETY: mirrors retail `+0x86F934..+0x86F953`.
    unsafe {
        let idx = *((base + TLS_INDEX_RVA) as *const u32);
        let tls_array: usize;
        core::arch::asm!("mov {}, gs:[0x58]", out(reg) tls_array, options(nostack, readonly, preserves_flags));
        let block = *((tls_array + idx as usize * 8) as *const usize);
        if *(block.wrapping_add(8) as *const u8) == 0 {
            let init: TlsInitFn = std::mem::transmute(base + TLS_INIT_FN_RVA);
            init();
        }
    }
}

#[inline]
unsafe fn bump_tls_counter() {
    // SAFETY: mirrors retail `+0x86FA4A..+0x86FA56`.
    unsafe {
        let tls_array: usize;
        core::arch::asm!("mov {}, gs:[0x58]", out(reg) tls_array, options(nostack, readonly, preserves_flags));
        let block0 = *(tls_array as *const usize);
        let ptr = (block0 + 0x780) as *mut u16;
        *ptr = (*ptr).wrapping_add(1);
    }
}

unsafe extern "system" fn read_entry(
    out: *mut usize,
    entry: *const u8,
    alloc_out: *mut usize,
    flag: u8,
) -> *mut usize {
    let m = mode();
    let orig: ReadEntryFn = unsafe { std::mem::transmute(ORIG.load(Relaxed)) };
    if m == Mode::Off || entry.is_null() || flag > 1 {
        return unsafe { orig(out, entry, alloc_out, flag) };
    }
    // SAFETY: `entry` is non-null and matches retail layout verified in `+0x86F8E0`.
    let (cached, device) = unsafe {
        let f = flag as usize;
        (*((entry.add(f * 8 + 8)) as *const usize), *((entry.add(0x38)) as *const usize))
    };
    if cached != 0 || device == 0 {
        return unsafe { orig(out, entry, alloc_out, flag) };
    }
    let base = BASE.load(Relaxed);
    if !HEARTBEAT.swap(true, Relaxed) {
        tracing::info!(
            ?m,
            positional_ok = POSITIONAL_OK.load(Relaxed),
            shards = SHARDS,
            "the engine: io_lock active on 0x86F8E0 (HURRICANE_IO_LOCK=0|device|handle|positional)"
        );
    }

    // SAFETY: exact mirror of retail `+0x86F8EF..+0x86FA69` with lock-free positional
    // fast path or sharded fallback and single Seek.
    unsafe {
        *alloc_out = 0;
        let size0 = *((entry.add(0x20)) as *const u32);
        let size = if flag != 0 { *((entry.add(0x2C)) as *const u32) } else { size0 };
        let handle = *((entry.add(0x30)) as *const usize);
        let base_off = *((entry.add(0x40)) as *const u64);
        let target_off = if flag != 0 {
            base_off.wrapping_add(u64::from(size0)).wrapping_add(4)
        } else {
            base_off
        };

        ensure_tls(base);
        let alloc: AllocFn = std::mem::transmute(base + ALLOC_FN_RVA);
        let buf = alloc(size as usize);
        *alloc_out = buf;

        let vtbl = *(device as *const usize);
        if FIRST_VTBL_RVA.load(Relaxed) == 0 {
            let _ = FIRST_VTBL_RVA.compare_exchange(0, vtbl.wrapping_sub(base) as u64, Relaxed, Relaxed);
        }
        record_unique(&UNIQUE_DEVICES, device);
        record_unique(&UNIQUE_HANDLES, handle);

        let got = if m == Mode::Positional
            && let Some(n) = try_positional_read(base, device, vtbl, handle, target_off, buf, size)
        {
            LOCKFREE.fetch_add(1, Relaxed);
            n
        } else {
            LOCKED.fetch_add(1, Relaxed);
            let shard = &SHARD_LOCKS[shard_index(device, handle, m)];
            let _guard = match shard.try_lock() {
                Ok(g) => g,
                Err(_) => {
                    let t0 = Instant::now();
                    let g = shard.lock().unwrap_or_else(|e| e.into_inner());
                    let ns = t0.elapsed().as_nanos() as u64;
                    CONTENDED.fetch_add(1, Relaxed);
                    WAIT_NS.fetch_add(ns, Relaxed);
                    let mut cur = MAX_WAIT_NS.load(Relaxed);
                    while ns > cur {
                        match MAX_WAIT_NS.compare_exchange_weak(cur, ns, Relaxed, Relaxed) {
                            Ok(_) => break,
                            Err(next) => cur = next,
                        }
                    }
                    g
                }
            };

            let seek: SeekFn = std::mem::transmute(*((vtbl + 0x80) as *const usize));
            let read: ReadFn = std::mem::transmute(*((vtbl + 0x50) as *const usize));
            let _ = seek(device, handle, target_off, 0);
            let n = read(device, handle, buf, size);
            drop(_guard);
            n
        };

        if got != size {
            READ_MISMATCH.fetch_add(1, Relaxed);
            tracing::warn!(got, expected = size, device = format_args!("{device:#x}"), "the engine: io_lock short read");
        }

        let mut ptr = buf;
        let mut final_size = size as usize;
        *out = ptr;
        *out.add(1) = final_size;

        if ptr != 0 && size >= 2 && *(ptr as *const u16) == 0xDCE7 {
            ensure_tls(base);
            final_size = *((ptr + 8) as *const u32) as usize;
            *out.add(1) = final_size;
            let dst = alloc(final_size);
            let decompress: DecompressFn = std::mem::transmute(base + DECOMPRESS_FN_RVA);
            decompress(ptr, dst);
            ptr = dst;
            *alloc_out = ptr;
            *out = ptr;
            DECOMPRESSED.fetch_add(1, Relaxed);
        }

        ensure_tls(base);
        bump_tls_counter();
        MISSES.fetch_add(1, Relaxed);
        maybe_report(m);
        out
    }
}

/// Checks whether the mapped binary matches the verified stateless positional
/// archive reader signatures and vtable slots.
///
/// # Safety
/// `base` is the mapped retail image base.
unsafe fn verify_positional_sites(base: usize) -> bool {
    for &(rva, expected) in POSITIONAL_SITES {
        // SAFETY: validated mapped retail code ranges.
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if got != expected {
            tracing::warn!(rva = format_args!("+{rva:#x}"), "the engine: io_lock positional signature mismatch; using sharded fallback");
            return false;
        }
    }
    // SAFETY: mapped vtable entries in `.rdata`.
    let (pack_bulk, pack_meta, local_bulk) = unsafe {
        (
            *((base + PACK_VTBL_RVA + 0x60) as *const usize),
            *((base + PACK_VTBL_RVA + 0x3F0) as *const usize),
            *((base + LOCAL_VTBL_RVA + 0x60) as *const usize),
        )
    };
    if pack_bulk != base + PACK_READBULK_RVA
        || pack_meta != base + PACK_HAS_META_RVA
        || local_bulk != base + LOCAL_READBULK_RVA
    {
        tracing::warn!("the engine: io_lock positional vtable mismatch; using sharded fallback");
        return false;
    }
    true
}

/// Installs the file-stream lock detour on `+0x86F8E0`.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let m = mode();
    if m == Mode::Off {
        tracing::info!("the engine: io_lock disabled via HURRICANE_IO_LOCK=0");
        return Ok(());
    }
    for &(rva, expected) in VERIFIED_SITES {
        // SAFETY: validated mapped retail code ranges.
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if got != expected {
            return Err(format!("unexpected bytes at +{rva:#x}"));
        }
    }
    let pos_ok = m == Mode::Positional && unsafe { verify_positional_sites(base) };
    POSITIONAL_OK.store(pos_ok, Relaxed);
    BASE.store(base, Relaxed);
    // SAFETY: exact 12-byte prologue verified inside `detour` before patching.
    unsafe { larp_loader::detour(base + FUNC_RVA, &FUNC_ENTRY, &[], read_entry as *const () as usize, &ORIG) }
        .map_err(|e| format!("detour at +{FUNC_RVA:#x}: {e}"))?;
    tracing::info!(?m, positional_ok = pos_ok, shards = SHARDS, "the engine: io_lock installed on +0x86F8E0");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shard_index_is_bounded_and_spreads_devices_and_handles() {
        let mut dev_bins = std::collections::BTreeSet::new();
        let mut hdl_bins = std::collections::BTreeSet::new();
        let mut pos_bins = std::collections::BTreeSet::new();
        for i in 0..32usize {
            let d = 0x1_0000_0000 + i * 0x100;
            let idx = shard_index(d, 0x42, Mode::Device);
            assert!(idx < SHARDS);
            dev_bins.insert(idx);

            let h = 0x200 + i * 8;
            let hidx = shard_index(0x1_0000_0000, h, Mode::Handle);
            assert!(hidx < SHARDS);
            hdl_bins.insert(hidx);

            let pidx = shard_index(0x1_0000_0000, h, Mode::Positional);
            assert_eq!(pidx, hidx);
            pos_bins.insert(pidx);
        }
        assert!(dev_bins.len() >= 16);
        assert!(hdl_bins.len() >= 16);
        assert!(pos_bins.len() >= 16);
    }

    #[test]
    fn unique_tracker_deduplicates() {
        let slots: [AtomicUsize; TRACK_SLOTS] = [const { AtomicUsize::new(0) }; TRACK_SLOTS];
        record_unique(&slots, 0x1000);
        record_unique(&slots, 0x1000);
        record_unique(&slots, 0x2000);
        assert_eq!(count_unique(&slots), 2);
    }

    #[test]
    fn parse_mode_handles_all_variants() {
        assert_eq!(parse_mode(None), Mode::Positional);
        assert_eq!(parse_mode(Some("")), Mode::Positional);
        assert_eq!(parse_mode(Some("positional")), Mode::Positional);
        assert_eq!(parse_mode(Some("device")), Mode::Device);
        assert_eq!(parse_mode(Some("0")), Mode::Off);
        assert_eq!(parse_mode(Some("OFF")), Mode::Off);
        assert_eq!(parse_mode(Some("stock")), Mode::Off);
        assert_eq!(parse_mode(Some("handle")), Mode::Handle);
        assert_eq!(parse_mode(Some("BOTH")), Mode::Handle);
    }
}

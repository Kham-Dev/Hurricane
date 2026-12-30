//! A thread that waits for the engine's lock, or for the queue of its jobs, gives way while it looks.
//!
//! The lock (`+0x4b40`, taken at some 14,600 places) is asked for a thousand times in a row with an instruction that takes the line away from whoever
//! holds it, and nothing between two of them; the queue (`+0x4d9da60`) is tried again at once. Two threads of one core slow each other down so, and
//! the one that has the lock the most.
//!
//! From Hurricane (`apps/larp/src/hooks.rs`, `spin_fixes`), after upstream v0.6.3 (GPL-3.0-or-later). Its third one, the memory of a frame
//! without divisions (`+0x31e30`), is not here: the renderer has that function (`render::on256`).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

use larp_game::hooks::SpinFixes;
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

/// The owner word of a free `sysCriticalSectionToken` (no owner, count 0).
const CS_FREE_OWNER: u64 = 0xFFFF_FFFF_0000_0000;
/// Probes of a held lock before the title's slow waiter (a lock's own spin
/// count at `+0x1C`, at most this, unless `LARP_TTAS_SPIN_CAP` says).
const CS_TTAS_SPIN_CAP_DEFAULT: u32 = 1024;
const MPMC_RING_MASK: u32 = 0x7FF;
const MPMC_RING_STRIDE: u32 = 0x800;

/// `LARP_TTAS_SPIN_CAP`: 0..=16384 probes, in place of the default cap.
fn cs_ttas_spin_cap() -> Option<u32> {
    static CAP: OnceLock<Option<u32>> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("LARP_TTAS_SPIN_CAP").ok().and_then(|s| s.trim().parse::<u32>().ok()).filter(|&v| v <= 16_384)
    })
}

/// `LARP_TTAS_SPINFIX` (default on; `0`/`off`/`false`/`no` keeps the title's own).
fn ttas_spinfix_requested(raw: Option<&str>) -> bool {
    !raw.map(str::trim).is_some_and(|v| ["0", "off", "false", "no"].iter().any(|o| v.eq_ignore_ascii_case(o)))
}

struct SpinFixState {
    fixes: SpinFixes,
    base: usize,
    tls_index: Option<u32>,
}

static SPIN_FIX_STATE: OnceLock<SpinFixState> = OnceLock::new();

const LOCK_PROF_SLOTS: usize = 32;

struct LockProfSlot {
    key: AtomicU64,
    ticks: AtomicU64,
    max_ticks: AtomicU64,
    contended: AtomicU64,
    slow_waits: AtomicU64,
}

impl LockProfSlot {
    const fn new() -> Self {
        Self {
            key: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            max_ticks: AtomicU64::new(0),
            contended: AtomicU64::new(0),
            slow_waits: AtomicU64::new(0),
        }
    }
}

static LOCK_PROF: [LockProfSlot; LOCK_PROF_SLOTS] = [const { LockProfSlot::new() }; LOCK_PROF_SLOTS];

const LOCK_CALLER_SLOTS: usize = 1024;
/// Retail `.text` upper bound (`0x5F4_1000` plus margin) used to filter stack frames.
const TITLE_TEXT_LIMIT: usize = 0x0600_0000;

/// Opt-in contended lock caller RVA sampler (`HURRICANE_PERF_XRAY=1` or `LARP_LOCK_CALLERS=1`).
/// Zero overhead when unset.
#[inline]
fn lock_callers_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env_flag_with_xray("LARP_LOCK_CALLERS"))
}

struct LockCallerSlot {
    /// `0` = empty, `1` = claiming, `2` = published.
    state: AtomicU8,
    lock_key: AtomicU64,
    /// Packed `(caller1_rva << 32) | caller0_rva`.
    callers: AtomicU64,
    ticks: AtomicU64,
    hits: AtomicU64,
}

impl LockCallerSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            lock_key: AtomicU64::new(0),
            callers: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            hits: AtomicU64::new(0),
        }
    }
}

struct LockCallerTable {
    slots: [LockCallerSlot; LOCK_CALLER_SLOTS],
}

impl LockCallerTable {
    const fn new() -> Self {
        Self { slots: [const { LockCallerSlot::new() }; LOCK_CALLER_SLOTS] }
    }

    fn record(&self, key: u64, callers: u64, dt: u64) {
        if key == 0 || callers == 0 {
            return;
        }
        let h = key.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ callers.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let start = ((h >> 32) ^ h) as usize & (LOCK_CALLER_SLOTS - 1);
        for probe in 0..LOCK_CALLER_SLOTS {
            let slot = &self.slots[(start + probe) & (LOCK_CALLER_SLOTS - 1)];
            let st = slot.state.load(Ordering::Acquire);
            if st == 2 {
                if slot.lock_key.load(Ordering::Relaxed) == key && slot.callers.load(Ordering::Relaxed) == callers {
                    slot.ticks.fetch_add(dt, Ordering::Relaxed);
                    slot.hits.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            } else if st == 0
                && slot.state.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok()
            {
                slot.lock_key.store(key, Ordering::Relaxed);
                slot.callers.store(callers, Ordering::Relaxed);
                slot.ticks.store(dt, Ordering::Relaxed);
                slot.hits.store(1, Ordering::Relaxed);
                slot.state.store(2, Ordering::Release);
                return;
            }
        }
    }

    fn drain_for_keys(&self, hot_keys: &[u64], frames: u64, ticks_per_ms: f64) -> Option<String> {
        let mut drained: Vec<(u64, u64, u64, u64)> = Vec::new();
        for slot in &self.slots {
            if slot.state.load(Ordering::Acquire) != 2 {
                continue;
            }
            let ticks = slot.ticks.swap(0, Ordering::Relaxed);
            let hits = slot.hits.swap(0, Ordering::Relaxed);
            if hits != 0 {
                let key = slot.lock_key.load(Ordering::Relaxed);
                let callers = slot.callers.load(Ordering::Relaxed);
                if hot_keys.contains(&key) {
                    drained.push((key, callers, ticks, hits));
                }
            }
        }
        if hot_keys.is_empty() || drained.is_empty() {
            return None;
        }
        let nf = frames.max(1) as f64;
        let tpms = ticks_per_ms.max(1.0);
        let mut groups = Vec::new();
        for &key in hot_keys {
            let mut entries: Vec<(u64, u64, u64)> = drained
                .iter()
                .filter(|&&(k, ..)| k == key)
                .map(|&(_, callers, ticks, hits)| (ticks, hits, callers))
                .collect();
            if entries.is_empty() {
                continue;
            }
            entries.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            entries.truncate(3);
            let formatted: Vec<String> = entries
                .into_iter()
                .map(|(ticks, hits, packed)| {
                    let c0 = packed as u32;
                    let c1 = (packed >> 32) as u32;
                    let ms_fr = (ticks as f64 / tpms) / nf;
                    let n_fr = hits as f64 / nf;
                    if c1 != 0 {
                        format!("+{c0:#x}<+{c1:#x}:{ms_fr:.2}ms/fr({n_fr:.1}/fr)")
                    } else {
                        format!("+{c0:#x}:{ms_fr:.2}ms/fr({n_fr:.1}/fr)")
                    }
                })
                .collect();
            groups.push(format!("{}=[{}]", format_lock_key(key), formatted.join(", ")));
        }
        (!groups.is_empty()).then(|| format!("lock callers ({frames}fr): {}", groups.join(" | ")))
    }
}

static LOCK_CALLER_PROF: LockCallerTable = LockCallerTable::new();

fn format_lock_key(key: u64) -> String {
    if key & (1u64 << 63) == 0 {
        format!("rva:0x{key:x}")
    } else {
        format!("heap:0x{:x}", key & !(1u64 << 63))
    }
}

fn capture_title_callers(base: usize) -> u64 {
    if base == 0 {
        return 0;
    }
    let mut up = [std::ptr::null_mut(); 12];
    // SAFETY: walks this thread's own stack into `up`.
    let n = unsafe { RtlCaptureStackBackTrace(1, up.len() as u32, up.as_mut_ptr(), std::ptr::null_mut()) };
    let mut c0 = 0u32;
    let mut c1 = 0u32;
    for &frame in &up[..usize::from(n)] {
        let off = (frame as usize).wrapping_sub(base);
        if off > 0 && off < TITLE_TEXT_LIMIT {
            if c0 == 0 {
                c0 = off as u32;
            } else {
                c1 = off as u32;
                break;
            }
        }
    }
    u64::from(c0) | (u64::from(c1) << 32)
}

#[inline]
fn lock_tsc() -> u64 {
    // SAFETY: RDTSC has no preconditions on x86_64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn lock_key(lock: usize) -> u64 {
    let base = SPIN_FIX_STATE.get().map_or(0, |s| s.base);
    if base != 0 && lock >= base && lock.wrapping_sub(base) < 0x1000_0000 {
        (lock - base) as u64
    } else {
        (lock as u64) | (1u64 << 63)
    }
}

fn record_contended_lock(lock: usize, dt: u64, slow: u64) {
    let key = lock_key(lock).max(1);
    let start = ((key >> 4) ^ (key >> 12)) as usize & (LOCK_PROF_SLOTS - 1);
    for probe in 0..LOCK_PROF_SLOTS {
        let slot = &LOCK_PROF[(start + probe) & (LOCK_PROF_SLOTS - 1)];
        let cur = slot.key.load(Ordering::Relaxed);
        if cur == key || (cur == 0 && slot.key.compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed).is_ok()) {
            slot.ticks.fetch_add(dt, Ordering::Relaxed);
            slot.contended.fetch_add(1, Ordering::Relaxed);
            if slow != 0 {
                slot.slow_waits.fetch_add(slow, Ordering::Relaxed);
            }
            let mut prev_max = slot.max_ticks.load(Ordering::Relaxed);
            while dt > prev_max {
                match slot.max_ticks.compare_exchange_weak(prev_max, dt, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => break,
                    Err(v) => prev_max = v,
                }
            }
            break;
        }
    }
    if lock_callers_enabled() {
        let base = SPIN_FIX_STATE.get().map_or(0, |s| s.base);
        let callers = capture_title_callers(base);
        LOCK_CALLER_PROF.record(key, callers, dt);
    }
}

/// Drains contended `sysCriticalSectionToken` wait statistics for the last `frames` frames.
/// Returns empty when total contended wait is negligible (`< 0.15 ms/fr`).
/// When `HURRICANE_PERF_XRAY=1` or `LARP_LOCK_CALLERS=1` is active, appends a second line with
/// the top `.text` caller RVAs for each hot lock.
pub(super) fn drain_hot_locks(frames: u64, ticks_per_ms: f64) -> Vec<String> {
    let frames_f = frames.max(1) as f64;
    let tpms = ticks_per_ms.max(1.0);
    let mut rows: Vec<(u64, u64, u64, u64, u64)> = Vec::new();
    let mut total_ticks = 0u64;
    for slot in &LOCK_PROF {
        let key = slot.key.load(Ordering::Relaxed);
        if key == 0 {
            continue;
        }
        let ticks = slot.ticks.swap(0, Ordering::Relaxed);
        let max_t = slot.max_ticks.swap(0, Ordering::Relaxed);
        let contended = slot.contended.swap(0, Ordering::Relaxed);
        let slow = slot.slow_waits.swap(0, Ordering::Relaxed);
        if contended != 0 {
            total_ticks = total_ticks.saturating_add(ticks);
            rows.push((ticks, max_t, contended, slow, key));
        }
    }
    let total_ms_fr = (total_ticks as f64 / tpms) / frames_f;
    if total_ms_fr < 0.15 || rows.is_empty() {
        if lock_callers_enabled() {
            let _ = LOCK_CALLER_PROF.drain_for_keys(&[], frames, tpms);
        }
        return Vec::new();
    }
    rows.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    rows.truncate(5);
    let hot_keys: Vec<u64> = rows.iter().map(|&(_, _, _, _, k)| k).collect();
    let top: Vec<String> = rows
        .into_iter()
        .map(|(t, mx, n, slow, k)| {
            let ms_fr = (t as f64 / tpms) / frames_f;
            let mx_ms = mx as f64 / tpms;
            let tag = format_lock_key(k);
            format!("{tag}:{ms_fr:.2}ms/fr(max={mx_ms:.2}ms,{:.1}/fr,slow={slow})", n as f64 / frames_f)
        })
        .collect();
    let mut out = vec![format!("locks contended ({frames}fr): total={total_ms_fr:.2}ms/fr | [{}]", top.join(", "))];
    if lock_callers_enabled()
        && let Some(callers_line) = LOCK_CALLER_PROF.drain_for_keys(&hot_keys, frames, tpms)
    {
        out.push(callers_line);
    }
    out
}

/// The calling thread's TLS array (`gs:[0x58]`).
#[inline]
fn current_tls_array() -> usize {
    let array: usize;
    // SAFETY: reads ThreadLocalStoragePointer from the Win64 TEB.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    array
}

/// The title's thread id for this thread, as `0x4B40` gets it: the title's
/// TLS cache of it (`+0x1454`, filled on first use), else its
/// `GetCurrentThreadId` thunk.
#[inline]
fn resolve_title_tid(state: &SpinFixState) -> u32 {
    // SAFETY: the title's `GetCurrentThreadId` IAT thunk at `base + get_current_tid`.
    let get_tid: extern "system" fn() -> u32 = unsafe { std::mem::transmute(state.base + state.fixes.get_current_tid) };
    let Some(tls_index) = state.tls_index else { return get_tid() };
    let array = current_tls_array();
    if array != 0 {
        // SAFETY: `tls_index` is the slot the loader gave the title's static TLS.
        let block = unsafe { *((array as *const usize).add(tls_index as usize)) };
        if block != 0 {
            // SAFETY: the title's cached `u32` thread id in its TLS block.
            let slot = (block + state.fixes.tls_tid_at) as *mut u32;
            let cached = unsafe { *slot };
            if cached != u32::MAX {
                return cached;
            }
            let tid = get_tid();
            // SAFETY: as above; this thread's own block.
            unsafe { *slot = tid };
            return tid;
        }
    }
    get_tid()
}

/// Recursive acquisition of a `sysCriticalSectionToken` (32 bytes: owner
/// word `tid << 32 | 1` at +0, recursion at +0x10, spin count at +0x1C) as
/// `0x4B40` does it, but test-and-test-and-set: a held lock is watched with
/// plain loads and `PAUSE` (backing off to four) instead of a `LOCK
/// CMPXCHG` per probe, so the owner keeps its line. Past the spin budget
/// the title's slow waiter takes over; it returns non-zero with the lock
/// taken.
#[inline]
fn acquire_critical_section_ttas(lock: usize, tid: u32, mut slow_wait: impl FnMut(usize, u32, u64) -> u64) {
    // SAFETY: `lock` is a live, 8-aligned critical section of the title.
    let owner_word = unsafe { &*(lock as *const AtomicU64) };
    let recursion = (lock + 0x10) as *mut u32;
    let mut observed = owner_word.load(Ordering::Relaxed);
    if (observed >> 32) as u32 == tid {
        // SAFETY: this thread holds it: only it writes the count.
        unsafe { *recursion = (*recursion).wrapping_add(1) };
        return;
    }
    let desired = (u64::from(tid) << 32) | 1;
    if observed == CS_FREE_OWNER {
        match owner_word.compare_exchange(CS_FREE_OWNER, desired, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => {
                // SAFETY: taken just now by this thread.
                unsafe { *recursion = 1 };
                return;
            }
            Err(current) => observed = current,
        }
    }
    // SAFETY: the live lock's spin count is only needed after contention.
    let contended_t0 = lock_tsc();
    let mut slow_count = 0u64;
    let spin_cap = unsafe { *((lock + 0x1C) as *const u32) };
    let mut remaining = spin_cap.min(cs_ttas_spin_cap().unwrap_or(CS_TTAS_SPIN_CAP_DEFAULT));
    let mut backoff = 1u32;
    while remaining > 0 {
        if observed == CS_FREE_OWNER {
            match owner_word.compare_exchange_weak(CS_FREE_OWNER, desired, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => {
                    // SAFETY: taken just now by this thread.
                    unsafe { *recursion = 1 };
                    record_contended_lock(lock, lock_tsc().saturating_sub(contended_t0), slow_count);
                    return;
                }
                Err(current) => observed = current,
            }
        } else {
            for _ in 0..backoff {
                std::hint::spin_loop();
            }
            if backoff < 4 {
                backoff <<= 1;
            }
            observed = owner_word.load(Ordering::Relaxed);
            remaining -= 1;
        }
    }
    loop {
        while observed != CS_FREE_OWNER {
            slow_count += 1;
            if slow_wait(lock, tid, observed) as u8 != 0 {
                record_contended_lock(lock, lock_tsc().saturating_sub(contended_t0), slow_count);
                return;
            }
            observed = owner_word.load(Ordering::Relaxed);
        }
        match owner_word.compare_exchange(CS_FREE_OWNER, desired, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => {
                // SAFETY: taken just now by this thread.
                unsafe { *recursion = 1 };
                record_contended_lock(lock, lock_tsc().saturating_sub(contended_t0), slow_count);
                return;
            }
            Err(current) => observed = current,
        }
    }
}

/// In place of `sysCriticalSectionToken::Lock(lock)` (`0x4B40`).
extern "system" fn critical_lock_hook(lock: usize) {
    let state = SPIN_FIX_STATE.get().expect("published before the replacement");
    let tid = resolve_title_tid(state);
    // SAFETY: the title's slow waiter `0xA7C330(lock, tid, observed) -> al`.
    let slow_wait: extern "system" fn(usize, u32, u64) -> u64 =
        unsafe { std::mem::transmute(state.base + state.fixes.critical_slow_wait) };
    acquire_critical_section_ttas(lock, tid, |l, t, o| slow_wait(l, t, o));
}

/// In place of the bounded 2048-slot Vyukov MPMC pop `0x4D9DA60(queue)`
/// (dequeue cursor +4, sequences +8, items +0x2008): the same pop, with
/// `PAUSE` on its retries. 0 when empty.
extern "system" fn mpmc_pop_hook(queue: usize) -> u64 {
    // SAFETY: `queue` is the title's job queue, laid out as above.
    let dequeue_pos = unsafe { &*((queue + 0x04) as *const AtomicU32) };
    let seqs = (queue + 0x08) as *const AtomicU32;
    let items = (queue + 0x2008) as *const u64;
    let mut pos = dequeue_pos.load(Ordering::Relaxed);
    loop {
        let idx = (pos & MPMC_RING_MASK) as usize;
        // SAFETY: `idx < 2048`.
        let seq_cell = unsafe { &*seqs.add(idx) };
        let expected = pos.wrapping_add(1);
        let seq = seq_cell.load(Ordering::Acquire);
        let diff = seq.wrapping_sub(expected) as i32;
        if diff == 0 {
            match dequeue_pos.compare_exchange_weak(pos, expected, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    // SAFETY: slot `idx` is this consumer's until the sequence store.
                    let item = unsafe { *items.add(idx) };
                    seq_cell.store(pos.wrapping_add(MPMC_RING_STRIDE), Ordering::Release);
                    return item;
                }
                Err(new_pos) => {
                    std::hint::spin_loop();
                    pos = new_pos;
                }
            }
        } else if diff < 0 {
            return 0;
        } else {
            std::hint::spin_loop();
            pos = dequeue_pos.load(Ordering::Relaxed);
        }
    }
}

/// Puts both in. Call last of all, right before the title runs: others check
/// the lock's entry bytes, which this replaces, and `joinwake.rs` the queue
/// pop's. Each is placed on its own and only when its entry bytes are what the
/// table names.
pub(super) fn install(base: usize) {
    if !ttas_spinfix_requested(std::env::var("LARP_TTAS_SPINFIX").ok().as_deref()) {
        tracing::info!("the engine: its lock and its jobs' queue stay its own (LARP_TTAS_SPINFIX=0)");
        return;
    }
    let Some(fixes) = super::places().ok().and_then(|h| h.spin_fixes) else { return };
    let state = SpinFixState { fixes, base, tls_index: larp_loader::title_tls_index() };
    if SPIN_FIX_STATE.set(state).is_err() {
        return;
    }
    let leave_lock = hurricane_input::native_controls() && !lock_callers_enabled();
    // SAFETY: the retail image mapped at `base`, before any title thread
    // runs; the state is published above.
    match unsafe { install_sites(base, &fixes, leave_lock) } {
        [Ok(()), Ok(())] if leave_lock => {
            tracing::info!("the engine: waits for its jobs' queue give way (LARP_TTAS_SPINFIX); its lock stays its own so TrueKeys' trigger pressure bar works");
        }
        [Ok(()), Ok(())] => tracing::info!("the engine: waits for its lock and its jobs' queue give way (LARP_TTAS_SPINFIX)"),
        [lock, pop] => tracing::warn!("the engine: only partly: its lock {lock:?}, its jobs' queue {pop:?} (LARP_TTAS_SPINFIX)"),
    }
}

/// Each loader call compares its own site's entry bytes before writing: a
/// mismatch leaves that site the title's and the other is placed on its own.
///
/// `leave_lock`: the lock stays the title's. TrueKeys draws its trigger
/// pressure bar with functions of the title's, this one among them, and only
/// when each begins with the title's original prologue; with ours in place
/// the bar never shows.
///
/// # Safety
/// The sites are mapped and no thread runs them; the state is published before
/// title code runs.
unsafe fn install_sites(base: usize, fixes: &SpinFixes, leave_lock: bool) -> [Result<(), larp_loader::DetourError>; 2] {
    // SAFETY: as this function's contract; the hooks have the sites' signatures.
    unsafe {
        [
            if leave_lock {
                Ok(())
            } else {
                larp_loader::replace(base + fixes.critical_lock.rva, fixes.critical_lock.entry, critical_lock_hook as *const () as usize)
            },
            larp_loader::replace(base + fixes.mpmc_pop.rva, fixes.mpmc_pop.entry, mpmc_pop_hook as *const () as usize),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[repr(C, align(8))]
    struct MockCritSec {
        owner: AtomicU64,
        wait_sema: u64,
        recursion: u32,
        pad: [u32; 2],
        spin_cap: u32,
    }

    #[test]
    fn ttas_critical_section_recursion_and_slow_wait() {
        let mut cs = MockCritSec { owner: AtomicU64::new(CS_FREE_OWNER), wait_sema: 0, recursion: 0, pad: [0; 2], spin_cap: 16 };
        let addr = (&raw mut cs) as usize;
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        assert_eq!(cs.owner.load(Ordering::Relaxed), (42u64 << 32) | 1);
        assert_eq!(cs.recursion, 1);
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        assert_eq!(cs.recursion, 2, "recursive entry only counts");

        let mut held = MockCritSec { owner: AtomicU64::new((99u64 << 32) | 1), wait_sema: 0, recursion: 1, pad: [0; 2], spin_cap: 4 };
        let at = (&raw mut held) as usize;
        let mut slow_calls = 0u32;
        acquire_critical_section_ttas(at, 77, |lock, tid, observed| {
            slow_calls += 1;
            assert_eq!(observed, (99u64 << 32) | 1);
            // SAFETY: the mock section above.
            unsafe {
                (*(lock as *const AtomicU64)).store((u64::from(tid) << 32) | 1, Ordering::Release);
                *((lock + 0x10) as *mut u32) = 1;
            }
            1
        });
        assert_eq!(slow_calls, 1, "the title's slow waiter after the spin budget");
        assert_eq!(held.owner.load(Ordering::Relaxed), (77u64 << 32) | 1);
    }

    #[test]
    fn ttas_lock_is_taken_by_a_spinner_when_the_owner_lets_go() {
        let cs = Arc::new(MockCritSec { owner: AtomicU64::new((5u64 << 32) | 1), wait_sema: 0, recursion: 1, pad: [0; 2], spin_cap: 1024 });
        let at = Arc::as_ptr(&cs) as usize;
        let releaser = {
            let cs = Arc::clone(&cs);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1));
                cs.owner.store(CS_FREE_OWNER, Ordering::Release);
            })
        };
        // A slow waiter that just yields and reports "not taken".
        acquire_critical_section_ttas(at, 6, |_, _, _| {
            std::thread::yield_now();
            0
        });
        releaser.join().unwrap();
        assert_eq!(cs.owner.load(Ordering::Relaxed), (6u64 << 32) | 1);
    }

    #[test]
    fn mpmc_pop_hook_drains_and_returns_zero_when_empty() {
        #[repr(C)]
        struct MockQueue {
            enqueue_pos: AtomicU32,
            dequeue_pos: AtomicU32,
            seqs: [AtomicU32; 2048],
            items: [u64; 2048],
        }
        let mut q = Box::new(MockQueue {
            enqueue_pos: AtomicU32::new(1),
            dequeue_pos: AtomicU32::new(0),
            seqs: std::array::from_fn(|i| AtomicU32::new(i as u32)),
            items: [0u64; 2048],
        });
        assert_eq!(std::mem::offset_of!(MockQueue, items), 0x2008);
        q.items[0] = 0xDEAD_BEEF;
        q.seqs[0].store(1, Ordering::Release);
        let at = (&raw mut *q) as usize;
        assert_eq!(mpmc_pop_hook(at), 0xDEAD_BEEF);
        assert_eq!(q.seqs[0].load(Ordering::Acquire), MPMC_RING_STRIDE);
        assert_eq!(mpmc_pop_hook(at), 0, "empty");
    }

    #[test]
    fn spin_sites_skip_only_the_mismatched_prologue() {
        let mut fixes = larp_game::hooks::hooks(crate::title::BUILD).unwrap().spin_fixes.unwrap();
        fixes.critical_lock.rva = 0x100;
        fixes.mpmc_pop.rva = 0x200;
        let sites = [fixes.critical_lock, fixes.mpmc_pop];
        for bad in sites {
            // A page of its own each round, never executed and never freed.
            let page: &'static mut [u8] = vec![0u8; 0x2000].leak();
            let base = page.as_mut_ptr() as usize;
            for site in sites {
                page[site.rva..site.rva + site.entry.len()].copy_from_slice(site.entry);
            }
            page[bad.rva + bad.entry.len() - 1] ^= 1;
            // SAFETY: synthetic sites in our own buffer; nothing runs them.
            let results = unsafe { install_sites(base, &fixes, false) };
            // SAFETY: re-borrow the buffer the loader wrote through `base`.
            let page = unsafe { std::slice::from_raw_parts(base as *const u8, 0x2000) };
            for (site, result) in sites.into_iter().zip(results) {
                if site.rva == bad.rva {
                    assert!(matches!(result, Err(larp_loader::DetourError::OtherCode(_))), "{result:?}");
                    assert_eq!(page[site.rva], site.entry[0], "left as it was");
                } else {
                    result.unwrap();
                    assert_eq!(page[site.rva], 0xE9, "a jump to the host version");
                }
            }
        }
    }

    #[test]
    fn with_truekeys_the_lock_stays_the_titles_and_the_queue_is_ours() {
        let mut fixes = larp_game::hooks::hooks(crate::title::BUILD).unwrap().spin_fixes.unwrap();
        fixes.critical_lock.rva = 0x100;
        fixes.mpmc_pop.rva = 0x200;
        // Never executed and never freed.
        let page: &'static mut [u8] = vec![0u8; 0x2000].leak();
        let base = page.as_mut_ptr() as usize;
        for site in [fixes.critical_lock, fixes.mpmc_pop] {
            page[site.rva..site.rva + site.entry.len()].copy_from_slice(site.entry);
        }
        // SAFETY: synthetic sites in our own buffer; nothing runs them.
        let results = unsafe { install_sites(base, &fixes, true) };
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        // SAFETY: re-borrow the buffer the loader wrote through `base`.
        let page = unsafe { std::slice::from_raw_parts(base as *const u8, 0x2000) };
        let lock = fixes.critical_lock;
        assert_eq!(page[lock.rva..lock.rva + lock.entry.len()], *lock.entry, "as TrueKeys knows it");
        assert_eq!(page[fixes.mpmc_pop.rva], 0xE9, "a jump to the host version");
    }

    #[test]
    fn missing_title_tls_uses_the_thread_id_thunk() {
        extern "system" fn get_tid() -> u32 {
            731
        }
        let fixes = larp_game::hooks::hooks(crate::title::BUILD).unwrap().spin_fixes.unwrap();
        let base = get_tid as *const () as usize - fixes.get_current_tid;
        assert_eq!(resolve_title_tid(&SpinFixState { fixes, base, tls_index: None }), 731);
    }

    #[test]
    fn lock_caller_table_aggregates_sorts_and_drains() {
        let table = LockCallerTable::new();
        let lock_a = 0x071c_27c0u64;
        let lock_b = 0x09e4_e9b8u64;
        let c_hot = 0x0022_1100u64 | (0x0033_4400u64 << 32);
        let c_warm = 0x0011_2200u64;
        table.record(lock_a, c_warm, 50_000);
        table.record(lock_a, c_hot, 120_000);
        table.record(lock_a, c_hot, 180_000);
        table.record(lock_b, 0x0044_5500, 90_000);

        let line = table.drain_for_keys(&[lock_a, lock_b], 10, 1_000.0).expect("callers line");
        assert!(line.contains("rva:0x71c27c0=[+0x221100<+0x334400:30.00ms/fr(0.2/fr), +0x112200:5.00ms/fr(0.1/fr)]"), "{line}");
        assert!(line.contains("rva:0x9e4e9b8=[+0x445500:9.00ms/fr(0.1/fr)]"), "{line}");
        assert!(table.drain_for_keys(&[lock_a, lock_b], 10, 1_000.0).is_none(), "second drain is empty");
    }
}

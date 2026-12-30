//! Background copy offload for large non-diffed buffer unlocks (`>= 256 KiB`).
//!
//! Because the engine never overwrites bytes still referenced by an in-flight command list, large
//! CPU-to-GPU buffer copies can run on a dedicated helper thread (`pc-copies`) and only need to
//! finish before command lists execute (`all_made`) or before overlapping ranges are accessed,
//! stamped, overwritten, or released (`none_left_in`). Waiters steal queued work directly so no
//! caller ever blocks behind an unscheduled helper thread.
//!
//! `LARP_PC_RENDER_COPIES=0`: copy synchronously on the unlocking thread.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use super::slow::{self, On};
use super::space::Space;
use super::submit::lock;

/// Threshold above which async offload amortizes thread wakeup overhead.
const BIG: u64 = 256 << 10;

struct Bytes {
    n: u64,
    address: u64,
    len: u64,
    space: Arc<Space>,
}

impl Bytes {
    #[inline]
    fn touches(&self, address: u64, len: u64) -> bool {
        self.address < address.saturating_add(len) && address < self.address.saturating_add(self.len)
    }
}

struct Row {
    waits: VecDeque<Bytes>,
    under_way: Vec<(u64, u64, u64)>,
    n: u64,
}

impl Row {
    const fn new() -> Row {
        Row { waits: VecDeque::new(), under_way: Vec::new(), n: 0 }
    }

    fn add(&mut self, address: u64, len: u64, space: Arc<Space>) {
        self.n += 1;
        self.waits.push_back(Bytes { n: self.n, address, len, space });
    }

    /// Pops the oldest queued copy that neither overlaps any in-flight copy nor any earlier queued
    /// copy, letting disjoint large uploads run concurrently across workers while strictly
    /// preserving FIFO ordering on overlapping address ranges.
    fn next(&mut self) -> Option<Bytes> {
        for i in 0..self.waits.len() {
            let cand = &self.waits[i];
            if self.under_way.iter().any(|&(_, address, len)| cand.touches(address, len)) {
                continue;
            }
            if self.waits.iter().take(i).any(|prev| cand.touches(prev.address, prev.len)) {
                continue;
            }
            let chosen = self.waits.remove(i)?;
            self.under_way.push((chosen.n, chosen.address, chosen.len));
            return Some(chosen);
        }
        None
    }

    fn made(&mut self, n: u64) {
        self.under_way.retain(|w| w.0 != n);
    }

    fn left(&self, n: u64) -> bool {
        self.waits.front().is_some_and(|w| w.n <= n) || self.under_way.iter().any(|w| w.0 <= n)
    }

    fn left_in(&self, address: u64, len: u64) -> bool {
        let end = address.saturating_add(len);
        self.waits.iter().any(|w| w.touches(address, len))
            || self.under_way.iter().any(|&(_, a, l)| a < end && address < a.saturating_add(l))
    }
}

static ROW: Mutex<Row> = Mutex::new(Row::new());
static CHANGED: Condvar = Condvar::new();
static LEFT: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicBool = AtomicBool::new(false);
static HEARTBEAT: AtomicBool = AtomicBool::new(false);

static GIVEN: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static HELPED: AtomicU64 = AtomicU64::new(0);
static STOOD: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static FAILED: AtomicU64 = AtomicU64::new(0);

fn worker_count() -> usize {
    if crate::engine::placement::overflow_affinity_mask().is_some_and(|m| m.count_ones() >= 4) {
        return 2;
    }
    let total = std::thread::available_parallelism().map_or(1, |n| n.get());
    if total >= 12 { 2 } else { 1 }
}

/// Starts background copy worker thread(s) unless `LARP_PC_RENDER_COPIES=0`.
pub(super) fn start() -> std::io::Result<()> {
    if std::env::var("LARP_PC_RENDER_COPIES").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        tracing::info!("PC renderer: async large-buffer copy offload disabled (LARP_PC_RENDER_COPIES=0)");
        return Ok(());
    }
    if ON.swap(true, AcqRel) {
        return Ok(());
    }
    let workers = worker_count();
    for i in 0..workers {
        std::thread::Builder::new().name(format!("pc-copies-{i}")).spawn(move || work(i))?;
    }
    tracing::info!(workers, "PC renderer: async large-buffer copy offload ready (>=256 KiB, LARP_PC_RENDER_COPIES=0 disables)");
    Ok(())
}

fn work(id: usize) {
    let overflow_pinned = if let Some(mask) = crate::engine::placement::overflow_affinity_mask() {
        // SAFETY: pins this helper thread to overflow/E-cores so it never preempts hot P-core workers.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::SetThreadAffinityMask(
                windows_sys::Win32::System::Threading::GetCurrentThread(),
                mask,
            ) != 0
        };
        if ok {
            tracing::info!(worker = id, placement = %format!("pinned_mask={mask:#x} prio=normal"), "PC renderer: pc-copies worker configured");
            true
        } else {
            // SAFETY: falls back to below-normal priority if affinity pinning fails.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            tracing::info!(worker = id, placement = %format!("pinned_failed={mask:#x} prio=below_normal"), "PC renderer: pc-copies worker configured");
            false
        }
    } else {
        // SAFETY: homogeneous / dual-CCD fallback — avoid preempting simulation/recording workers.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        tracing::info!(worker = id, placement = "behind/below_normal", "PC renderer: pc-copies worker configured");
        false
    };
    let mut row = lock(&ROW);
    loop {
        if !overflow_pinned {
            crate::engine::placement::behind(true);
        }
        row = match row.next() {
            Some(bytes) => make(row, bytes),
            None => CHANGED.wait(row).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

fn make(row: MutexGuard<'static, Row>, bytes: Bytes) -> MutexGuard<'static, Row> {
    drop(row);
    if !HEARTBEAT.swap(true, Relaxed) {
        tracing::info!(len = bytes.len, "PC renderer: async large-buffer copy offload active");
    }
    // SAFETY: source range remains live and unmodified until `none_left_in` returns.
    if let Err(why) = unsafe { bytes.space.write(bytes.address, bytes.address as *const u8, bytes.len) }
        && FAILED.fetch_add(1, Relaxed) == 0
    {
        tracing::warn!(why, "PC renderer: async buffer copy failed (counted from here on)");
    }
    let mut row = lock(&ROW);
    row.made(bytes.n);
    LEFT.fetch_sub(1, Release);
    CHANGED.notify_all();
    row
}

/// Queues `[address, address + len)` if it is large enough or overlaps an already-queued copy.
///
/// # Safety
/// The memory at `[address, address + len)` must remain readable and unchanged until
/// `none_left_in(address, len)` or `all_made()` completes.
pub(super) unsafe fn takes(space: &Arc<Space>, address: u64, len: u64) -> bool {
    if !ON.load(Relaxed) || len == 0 || (len < BIG && LEFT.load(Acquire) == 0) {
        return false;
    }
    let mut row = lock(&ROW);
    if len < BIG && !row.left_in(address, len) {
        return false;
    }
    row.add(address, len, space.clone());
    LEFT.fetch_add(1, Release);
    drop(row);
    GIVEN.fetch_add(1, Relaxed);
    BYTES.fetch_add(len, Relaxed);
    CHANGED.notify_all();
    true
}

/// Ensures every copy queued so far has finished writing to GPU memory.
pub(super) fn all_made() {
    if LEFT.load(Acquire) != 0 {
        let row = lock(&ROW);
        let n = row.n;
        until(row, |row| !row.left(n));
    }
}

/// Ensures no queued or active copy overlaps `[address, address + len)`.
pub(super) fn none_left_in(address: u64, len: u64) {
    if len != 0 && LEFT.load(Acquire) != 0 {
        until(lock(&ROW), |row| !row.left_in(address, len));
    }
}

fn until(mut row: MutexGuard<'static, Row>, over: impl Fn(&Row) -> bool) {
    if over(&row) {
        return;
    }
    let since = Instant::now();
    while !over(&row) {
        row = match row.next() {
            Some(bytes) => {
                HELPED.fetch_add(1, Relaxed);
                make(row, bytes)
            }
            None => CHANGED.wait(row).unwrap_or_else(|e| e.into_inner()),
        };
    }
    drop(row);
    STOOD[0].fetch_add(1, Relaxed);
    STOOD[1].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
    slow::spent(On::Buffers, since.elapsed());
}

/// Periodic summary appended to `buffers::line()`.
pub(super) fn line() -> String {
    let n = |v: &AtomicU64| v.load(Relaxed);
    if !ON.load(Relaxed) {
        return "async_copies=off".into();
    }
    format!(
        "async_copies: {} queued ({} MiB; {} stolen, {} err), waited {}x ({:.1} ms)",
        n(&GIVEN),
        n(&BYTES) >> 20,
        n(&HELPED),
        n(&FAILED),
        n(&STOOD[0]),
        n(&STOOD[1]) as f64 / 1000.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_orders_overlapping_copies_and_allows_disjoint_parallel() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let mut row = Row::new();
        row.add(1000, 512, space.clone()); // n=1
        row.add(1200, 256, space.clone()); // n=2 (overlaps n=1)
        row.add(3000, 512, space.clone()); // n=3 (disjoint)
        row.add(1400, 128, space.clone()); // n=4 (overlaps n=2)

        // Worker 1 takes n=1; worker 2 skips overlapping n=2 and runs disjoint n=3 in parallel.
        let a = row.next().expect("n=1");
        assert_eq!(a.n, 1);
        let c = row.next().expect("n=3 runs concurrently while n=2 waits on n=1");
        assert_eq!(c.n, 3);
        assert!(row.next().is_none(), "n=2 blocked by active n=1; n=4 blocked by earlier n=2");
        assert!(row.left(1) && row.left(2) && row.left(3));
        assert!(row.left_in(1200, 64) && row.left_in(3100, 64));

        // Finish n=3: n=2 still blocked by n=1.
        row.made(c.n);
        assert!(!row.left_in(3100, 64));
        assert!(row.next().is_none());

        // Finish n=1: n=2 unblocks, while n=4 still waits on n=2.
        row.made(a.n);
        let b = row.next().expect("n=2");
        assert_eq!(b.n, 2);
        assert!(row.next().is_none());
        row.made(b.n);

        let d = row.next().expect("n=4");
        assert_eq!(d.n, 4);
        row.made(d.n);
        assert!(!row.left(4));
        assert!(!row.left_in(1000, 4000));
    }
}

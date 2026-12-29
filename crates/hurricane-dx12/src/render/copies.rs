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

    /// Pops the oldest queued copy unless an earlier overlapping copy is currently in flight.
    fn next(&mut self) -> Option<Bytes> {
        let first = self.waits.front()?;
        if self.under_way.iter().any(|&(_, address, len)| first.touches(address, len)) {
            return None;
        }
        let first = self.waits.pop_front()?;
        self.under_way.push((first.n, first.address, first.len));
        Some(first)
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

/// Starts the background copy worker thread unless `LARP_PC_RENDER_COPIES=0`.
pub(super) fn start() -> std::io::Result<()> {
    if std::env::var("LARP_PC_RENDER_COPIES").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        tracing::info!("PC renderer: async large-buffer copy offload disabled (LARP_PC_RENDER_COPIES=0)");
        return Ok(());
    }
    if ON.swap(true, AcqRel) {
        return Ok(());
    }
    std::thread::Builder::new().name("pc-copies".into()).spawn(work)?;
    tracing::info!("PC renderer: async large-buffer copy offload ready (>=256 KiB, LARP_PC_RENDER_COPIES=0 disables)");
    Ok(())
}

fn work() {
    let mode = if let Some(mask) = crate::engine::placement::overflow_affinity_mask() {
        // SAFETY: pins this helper thread to overflow/E-cores so it never preempts hot P-core workers.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::SetThreadAffinityMask(
                windows_sys::Win32::System::Threading::GetCurrentThread(),
                mask,
            ) != 0
        };
        if ok {
            format!("pinned_mask={mask:#x} prio=normal")
        } else {
            // SAFETY: falls back to below-normal priority if affinity pinning fails.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            format!("pinned_failed={mask:#x} prio=below_normal")
        }
    } else {
        // SAFETY: homogeneous CPU fallback — avoid preempting simulation/recording workers.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        "unpinned prio=below_normal".to_string()
    };
    tracing::info!(placement = %mode, "PC renderer: pc-copies worker configured");
    let mut row = lock(&ROW);
    loop {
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
        let mut row = Row::new();
        let touches = |a: (u64, u64), b: (u64, u64)| a.0 < b.0 + b.1 && b.0 < a.0 + a.1;
        assert!(touches((100, 50), (149, 10)));
        assert!(!touches((100, 50), (150, 10)));
        row.under_way.push((1, 1000, 512));
        assert!(row.left_in(1200, 64));
        assert!(!row.left_in(1512, 64));
        assert!(row.left(1));
        assert!(!row.left(0));
        row.made(1);
        assert!(!row.left_in(1200, 64));
        assert!(!row.left(1));
    }
}

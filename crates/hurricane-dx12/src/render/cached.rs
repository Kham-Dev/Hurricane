//! Memory the engine writes for the card and reads itself: the processor's own, with a copy on the card.
//!
//! On the console three of the frame heaps and a few pools (what is placed in the world, draws, transforms) are memory the processor keeps
//! in its caches, and the card does not look into those. So the engine says of every stretch when it is done with it, and has the caches
//! written back: of the frame heaps once a frame, in a job whose end the card waits for, and piece by piece of what is added later. (One
//! function does it, called from 33 places.)
//!
//! On a PC such memory is ordinary memory, which the card reads over the bus, and it reads much of it in small pieces: 1.5 ms of a frame at
//! 2560x1440. In the card's memory it cannot be: the processor reads that 65 times slower, and the game went at 12 frames a second. So there
//! are both, and a stretch goes to the card when the engine says that it is done. The rule is the engine's own; nothing is watched, compared
//! or guessed.
//!
//! The engine forgets one thing, which nobody sees on the console because the caches are small there and what is in them reaches the memory
//! soon enough: the record of a draw that no batch takes ([`super::hooks`], `draw_described`). We say that for it.
//! `LARP_PC_RENDER_CACHED_CHECK=1` looks for more of that kind, in the frame heaps at each of their turns and in all of it now and then.
//!
//! Exactly the bytes that were named are copied, though the console writes back whole lines of a cache: two threads that are done with
//! neighbours in one line would else put the other's old bytes over its new ones.
//!
//! What the job copies is large, and threads go on with the lasting data in it. A cache has the newest bytes whoever writes them back; of two
//! copies the last one stays, and that may have begun first. So the job looks after each [`BLOCK`] whether somebody was done with a piece of
//! it meanwhile, and retries the affected span within the block.
use std::cell::{Cell, UnsafeCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Per-thread deferred `_mm_sfence()` scope during `subrender` recording tasks (`LARP_DEFER_WC_SFENCE=0` disables).
/// Instead of flushing WC buffers on every 80-92 byte `written_back` call (~10,500x/frame), recording cores
/// batch consecutive small streaming writes and execute one `_mm_sfence()` on task exit, split signal, or submit.
const DEFER_WC_MAX_BYTES: usize = 4096;
const WC_REPORT_INTERVAL_MS: u64 = 5000;
static WC_DEFERRED: AtomicU64 = AtomicU64::new(0);
static WC_FLUSHED: AtomicU64 = AtomicU64::new(0);
static WC_LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);
static WC_HEARTBEAT: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TLS_WC_DEPTH: Cell<u32> = const { Cell::new(0) };
    static TLS_WC_DIRTY: Cell<bool> = const { Cell::new(false) };
}

fn defer_wc_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_DEFER_WC_SFENCE").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")))
}

fn wc_diag_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env_flag_with_xray("LARP_RENDER_DIAG"))
}

/// Persistent `LASTING` pool 64-byte AVX2 shadow diff (`HURRICANE_LASTING_DIFF=0` or `LARP_LASTING_DIFF=0` disables).
fn lasting_diff_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let disabled = |name: &str| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
        };
        !disabled("HURRICANE_LASTING_DIFF") && !disabled("LARP_LASTING_DIFF")
    })
}

/// Enters a deferred WC `_mm_sfence()` scope on the current recording thread.
#[inline]
pub(crate) fn enter_deferred_wc() {
    if defer_wc_enabled() {
        TLS_WC_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    }
}

/// Exits a deferred WC `_mm_sfence()` scope and flushes any pending WC writes on the current core.
#[inline]
pub(crate) fn exit_deferred_wc() {
    if !defer_wc_enabled() {
        return;
    }
    let rem = TLS_WC_DEPTH.with(|d| {
        let next = d.get().saturating_sub(1);
        d.set(next);
        next
    });
    if rem == 0 {
        flush_thread_wc();
    }
}

/// Flushes any deferred WC streaming writes issued on the current core via one `_mm_sfence()`.
#[inline]
pub(crate) fn flush_thread_wc() {
    if TLS_WC_DIRTY.with(|f| f.replace(false)) {
        // SAFETY: SFENCE has no preconditions on x86_64.
        unsafe { std::arch::x86_64::_mm_sfence() };
        let flushed = WC_FLUSHED.fetch_add(1, Relaxed) + 1;
        if wc_diag_enabled() && flushed & 0x3FF == 0 {
            maybe_report_wc();
        }
    }
}

fn maybe_report_wc() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    let last = WC_LAST_REPORT_MS.load(Relaxed);
    if last == 0 {
        let _ = WC_LAST_REPORT_MS.compare_exchange(0, now, Relaxed, Relaxed);
        return;
    }
    if now.saturating_sub(last) < WC_REPORT_INTERVAL_MS {
        return;
    }
    if WC_LAST_REPORT_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let deferred = WC_DEFERRED.swap(0, Relaxed);
    let flushed = WC_FLUSHED.swap(0, Relaxed);
    if deferred != 0 {
        tracing::info!(
            deferred,
            flushed,
            ratio = format_args!("{:.1}x", deferred as f64 / flushed.max(1) as f64),
            "PC renderer: deferred WC sfence ({WC_REPORT_INTERVAL_MS}ms)"
        );
    }
}

/// A line of a cache, and what the card's memory is best written in.
const LINE: usize = 64;
/// What the check looks at in one piece.
const PAGE: usize = 4096;
/// A large stretch is copied in blocks of this many bytes, each until nobody was at work in it.
const BLOCK: usize = 64 << 10;
/// Number of 64 KiB blocks coalesced per serializing `_mm_mfence()` (256 KiB work chunk).
const MFENCE_BATCH: usize = 4;
/// One bit per 2 KiB. The upper half counts resets so concurrent frame jobs can detect a lost mask.
const PIECE: usize = BLOCK / 32;
const RESET: u64 = 1 << 32;

// Independent 64 KiB regions are often updated by different recording threads.
#[repr(align(64))]
#[derive(Default)]
struct Activity(AtomicU64);

impl Activity {
    /// Local half-open range within this block.
    fn mark(&self, start: usize, end: usize) {
        let mask = (u32::MAX << (start / PIECE)) & (u32::MAX >> (31 - (end - 1) / PIECE));
        self.0.fetch_or(u64::from(mask), SeqCst);
    }

    fn begin(&self) -> u64 {
        self.begin_with_dirty().0
    }

    /// Clears pending 2 KiB piece marks and returns `(reset_token, dirty_mask)`, where `dirty_mask`
    /// is the union of all 2 KiB pieces touched by `written_back()` since the previous clear.
    fn begin_with_dirty(&self) -> (u64, u32) {
        let mut dirty = 0u32;
        let mut old = self.0.load(Acquire);
        while old as u32 != 0 {
            dirty |= old as u32;
            let new = (old & !(RESET - 1)).wrapping_add(RESET);
            match self.0.compare_exchange(old, new, SeqCst, Acquire) {
                Ok(_) => return (new, dirty),
                Err(now) => old = now,
            }
        }
        (old, dirty)
    }

    /// The caller has fenced all its stores. A competing job may already have cleared the marks.
    /// In that case retry the entire span just copied. Otherwise only marked pieces could overlap.
    fn retry(&self, before: u64, start: usize, end: usize) -> Option<(usize, usize)> {
        let now = self.0.load(Acquire);
        if now == before {
            return None;
        }
        if now / RESET != before / RESET {
            return Some((start, end));
        }
        let mask = now as u32;
        let first = start.max(mask.trailing_zeros() as usize * PIECE);
        let last = end.min(BLOCK - mask.leading_zeros() as usize * PIECE);
        (first < last).then_some((first, last))
    }
}

/// From this many bytes on the time of a copy is taken.
const LARGE: usize = 64 << 10;
/// One stretch in [`Cached::sent`]; the bytes lie below.
const ONE: u64 = 1 << 40;

// Keep the telemetry for one worker off the cache lines of other workers.
// A collision in the bounded set only costs contention, never a lost count.
const LANES: usize = 32;
#[repr(align(64))]
struct Traffic(AtomicU64);
thread_local! {
    static LANE: usize = {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        NEXT.fetch_add(1, Relaxed) % LANES
    };
}

/// 64-byte aligned CPU-RAM buffer for AVX2 `LASTING` shadow diffing.
struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: `AlignedBuf` exclusively owns its heap allocation.
unsafe impl Send for AlignedBuf {}
// SAFETY: `AlignedBuf` is only accessed through `Mutex<LastingShadow>` or disjoint parallel slices.
unsafe impl Sync for AlignedBuf {}

impl AlignedBuf {
    fn empty() -> Self {
        Self { ptr: std::ptr::NonNull::dangling().as_ptr(), len: 0 }
    }

    fn zeroed(len: usize) -> Self {
        if len == 0 {
            return Self::empty();
        }
        let layout = std::alloc::Layout::from_size_align(len, LINE).expect("valid 64-byte aligned layout");
        // SAFETY: `len > 0` and `LINE` is a power of two.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Self { ptr, len }
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        if self.len != 0 {
            let layout = std::alloc::Layout::from_size_align(self.len, LINE).expect("valid 64-byte aligned layout");
            // SAFETY: allocated with the exact same `layout` in `Self::zeroed`.
            unsafe { std::alloc::dealloc(self.ptr, layout) };
        }
    }
}

struct LastingShadow {
    off: usize,
    len: usize,
    buf: AlignedBuf,
    primed: bool,
}

impl Default for LastingShadow {
    fn default() -> Self {
        Self { off: 0, len: 0, buf: AlignedBuf::empty(), primed: false }
    }
}

pub(crate) struct Cached {
    /// Where the processor has it, and where it finds the card's copy.
    own: usize,
    card: usize,
    len: usize,
    /// Since the last line: how many stretches ([`ONE`] each) and bytes, in one word, for threads say so thousands of times a frame; and the
    /// bytes and the nanoseconds of the large ones.
    sent: Box<[Traffic]>,
    large: AtomicU64,
    ns: AtomicU64,
    /// Overlapping writes per block, plus retries and the bytes saved by narrowing those retries.
    pieces: Box<[Activity]>,
    again: AtomicU64,
    saved: AtomicU64,
    /// Persistent `LASTING` pool shadow buffer (serialized across overlapping `Turns::next` calls).
    lasting_shadow: Mutex<LastingShadow>,
    lasting_sent: AtomicU64,
    lasting_spared: AtomicU64,
    /// With `LARP_PC_RENDER_CACHED_CHECK=1`.
    watch: Option<Watch>,
}

/// What the engine said, to find what it did not.
struct Watch {
    /// What the card must have.
    shadow: Mutex<Vec<u8>>,
    /// Who said something: the place in the engine's code, how often, and of how many bytes.
    who: Mutex<HashMap<usize, (u64, u64)>>,
    /// Pages with bytes it had not said when last looked at, each with a mark of what was in it.
    open: Mutex<Vec<(usize, u64)>>,
}

impl Watch {
    fn new(len: usize) -> Watch {
        Watch { shadow: Mutex::new(vec![0; len]), who: Mutex::default(), open: Mutex::default() }
    }

    fn shadow(&self) -> MutexGuard<'_, Vec<u8>> {
        self.shadow.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Bytes that are others now than the engine last said: where a stretch of them begins, its length, and how many of it they are.
pub(crate) type Unsaid = (usize, usize, usize);

/// Whether what the engine never said is looked for.
fn checked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PC_RENDER_CACHED_CHECK").is_ok_and(|v| v.trim() == "1"))
}

impl Cached {
    /// # Safety
    /// Both are `len` bytes of nought, mapped for as long as this lives, and lie alike within a [`LINE`].
    pub(crate) unsafe fn new(own: usize, card: usize, len: usize) -> Cached {
        debug_assert_eq!(own % LINE, card % LINE);
        let none = || AtomicU64::new(0);
        let pieces = (0..len.div_ceil(BLOCK)).map(|_| Activity::default()).collect();
        let sent = (0..LANES).map(|_| Traffic(none())).collect();
        Cached {
            own,
            card,
            len,
            sent,
            large: none(),
            ns: none(),
            pieces,
            again: none(),
            saved: none(),
            lasting_shadow: Mutex::default(),
            lasting_sent: none(),
            lasting_spared: none(),
            watch: checked().then(|| Watch::new(len)),
        }
    }

    /// The engine is done with a stretch of memory: the card is to see it. `false`: nothing of it is in here.
    ///
    /// # Safety
    /// As the engine promises: the stretch is memory of its own, and nobody writes to it now.
    pub(crate) unsafe fn written_back(&self, at: usize, bytes: usize) -> bool {
        let Some((off, n)) = self.inside(at, bytes) else { return false };
        let began = (n >= LARGE).then(Instant::now);
        // (First: who is copying the block sees it, or is over before this begins.)
        for i in off / BLOCK..=(off + n - 1) / BLOCK {
            let base = i * BLOCK;
            self.pieces[i].mark(off.saturating_sub(base), (off + n - base).min(BLOCK));
        }
        // SAFETY: inside; the rest is the caller's.
        if n < DEFER_WC_MAX_BYTES && TLS_WC_DEPTH.with(Cell::get) > 0 {
            if !WC_HEARTBEAT.swap(true, Relaxed) {
                tracing::info!("PC renderer: deferred WC sfence active during subrender tasks (LARP_DEFER_WC_SFENCE=0 disables)");
            }
            unsafe { self.copy_no_fence(off, n) };
            TLS_WC_DIRTY.with(|f| f.set(true));
            WC_DEFERRED.fetch_add(1, Relaxed);
        } else {
            unsafe { self.copy(off, n) };
        }
        self.said(n, began);
        true
    }

    /// The same for a large stretch in which threads may be at work: whatever they are done with, here too, the card has their newest bytes in
    /// the end.
    ///
    /// # Safety
    /// The stretch is memory of the engine's. What is written to it meanwhile is said to be done, or comes with the next call.
    pub(crate) unsafe fn written_back_whole(&self, at: usize, bytes: usize) {
        let Some((off, n)) = self.inside(at, bytes) else { return };
        let began = Instant::now();
        self.whole_range_coalesced(off, off + n);
        self.said(n, Some(began));
    }

    /// Copies a batch of disjoint frame-data stretches in parallel across persistent helper workers
    /// (`LARP_FRAME_COPY_THREADS`, default up to 4 total threads; `1` disables parallel helpers).
    ///
    /// # Safety
    /// Same as [`Self::written_back_whole`] for every `(at, bytes)` in `ranges`.
    pub(crate) unsafe fn written_back_whole_batch(&self, ranges: &[(usize, usize)]) {
        if self.watch.is_some() {
            for &(at, bytes) in ranges {
                // SAFETY: caller's contract.
                unsafe { self.written_back_whole(at, bytes) };
            }
            return;
        }
        let mut spans: [(usize, usize); 8] = [(0, 0); 8];
        let mut span_count = 0usize;
        let mut total_bytes = 0usize;
        for &(at, bytes) in ranges {
            if let Some((off, n)) = self.inside(at, bytes) {
                if span_count < spans.len() {
                    spans[span_count] = (off, off + n);
                    span_count += 1;
                    total_bytes += n;
                } else {
                    for &(a, b) in ranges {
                        // SAFETY: caller's contract.
                        unsafe { self.written_back_whole(a, b) };
                    }
                    return;
                }
            }
        }
        if total_bytes == 0 {
            return;
        }
        // Only engage helper threads when there is enough data (>= 512 KiB) to amortize wakeup
        // and all regions map to disjoint 64 KiB Activity blocks.
        let pool = frame_copy_pool();
        if total_bytes < 8 * BLOCK || pool.helpers == 0 {
            for &(start, end) in &spans[..span_count] {
                // SAFETY: caller's contract.
                unsafe { self.written_back_whole(self.own + start, end - start) };
            }
            return;
        }
        let valid = &mut spans[..span_count];
        valid.sort_unstable_by_key(|s| s.0);
        // Verify disjoint 64 KiB block indices across regions so two threads never contend on the same `Activity`.
        for pair in valid.windows(2) {
            let prev_last_block = (pair[0].1 - 1) / BLOCK;
            let next_first_block = pair[1].0 / BLOCK;
            if prev_last_block >= next_first_block {
                for &(start, end) in valid.iter() {
                    // SAFETY: caller's contract.
                    unsafe { self.written_back_whole(self.own + start, end - start) };
                }
                return;
            }
        }
        if pool.busy.compare_exchange(false, true, Acquire, Relaxed).is_err() {
            for &(start, end) in valid.iter() {
                // SAFETY: caller's contract.
                unsafe { self.written_back_whole(self.own + start, end - start) };
            }
            return;
        }
        // Build block-aligned work chunks (4 blocks = 256 KiB each, dynamically widened if > MAX_COPY_ITEMS).
        let total_blocks: usize = valid.iter().map(|&(s, e)| (e - 1) / BLOCK - s / BLOCK + 1).sum();
        let blocks_per_chunk = (total_blocks.div_ceil(MAX_COPY_ITEMS)).max(MFENCE_BATCH);
        let mut item_count = 0usize;
        // SAFETY: we exclusively hold `pool.busy == true` and `pool.generation` is even (idle).
        let items = unsafe { &mut *pool.items.get() };
        for &(start, end) in valid.iter() {
            let mut cur = start;
            while cur < end {
                let first_block = cur / BLOCK;
                let next_boundary = (first_block + blocks_per_chunk) * BLOCK;
                let chunk_end = next_boundary.min(end);
                items[item_count] = CopyItem { start: cur, end: chunk_end, kind: KIND_TRANSIENT };
                item_count += 1;
                cur = chunk_end;
            }
        }
        let began = Instant::now();
        pool.shadow_ptr.store(0, Relaxed);
        pool.shadow_base_off.store(0, Relaxed);
        pool.lasting_sent.store(0, Relaxed);
        pool.lasting_spared.store(0, Relaxed);
        pool.item_count.store(item_count, Relaxed);
        pool.next_item.store(0, Relaxed);
        pool.done_items.store(0, Relaxed);
        pool.cached.store((self as *const Cached) as usize, Release);
        // Transition generation even -> odd (ACTIVE) and wake all helper threads.
        let active_gen = pool.generation.fetch_add(1, SeqCst).wrapping_add(1);
        debug_assert!((active_gen & 1) == 1);
        pool.wake_all();
        // Caller participates in work-stealing until all items are claimed.
        self.drain_parallel_items(pool);
        while pool.done_items.load(Acquire) < item_count {
            std::hint::spin_loop();
        }
        // Close batch (odd -> even) and wait for any helper still inside the active check (Dekker SeqCst fence).
        pool.generation.store(active_gen.wrapping_add(1), SeqCst);
        pool.cached.store(0, Release);
        while pool.active.load(SeqCst) != 0 {
            std::hint::spin_loop();
        }
        pool.busy.store(false, Release);
        self.said(total_bytes, Some(began));
    }

    /// Parallel frame batch separating transient frame `heaps` (unconditional WC streaming with
    /// 4-block `_mm_mfence` coalescing) from the persistent `lasting` pool (`rva::LASTING`),
    /// which is diffed in 64-byte cache lines via AVX2 against an aligned RAM shadow copy.
    ///
    /// # Safety
    /// Same as [`Self::written_back_whole`] for every range in `heaps` and `lasting`.
    pub(crate) unsafe fn written_back_frame_batch(&self, heaps: &[(usize, usize)], lasting: (usize, usize)) {
        if self.watch.is_some() || !lasting_diff_enabled() {
            let mut all = [(0usize, 0usize); 8];
            if heaps.len() + 1 <= all.len() {
                all[..heaps.len()].copy_from_slice(heaps);
                all[heaps.len()] = lasting;
                // SAFETY: caller's contract.
                unsafe { self.written_back_whole_batch(&all[..heaps.len() + 1]) };
            } else {
                for &(a, b) in heaps {
                    // SAFETY: caller's contract.
                    unsafe { self.written_back_whole(a, b) };
                }
                // SAFETY: caller's contract.
                unsafe { self.written_back_whole(lasting.0, lasting.1) };
            }
            return;
        }
        let Some((l_off, l_len)) = self.inside(lasting.0, lasting.1) else {
            // SAFETY: caller's contract.
            unsafe { self.written_back_whole_batch(heaps) };
            return;
        };
        let l_end = l_off + l_len;

        let mut h_spans = [(0usize, 0usize); 7];
        let mut h_count = 0usize;
        let mut heaps_bytes = 0usize;
        for &(at, bytes) in heaps {
            if let Some((off, n)) = self.inside(at, bytes) {
                if h_count < h_spans.len() {
                    h_spans[h_count] = (off, off + n);
                    h_count += 1;
                    heaps_bytes += n;
                } else {
                    // Unlikely (>7 transient heaps): fall back sequentially while still diffing LASTING below.
                    // SAFETY: caller's contract.
                    unsafe { self.written_back_whole(at, bytes) };
                }
            }
        }

        let began = Instant::now();
        // Serialize LASTING access across overlapping `Turns::next` calls so `shadow` and `card`
        // can never be written out-of-order by two concurrent frame jobs.
        let mut shadow = self.lasting_shadow.lock().unwrap_or_else(|e| e.into_inner());
        if shadow.off != l_off || shadow.len != l_len {
            shadow.buf = AlignedBuf::zeroed(l_len);
            shadow.off = l_off;
            shadow.len = l_len;
            shadow.primed = false;
            static HEARTBEAT: AtomicBool = AtomicBool::new(false);
            if !HEARTBEAT.swap(true, Relaxed) {
                tracing::info!(
                    lasting_mib = format_args!("{:.2}", l_len as f64 / (1024.0 * 1024.0)),
                    "PC renderer: LASTING AVX2 shadow diff active (4-block mfence coalescing; HURRICANE_LASTING_DIFF=0 disables)"
                );
            }
        }

        // Verify disjoint 64 KiB block indices across all spans (transient heaps + LASTING).
        let mut all_spans = [(0usize, 0usize, 0u8); 8];
        let mut all_count = 0usize;
        for &(s, e) in &h_spans[..h_count] {
            all_spans[all_count] = (s, e, KIND_TRANSIENT);
            all_count += 1;
        }
        let lasting_kind = if shadow.primed { KIND_LASTING_DIFF } else { KIND_LASTING_PRIME };
        all_spans[all_count] = (l_off, l_end, lasting_kind);
        all_count += 1;
        all_spans[..all_count].sort_unstable_by_key(|s| s.0);

        let disjoint_blocks = all_spans[..all_count]
            .windows(2)
            .all(|pair| (pair[0].1 - 1) / BLOCK < pair[1].0 / BLOCK);
        let total_bytes = heaps_bytes + l_len;
        let pool = frame_copy_pool();

        let (l_sent, l_spared) = if disjoint_blocks
            && total_bytes >= 8 * BLOCK
            && pool.helpers > 0
            && pool.busy.compare_exchange(false, true, Acquire, Relaxed).is_ok()
        {
            let total_blocks: usize = all_spans[..all_count]
                .iter()
                .map(|&(s, e, _)| (e - 1) / BLOCK - s / BLOCK + 1)
                .sum();
            let blocks_per_chunk = (total_blocks.div_ceil(MAX_COPY_ITEMS)).max(MFENCE_BATCH);
            let mut item_count = 0usize;
            // SAFETY: we exclusively hold `pool.busy == true` and `pool.generation` is even (idle).
            let items = unsafe { &mut *pool.items.get() };
            for &(start, end, kind) in &all_spans[..all_count] {
                let mut cur = start;
                while cur < end {
                    let first_block = cur / BLOCK;
                    let next_boundary = (first_block + blocks_per_chunk) * BLOCK;
                    let chunk_end = next_boundary.min(end);
                    items[item_count] = CopyItem { start: cur, end: chunk_end, kind };
                    item_count += 1;
                    cur = chunk_end;
                }
            }
            pool.shadow_ptr.store(shadow.buf.as_mut_ptr() as usize, Release);
            pool.shadow_base_off.store(shadow.off, Relaxed);
            pool.lasting_sent.store(0, Relaxed);
            pool.lasting_spared.store(0, Relaxed);
            pool.item_count.store(item_count, Relaxed);
            pool.next_item.store(0, Relaxed);
            pool.done_items.store(0, Relaxed);
            pool.cached.store((self as *const Cached) as usize, Release);

            let active_gen = pool.generation.fetch_add(1, SeqCst).wrapping_add(1);
            debug_assert!((active_gen & 1) == 1);
            pool.wake_all();
            self.drain_parallel_items(pool);
            while pool.done_items.load(Acquire) < item_count {
                std::hint::spin_loop();
            }
            pool.generation.store(active_gen.wrapping_add(1), SeqCst);
            pool.cached.store(0, Release);
            pool.shadow_ptr.store(0, Release);
            while pool.active.load(SeqCst) != 0 {
                std::hint::spin_loop();
            }
            let sent = pool.lasting_sent.load(Relaxed) as usize;
            let spared = pool.lasting_spared.load(Relaxed) as usize;
            shadow.primed = true;
            pool.busy.store(false, Release);
            (sent, spared)
        } else {
            // Sequential fallback (small batch, single-threaded pool, or block-overlapping spans).
            let overlaps_lasting = h_spans[..h_count].iter().any(|&(s, e)| s < l_end && e > l_off);
            if overlaps_lasting {
                shadow.primed = false;
            }
            for &(s, e) in &h_spans[..h_count] {
                self.whole_range_coalesced(s, e);
            }
            let prime = !shadow.primed;
            let base_off = shadow.off;
            // SAFETY: caller holds `shadow` exclusively and `[l_off .. l_end)` matches `shadow`.
            let res = unsafe { self.lasting_range_coalesced(l_off, l_end, shadow.buf.as_mut_ptr(), base_off, prime) };
            shadow.primed = true;
            res
        };
        drop(shadow);

        self.lasting_sent.fetch_add(l_sent as u64, Relaxed);
        self.lasting_spared.fetch_add(l_spared as u64, Relaxed);
        self.said(heaps_bytes + l_sent, Some(began));
    }

    fn drain_parallel_items(&self, pool: &FrameCopyPool) {
        let count = pool.item_count.load(Relaxed);
        let shadow_ptr = pool.shadow_ptr.load(Acquire) as *mut u8;
        let shadow_base = pool.shadow_base_off.load(Relaxed);
        // SAFETY: `items[..count]` is immutable while `generation` is odd and `active` or caller owns the batch.
        let items = unsafe { &*pool.items.get() };
        let mut local_sent = 0u64;
        let mut local_spared = 0u64;
        loop {
            let idx = pool.next_item.fetch_add(1, Relaxed);
            if idx >= count {
                break;
            }
            let item = items[idx];
            match item.kind {
                KIND_TRANSIENT => self.whole_range_coalesced(item.start, item.end),
                KIND_LASTING_DIFF | KIND_LASTING_PRIME => {
                    let prime = item.kind == KIND_LASTING_PRIME;
                    // SAFETY: `shadow_ptr` is alive until `pool.active == 0` and all `LASTING` chunks are
                    // pairwise block-disjoint sub-ranges of `[shadow_base .. shadow_base + shadow_len)`.
                    let (s, sp) = unsafe { self.lasting_range_coalesced(item.start, item.end, shadow_ptr, shadow_base, prime) };
                    local_sent += s as u64;
                    local_spared += sp as u64;
                }
                _ => self.whole_range_coalesced(item.start, item.end),
            }
            pool.done_items.fetch_add(1, Release);
        }
        if local_sent != 0 {
            pool.lasting_sent.fetch_add(local_sent, Relaxed);
        }
        if local_spared != 0 {
            pool.lasting_spared.fetch_add(local_spared, Relaxed);
        }
    }

    /// `copy` copies some bytes at a place in here.
    fn whole(&self, at: usize, bytes: usize, copy: impl Fn(usize, usize)) {
        let Some((off, n)) = self.inside(at, bytes) else { return };
        let began = Instant::now();
        self.whole_range(off, off + n, copy);
        self.said(n, Some(began));
    }

    /// Copies `[off .. end_off)` in 64 KiB `Activity`-tracked blocks with `_mm_mfence` per block.
    fn whole_range(&self, off: usize, end_off: usize, copy: impl Fn(usize, usize)) {
        let mut from = off;
        while from < end_off {
            let (block, to) = (&self.pieces[from / BLOCK], ((from / BLOCK + 1) * BLOCK).min(end_off));
            let base = from / BLOCK * BLOCK;
            let (mut start, mut end) = (from - base, to - base);
            // (An end, should somebody never stop: then he is the last one to copy.)
            for _ in 0..1000 {
                let before = block.begin();
                copy(base + start, end - start);
                // What was copied is there before it is looked: a load does not wait for the stores in front of it.
                // SAFETY: every x86-64 processor has it.
                unsafe { std::arch::x86_64::_mm_mfence() };
                let Some(span) = block.retry(before, start, end) else { break };
                (start, end) = span;
                self.again.fetch_add(1, Relaxed);
                self.saved.fetch_add(((to - from) - (end - start)) as u64, Relaxed);
            }
            from = to;
        }
    }

    /// Copies `[off .. end_off)` in 64 KiB `Activity`-tracked blocks, coalescing up to
    /// [`MFENCE_BATCH`] blocks (256 KiB) per serializing `_mm_mfence()`.
    fn whole_range_coalesced(&self, off: usize, end_off: usize) {
        let mut from = off;
        while from < end_off {
            let mut batch = [(0usize, 0usize, 0usize, 0u64); MFENCE_BATCH];
            let mut count = 0usize;
            while from < end_off && count < MFENCE_BATCH {
                let idx = from / BLOCK;
                let base = idx * BLOCK;
                let to = (base + BLOCK).min(end_off);
                let (start, end) = (from - base, to - base);
                let before = self.pieces[idx].begin();
                // SAFETY: `[from .. to)` lies inside `Cached`; fenced below before exposing writes.
                unsafe { self.copy_no_fence(from, to - from) };
                batch[count] = (idx, start, end, before);
                count += 1;
                from = to;
            }
            // Single serializing fence flushes all WC stores in this batch before any `retry` Acquire load.
            // SAFETY: every x86-64 processor has MFENCE.
            unsafe { std::arch::x86_64::_mm_mfence() };
            for &(idx, orig_start, orig_end, before) in &batch[..count] {
                let block = &self.pieces[idx];
                let Some((mut start, mut end)) = block.retry(before, orig_start, orig_end) else { continue };
                let base = idx * BLOCK;
                let orig_len = orig_end - orig_start;
                self.again.fetch_add(1, Relaxed);
                self.saved.fetch_add((orig_len - (end - start)) as u64, Relaxed);
                for _ in 0..999 {
                    let b2 = block.begin();
                    // SAFETY: `[base + start .. base + end)` lies inside `Cached`.
                    unsafe {
                        self.copy_no_fence(base + start, end - start);
                        std::arch::x86_64::_mm_mfence();
                    }
                    let Some(span) = block.retry(b2, start, end) else { break };
                    (start, end) = span;
                    self.again.fetch_add(1, Relaxed);
                    self.saved.fetch_add((orig_len - (end - start)) as u64, Relaxed);
                }
            }
        }
    }

    /// Diffs (or primes) `[off .. end_off)` of `LASTING` against `shadow_ptr` (whose byte 0 corresponds
    /// to `Cached` offset `shadow_base`), coalescing up to [`MFENCE_BATCH`] blocks per `_mm_mfence()`.
    ///
    /// Returns `(bytes_sent, bytes_spared)`.
    ///
    /// # Safety
    /// `[off .. end_off)` lies inside `Cached` and within `[shadow_base .. shadow_base + shadow_len)`,
    /// and no other thread concurrently accesses `[off - shadow_base .. end_off - shadow_base)` of `shadow_ptr`.
    unsafe fn lasting_range_coalesced(
        &self,
        off: usize,
        end_off: usize,
        shadow_ptr: *mut u8,
        shadow_base: usize,
        prime: bool,
    ) -> (usize, usize) {
        let mut sent = 0usize;
        let mut spared = 0usize;
        let mut from = off;
        while from < end_off {
            let mut batch = [(0usize, 0usize, 0usize, 0u64); MFENCE_BATCH];
            let mut count = 0usize;
            while from < end_off && count < MFENCE_BATCH {
                let idx = from / BLOCK;
                let base = idx * BLOCK;
                let to = (base + BLOCK).min(end_off);
                let (start, end) = (from - base, to - base);
                let (before, dirty_mask) = self.pieces[idx].begin_with_dirty();
                if prime {
                    let sh_off = from - shadow_base;
                    let n = to - from;
                    // SAFETY: caller's contract; `own`, `card`, and `shadow` are valid for `n` bytes.
                    unsafe {
                        copy_and_sync_no_fence(
                            (self.own + from) as *const u8,
                            (self.card + from) as *mut u8,
                            shadow_ptr.add(sh_off),
                            n,
                        );
                    }
                    sent += n;
                } else if dirty_mask == 0 {
                    // Fast path: no `written_back()` touched this 64 KiB block since the previous frame,
                    // so `card == shadow` holds across the entire block (zero ABA possible).
                    let sh_off = from - shadow_base;
                    let n = to - from;
                    // SAFETY: caller's contract.
                    let (s, sp) = unsafe {
                        diff_and_stream_no_fence(
                            (self.own + from) as *const u8,
                            (self.card + from) as *mut u8,
                            shadow_ptr.add(sh_off),
                            n,
                        )
                    };
                    sent += s;
                    spared += sp;
                } else {
                    // Piece-granular ABA guard: any 2 KiB piece touched by `written_back()` is force-synced
                    // into both `shadow` and `card`; untouched 2 KiB pieces still use AVX2 shadow diffing.
                    let first_piece = start / PIECE;
                    let last_piece = (end - 1) / PIECE;
                    let mut p = first_piece;
                    while p <= last_piece {
                        let bit_dirty = (dirty_mask & (1u32 << p)) != 0;
                        let run_start = p;
                        while p + 1 <= last_piece && ((dirty_mask & (1u32 << (p + 1))) != 0) == bit_dirty {
                            p += 1;
                        }
                        let sub_start = start.max(run_start * PIECE);
                        let sub_end = end.min((p + 1) * PIECE);
                        let abs_off = base + sub_start;
                        let sh_off = abs_off - shadow_base;
                        let n = sub_end - sub_start;
                        if bit_dirty {
                            // SAFETY: caller's contract.
                            unsafe {
                                copy_and_sync_no_fence(
                                    (self.own + abs_off) as *const u8,
                                    (self.card + abs_off) as *mut u8,
                                    shadow_ptr.add(sh_off),
                                    n,
                                );
                            }
                            sent += n;
                        } else {
                            // SAFETY: caller's contract.
                            let (s, sp) = unsafe {
                                diff_and_stream_no_fence(
                                    (self.own + abs_off) as *const u8,
                                    (self.card + abs_off) as *mut u8,
                                    shadow_ptr.add(sh_off),
                                    n,
                                )
                            };
                            sent += s;
                            spared += sp;
                        }
                        p += 1;
                    }
                }
                batch[count] = (idx, start, end, before);
                count += 1;
                from = to;
            }
            // Flush all WC stores in this 4-block chunk strictly before checking `Activity::retry`.
            // SAFETY: every x86-64 processor has MFENCE.
            unsafe { std::arch::x86_64::_mm_mfence() };
            for &(idx, orig_start, orig_end, before) in &batch[..count] {
                let block = &self.pieces[idx];
                let Some((mut r_start, mut r_end)) = block.retry(before, orig_start, orig_end) else { continue };
                let base = idx * BLOCK;
                let orig_len = orig_end - orig_start;
                self.again.fetch_add(1, Relaxed);
                self.saved.fetch_add((orig_len - (r_end - r_start)) as u64, Relaxed);
                for _ in 0..999 {
                    let (b2, d2) = block.begin_with_dirty();
                    if d2 != 0 {
                        let d_first = orig_start.max(d2.trailing_zeros() as usize * PIECE);
                        let d_last = orig_end.min(BLOCK - d2.leading_zeros() as usize * PIECE);
                        if d_first < d_last {
                            r_start = r_start.min(d_first);
                            r_end = r_end.max(d_last);
                        }
                    }
                    let abs_off = base + r_start;
                    let sh_off = abs_off - shadow_base;
                    let n = r_end - r_start;
                    // SAFETY: caller's contract.
                    unsafe {
                        copy_and_sync_no_fence(
                            (self.own + abs_off) as *const u8,
                            (self.card + abs_off) as *mut u8,
                            shadow_ptr.add(sh_off),
                            n,
                        );
                        std::arch::x86_64::_mm_mfence();
                    }
                    sent += n;
                    let Some(next) = block.retry(b2, orig_start, orig_end) else { break };
                    (r_start, r_end) = next;
                    self.again.fetch_add(1, Relaxed);
                    self.saved.fetch_add((orig_len - (r_end - r_start)) as u64, Relaxed);
                }
            }
        }
        (sent, spared)
    }

    /// The part of a stretch that is in here: where it begins, and its bytes.
    fn inside(&self, at: usize, bytes: usize) -> Option<(usize, usize)> {
        let (from, to) = (at.max(self.own), at.saturating_add(bytes).min(self.own + self.len));
        (from < to).then(|| (from - self.own, to - from))
    }

    /// # Safety
    /// `n` bytes at `off` are in here.
    unsafe fn copy(&self, off: usize, n: usize) {
        let from = (self.own + off) as *const u8;
        // SAFETY: the caller's.
        unsafe { send(from, (self.card + off) as *mut u8, n) };
        if let Some(w) = &self.watch {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from, w.shadow().as_mut_ptr().add(off), n) };
        }
    }

    /// Same as [`Self::copy`], omitting the trailing `_mm_sfence()` for callers that immediately
    /// execute `_mm_mfence()` per block ([`Self::whole_range`]).
    ///
    /// # Safety
    /// `n` bytes at `off` are in here, and the caller issues `_mm_mfence()` before exposing writes.
    unsafe fn copy_no_fence(&self, off: usize, n: usize) {
        let from = (self.own + off) as *const u8;
        // SAFETY: the caller's.
        unsafe { send_no_fence(from, (self.card + off) as *mut u8, n) };
        if let Some(w) = &self.watch {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from, w.shadow().as_mut_ptr().add(off), n) };
        }
    }

    fn said(&self, n: usize, began: Option<Instant>) {
        LANE.with(|i| self.sent[*i].0.fetch_add(ONE + n as u64, Relaxed));
        if let Some(began) = began {
            self.large.fetch_add(n as u64, Relaxed);
            self.ns.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    /// The pages of 4 KiB with bytes that are others now than the engine last said, with a mark of what is in them.
    fn open(&self, w: &Watch) -> Vec<(usize, u64)> {
        let shadow = w.shadow();
        // SAFETY: mapped for as long as this lives; that others write to it meanwhile is what is looked for.
        let own = unsafe { std::slice::from_raw_parts(self.own as *const u8, self.len) };
        let pages = own.chunks(PAGE).zip(shadow.chunks(PAGE)).enumerate().filter(|(_, (a, b))| a != b);
        pages
            .map(|(i, (a, _))| {
                let mut mark = DefaultHasher::new();
                mark.write(a);
                (i * PAGE, mark.finish())
            })
            .collect()
    }

    /// Looks at all of it, for [`Self::forgotten`] some frames later. (There are such pages at any time: what the engine is writing for the
    /// next frame.)
    pub(crate) fn look(&self) {
        if let Some(w) = &self.watch {
            let now = self.open(w);
            *w.open.lock().unwrap_or_else(|e| e.into_inner()) = now;
        }
    }

    /// Stretches (address, length) of pages that hold what they held when last looked at, and the engine still did not say so.
    pub(crate) fn forgotten(&self) -> Vec<(usize, usize)> {
        let Some(w) = &self.watch else { return Vec::new() };
        let before: HashMap<_, _> = std::mem::take(&mut *w.open.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
        let mut all: Vec<(usize, usize)> = Vec::new();
        for (at, _) in self.open(w).into_iter().filter(|(at, mark)| before.get(at) == Some(mark)) {
            match all.last_mut() {
                Some((from, len)) if *from + *len == self.own + at => *len += PAGE,
                _ => all.push((self.own + at, PAGE)),
            }
        }
        all
    }

    /// Whether what the engine never said is looked for.
    pub(crate) fn watched(&self) -> bool {
        self.watch.is_some()
    }

    /// The bytes of a stretch of memory that are others now than the engine last said; what lies less than two lines apart is one.
    pub(crate) fn unsaid_of(&self, at: usize, bytes: usize) -> Vec<Unsaid> {
        let (from, to) = (at.max(self.own), at.saturating_add(bytes).min(self.own + self.len));
        let Some(w) = self.watch.as_ref().filter(|_| from < to) else { return Vec::new() };
        let shadow = w.shadow();
        // SAFETY: as in [`Self::open`].
        let own = unsafe { std::slice::from_raw_parts(from as *const u8, to - from) };
        let mut all: Vec<Unsaid> = Vec::new();
        for (i, _) in own.iter().zip(&shadow[from - self.own..to - self.own]).enumerate().filter(|(_, (a, b))| a != b) {
            match all.last_mut() {
                Some((first, len, n)) if from + i < *first + *len + 2 * LINE => (*len, *n) = (from + i + 1 - *first, *n + 1),
                _ => all.push((from + i, 1, 1)),
            }
        }
        all
    }

    /// The place in the engine's code said it is done with some bytes, if that is looked for.
    pub(crate) fn said_by(&self, by: impl FnOnce() -> usize, bytes: usize) {
        if let Some(w) = &self.watch {
            let by = by();
            let mut who = w.who.lock().unwrap_or_else(|e| e.into_inner());
            let (n, sum) = who.entry(by).or_default();
            (*n, *sum) = (*n + 1, *sum + bytes as u64);
        }
    }

    /// Who said so since the last time, the most bytes first: place in the code, how often, and of how many bytes.
    pub(crate) fn who(&self) -> Vec<(usize, u64, u64)> {
        let Some(w) = &self.watch else { return Vec::new() };
        let who = std::mem::take(&mut *w.who.lock().unwrap_or_else(|e| e.into_inner()));
        let mut all: Vec<_> = who.into_iter().map(|(by, (n, bytes))| (by, n, bytes)).collect();
        all.sort_by_key(|(_, _, bytes)| std::cmp::Reverse(*bytes));
        all
    }

    /// Its bytes.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// For the log.
    pub(crate) fn line(&self) -> String {
        let sent = self.sent.iter().map(|lane| lane.0.swap(0, Relaxed)).sum::<u64>();
        let [large, ns, again, saved, l_sent, l_spared] =
            [&self.large, &self.ns, &self.again, &self.saved, &self.lasting_sent, &self.lasting_spared].map(|c| c.swap(0, Relaxed));
        let lasting_note = if l_sent + l_spared > 0 {
            let total = (l_sent + l_spared) as f64;
            let pct = (l_spared as f64 * 100.0) / total;
            format!(
                "; lasting diff: {:.1} MiB sent / {:.1} MiB spared ({pct:.1}% saved)",
                l_sent as f64 / (1024.0 * 1024.0),
                l_spared as f64 / (1024.0 * 1024.0),
            )
        } else {
            String::new()
        };
        format!(
            "{} stretches the engine was done with since the last line ({} MiB) copied there, the large ones ({} MiB) in {:.1} ms, {again} blocks of them \
             again because somebody was at work there ({saved} bytes avoided on retries){lasting_note}",
            sent / ONE,
            (sent % ONE) >> 20,
            large >> 20,
            ns as f64 / 1e6
        )
    }
}

/// Maximum number of parallel work items per frame-data batch (512 * 256 KiB = 128 MiB before widening).
const MAX_COPY_ITEMS: usize = 512;

const KIND_TRANSIENT: u8 = 0;
const KIND_LASTING_DIFF: u8 = 1;
const KIND_LASTING_PRIME: u8 = 2;

#[derive(Clone, Copy)]
struct CopyItem {
    start: usize,
    end: usize,
    kind: u8,
}

/// Persistent futex-parked helper pool for parallel WC streaming of `the frames' data`
/// (`Turns::next` / `0x2678250`), scaling single-core WC writes to full PCIe/memory bandwidth.
struct FrameCopyPool {
    helpers: usize,
    busy: AtomicBool,
    /// Even = idle, odd = active batch. Synchronized with `active` via Dekker `SeqCst` protocol.
    generation: AtomicU32,
    active: AtomicU32,
    cached: AtomicUsize,
    shadow_ptr: AtomicUsize,
    shadow_base_off: AtomicUsize,
    lasting_sent: AtomicU64,
    lasting_spared: AtomicU64,
    item_count: AtomicUsize,
    next_item: AtomicUsize,
    done_items: AtomicUsize,
    items: UnsafeCell<[CopyItem; MAX_COPY_ITEMS]>,
}

// SAFETY: `items` is written strictly while `busy == true` and `generation` is even (before `SeqCst`
// odd transition), and only read while `generation` is odd and `active > 0`.
unsafe impl Sync for FrameCopyPool {}

impl FrameCopyPool {
    fn wake_all(&self) {
        #[cfg(windows)]
        // SAFETY: `self.generation` is a valid 4-byte aligned static atomic address.
        unsafe {
            windows_sys::Win32::System::Threading::WakeByAddressAll(self.generation.as_ptr().cast());
        }
    }

    fn wait_generation(&self, expected: u32) {
        #[cfg(windows)]
        // SAFETY: `self.generation` is a valid 4-byte aligned static atomic address.
        unsafe {
            windows_sys::Win32::System::Threading::WaitOnAddress(
                self.generation.as_ptr().cast(),
                (&raw const expected).cast(),
                size_of::<u32>(),
                windows_sys::Win32::System::Threading::INFINITE,
            );
        }
        #[cfg(not(windows))]
        {
            let _ = expected;
            std::thread::yield_now();
        }
    }
}

fn default_frame_copy_threads() -> usize {
    let logical = std::thread::available_parallelism().map(usize::from).unwrap_or(8);
    (logical / 4).clamp(1, 4)
}

fn frame_copy_pool() -> &'static FrameCopyPool {
    static POOL: OnceLock<&'static FrameCopyPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let total = std::env::var("LARP_FRAME_COPY_THREADS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 4))
            .unwrap_or_else(default_frame_copy_threads);
        let helpers = total.saturating_sub(1);
        let pool: &'static FrameCopyPool = Box::leak(Box::new(FrameCopyPool {
            helpers,
            busy: AtomicBool::new(false),
            generation: AtomicU32::new(0),
            active: AtomicU32::new(0),
            cached: AtomicUsize::new(0),
            shadow_ptr: AtomicUsize::new(0),
            shadow_base_off: AtomicUsize::new(0),
            lasting_sent: AtomicU64::new(0),
            lasting_spared: AtomicU64::new(0),
            item_count: AtomicUsize::new(0),
            next_item: AtomicUsize::new(0),
            done_items: AtomicUsize::new(0),
            items: UnsafeCell::new([CopyItem { start: 0, end: 0, kind: KIND_TRANSIENT }; MAX_COPY_ITEMS]),
        }));
        for idx in 0..helpers {
            let name = format!("frame-copy-{}", idx + 1);
            let _ = std::thread::Builder::new().name(name).spawn(move || {
                // Do not pile WC frame-copy helpers onto the same 4 E-cores already carrying
                // Pool 1 simulation workers; opt back in with `LARP_FRAME_COPY_PIN=1`.
                #[cfg(windows)]
                if std::env::var("LARP_FRAME_COPY_PIN")
                    .ok()
                    .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
                {
                    let _ = crate::engine::placement::pin_overflow_pool();
                }
                let mut last_gen = 0u32;
                loop {
                    let mut cur = pool.generation.load(Acquire);
                    while (cur & 1) == 0 || cur == last_gen {
                        pool.wait_generation(cur);
                        cur = pool.generation.load(Acquire);
                    }
                    last_gen = cur;
                    pool.active.fetch_add(1, SeqCst);
                    if pool.generation.load(SeqCst) == cur {
                        let ptr = pool.cached.load(Acquire) as *const Cached;
                        if !ptr.is_null() {
                            // SAFETY: caller blocks until `active == 0` after closing `generation`.
                            unsafe { (&*ptr).drain_parallel_items(pool) };
                        }
                    }
                    pool.active.fetch_sub(1, Release);
                }
            });
        }
        tracing::info!(
            threads = total,
            helpers,
            "PC renderer: parallel frame-data WC copy pool ready (LARP_FRAME_COPY_THREADS=1 disables)"
        );
        pool
    })
}

/// Copies into memory of the card's that the processor writes: whole lines past the caches, as that memory takes them best.
///
/// # Safety
/// Both are `bytes` long, do not overlap, and lie alike within a [`LINE`].
unsafe fn send(from: *const u8, to: *mut u8, bytes: usize) {
    // SAFETY: caller's contract.
    unsafe {
        send_no_fence(from, to, bytes);
        std::arch::x86_64::_mm_sfence();
    }
}

/// Same as [`send`], without a trailing `_mm_sfence()`.
///
/// # Safety
/// Same as [`send`]; caller must fence (`_mm_sfence` or `_mm_mfence`) before exposing writes.
unsafe fn send_no_fence(from: *const u8, to: *mut u8, bytes: usize) {
    let head = (from as usize).wrapping_neg() % LINE;
    let head = head.min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    // SAFETY: the caller's; the parts lie one behind the other. (The game itself needs a processor with AVX2.)
    unsafe {
        std::ptr::copy_nonoverlapping(from, to, head);
        lines_of(from.add(head), to.add(head), lines);
        std::ptr::copy_nonoverlapping(from.add(head + lines), to.add(head + lines), bytes - head - lines);
    }
}

#[cfg(target_arch = "x86_64")]
fn avx512_opt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::is_x86_feature_detected!("avx512f")
            && !std::env::var("LARP_PC_AVX512")
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// # Safety
/// As [`send`], with both on a line and whole lines of bytes.
#[target_feature(enable = "avx")]
unsafe fn lines_of(from: *const u8, to: *mut u8, bytes: usize) {
    use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch, _mm256_load_si256, _mm256_stream_si256};
    let mut at = 0usize;
    let unrolled = bytes & !127;
    while at < unrolled {
        // SAFETY: the caller's; 64-byte aligned, `at + 128 <= bytes`.
        unsafe {
            if at + 256 < bytes {
                _mm_prefetch::<_MM_HINT_T0>(from.add(at + 256).cast());
                _mm_prefetch::<_MM_HINT_T0>(from.add(at + 320).cast());
            }
            let a = _mm256_load_si256(from.add(at).cast());
            let b = _mm256_load_si256(from.add(at + 32).cast());
            let c = _mm256_load_si256(from.add(at + 64).cast());
            let d = _mm256_load_si256(from.add(at + 96).cast());
            _mm256_stream_si256(to.add(at).cast(), a);
            _mm256_stream_si256(to.add(at + 32).cast(), b);
            _mm256_stream_si256(to.add(at + 64).cast(), c);
            _mm256_stream_si256(to.add(at + 96).cast(), d);
        }
        at += 128;
    }
    while at < bytes {
        // SAFETY: the caller's; remaining 64-byte line.
        unsafe {
            let (a, b) = (_mm256_load_si256(from.add(at).cast()), _mm256_load_si256(from.add(at + 32).cast()));
            _mm256_stream_si256(to.add(at).cast(), a);
            _mm256_stream_si256(to.add(at + 32).cast(), b);
        }
        at += LINE;
    }
}

/// Loads `own[..bytes]` ONCE and writes the exact loaded bytes to both `shadow` (ordinary RAM)
/// and `card` (Write-Combined streaming stores) without a trailing fence.
///
/// # Safety
/// `own`, `card`, and `shadow` are valid for `bytes`, pairwise non-overlapping, and
/// `(own as usize) % LINE == (card as usize) % LINE`. Caller must fence (`_mm_mfence`).
unsafe fn copy_and_sync_no_fence(own: *const u8, card: *mut u8, shadow: *mut u8, bytes: usize) {
    let head = ((own as usize).wrapping_neg() % LINE).min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    let tail = bytes - head - lines;
    // SAFETY: caller's contract; `head + lines + tail == bytes`.
    unsafe {
        if head != 0 {
            let mut tmp = [0u8; LINE];
            std::ptr::copy_nonoverlapping(own, tmp.as_mut_ptr(), head);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), shadow, head);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), card, head);
        }
        if lines != 0 {
            copy_and_sync_lines_avx(own.add(head), card.add(head), shadow.add(head), lines);
        }
        if tail != 0 {
            let mut tmp = [0u8; LINE];
            let off = head + lines;
            std::ptr::copy_nonoverlapping(own.add(off), tmp.as_mut_ptr(), tail);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), shadow.add(off), tail);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), card.add(off), tail);
        }
    }
}

/// # Safety
/// `own` and `card` are 64-byte aligned, `bytes % LINE == 0`, all three pointers valid and disjoint.
#[target_feature(enable = "avx")]
unsafe fn copy_and_sync_lines_avx(own: *const u8, card: *mut u8, shadow: *mut u8, bytes: usize) {
    use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch, _mm256_load_si256, _mm256_storeu_si256, _mm256_stream_si256};
    let mut at = 0usize;
    let unrolled = bytes & !127;
    while at < unrolled {
        // SAFETY: 64-byte aligned `own`/`card`, `at + 128 <= bytes`.
        unsafe {
            if at + 256 < bytes {
                _mm_prefetch::<_MM_HINT_T0>(own.add(at + 256).cast());
                _mm_prefetch::<_MM_HINT_T0>(own.add(at + 320).cast());
            }
            let a = _mm256_load_si256(own.add(at).cast());
            let b = _mm256_load_si256(own.add(at + 32).cast());
            let c = _mm256_load_si256(own.add(at + 64).cast());
            let d = _mm256_load_si256(own.add(at + 96).cast());
            _mm256_storeu_si256(shadow.add(at).cast(), a);
            _mm256_storeu_si256(shadow.add(at + 32).cast(), b);
            _mm256_storeu_si256(shadow.add(at + 64).cast(), c);
            _mm256_storeu_si256(shadow.add(at + 96).cast(), d);
            _mm256_stream_si256(card.add(at).cast(), a);
            _mm256_stream_si256(card.add(at + 32).cast(), b);
            _mm256_stream_si256(card.add(at + 64).cast(), c);
            _mm256_stream_si256(card.add(at + 96).cast(), d);
        }
        at += 128;
    }
    while at < bytes {
        // SAFETY: remaining 64-byte line.
        unsafe {
            let a = _mm256_load_si256(own.add(at).cast());
            let b = _mm256_load_si256(own.add(at + 32).cast());
            _mm256_storeu_si256(shadow.add(at).cast(), a);
            _mm256_storeu_si256(shadow.add(at + 32).cast(), b);
            _mm256_stream_si256(card.add(at).cast(), a);
            _mm256_stream_si256(card.add(at + 32).cast(), b);
        }
        at += LINE;
    }
}

/// Compares `own[..bytes]` against `shadow[..bytes]` at 64-byte cache-line granularity.
/// Unmodified cache lines issue zero RAM/WC stores; modified lines write the exact loaded
/// bytes to `shadow` and stream them to `card` without a trailing fence.
///
/// Returns `(bytes_sent, bytes_spared)`.
///
/// # Safety
/// Same as [`copy_and_sync_no_fence`].
unsafe fn diff_and_stream_no_fence(own: *const u8, card: *mut u8, shadow: *mut u8, bytes: usize) -> (usize, usize) {
    let head = ((own as usize).wrapping_neg() % LINE).min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    let tail = bytes - head - lines;
    let mut sent = 0usize;
    let mut spared = 0usize;
    // SAFETY: caller's contract; `head + lines + tail == bytes`.
    unsafe {
        if head != 0 {
            let mut tmp = [0u8; LINE];
            std::ptr::copy_nonoverlapping(own, tmp.as_mut_ptr(), head);
            if &tmp[..head] != std::slice::from_raw_parts(shadow, head) {
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), shadow, head);
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), card, head);
                sent += head;
            } else {
                spared += head;
            }
        }
        if lines != 0 {
            #[cfg(target_arch = "x86_64")]
            let (s, sp) = if avx512_opt() {
                diff_lines_avx512(own.add(head), card.add(head), shadow.add(head), lines)
            } else if std::is_x86_feature_detected!("avx2") {
                diff_lines_avx2(own.add(head), card.add(head), shadow.add(head), lines)
            } else {
                diff_lines_scalar(own.add(head), card.add(head), shadow.add(head), lines)
            };
            #[cfg(not(target_arch = "x86_64"))]
            let (s, sp) = diff_lines_scalar(own.add(head), card.add(head), shadow.add(head), lines);
            sent += s;
            spared += sp;
        }
        if tail != 0 {
            let mut tmp = [0u8; LINE];
            let off = head + lines;
            std::ptr::copy_nonoverlapping(own.add(off), tmp.as_mut_ptr(), tail);
            if &tmp[..tail] != std::slice::from_raw_parts(shadow.add(off), tail) {
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), shadow.add(off), tail);
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), card.add(off), tail);
                sent += tail;
            } else {
                spared += tail;
            }
        }
    }
    (sent, spared)
}

/// # Safety
/// `own` and `card` are 64-byte aligned, `bytes % LINE == 0`, CPU supports AVX-512F, pointers valid and disjoint.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn diff_lines_avx512(own: *const u8, card: *mut u8, shadow: *mut u8, bytes: usize) -> (usize, usize) {
    use std::arch::x86_64::{
        _MM_HINT_T0, _mm_prefetch, _mm512_load_si512, _mm512_loadu_si512, _mm512_storeu_si512,
        _mm512_stream_si512, _mm512_test_epi64_mask, _mm512_xor_si512,
    };
    let mut at = 0usize;
    let mut sent = 0usize;
    let mut spared = 0usize;
    while at < bytes {
        // SAFETY: 64-byte aligned `own`/`card`, `at + LINE <= bytes`.
        unsafe {
            if at + 256 < bytes {
                _mm_prefetch::<_MM_HINT_T0>(own.add(at + 256).cast());
                _mm_prefetch::<_MM_HINT_T0>(shadow.add(at + 256).cast());
            }
            let o = _mm512_load_si512(own.add(at).cast());
            let s = _mm512_loadu_si512(shadow.add(at).cast());
            let diff = _mm512_xor_si512(o, s);
            if _mm512_test_epi64_mask(diff, diff) != 0 {
                _mm512_storeu_si512(shadow.add(at).cast(), o);
                _mm512_stream_si512(card.add(at).cast(), o);
                sent += LINE;
            } else {
                spared += LINE;
            }
        }
        at += LINE;
    }
    (sent, spared)
}

/// # Safety
/// `own` and `card` are 64-byte aligned, `bytes % LINE == 0`, CPU supports AVX2, pointers valid and disjoint.
#[target_feature(enable = "avx2")]
unsafe fn diff_lines_avx2(own: *const u8, card: *mut u8, shadow: *mut u8, bytes: usize) -> (usize, usize) {
    use std::arch::x86_64::{
        _MM_HINT_T0, _mm_prefetch, _mm256_load_si256, _mm256_loadu_si256, _mm256_or_si256, _mm256_storeu_si256,
        _mm256_stream_si256, _mm256_testz_si256, _mm256_xor_si256,
    };
    let mut at = 0usize;
    let mut sent = 0usize;
    let mut spared = 0usize;
    while at < bytes {
        // SAFETY: 64-byte aligned `own`/`card`, `at + LINE <= bytes`.
        unsafe {
            if at + 256 < bytes {
                _mm_prefetch::<_MM_HINT_T0>(own.add(at + 256).cast());
                _mm_prefetch::<_MM_HINT_T0>(shadow.add(at + 256).cast());
            }
            let o0 = _mm256_load_si256(own.add(at).cast());
            let o1 = _mm256_load_si256(own.add(at + 32).cast());
            let s0 = _mm256_loadu_si256(shadow.add(at).cast());
            let s1 = _mm256_loadu_si256(shadow.add(at + 32).cast());
            let diff = _mm256_or_si256(_mm256_xor_si256(o0, s0), _mm256_xor_si256(o1, s1));
            if _mm256_testz_si256(diff, diff) == 0 {
                _mm256_storeu_si256(shadow.add(at).cast(), o0);
                _mm256_storeu_si256(shadow.add(at + 32).cast(), o1);
                _mm256_stream_si256(card.add(at).cast(), o0);
                _mm256_stream_si256(card.add(at + 32).cast(), o1);
                sent += LINE;
            } else {
                spared += LINE;
            }
        }
        at += LINE;
    }
    (sent, spared)
}

/// Scalar fallback for [`diff_lines_avx2`].
///
/// # Safety
/// Same alignment and disjointness preconditions as [`diff_lines_avx2`].
unsafe fn diff_lines_scalar(own: *const u8, card: *mut u8, shadow: *mut u8, bytes: usize) -> (usize, usize) {
    let mut at = 0usize;
    let mut sent = 0usize;
    let mut spared = 0usize;
    let mut tmp = [0u8; LINE];
    while at < bytes {
        // SAFETY: `at + LINE <= bytes`.
        unsafe {
            std::ptr::copy_nonoverlapping(own.add(at), tmp.as_mut_ptr(), LINE);
            if tmp != *shadow.add(at).cast::<[u8; LINE]>() {
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), shadow.add(at), LINE);
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), card.add(at), LINE);
                sent += LINE;
            } else {
                spared += LINE;
            }
        }
        at += LINE;
    }
    (sent, spared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(64))]
    struct Memory([u8; 1 << 14]);

    #[test]
    fn exactly_what_the_engine_names_is_copied() {
        let (mut own, mut card) = (Box::new(Memory([0; 1 << 14])), Box::new(Memory([0; 1 << 14])));
        own.0.iter_mut().enumerate().for_each(|(i, b)| *b = (i * 7 % 251 + 1) as u8);
        let at = own.0.as_ptr() as usize;
        // The memory in here begins a line into the test's and ends a line before its end.
        let (from, len) = (at + LINE, own.0.len() - 2 * LINE);
        // SAFETY: the test's memory, which outlives it.
        let mut c = unsafe { Cached::new(from, card.0.as_mut_ptr() as usize + LINE, len) };
        c.watch = Some(Watch::new(len));
        let mut must = vec![0u8; own.0.len()];
        // Within a line, over the edge of one, whole ones, many with a piece at both ends, and nothing.
        for (off, n) in [(70, 5), (190, 10), (256, 128), (1001, 3333), (5000, 0)] {
            // SAFETY: as above.
            assert_eq!(unsafe { c.written_back(at + off, n) }, n != 0);
            must[off..off + n].copy_from_slice(&own.0[off..off + n]);
            assert!(card.0[..] == must[..], "{off}+{n}");
        }
        // What begins before the memory or ends behind it: the part inside. What lies outside: nothing.
        let end = own.0.len();
        for (off, n, inside) in [(0, 80, LINE..80), (end - 100, 100, end - 100..end - LINE), (0, LINE, 0..0), (end - LINE, 64, 0..0)] {
            // SAFETY: as above.
            assert_eq!(unsafe { c.written_back(at + off, n) }, !inside.is_empty());
            must[inside.clone()].copy_from_slice(&own.0[inside]);
            assert!(card.0[..] == must[..], "{off}+{n}");
        }
        let line = c.line();
        assert!(line.starts_with("6 stretches the engine was done with since the last line (0 MiB)"), "{line}");
        assert!(c.line().starts_with("0 stretches"));
        // Everything said: nothing is missing. A byte written and not said: its page is.
        // SAFETY: as above.
        unsafe { c.written_back(from, len) };
        c.look();
        assert_eq!((c.forgotten(), c.unsaid_of(from, len)), (vec![], vec![]));
        for i in [5000, 5007, 5200] {
            own.0[LINE + i] ^= 1;
        }
        assert_eq!(c.unsaid_of(from, len), vec![(from + 5000, 8, 2), (from + 5200, 1, 1)]);
        assert_eq!((c.unsaid_of(from + 4990, 10), c.unsaid_of(from + 5001, 100)), (vec![], vec![(from + 5007, 1, 1)]));
        // Two pages with something new, one of which goes on changing: the other was forgotten.
        own.0[LINE + 9000] ^= 1;
        c.look();
        own.0[LINE + 9001] ^= 1;
        assert_eq!((c.forgotten(), c.forgotten()), (vec![(from + 4096, 4096)], vec![]));
        // Who said what, once.
        [(7, 100), (9, 5000), (7, 200)].into_iter().for_each(|(by, n)| c.said_by(|| by, n));
        assert_eq!((c.who(), c.who()), (vec![(9, 1, 5000), (7, 2, 300)], vec![]));
    }

    /// Somebody changes a word and is done with it between the moment a block is read and the one it is written to the card.
    #[test]
    fn the_newest_bytes_stay_whoever_copies_last() {
        const LEN: usize = 3 * BLOCK + 4096;
        let room = || vec![0u64; LEN / 8 + 8];
        let (own, card) = (room(), room());
        let line = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let (from, to) = (line(&own), line(&card));
        // SAFETY: the test's memory, which outlives it.
        let c = unsafe { Cached::new(from, to, LEN) };
        let words = |at: usize| (0..LEN / 4).map(move |i| unsafe { ((at + 4 * i) as *const u32).read_volatile() });
        let word = |off: usize, value: u32| unsafe { ((from + off) as *mut u32).write_volatile(value) };
        let blocks = Mutex::new(Vec::new());
        // SAFETY: as above, for all of these; nobody but this thread is there.
        c.whole(from, LEN, |off, n| unsafe {
            let read = std::slice::from_raw_parts((from + off) as *const u8, n).to_vec();
            let mut blocks = blocks.lock().unwrap();
            blocks.push(off / BLOCK);
            match blocks[..] {
                // In the block at work: twice, so that it is copied three times. In one that comes later, and in one that is over.
                [0] | [0, 0] => (word(8, 5 + blocks.len() as u32), c.written_back(from + 8, 4)),
                [0, 0, 0] => (word(BLOCK + 8, 8), c.written_back(from + BLOCK + 8, 4)),
                [0, 0, 0, 1] => (word(12, 9), c.written_back(from + 12, 4)),
                _ => ((), true),
            };
            std::ptr::copy_nonoverlapping(read.as_ptr(), (to + off) as *mut u8, n);
        });
        assert_eq!(*blocks.lock().unwrap(), [0, 0, 0, 1, 2, 3]);
        assert_eq!(words(to).take(4).collect::<Vec<_>>(), [0, 0, 7, 9]);
        assert!(words(from).eq(words(to)), "old bytes over new ones");
        let line = c.line();
        assert!(line.starts_with("5 stretches") && line.contains(", 2 blocks of them again"), "{line}");
        // A stretch within: just that.
        // SAFETY: as above.
        unsafe {
            (0..LEN / 4).for_each(|i| ((from + 4 * i) as *mut u32).write(77));
            c.written_back_whole(from + BLOCK - 100, BLOCK + 200);
        }
        let there: Vec<_> = words(to).enumerate().filter(|(_, w)| *w == 77).map(|(i, _)| i).collect();
        assert_eq!((there[0], there.len(), there[there.len() - 1]), ((BLOCK - 100) / 4, (BLOCK + 200) / 4, (2 * BLOCK + 100) / 4 - 1));
    }

    #[test]
    fn parallel_whole_batch_copies_disjoint_regions_identically() {
        const TOTAL: usize = 20 * BLOCK; // 1.28 MiB > 512 KiB parallel threshold
        let own = vec![0u64; TOTAL / 8 + 16];
        let mut card = vec![0u64; TOTAL / 8 + 16];
        let base_own = (own.as_ptr() as usize).next_multiple_of(LINE);
        let base_card = (card.as_mut_ptr() as usize).next_multiple_of(LINE);
        // SAFETY: aligned slices within `own`/`card` for the test lifetime.
        let own_bytes = unsafe { std::slice::from_raw_parts_mut(base_own as *mut u8, TOTAL) };
        let card_bytes = unsafe { std::slice::from_raw_parts(base_card as *const u8, TOTAL) };
        for (i, b) in own_bytes.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(31) ^ (i >> 8)) & 0xFF) as u8;
        }
        let c = unsafe { Cached::new(base_own, base_card, TOTAL) };
        // Four disjoint regions mirroring 3 frame heaps + lasting pool.
        let ranges = [
            (base_own + 64, 5 * BLOCK - 128),
            (base_own + 6 * BLOCK, 4 * BLOCK + 1234),
            (base_own + 11 * BLOCK + 512, 3 * BLOCK),
            (base_own + 15 * BLOCK, 5 * BLOCK),
        ];
        for iter in 0..3 {
            if iter > 0 {
                own_bytes[64] ^= 0x5A;
                own_bytes[15 * BLOCK + 1024] ^= 0xA5;
            }
            // SAFETY: disjoint ranges inside `c`.
            unsafe { c.written_back_whole_batch(&ranges) };
            for &(at, len) in &ranges {
                let off = at - base_own;
                assert_eq!(&card_bytes[off..off + len], &own_bytes[off..off + len], "iter={iter} off={off:#x}");
            }
        }
    }

    #[test]
    fn deferred_wc_batches_small_writes_and_flushes_on_exit() {
        let (mut own, card) = (Box::new(Memory([0; 1 << 14])), Box::new(Memory([0; 1 << 14])));
        for (i, b) in own.0[..512].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3).wrapping_add(1);
        }
        // SAFETY: aligned own/card buffers alive for the test.
        let c = unsafe { Cached::new(own.0.as_ptr() as usize, card.0.as_ptr() as usize, own.0.len()) };
        let before_def = WC_DEFERRED.load(Relaxed);
        let before_fl = WC_FLUSHED.load(Relaxed);
        enter_deferred_wc();
        enter_deferred_wc();
        // Nested scope defers all small writes without flushing early.
        unsafe {
            assert!(c.written_back(own.0.as_ptr() as usize, 80));
            assert!(c.written_back(own.0.as_ptr() as usize + 128, 92));
        }
        assert_eq!(WC_FLUSHED.load(Relaxed), before_fl);
        exit_deferred_wc();
        assert_eq!(WC_FLUSHED.load(Relaxed), before_fl);
        exit_deferred_wc();
        assert_eq!(WC_DEFERRED.load(Relaxed), before_def + 2);
        assert_eq!(WC_FLUSHED.load(Relaxed), before_fl + 1);
        assert_eq!(&card.0[..80], &own.0[..80]);
        assert_eq!(&card.0[128..220], &own.0[128..220]);
    }

    #[test]
    fn lasting_diff_skips_unchanged_handles_aba_and_retries_concurrent_writes() {
        const TOTAL: usize = 24 * BLOCK; // 1.5 MiB -> exercises parallel pool
        let own = vec![0u64; TOTAL / 8 + 16];
        let mut card = vec![0u64; TOTAL / 8 + 16];
        let base_own = (own.as_ptr() as usize).next_multiple_of(LINE);
        let base_card = (card.as_mut_ptr() as usize).next_multiple_of(LINE);
        // SAFETY: aligned slices within `own`/`card` for the test lifetime.
        let own_bytes = unsafe { std::slice::from_raw_parts_mut(base_own as *mut u8, TOTAL) };
        let card_bytes = unsafe { std::slice::from_raw_parts(base_card as *const u8, TOTAL) };
        for (i, b) in own_bytes.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(29) ^ (i >> 7)) & 0xFF) as u8;
        }
        // SAFETY: aligned zeroed-compatible backing buffers.
        let c = unsafe { Cached::new(base_own, base_card, TOTAL) };
        let heaps = [
            (base_own + 64, 3 * BLOCK - 128),
            (base_own + 4 * BLOCK, 2 * BLOCK + 500),
            (base_own + 7 * BLOCK, 2 * BLOCK),
        ];
        // Intentionally unaligned start & non-64-multiple length to test head/tail handling too.
        let lasting_off = 10 * BLOCK + 13;
        let lasting_len = 13 * BLOCK + 333;
        let lasting = (base_own + lasting_off, lasting_len);

        // 1. Prime frame: copies all heaps + all of LASTING.
        unsafe { c.written_back_frame_batch(&heaps, lasting) };
        for &(at, len) in heaps.iter().chain(std::iter::once(&lasting)) {
            let off = at - base_own;
            assert_eq!(&card_bytes[off..off + len], &own_bytes[off..off + len], "prime mismatch off={off:#x}");
        }
        let sent_prime = c.lasting_sent.swap(0, Relaxed);
        let spared_prime = c.lasting_spared.swap(0, Relaxed);
        assert_eq!(sent_prime as usize, lasting_len);
        assert_eq!(spared_prime, 0);

        // 2. Unchanged frame: 0 bytes of LASTING sent, 100% spared!
        unsafe { c.written_back_frame_batch(&heaps, lasting) };
        let sent_clean = c.lasting_sent.swap(0, Relaxed);
        let spared_clean = c.lasting_spared.swap(0, Relaxed);
        assert_eq!(sent_clean, 0, "clean LASTING should send 0 bytes");
        assert_eq!(spared_clean as usize, lasting_len);

        // 3. Modify head byte, one interior 64B line, and tail byte: only those spans are sent.
        own_bytes[lasting_off] ^= 0xFF;
        own_bytes[lasting_off + 4 * BLOCK + 512] ^= 0x55;
        own_bytes[lasting_off + lasting_len - 1] ^= 0xAA;
        unsafe { c.written_back_frame_batch(&heaps, lasting) };
        assert_eq!(&card_bytes[lasting_off..lasting_off + lasting_len], &own_bytes[lasting_off..lasting_off + lasting_len]);
        let sent_delta = c.lasting_sent.swap(0, Relaxed) as usize;
        let spared_delta = c.lasting_spared.swap(0, Relaxed) as usize;
        assert_eq!(sent_delta + spared_delta, lasting_len);
        assert!(sent_delta <= 256, "expected tiny delta, got {sent_delta}");

        // 4. ABA test: write B + written_back (updates card to B, marks Activity), then revert own to A
        //    WITHOUT calling written_back. Next frame_batch MUST see Activity dirty_mask and restore card to A!
        let aba_off = lasting_off + 2 * BLOCK + 1024;
        let orig_a = own_bytes[aba_off];
        own_bytes[aba_off] = orig_a ^ 0x77;
        assert!(unsafe { c.written_back(base_own + aba_off, 16) });
        assert_eq!(card_bytes[aba_off], orig_a ^ 0x77, "written_back updated card to B");
        own_bytes[aba_off] = orig_a; // Revert to A without calling written_back!
        unsafe { c.written_back_frame_batch(&heaps, lasting) };
        assert_eq!(card_bytes[aba_off], orig_a, "ABA bug: card must be restored to A");
        assert_eq!(&card_bytes[lasting_off..lasting_off + lasting_len], &own_bytes[lasting_off..lasting_off + lasting_len]);

        // 5. Concurrent written_back storm during parallel frame_batch: final state must match own exactly.
        // Drop `&mut [u8]` before spawning a concurrent writer thread on `base_own + storm_off`.
        let _ = own_bytes;
        let stop = AtomicBool::new(false);
        let storm_off = (lasting_off + 6 * BLOCK + 128).next_multiple_of(4);
        std::thread::scope(|s| {
            let c_ref = &c;
            let writer = s.spawn(|| {
                let mut v = 1u32;
                while !stop.load(Relaxed) {
                    // SAFETY: single writer owns `storm_off..storm_off+4`.
                    unsafe {
                        ((base_own + storm_off) as *mut u32).write_volatile(v);
                        c_ref.written_back(base_own + storm_off, 4);
                    }
                    v = v.wrapping_add(1);
                }
            });
            for _ in 0..16 {
                // SAFETY: valid test buffers.
                unsafe { c_ref.written_back_frame_batch(&heaps, lasting) };
            }
            stop.store(true, Relaxed);
            writer.join().unwrap();
        });
        // One quiet settle batch after writer exits must leave card == own bit-for-bit.
        unsafe { c.written_back_frame_batch(&heaps, lasting) };
        let own_after = unsafe { std::slice::from_raw_parts(base_own as *const u8, TOTAL) };
        assert_eq!(&card_bytes[lasting_off..lasting_off + lasting_len], &own_after[lasting_off..lasting_off + lasting_len]);
        let line = c.line();
        assert!(line.contains("lasting diff:"), "{line}");
    }
}

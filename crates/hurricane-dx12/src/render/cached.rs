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
    *ON.get_or_init(|| std::env::var("LARP_RENDER_DIAG").ok().is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")))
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
        let mut old = self.0.load(Acquire);
        while old as u32 != 0 {
            let new = (old & !(RESET - 1)).wrapping_add(RESET);
            match self.0.compare_exchange(old, new, SeqCst, Acquire) {
                Ok(_) => return new,
                Err(now) => old = now,
            }
        }
        old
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
        Cached { own, card, len, sent, large: none(), ns: none(), pieces, again: none(), saved: none(), watch: checked().then(|| Watch::new(len)) }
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
        // SAFETY: inside; `whole` fences every block with `_mm_mfence`, making an inner `_mm_sfence` redundant.
        self.whole(at, bytes, |off, n| unsafe { self.copy_no_fence(off, n) });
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
                    unsafe { self.written_back_whole(self.own + start, end - start) };
                }
                return;
            }
        }
        if pool.busy.compare_exchange(false, true, Acquire, Relaxed).is_err() {
            for &(start, end) in valid.iter() {
                unsafe { self.written_back_whole(self.own + start, end - start) };
            }
            return;
        }
        // Build block-aligned work chunks (4 blocks = 256 KiB each, dynamically widened if > MAX_COPY_ITEMS).
        let total_blocks: usize = valid.iter().map(|&(s, e)| (e - 1) / BLOCK - s / BLOCK + 1).sum();
        let blocks_per_chunk = (total_blocks.div_ceil(MAX_COPY_ITEMS)).max(4);
        let mut item_count = 0usize;
        // SAFETY: we exclusively hold `pool.busy == true` and `pool.generation` is even (idle).
        let items = unsafe { &mut *pool.items.get() };
        for &(start, end) in valid.iter() {
            let mut cur = start;
            while cur < end {
                let first_block = cur / BLOCK;
                let next_boundary = (first_block + blocks_per_chunk) * BLOCK;
                let chunk_end = next_boundary.min(end);
                items[item_count] = (cur, chunk_end);
                item_count += 1;
                cur = chunk_end;
            }
        }
        let began = Instant::now();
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

    fn drain_parallel_items(&self, pool: &FrameCopyPool) {
        let count = pool.item_count.load(Relaxed);
        // SAFETY: `items[..count]` is immutable while `generation` is odd and `active` or caller owns the batch.
        let items = unsafe { &*pool.items.get() };
        loop {
            let idx = pool.next_item.fetch_add(1, Relaxed);
            if idx >= count {
                break;
            }
            let (start, end) = items[idx];
            self.whole_range(start, end, |off, n| unsafe { self.copy_no_fence(off, n) });
            pool.done_items.fetch_add(1, Release);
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
        let [large, ns, again, saved] = [&self.large, &self.ns, &self.again, &self.saved].map(|c| c.swap(0, Relaxed));
        format!(
            "{} stretches the engine was done with since the last line ({} MiB) copied there, the large ones ({} MiB) in {:.1} ms, {again} blocks of them \
             again because somebody was at work there ({saved} bytes avoided on retries)",
            sent / ONE,
            (sent % ONE) >> 20,
            large >> 20,
            ns as f64 / 1e6
        )
    }
}

/// Maximum number of parallel work items per frame-data batch (512 * 256 KiB = 128 MiB before widening).
const MAX_COPY_ITEMS: usize = 512;

/// Persistent futex-parked helper pool for parallel WC streaming of `the frames' data`
/// (`Turns::next` / `0x2678250`), scaling single-core WC writes to full PCIe/memory bandwidth.
struct FrameCopyPool {
    helpers: usize,
    busy: AtomicBool,
    /// Even = idle, odd = active batch. Synchronized with `active` via Dekker `SeqCst` protocol.
    generation: AtomicU32,
    active: AtomicU32,
    cached: AtomicUsize,
    item_count: AtomicUsize,
    next_item: AtomicUsize,
    done_items: AtomicUsize,
    items: UnsafeCell<[(usize, usize); MAX_COPY_ITEMS]>,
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
            item_count: AtomicUsize::new(0),
            next_item: AtomicUsize::new(0),
            done_items: AtomicUsize::new(0),
            items: UnsafeCell::new([(0, 0); MAX_COPY_ITEMS]),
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
}

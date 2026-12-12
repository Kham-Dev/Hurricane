//! List calls that only write down their arguments (`LARP_DEFER_LISTS=1`);
//! what they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title's render workers spend most of their time inside our
//! translation of its list calls. An xperf at a heavy spot (12/07,
//! larp-r4-720p): six recording threads about 55% busy each, 72% of their
//! time inside larp and the driver below it, 28% in the title's own code;
//! the title's submitting thread hands them a phase of work and waits for
//! all of them (66% of its time), so the frame is that loop, while the rest
//! of a 36-thread processor sits idle. On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a
//! list of ours ([`Recording::back`]) the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), many
//! lists at a time. A submission waits until its lists are translated
//! (`crate::queue` takes the lists of ours in their place).
//!
//! The design is ReVictory's thin lists (`victory_gpu::list::thin`), made
//! for larp's lists without its line of submissions: the title's submitting
//! thread waits at its submission, and translates the list itself if no
//! thread of ours has begun it.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the console's card looks at when the list runs (descriptor heaps,
//! tables, constants, upload memory, indirect arguments) must stay as it is
//! until the list has run. What D3D12 reads at the call is copied at the
//! call: the arrays and structures passed, and the render target, depth and
//! clear views, whose slots may be written again right after. What the
//! title's thread told us just before the call (a table it filled,
//! `crate::tablefill::noted`; a root view's size, `crate::rootsize`) is
//! taken at the call. A rewrite of a global block's table, once a frame,
//! first waits until what was handed over before it is translated
//! ([`drain`]): the rewrite puts a null entry there for a moment.
//!
//! A method not written down here still works: its function reaches the
//! list through `with_state` / `host_list`, which wait until the stream so
//! far is translated and give it the list of ours ([`for_external`]).
//!
//! `LARP_DEFER_LISTS=auto`: lists are written down, and whether threads of
//! ours or the title's own translate them is tried and chosen while the
//! title runs ([`adapt`]).
//!
//! Translating threads: the logical processors less two, at most 8 (the
//! best of 4, 8, 16 and 32 at a heavy spot; more contend inside
//! translation).

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads (384:
/// the best of 128, 384, 1024 and 4096 at a heavy spot).
const CHUNK: usize = 384;

/// Default maximum word length of a closed direct command list held for
/// coalescing at `ExecuteCommandLists` time (overridable via
/// `LARP_COALESCE_LIST_MAX`). Lists above 192 words (`193..383` words) hand off
/// immediately at `Close()` so `larp-list` workers translate heavy draw batches
/// concurrently during title recording, while small and upload-bearing lists
/// (`<= 192` words) coalesce into shared `HostList`s to cut inter-list GPU bubbles.
const COALESCE_LIST_MAX_DEFAULT: usize = 192;

/// Default maximum words packed into a single coalesced `Recording` for
/// consecutive small direct command lists (overridable via
/// `LARP_COALESCE_GROUP_WORDS`).
const COALESCE_GROUP_WORDS_DEFAULT: usize = 1536;
/// Maximum consecutive small direct lists packed into one coalesced `Recording`.
const COALESCE_GROUP_MAX_LISTS: usize = 48;

fn chunk() -> usize {
    CHUNK
}

#[inline]
fn coalesce_list_max() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LARP_COALESCE_LIST_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(COALESCE_LIST_MAX_DEFAULT, |n| n.min(CHUNK))
    })
}

#[inline]
fn coalesce_group_words() -> usize {
    static WORDS: OnceLock<usize> = OnceLock::new();
    *WORDS.get_or_init(|| {
        std::env::var("LARP_COALESCE_GROUP_WORDS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(COALESCE_GROUP_WORDS_DEFAULT, |n| n.clamp(256, 4096))
    })
}

/// Whether `LARP_COALESCE_LISTS` allows coalescing consecutive tiny single-chunk
/// direct command lists at `ExecuteCommandLists` time (default ON; `0`/`off`/`false`/`no` opts out).
fn coalesce_switch(value: Option<&str>) -> bool {
    !matches!(
        value.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

#[inline]
fn coalesce_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_COALESCE_LISTS").ok();
        let on = coalesce_switch(raw.as_deref());
        let list_max = coalesce_list_max();
        let group_words = coalesce_group_words();
        tracing::info!(
            enabled = on,
            chunk = CHUNK,
            list_max_words = list_max,
            max_group_words = group_words,
            max_group_lists = COALESCE_GROUP_MAX_LISTS,
            upload_coalesce = true,
            "deferred lists (v53): latency-aware coalescing with upload-list merging (LARP_COALESCE_LISTS)"
        );
        on
    })
}

/// Coalescing telemetry since last `submit_stats` window:
/// `[0] = in_lists`, `[1] = out_recordings`, `[2] = merged_lists`, `[3] = dropped_empty`,
/// `[4] = uncoalesced_big (handed off >= FIRST_CHUNK)`, `[5] = uncoalesced_no_coalesce`,
/// `[6] = uncoalesced_other (non-direct / resubmitted / dup / external)`, `[7] = group_cap_splits`.
static COALESCE_STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub(crate) fn coalesce_stats() -> [u64; 8] {
    std::array::from_fn(|i| COALESCE_STATS[i].swap(0, Relaxed))
}

/// Translating threads with a lock of their own of each table ([`LOCKS`]);
/// more share the last.
const MOST_THREADS: usize = 32;

/// Fast-path state of [`on`] (`0` = uninitialized, `1` = off, `2` = on) so the
/// 55M+ per-draw `thin::on()` checks avoid `OnceLock::get_or_init` overhead.
static ON_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cold]
#[inline(never)]
fn on_init() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let v = *ON.get_or_init(|| {
        let asked = std::env::var("LARP_DEFER_LISTS").ok().map(|v| v.trim().to_ascii_lowercase());
        let auto = asked.as_deref() == Some("auto");
        if !(auto || asked.as_deref() == Some("1")) {
            return false;
        }
        // Asked for but no host device yet: said, so a tester does not take a run without it
        // for one with it (jfm1894 on #3863; every caller today comes after the device).
        if crate::host::host().is_none() {
            tracing::warn!(asked = asked.as_deref(), "LARP_DEFER_LISTS asked for before the host device was made: off for this run");
            return false;
        }
        let _ = AUTO.set(auto);
        start();
        true
    });
    ON_STATE.store(if v { 2 } else { 1 }, Release);
    v
}

/// Whether list calls are only written down (`LARP_DEFER_LISTS=1`, with a
/// host device).
#[inline(always)]
pub(crate) fn on() -> bool {
    match ON_STATE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => on_init(),
    }
}

mod adapt;

/// `LARP_DEFER_LISTS=auto` ([`adapt`]).
static AUTO: OnceLock<bool> = OnceLock::new();
/// Whether threads of ours translate what is handed over now (always with
/// `LARP_DEFER_LISTS=1`; as [`adapt`] decides with `auto`).
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

/// A frame the title presented (`crate::host`'s meter): with
/// `LARP_DEFER_LISTS=auto`, tells [`adapt`], which may switch who translates.
pub(crate) fn frame(now: std::time::Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!("deferred lists (auto): trying threads of ours and the title's own in turn");
        adapt::Adapt::new(now)
    });
    let verdict = adapt.frame(now, crate::draw::drawn());
    DEFERRING.store(adapt.defer(), Relaxed);
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer { "threads of ours" } else { "the title's threads" },
            adapt::HOLD.as_secs(),
        );
    }
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a title list keeps: the recording being written and its words not
/// handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    kind: u32,
    /// Number of `begin()` resets seen on this title list; one-time setup lists
    /// recorded once at boot and re-submitted forever have `resets <= 2`, while
    /// pooled per-frame lists have `resets > 2`.
    resets: u32,
    active: bool,
    closed: bool,
    submitted: bool,
    /// True when a small single-chunk direct list closed without handing off yet
    /// so `enqueue_submitted` / `submitted` can coalesce consecutive small lists
    /// into one shared `HostList` (`COALESCE_RESET`).
    held_for_coalesce: bool,
    /// Set on ops whose semantics require standalone list boundaries
    /// (value `write32/64`, `wait_value/64`, setup `sync_wait`).
    no_coalesce: bool,
    /// True when this recording exceeded `FIRST_CHUNK_COALESCE` mid-recording
    /// and handed off a chunk to `larp-list` workers before `close()`.
    big_handed: bool,
    /// Blocks [`allocate_upload`] handed out while nothing was recorded (the
    /// list closed): kept until the next reset, as without the deferral.
    unrecorded: Vec<Vec<u8>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run
    /// any further (its calls are passed over).
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        free_untranslated_uploads(&self.words);
        self.words.clear();
        self.active = false;
        self.held_for_coalesce = false;
        self.no_coalesce = false;
        self.big_handed = false;
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        if self.words.capacity() == 0 {
            self.words = take_words();
        }
        self.kind = kind;
        self.resets = self.resets.saturating_add(1);
        self.active = true;
        self.unrecorded.clear();
        self.closed = false;
        self.submitted = false;
        self.held_for_coalesce = false;
        self.no_coalesce = false;
        self.big_handed = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn handoff_limit(&self) -> usize {
        chunk()
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || !self.active {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= self.handoff_limit() {
            self.big_handed = true;
            self.hand_over();
        }
    }

    #[inline]
    fn put_no_coalesce(&mut self, op: u64, args: &[u64]) {
        self.no_coalesce = true;
        self.put(op, args);
    }

    #[inline]
    fn put_sync_wait(&mut self, op: u64, args: &[u64]) {
        if self.resets <= 2 {
            self.no_coalesce = true;
        } else {
            static POOLED_SYNC_HB: AtomicBool = AtomicBool::new(false);
            if !POOLED_SYNC_HB.load(Relaxed) && !POOLED_SYNC_HB.swap(true, Relaxed) {
                tracing::info!("deferred lists: pooled per-frame sync_wait coalescing active (resets > 2)");
            }
        }
        self.put(op, args);
    }

    #[inline]
    fn put_write32(&mut self, op: u64, args: &[u64], address: u64) {
        // `list::write32` only splits a host list (`end_at_write`) when another
        // queue has waited on `address` (`super::waited`). Watchdog/breadcrumb
        // markers that no queue waits on only call `defer_write` and coalesce safely.
        if address != 0 && super::waited(address, 4) {
            self.no_coalesce = true;
        } else {
            static WRITE32_COAL_HB: AtomicBool = AtomicBool::new(false);
            if !WRITE32_COAL_HB.load(Relaxed) && !WRITE32_COAL_HB.swap(true, Relaxed) {
                tracing::info!("deferred lists (v56): non-waited write32 marker coalescing active (Bloom-gated)");
            }
        }
        self.put(op, args);
    }

    #[inline]
    fn put_write64(&mut self, op: u64, args: &[u64], address: u64, flags: u32) {
        // `list::write64` only splits a host list (`end_at_write`) for value
        // writes whose address another queue has waited on (`super::waited`);
        // timestamps and non-waited markers only call `defer_write` and coalesce safely.
        const GPU_TIMESTAMP: u32 = 1;
        const SYSTEM_TIMESTAMP: u32 = 2;
        if flags != GPU_TIMESTAMP && flags != SYSTEM_TIMESTAMP {
            if address != 0 && super::waited(address, 8) {
                self.no_coalesce = true;
            }
        } else {
            static TS_WRITE64_HB: AtomicBool = AtomicBool::new(false);
            if !TS_WRITE64_HB.load(Relaxed) && !TS_WRITE64_HB.swap(true, Relaxed) {
                tracing::info!("deferred lists: timestamp write64 coalescing active");
            }
        }
        self.put(op, args);
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || !self.active {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            if blob.is_empty() {
                continue;
            }
            let words = blob.len().div_ceil(8);
            let from = self.words.len();
            self.words.reserve(words);
            // SAFETY: `reserve(words)` guarantees spare capacity for `words` u64s;
            // we zero the trailing partial word (if any) and copy `blob.len()` bytes
            // so every byte in `from..from + words` is initialized before `set_len`.
            unsafe {
                let dst = self.words.as_mut_ptr().add(from);
                if !blob.len().is_multiple_of(8) {
                    dst.add(words - 1).write(0);
                }
                std::ptr::copy_nonoverlapping(blob.as_ptr(), dst.cast::<u8>(), blob.len());
                self.words.set_len(from + words);
            }
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= self.handoff_limit() {
            self.big_handed = true;
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        self.hand_over_inner(false);
    }

    fn hand_over_inner(&mut self, closing: bool) {
        if !self.active || self.words.is_empty() {
            return;
        }
        let recording = self.recording.get_or_insert_with(|| Arc::new(Recording::new(self.kind)));
        let words = if closing {
            std::mem::take(&mut self.words)
        } else {
            let fresh = take_words();
            std::mem::replace(&mut self.words, fresh)
        };
        recording.handed.fetch_add(1, Release);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if !schedule {
            // A thread (of ours, or the title's) is on it and takes this
            // chunk too, in order.
            return;
        }
        // Not deferring: translated here, at once, as without the deferral
        // ([`adapt`]). Not while this thread rewrites a global table: the
        // translation would wait for the rewrite it is inside.
        if !deferring() && !REWRITING.get() {
            recording.clone().run_guarded();
            return;
        }
        {
            let mut ready = held(&READY);
            recording.queued.store(true, Release);
            ready.push_back(recording.clone());
        }
        WORK.notify_one();
    }

    /// Flushes a held-for-coalesce stream into its own standalone `Recording`.
    fn flush_held(&mut self) {
        if !self.held_for_coalesce {
            return;
        }
        self.held_for_coalesce = false;
        self.words.push(CLOSE);
        self.hand_over_inner(true);
    }

    fn close(&mut self) {
        if self.closed || !self.active {
            return;
        }
        let can_coalesce = coalesce_enabled()
            && self.kind == 0
            && !self.no_coalesce
            && self.recording.is_none()
            && self.words.len() <= coalesce_list_max()
            && !crate::pix::capturing()
            && !crate::pix::forward_enabled();
        if can_coalesce {
            self.closed = true;
            self.held_for_coalesce = true;
            return;
        }
        if self.kind == 0 && !self.no_coalesce && self.recording.is_none() && self.words.len() > coalesce_list_max() {
            self.big_handed = true;
            static EARLY_HB: AtomicBool = AtomicBool::new(false);
            if !EARLY_HB.load(Relaxed) && !EARLY_HB.swap(true, Relaxed) {
                tracing::info!(
                    list_max = coalesce_list_max(),
                    words = self.words.len(),
                    "deferred lists: medium direct list handed off immediately at Close() for parallel translation"
                );
            }
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over_inner(true);
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

/// The most bytes of streams [`WORDS`] keeps: a stream is usually made with
/// `chunk() + 256` words (5 KiB), so 1,024 of them are 5 MiB. Without a
/// ceiling in bytes, 1,024 streams grown to `16 * CHUNK` words would be kept
/// for good (48 MiB).
const POOL_BYTES: usize = 8 << 20;

/// Streams kept to use again, at most 1,024 and [`POOL_BYTES`].
struct Pool {
    streams: Vec<Vec<u64>>,
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    /// Keeps `s` if it fits; else it is freed.
    fn keep(&mut self, mut s: Vec<u64>) {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024 && s.capacity() <= 16 * CHUNK && self.bytes + bytes <= POOL_BYTES {
            s.clear();
            self.bytes += bytes;
            self.streams.push(s);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    if streams.is_empty() {
        return;
    }
    let mut words = held(&WORDS);
    for s in streams {
        words.keep(s);
    }
}

/// Pops a chunk stream from a small per-thread cache, batch-refilling up to 8
/// streams per `WORDS` lock to cut global allocator mutex contention on the
/// title's recording threads by ~8x.
fn take_words() -> Vec<u64> {
    thread_local! {
        static LOCAL_WORDS: std::cell::RefCell<Vec<Vec<u64>>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    LOCAL_WORDS.with(|cell| {
        let mut local = cell.borrow_mut();
        if let Some(s) = local.pop() {
            return s;
        }
        {
            let mut pool = held(&WORDS);
            for _ in 0..8 {
                let Some(s) = pool.take() else { break };
                local.push(s);
            }
        }
        local.pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256))
    })
}

/// OS priority inheritance for `larp-list` workers running below `HIGHEST`
/// (e.g., `LARP_WORKER_PRIORITY=list_normal`): keeps background translation at
/// `NORMAL` so title simulation/culling threads are never starved, then boosts
/// only the worker(s) translating an urgent `ExecuteCommandLists` batch to
/// `HIGHEST` until that recording finishes.
mod worker_prio {
    use std::sync::atomic::AtomicBool;

    static ARMED_LOGGED: AtomicBool = AtomicBool::new(false);
    static BOOST_LOGGED: AtomicBool = AtomicBool::new(false);

    #[cfg(windows)]
    mod imp {
        use super::{ARMED_LOGGED, BOOST_LOGGED};
        use std::cell::Cell;
        use std::sync::atomic::Ordering::Relaxed;
        use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, GetThreadPriority, SetThreadPriority,
            THREAD_PRIORITY_HIGHEST, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
        };

        thread_local! {
            static WORKER_INFO: Cell<(usize, i32)> = const { Cell::new((0, 0)) };
        }

        pub fn register_current_worker() {
            // SAFETY: pseudo-handle of the calling worker thread.
            let base = unsafe { GetThreadPriority(GetCurrentThread()) };
            if base == i32::MAX || base >= THREAD_PRIORITY_HIGHEST {
                WORKER_INFO.with(|c| c.set((0, 0)));
                return;
            }
            let mut handle: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicates this worker's pseudo-handle into a real handle
            // valid for process lifetime (workers never exit).
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    GetCurrentThread(),
                    GetCurrentProcess(),
                    &mut handle,
                    THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    0,
                )
            } != 0;
            if ok && !handle.is_null() {
                WORKER_INFO.with(|c| c.set((handle as usize, base)));
                if !ARMED_LOGGED.load(Relaxed) && !ARMED_LOGGED.swap(true, Relaxed) {
                    tracing::info!(
                        base_priority = base,
                        boost_priority = THREAD_PRIORITY_HIGHEST,
                        "deferred lists: priority inheritance armed for larp-list workers"
                    );
                }
            }
        }

        #[inline]
        pub fn current_worker() -> (usize, i32) {
            WORKER_INFO.with(Cell::get)
        }

        #[inline]
        pub fn boost_handle(handle: usize) -> bool {
            if handle == 0 {
                return false;
            }
            // SAFETY: duplicated worker thread handle with THREAD_SET_LIMITED_INFORMATION.
            let ok = unsafe { SetThreadPriority(handle as HANDLE, THREAD_PRIORITY_HIGHEST) != 0 };
            if ok && !BOOST_LOGGED.load(Relaxed) && !BOOST_LOGGED.swap(true, Relaxed) {
                tracing::info!(
                    boost_priority = THREAD_PRIORITY_HIGHEST,
                    "deferred lists: priority inheritance fired (boosted urgent larp-list worker to HIGHEST)"
                );
            }
            ok
        }

        #[inline]
        pub fn restore_handle(handle: usize, base: i32) {
            if handle == 0 {
                return;
            }
            // SAFETY: duplicated worker thread handle with THREAD_SET_LIMITED_INFORMATION.
            unsafe {
                let _ = SetThreadPriority(handle as HANDLE, base);
            }
        }
    }

    #[cfg(not(windows))]
    mod imp {
        pub fn register_current_worker() {}
        #[inline]
        pub fn current_worker() -> (usize, i32) {
            (0, 0)
        }
        #[inline]
        pub fn boost_handle(_handle: usize) -> bool {
            false
        }
        #[inline]
        pub fn restore_handle(_handle: usize, _base: i32) {}
    }

    pub(super) use imp::{boost_handle, current_worker, register_current_worker, restore_handle};
}

/// Moves any queued `urgent` recordings to the front of `ready` in their exact
/// submission order, ahead of non-urgent future-frame recordings.
fn promote_urgent_in(ready: &mut VecDeque<Arc<Recording>>, urgent: &[Arc<Recording>]) -> usize {
    let mut moved = 0;
    for target in urgent.iter().rev() {
        if let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, target))
            && pos > 0
            && let Some(item) = ready.remove(pos)
        {
            ready.push_front(item);
            moved += 1;
        }
    }
    moved
}

/// Recordings with words to translate, waiting for a thread.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();

fn pop_ready_other_in(ready: &mut VecDeque<Arc<Recording>>, skip: &Arc<Recording>) -> Option<Arc<Recording>> {
    let idx = ready.iter().position(|r| !Arc::ptr_eq(r, skip) && !r.done())?;
    let other = ready.remove(idx)?;
    other.queued.store(false, Release);
    Some(other)
}


/// Lists of ours no recording uses.
/// Separate back-list pools for `DIRECT` (`0`) and `COMPUTE` (`1`) host lists so
/// a `D3D12_COMMAND_LIST_TYPE_DIRECT` back-list is never reused for a compute recording.
static BACKS: [Mutex<Vec<usize>>; 2] = [Mutex::new(Vec::new()), Mutex::new(Vec::new())];

#[inline]
fn backs_pool(kind: u32) -> usize {
    usize::from(super::alloc_kind_for(kind) == crate::allocators::COMPUTE)
}

/// A title list's calls, handed over in chunks, and the list of ours they
/// are made on.
pub(crate) struct Recording {
    kind: u32,
    /// True if built at `ExecuteCommandLists` from held-for-coalesce tiny lists.
    coalesced: bool,
    inner: Mutex<Inner>,
    /// Mirror of `inner.back` for lock-free reads once allocated.
    back: AtomicUsize,
    /// Translated to its end.
    done: AtomicBool,
    /// Told when chunks are translated and when it is done.
    moved: Condvar,
    abandoned: AtomicBool,
    /// Chunks handed over, and translated.
    handed: AtomicU64,
    translated: AtomicU64,
    /// True while queued in [`READY`] waiting for a worker.
    queued: AtomicBool,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// True once `ExecuteCommandLists` (`submitted`) or `wait` needs this list now.
    urgent: bool,
    /// Duplicated OS thread handle of the `larp-list` worker translating this list (0 if none/already >= HIGHEST).
    owner_handle: usize,
    /// Base OS priority of `owner_handle` to restore when translation exits.
    owner_base_prio: i32,
    /// True if `owner_handle` was boosted to HIGHEST for this recording.
    owner_boosted: bool,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Self::with_coalesced(kind, false)
    }

    fn new_coalesced(kind: u32) -> Self {
        Self::with_coalesced(kind, true)
    }

    fn with_coalesced(kind: u32, coalesced: bool) -> Self {
        Recording {
            kind,
            coalesced,
            inner: Mutex::default(),
            back: AtomicUsize::new(0),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            queued: AtomicBool::new(false),
        }
    }

    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// The list of ours it went to (null: none yet).
    fn back(&self) -> This {
        self.back.load(Acquire) as This
    }

    /// Takes it out of [`READY`] if no thread has taken it yet: the caller
    /// translates it ([`Self::run`]).
    fn claim(self: &Arc<Self>) -> bool {
        if !self.queued.load(Acquire) {
            return false;
        }
        let mut ready = held(&READY);
        match ready.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.remove(i);
                self.queued.store(false, Release);
                true
            }
            None => {
                self.queued.store(false, Release);
                false
            }
        }
    }

    /// Marks this recording urgent and immediately boosts any `larp-list` worker
    /// currently translating it to `HIGHEST` under `self.inner` (race-free with
    /// worker exit/restore).
    fn mark_urgent(&self) {
        if self.done() {
            return;
        }
        let mut inner = held(&self.inner);
        if inner.closed {
            return;
        }
        inner.urgent = true;
        if inner.owner_handle != 0 && !inner.owner_boosted && worker_prio::boost_handle(inner.owner_handle) {
            inner.owner_boosted = true;
        }
    }

    /// Waits until the chunks handed over so far are translated (and with
    /// `whole`, until it is done); translates it here if no thread of ours
    /// has taken it.
    fn wait(self: &Arc<Self>, whole: bool) {
        self.wait_with_help::<Arc<Recording>>(whole, &[], false);
    }

    /// Pops an unclaimed recording from global [`READY`] other than `self` so
    /// `larp-submit` can pre-translate upcoming submissions instead of sleeping
    /// idly during `THIN_WAIT_PRE`.
    fn pop_ready_other(self: &Arc<Self>) -> Option<Arc<Self>> {
        let mut ready = held(&READY);
        pop_ready_other_in(&mut ready, self)
    }

    /// Like [`Self::wait`], and when another worker is already translating
    /// `self`, opportunistically claims and translates unclaimed sibling
    /// recordings from the caller's own submission batch (`siblings`), and when
    /// `allow_global` is true (on `larp-submit`), steals chunk-preemptively
    /// from global [`READY`] instead of sleeping idly on the condvar.
    fn wait_with_help<S: HelpSibling>(self: &Arc<Self>, whole: bool, siblings: &[S], allow_global: bool) {
        let target = self.handed.load(Acquire);
        let is_finished = || if whole { self.done() } else { self.translated.load(Acquire) >= target };
        if is_finished() {
            return;
        }
        self.mark_urgent();
        // Steal from the tail of the caller's batch while `larp-list` workers
        // pop from the head of `READY`, minimizing contention and knocking out
        // tail stragglers in parallel.
        let mut help_cursor = siblings.len();
        loop {
            if is_finished() {
                return;
            }
            if self.claim() {
                self.run_guarded();
                continue;
            }
            if !REWRITING.get() {
                if help_cursor > 0 {
                    let mut helped = false;
                    while help_cursor > 0 {
                        help_cursor -= 1;
                        if let Some(other) = siblings[help_cursor].as_recording()
                            && !other.done()
                            && other.claim()
                        {
                            static HELP_HB: AtomicBool = AtomicBool::new(false);
                            if !HELP_HB.load(Relaxed) && !HELP_HB.swap(true, Relaxed) {
                                tracing::info!(
                                    "deferred lists: submit-thread batch work-stealing active (thin_wait critical-path assist)"
                                );
                            }
                            crate::host::submit_stats::note_thin_help();
                            other.run_guarded_until(is_finished);
                            helped = true;
                            break;
                        }
                    }
                    if helped {
                        continue;
                    }
                }
                if allow_global && let Some(other) = self.pop_ready_other() {
                    static GLOBAL_STEAL_HB: AtomicBool = AtomicBool::new(false);
                    if !GLOBAL_STEAL_HB.load(Relaxed) && !GLOBAL_STEAL_HB.swap(true, Relaxed) {
                        tracing::info!(
                            "deferred lists: chunk-preemptive global READY work-stealing active on submit thread (v55)"
                        );
                    }
                    crate::host::submit_stats::note_thin_help();
                    other.run_guarded_until(is_finished);
                    continue;
                }
            }
            let inner = held(&self.inner);
            if is_finished() {
                return;
            }
            // (Timed: a chunk handed after the check is told too, but a
            // claim of ours races the thread that takes it.)
            drop(self.moved.wait_timeout(inner, std::time::Duration::from_millis(2)));
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        self.run_guarded_until(|| false);
    }

    fn run_guarded_until<F: Fn() -> bool>(self: &Arc<Self>, stop: F) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run_until(&stop))).is_err() {
            crate::host::fail(format_args!("a thread that translates lists panicked"));
        }
    }

    /// Translates queued chunks, stopping cleanly at a chunk boundary and
    /// re-queueing remaining chunks onto [`READY`] if `stop()` becomes true
    /// (so submit-thread helpers yield back to their target within ~1 chunk).
    fn run_until<F: Fn() -> bool>(self: &Arc<Self>, stop: &F) {
        let (my_handle, my_base) = worker_prio::current_worker();
        struct OwnerCleanup<'a> {
            rec: &'a Recording,
            handle: usize,
            active: bool,
        }
        impl Drop for OwnerCleanup<'_> {
            fn drop(&mut self) {
                if !self.active || self.handle == 0 {
                    return;
                }
                let restore = {
                    let mut inner = held(&self.rec.inner);
                    if inner.owner_handle == self.handle {
                        inner.owner_handle = 0;
                        inner.urgent = false;
                        if inner.owner_boosted {
                            inner.owner_boosted = false;
                            Some(inner.owner_base_prio)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(base) = restore {
                    worker_prio::restore_handle(self.handle, base);
                }
            }
        }
        let mut cleanup = OwnerCleanup { rec: self, handle: my_handle, active: my_handle != 0 };
        let mut chunks_done = 0usize;
        loop {
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                if my_handle != 0 && inner.owner_handle == 0 {
                    inner.owner_handle = my_handle;
                    inner.owner_base_prio = my_base;
                    if inner.urgent && !inner.owner_boosted && worker_prio::boost_handle(my_handle) {
                        inner.owner_boosted = true;
                    }
                }
                if chunks_done > 0 && stop() && !inner.chunks.is_empty() {
                    let restore = if inner.owner_boosted {
                        inner.owner_boosted = false;
                        Some((inner.owner_handle, inner.owner_base_prio))
                    } else {
                        None
                    };
                    inner.owner_handle = 0;
                    // Keep `inner.scheduled = true` across the hand-back so concurrent
                    // `hand_over()` calls do not double-enqueue while we re-insert into READY.
                    drop(inner);
                    cleanup.active = false;
                    {
                        let mut ready = held(&READY);
                        self.queued.store(true, Release);
                        ready.push_front(self.clone());
                    }
                    WORK.notify_one();
                    if let Some((h, base)) = restore {
                        worker_prio::restore_handle(h, base);
                    }
                    return;
                }
                let Some(chunk) = inner.chunks.pop_front() else {
                    let restore = if inner.owner_boosted {
                        inner.owner_boosted = false;
                        Some((inner.owner_handle, inner.owner_base_prio))
                    } else {
                        None
                    };
                    inner.owner_handle = 0;
                    inner.urgent = false;
                    inner.scheduled = false;
                    drop(inner);
                    cleanup.active = false;
                    self.moved.notify_all();
                    if let Some((h, base)) = restore {
                        worker_prio::restore_handle(h, base);
                    }
                    return;
                };
                if inner.back == 0 {
                    let b = back_list(self.kind) as usize;
                    inner.back = b;
                    self.back.store(b, Release);
                }
                (chunk, inner.back as This)
            };
            // (A global table is read under [`reading`], at each draw.)
            let (_calls, closed) = translate(back, &chunk, &self.abandoned);
            chunks_done += 1;
            let mut inner = held(&self.inner);
            inner.kept.push(chunk);
            self.translated.fetch_add(1, Release);
            if closed {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                self.done.store(true, Release);
                drop(inner);
                // Wake the submitting waiter immediately before returning chunk
                // buffers to the global WORDS pool.
                self.moved.notify_all();
                give_back(kept);
            } else {
                drop(inner);
                self.moved.notify_all();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        for chunk in &inner.chunks {
            free_untranslated_uploads(chunk);
        }
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                super::close(inner.back as This);
            }
            const BACKS_MOST: usize = 256;
            // SAFETY: `inner.back` is a `List` we exclusively own here.
            let pool = backs_pool(unsafe { (*(inner.back as *const List)).kind });
            let keep = {
                let mut backs = held(&BACKS[pool]);
                (backs.len() < BACKS_MOST).then(|| backs.push(inner.back)).is_some()
            };
            if !keep {
                // SAFETY: `back_list` made it with `Box::into_raw`; nobody uses it.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
    }
}

/// A list of ours, closed (opened by its stream's first call, a reset).
fn back_list(kind: u32) -> This {
    let pool = backs_pool(kind);
    if let Some(back) = held(&BACKS[pool]).pop() {
        // SAFETY: a list of ours nobody uses, with matching host command-list type.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind)).cast_const().cast()
}

thread_local! {
    /// This thread is one of ours that translates.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn is_translator() -> bool {
    TRANSLATOR.get()
}

fn threads() -> usize {
    if let Ok(val) = std::env::var("LARP_DEFER_THREADS")
        && let Ok(n) = val.trim().parse::<usize>()
        && n > 0
    {
        return n.clamp(1, MOST_THREADS);
    }
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    // All but two, at most 8 (the best of 4, 8, 16 and 32 at a heavy spot
    // on 36 logical CPUs, round 7; more contend inside translation). Up to 12
    // logical CPUs all but two: on 6 cores / 12 threads 10 beat 8 in every
    // pair and 12 tied 10, and 4 lost the whole gain (larpcity/larp#2837).
    let most = if cpus <= 12 { 10 } else { 8 };
    cpus.saturating_sub(2).clamp(1, most)
}

fn start() {
    let n = threads();
    for i in 0..n {
        let worker = move || {
            crate::host::frame_thread();
            super::raise_worker_priority("larp-list");
            worker_prio::register_current_worker();
            TRANSLATOR.set(true);
            SHARD.set(i.min(MOST_THREADS - 1));
            loop {
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        if let Some(r) = ready.pop_front() {
                            r.queued.store(false, Release);
                            break r;
                        }
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                };
                recording.run_guarded();
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("larp-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        }
    }
    tracing::info!(
        threads = n,
        frame_bound = true,
        "deferred lists: list calls are written down and translated by frame-bound threads of ours (LARP_DEFER_LISTS=1, or auto: as tried)"
    );
}

/// The front of a title list whose calls are written down.
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Whether `this` is a title list whose calls are written down.
pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: an object whose first field is its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The list of ours to use for `this` now, for a call made outside the
/// stream (a method not written down, an upscaler's or a ray tracing
/// build's recording): what was handed over before is translated first, so
/// the call takes its place in order. `this` itself if it is not a title
/// list written down; null if it has no recording.
pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    let front = front(this);
    if front.held_for_coalesce {
        front.flush_held();
    } else {
        front.hand_over();
    }
    let Some(recording) = front.recording.clone() else {
        return std::ptr::null();
    };
    recording.wait(false);
    recording.back()
}

/// The list a submission of `this` will name in its place ([`submitted`]):
/// the list of ours of its recording so far (no wait), else `this`.
pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

trait HelpSibling {
    fn as_recording(&self) -> Option<&Arc<Recording>>;
}

enum SubmittedEntry {
    Pass(This),
    Rec(Arc<Recording>),
}

impl HelpSibling for SubmittedEntry {
    #[inline]
    fn as_recording(&self) -> Option<&Arc<Recording>> {
        match self {
            Self::Rec(rec) => Some(rec),
            Self::Pass(_) => None,
        }
    }
}

impl HelpSibling for Arc<Recording> {
    #[inline]
    fn as_recording(&self) -> Option<&Arc<Recording>> {
        Some(self)
    }
}

/// Whether a held-for-coalesce stream contains only `[RESET, pipeline]` with
/// zero recorded commands.
#[inline]
fn is_strictly_empty_stream(words: &[u64]) -> bool {
    words.len() == 2 && words[0] == (RESET | (1u64 << 16))
}

/// Appends one held-for-coalesce direct stream into `group_words` (which must
/// already start with a `RESET` stream), rewriting its leading `RESET` into
/// `COALESCE_RESET` so `translate` resets console-visible `draw::State` on the
/// SAME open `HostList`.
fn append_coalesced_stream(group_words: &mut Vec<u64>, next_words: &[u64]) {
    debug_assert!(next_words.len() >= 2 && next_words[0] == (RESET | (1u64 << 16)));
    group_words.reserve(next_words.len());
    group_words.push(COALESCE_RESET | (1u64 << 16));
    group_words.push(next_words[1]);
    if next_words.len() > 2 {
        group_words.extend_from_slice(&next_words[2..]);
    }
}

/// Finalizes a coalesced word stream into a single urgent direct `Recording`,
/// either translating it inline (when deferral is off) or staging it in
/// `pending_ready` for a single urgent-front `READY` enqueue.
fn finish_coalesced_group(mut words: Vec<u64>, pending_ready: &mut Vec<Arc<Recording>>) -> Arc<Recording> {
    words.push(CLOSE);
    let rec = Arc::new(Recording::new_coalesced(0));
    rec.handed.store(1, Release);
    {
        let mut inner = held(&rec.inner);
        inner.chunks.push_back(words);
        inner.scheduled = true;
        inner.urgent = true;
    }
    if !deferring() && !REWRITING.get() {
        rec.clone().run_guarded();
    } else {
        rec.queued.store(true, Release);
        pending_ready.push(rec.clone());
    }
    rec
}

/// Flushes any duplicate front list pointers appearing more than once in `lists`
/// so duplicate submissions inside one `ExecuteCommandLists` call retain exact
/// per-list pointer identity for `list::detach` deduplication.
fn flush_duplicate_fronts(lists: &[This]) {
    if lists.len() <= 1 {
        return;
    }
    for i in 0..lists.len() {
        let l = lists[i];
        if !is_front(l) {
            continue;
        }
        if lists[i + 1..].contains(&l) {
            front(l).flush_held();
        }
    }
}

/// Dispatches newly coalesced urgent recordings (`pending_ready`) and promotes
/// any unfinished pre-existing recordings in `recordings` to the front of
/// `READY` in submission order under a single `READY` lock acquisition.
fn dispatch_urgent_batch(recordings: &[Arc<Recording>], pending_ready: Vec<Arc<Recording>>) {
    static PROMOTE_LOGGED: AtomicBool = AtomicBool::new(false);
    // Boost workers already translating pre-existing recordings (newly created
    // coalesced recordings already have `inner.urgent = true`).
    let mut promote_existing: Vec<Arc<Recording>> = Vec::new();
    for recording in recordings {
        if recording.done() {
            continue;
        }
        let is_new = pending_ready.iter().any(|p| Arc::ptr_eq(p, recording));
        if !is_new {
            recording.mark_urgent();
            if recording.queued.load(Acquire) {
                promote_existing.push(recording.clone());
            }
        }
    }
    if pending_ready.is_empty() && promote_existing.is_empty() {
        return;
    }
    let wake_count = pending_ready.len() + promote_existing.len();
    let moved = {
        let mut ready = held(&READY);
        // Push newly coalesced recordings straight to the front in reverse
        // order so they lead READY in exact submission order, then pull any
        // pre-existing queued batch recordings ahead in submission order.
        for rec in pending_ready.into_iter().rev() {
            ready.push_front(rec);
        }
        if !promote_existing.is_empty() {
            promote_urgent_in(&mut ready, &promote_existing)
        } else {
            0
        }
    };
    if wake_count > 1 {
        WORK.notify_all();
    } else {
        WORK.notify_one();
    }
    if moved > 0 && !PROMOTE_LOGGED.load(Relaxed) && !PROMOTE_LOGGED.swap(true, Relaxed) {
        tracing::info!("deferred lists: urgent-front READY queue promotion fired");
    }
}

fn record_coalesce_stats(
    in_lists: u64,
    out_recs: u64,
    merged: u64,
    dropped_empty: u64,
    big: u64,
    nc: u64,
    other: u64,
    splits: u64,
) {
    let vals = [in_lists, out_recs, merged, dropped_empty, big, nc, other, splits];
    for (slot, val) in COALESCE_STATS.iter().zip(vals) {
        if val > 0 {
            slot.fetch_add(val, Relaxed);
        }
    }
    if merged > 0 {
        static MERGED_HB: AtomicBool = AtomicBool::new(false);
        if !MERGED_HB.load(Relaxed) && !MERGED_HB.swap(true, Relaxed) {
            tracing::info!("deferred lists: small direct command-list coalescing fired (merged consecutive lists into shared HostList)");
        }
    }
}

/// Pass 1 + Pass 1.5 for an async `ExecuteCommandLists` submission: closes and
/// detaches `Arc<Recording>` handles for every front list in `lists` (coalescing
/// consecutive held single-chunk direct lists into shared `Recording`s), boosts
/// and promotes unfinished recordings to the front of `READY`, and returns
/// immediately without waiting for translation. Returns `None` if `lists` is
/// empty or contains any non-front list (caller falls back to synchronous path).
pub(crate) fn enqueue_submitted(lists: &[This]) -> Option<Vec<Arc<Recording>>> {
    if lists.is_empty() || !lists.iter().all(|&l| is_front(l)) {
        return None;
    }
    static HEARTBEAT: std::sync::Once = std::sync::Once::new();
    HEARTBEAT.call_once(|| {
        tracing::info!("deferred lists: two-pass batch submit + priority inheritance + urgent-front queue active");
    });
    flush_duplicate_fronts(lists);
    let drop_empty_ok = !cfg!(feature = "diagnostics") && !crate::pix::capturing();
    let mut recordings = Vec::with_capacity(lists.len());
    let mut pending_ready: Vec<Arc<Recording>> = Vec::new();
    let mut group_words: Option<Vec<u64>> = None;
    let mut group_count: usize = 0;
    let mut merged: u64 = 0;
    let mut dropped_empty: u64 = 0;
    let mut uncoal_big: u64 = 0;
    let mut uncoal_nc: u64 = 0;
    let mut uncoal_other: u64 = 0;
    let mut splits: u64 = 0;
    let mut first_empty_backup: Option<Vec<u64>> = None;

    let flush_group = |gw: &mut Option<Vec<u64>>,
                       gc: &mut usize,
                       recs: &mut Vec<Arc<Recording>>,
                       pending: &mut Vec<Arc<Recording>>| {
        if let Some(words) = gw.take() {
            recs.push(finish_coalesced_group(words, pending));
            *gc = 0;
        }
    };

    for &l in lists {
        let f = front(l);
        if !f.closed && f.active {
            f.close();
        }
        if f.held_for_coalesce && !f.submitted && f.words.len() >= 2 && f.words[0] == (RESET | (1u64 << 16)) {
            if drop_empty_ok && is_strictly_empty_stream(&f.words) {
                if first_empty_backup.is_none() && recordings.is_empty() && group_words.is_none() {
                    first_empty_backup = Some(f.words.clone());
                }
                f.words.clear();
                f.held_for_coalesce = false;
                f.submitted = true;
                f.active = false;
                dropped_empty += 1;
                continue;
            }
            let next_len = f.words.len();
            if let Some(ref g) = group_words
                && (g.len() + next_len > coalesce_group_words() || group_count >= COALESCE_GROUP_MAX_LISTS)
            {
                flush_group(&mut group_words, &mut group_count, &mut recordings, &mut pending_ready);
                splits += 1;
            }
            if let Some(ref mut g) = group_words {
                append_coalesced_stream(g, &f.words);
                f.words.clear();
                group_count += 1;
                merged += 1;
            } else {
                group_words = Some(std::mem::take(&mut f.words));
                group_count = 1;
            }
            f.held_for_coalesce = false;
            f.submitted = true;
            f.active = false;
            continue;
        }
        flush_group(&mut group_words, &mut group_count, &mut recordings, &mut pending_ready);
        if f.no_coalesce {
            uncoal_nc += 1;
        } else if f.big_handed {
            uncoal_big += 1;
        } else {
            uncoal_other += 1;
        }
        f.flush_held();
        f.close();
        f.submitted = true;
        if let Some(recording) = f.recording.clone() {
            recordings.push(recording);
        }
    }
    flush_group(&mut group_words, &mut group_count, &mut recordings, &mut pending_ready);
    // If every single list in this submission was strictly empty, keep one empty
    // recording so `Host::submit` still flushes pending host uploads/events.
    if recordings.is_empty()
        && let Some(words) = first_empty_backup
    {
        dropped_empty = dropped_empty.saturating_sub(1);
        recordings.push(finish_coalesced_group(words, &mut pending_ready));
    }
    dispatch_urgent_batch(&recordings, pending_ready);
    record_coalesce_stats(
        lists.len() as u64,
        recordings.len() as u64,
        merged,
        dropped_empty,
        uncoal_big,
        uncoal_nc,
        uncoal_other,
        splits,
    );
    Some(recordings)
}

/// Pass 2 for an async `ExecuteCommandLists` submission (run on `larp-submit`):
/// waits for each `Recording` in submission order with tail work-stealing on
/// unclaimed sibling recordings, and returns its backing list.
pub(crate) fn finish_recordings(recordings: &[Arc<Recording>]) -> Vec<This> {
    static ASYNC_STEAL_HB: AtomicBool = AtomicBool::new(false);
    if !ASYNC_STEAL_HB.load(Relaxed) && !ASYNC_STEAL_HB.swap(true, Relaxed) {
        tracing::info!("deferred lists: async larp-submit tail work-stealing active in finish_recordings");
    }
    let mut out = Vec::with_capacity(recordings.len());
    for (idx, recording) in recordings.iter().enumerate() {
        if !recording.done() {
            let rest = &recordings[idx + 1..];
            if crate::host::submit_stats::on() {
                let t = std::time::Instant::now();
                recording.wait_with_help(true, rest, true);
                crate::host::submit_stats::add_thin_wait(t.elapsed().as_micros() as u64, recording.coalesced);
            } else {
                recording.wait_with_help(true, rest, true);
            }
        }
        let back = recording.back();
        if !back.is_null() {
            out.push(back);
        }
    }
    out
}

/// Translated backing lists returned by [`submitted`] together with the
/// `Arc<Recording>` handles that own them.
///
/// Coalesced and single held-for-coalesce direct lists are owned solely by the
/// batch's `Recording`s (not by `Front::recording`), so dropping those handles
/// before `submit_cut` / `detach` / `dlssfg::submitted` finish would immediately
/// recycle their `back` `*mut List` pointers into [`BACKS`] while the submission
/// still references them.
pub(crate) struct SubmittedLists {
    lists: Vec<This>,
    _keep: Vec<Arc<Recording>>,
}

impl SubmittedLists {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[This] {
        &self.lists
    }
}

/// The lists of ours for the title lists of a submission, in order, each
/// translated to its end (lists not written down as they are).
///
/// Two-pass: closes and hands over all front lists' tail chunks first
/// (coalescing consecutive held single-chunk direct lists into shared
/// `Recording`s) so all `larp-list` workers begin translating the entire batch
/// in parallel, then waits in submission order with tail work-stealing on
/// unclaimed sibling recordings. Returns [`SubmittedLists`] so every
/// `Recording` (and its backing `List`) stays alive until submission finishes.
pub(crate) fn submitted(lists: &[This]) -> SubmittedLists {
    static HEARTBEAT: std::sync::Once = std::sync::Once::new();
    HEARTBEAT.call_once(|| {
        tracing::info!(
            "deferred lists: two-pass batch submit + priority inheritance + urgent-front queue + SubmittedLists lifetime guard active"
        );
    });
    flush_duplicate_fronts(lists);
    let drop_empty_ok = !cfg!(feature = "diagnostics") && !crate::pix::capturing();
    let mut entries = Vec::with_capacity(lists.len());
    let mut recs = Vec::with_capacity(lists.len());
    let mut pending_ready: Vec<Arc<Recording>> = Vec::new();
    let mut group_words: Option<Vec<u64>> = None;
    let mut group_count: usize = 0;
    let mut merged: u64 = 0;
    let mut dropped_empty: u64 = 0;
    let mut uncoal_big: u64 = 0;
    let mut uncoal_nc: u64 = 0;
    let mut uncoal_other: u64 = 0;
    let mut splits: u64 = 0;
    let mut first_empty_backup: Option<Vec<u64>> = None;

    let flush_group = |gw: &mut Option<Vec<u64>>,
                       gc: &mut usize,
                       entries: &mut Vec<SubmittedEntry>,
                       recs: &mut Vec<Arc<Recording>>,
                       pending: &mut Vec<Arc<Recording>>| {
        if let Some(words) = gw.take() {
            let rec = finish_coalesced_group(words, pending);
            recs.push(rec.clone());
            entries.push(SubmittedEntry::Rec(rec));
            *gc = 0;
        }
    };

    for &l in lists {
        if !is_front(l) {
            flush_group(&mut group_words, &mut group_count, &mut entries, &mut recs, &mut pending_ready);
            uncoal_other += 1;
            entries.push(SubmittedEntry::Pass(l));
            continue;
        }
        let f = front(l);
        if !f.closed && f.active {
            f.close();
        }
        if f.held_for_coalesce && !f.submitted && f.words.len() >= 2 && f.words[0] == (RESET | (1u64 << 16)) {
            if drop_empty_ok && is_strictly_empty_stream(&f.words) {
                if first_empty_backup.is_none() && entries.is_empty() && group_words.is_none() {
                    first_empty_backup = Some(f.words.clone());
                }
                f.words.clear();
                f.held_for_coalesce = false;
                f.submitted = true;
                f.active = false;
                dropped_empty += 1;
                continue;
            }
            let next_len = f.words.len();
            if let Some(ref g) = group_words
                && (g.len() + next_len > coalesce_group_words() || group_count >= COALESCE_GROUP_MAX_LISTS)
            {
                flush_group(&mut group_words, &mut group_count, &mut entries, &mut recs, &mut pending_ready);
                splits += 1;
            }
            if let Some(ref mut g) = group_words {
                append_coalesced_stream(g, &f.words);
                f.words.clear();
                group_count += 1;
                merged += 1;
            } else {
                group_words = Some(std::mem::take(&mut f.words));
                group_count = 1;
            }
            f.held_for_coalesce = false;
            f.submitted = true;
            f.active = false;
            continue;
        }
        flush_group(&mut group_words, &mut group_count, &mut entries, &mut recs, &mut pending_ready);
        if f.no_coalesce {
            uncoal_nc += 1;
        } else if f.big_handed {
            uncoal_big += 1;
        } else {
            uncoal_other += 1;
        }
        f.flush_held();
        f.close();
        f.submitted = true;
        if let Some(recording) = f.recording.clone() {
            recs.push(recording.clone());
            entries.push(SubmittedEntry::Rec(recording));
        }
    }
    flush_group(&mut group_words, &mut group_count, &mut entries, &mut recs, &mut pending_ready);
    if entries.is_empty()
        && let Some(words) = first_empty_backup
    {
        dropped_empty = dropped_empty.saturating_sub(1);
        let rec = finish_coalesced_group(words, &mut pending_ready);
        recs.push(rec.clone());
        entries.push(SubmittedEntry::Rec(rec));
    }
    // Single-lock urgent-front dispatch for newly coalesced groups and
    // pre-existing unfinished recordings in this ExecuteCommandLists batch.
    dispatch_urgent_batch(&recs, pending_ready);
    record_coalesce_stats(
        lists.len() as u64,
        entries.len() as u64,
        merged,
        dropped_empty,
        uncoal_big,
        uncoal_nc,
        uncoal_other,
        splits,
    );
    let mut out = Vec::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        match entry {
            SubmittedEntry::Pass(l) => out.push(*l),
            SubmittedEntry::Rec(recording) => {
                if !recording.done() {
                    let rest = &entries[idx + 1..];
                    static SUBMIT_SCOPED_HB: AtomicBool = AtomicBool::new(false);
                    if !SUBMIT_SCOPED_HB.load(Relaxed) && !SUBMIT_SCOPED_HB.swap(true, Relaxed) {
                        tracing::info!(
                            "deferred lists (v70): submission-scoped wait_with_help active (192w early close, no cross-submission steal)"
                        );
                    }
                    if crate::host::submit_stats::on() {
                        let t = std::time::Instant::now();
                        recording.wait_with_help(true, rest, false);
                        crate::host::submit_stats::add_thin_wait(t.elapsed().as_micros() as u64, recording.coalesced);
                    } else {
                        recording.wait_with_help(true, rest, false);
                    }
                }
                let back = recording.back();
                if !back.is_null() {
                    out.push(back);
                }
            }
        }
    }
    SubmittedLists { lists: out, _keep: recs }
}

/// Before the title rewrites a global block's table (once a frame): while the
/// returned guard lives, each persistent table this thread writes is kept from
/// the draws being translated, from its first write on ([`table_writing`]).
/// The caller lets one rewrite run at a time (the front end's lock): a rewrite
/// takes tables' locks in the order it writes them. (Waiting first for
/// everything handed over to be translated cost the title's threads ~119 ms a
/// frame at a heavy spot.)
pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

/// The title's persistent tables: 62+ global blocks, two frame halves each
/// (the title reaches 126+ in combat). A 256-bit set (`[u64; 4]`) gives every
/// persistent table its own `FastRwGate` row with zero modulo-128 collisions.
const TABLES: usize = 256;

#[inline]
fn locked_has(bits: [u64; 4], table: usize) -> bool {
    (bits[table >> 6] >> (table & 63)) & 1 != 0
}

#[inline]
fn locked_set(mut bits: [u64; 4], table: usize) -> [u64; 4] {
    bits[table >> 6] |= 1u64 << (table & 63);
    bits
}

/// Cache-line-padded reader-writer gate with an inline atomic fast path for
/// uncontended readers (1 `fetch_add` on acquire + 1 `fetch_sub` on drop,
/// avoiding `ntdll!RtlAcquireSRWLockShared` DLL calls and `Result`/poison
/// overhead on the 99.99% uncontended draw/heapfeed read path) and a
/// `Mutex`/`Condvar` slow path whenever a writer is active or waiting.
const FAST_RW_WRITER: u32 = 1 << 31;
const FAST_RW_READER: u32 = 1;

#[repr(align(64))]
pub(crate) struct FastRwGate {
    state: AtomicU32,
    slow: Mutex<()>,
    cv: Condvar,
}

pub(crate) struct FastReadGuard<'a>(&'a FastRwGate);

pub(crate) struct FastWriteGuard<'a> {
    gate: &'a FastRwGate,
    _slow: std::sync::MutexGuard<'a, ()>,
}

impl FastRwGate {
    pub(crate) const fn new() -> Self {
        Self {
            state: AtomicU32::new(0),
            slow: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline(always)]
    pub(crate) fn read(&self) -> FastReadGuard<'_> {
        let prev = self.state.fetch_add(FAST_RW_READER, Acquire);
        if (prev & FAST_RW_WRITER) == 0 {
            return FastReadGuard(self);
        }
        self.read_slow()
    }

    #[cold]
    #[inline(never)]
    fn read_slow(&self) -> FastReadGuard<'_> {
        let after = self.state.fetch_sub(FAST_RW_READER, Release) - FAST_RW_READER;
        if after == FAST_RW_WRITER {
            self.wake_all();
        }
        let mut g = held(&self.slow);
        loop {
            let s = self.state.load(Acquire);
            if (s & FAST_RW_WRITER) == 0 {
                if self
                    .state
                    .compare_exchange_weak(s, s + FAST_RW_READER, Acquire, Relaxed)
                    .is_ok()
                {
                    return FastReadGuard(self);
                }
                continue;
            }
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cold]
    #[inline(never)]
    fn wake_all(&self) {
        let _g = held(&self.slow);
        self.cv.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn try_read(&self) -> Option<FastReadGuard<'_>> {
        let s = self.state.load(Acquire);
        if (s & FAST_RW_WRITER) != 0 {
            return None;
        }
        let prev = self.state.fetch_add(FAST_RW_READER, Acquire);
        if (prev & FAST_RW_WRITER) == 0 {
            return Some(FastReadGuard(self));
        }
        let after = self.state.fetch_sub(FAST_RW_READER, Release) - FAST_RW_READER;
        if after == FAST_RW_WRITER {
            self.wake_all();
        }
        None
    }

    pub(crate) fn write(&self) -> FastWriteGuard<'_> {
        let mut g = held(&self.slow);
        while (self.state.load(Acquire) & FAST_RW_WRITER) != 0 {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        let prev = self.state.fetch_or(FAST_RW_WRITER, AcqRel);
        debug_assert_eq!(prev & FAST_RW_WRITER, 0);
        while (self.state.load(Acquire) & !FAST_RW_WRITER) != 0 {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        FastWriteGuard { gate: self, _slow: g }
    }
}

impl Drop for FastReadGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        let prev = self.0.state.fetch_sub(FAST_RW_READER, Release);
        if prev == (FAST_RW_WRITER | FAST_RW_READER) {
            self.0.wake_all();
        }
    }
}

impl Drop for FastWriteGuard<'_> {
    fn drop(&mut self) {
        self.gate.state.fetch_and(!FAST_RW_WRITER, Release);
        self.gate.cv.notify_all();
    }
}

/// Per persistent table, a lock per translating thread (and one for the
/// others), each on its own cache line: a draw being translated reads a table
/// under its thread's ([`reading`]); a rewrite takes them all. With one lock
/// for all tables every draw stayed out of any rewrite: in a trace of a heavy
/// spot, seven or eight of eight translating threads stood at it a quarter of
/// the time a submission waited for them. A draw holds one table's lock at a
/// time and waits for no other, so a rewrite may take them in any order.
const SHARDS: usize = MOST_THREADS + 1;
static LOCKS: [[FastRwGate; SHARDS]; TABLES] = [const { [const { FastRwGate::new() }; SHARDS] }; TABLES];

/// Cached lane count for [`lanes`] (`0` = uninitialized).
static LANES_FAST: AtomicUsize = AtomicUsize::new(0);

#[cold]
#[inline(never)]
fn lanes_init() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    let v = *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1);
    LANES_FAST.store(v, Release);
    v
}

/// The locks a table has in use: one for each translating thread and one for
/// the others.
#[inline(always)]
fn lanes() -> usize {
    let v = LANES_FAST.load(Relaxed);
    if v != 0 { v } else { lanes_init() }
}

thread_local! {
    /// This thread's lock of each table.
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    /// A rewrite is under way on this thread (what it hands over then goes to
    /// threads of ours, whatever [`adapt`] says), the tables it has locked,
    /// and their locks.
    static REWRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCKED: std::cell::Cell<[u64; 4]> = const { std::cell::Cell::new([0; 4]) };
    static HELD: std::cell::RefCell<Vec<FastWriteGuard<'static>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Number of threads currently inside a [`Rewriting`] guard. Fast-path gate for
/// [`rewriting`] so the 100M+ `CopyDescriptorsSimple` calls per session skip
/// Windows TLS lookup whenever no global-table rewrite is in progress.
static REWRITING_ACTIVE: AtomicU32 = AtomicU32::new(0);

/// A rewrite of a global table under way on this thread (not `Send`: the locks
/// it takes are the thread's).
pub(crate) struct Rewriting(std::marker::PhantomData<*const ()>);

impl Rewriting {
    fn begin() -> Self {
        static HEARTBEAT: std::sync::Once = std::sync::Once::new();
        HEARTBEAT.call_once(|| {
            tracing::info!("deferred lists: atomic REWRITING_ACTIVE fast-path gate active");
        });
        REWRITING_ACTIVE.fetch_add(1, AcqRel);
        REWRITING.set(true);
        Rewriting(std::marker::PhantomData)
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        REWRITING.set(false);
        REWRITING_ACTIVE.fetch_sub(1, Release);
        LOCKED.set([0; 4]);
        HELD.with_borrow_mut(Vec::clear);
    }
}

/// Whether this thread is rewriting a global table.
#[inline]
pub(crate) fn rewriting() -> bool {
    REWRITING_ACTIVE.load(Relaxed) != 0 && REWRITING.get()
}

/// Persistent table `i` is about to be written on this thread: in a rewrite,
/// no draw reads it until the rewrite ends.
pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        // Tables past the locks' count share them (more waiting, no lock missed): said once.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(table = i, locks = TABLES, "deferred lists: a table past the lock count; it shares a lock"));
    }
    let table = i as usize % TABLES;
    let bits = LOCKED.get();
    if !REWRITING.get() || locked_has(bits, table) {
        return;
    }
    HELD.with_borrow_mut(|held| {
        held.extend(LOCKS[table][..lanes()].iter().map(FastRwGate::write));
    });
    LOCKED.set(locked_set(bits, table));
}

/// Around a draw's reading of persistent table `i` (`crate::draw`), with
/// calls written down: not while it is rewritten.
#[inline]
pub(crate) fn reading(i: u32) -> Option<FastReadGuard<'static>> {
    if !on() {
        return None;
    }
    static HB_FAST_RW: AtomicBool = AtomicBool::new(false);
    if !HB_FAST_RW.load(Relaxed) && !HB_FAST_RW.swap(true, Relaxed) {
        tracing::info!("deferred lists (v57): inline atomic FastRwGate active for persistent table locks");
    }
    let lane = SHARD.get().min(lanes() - 1);
    Some(LOCKS[i as usize % TABLES][lane].read())
}

// ---------------------------------------------------------------------------
// The words of a call.

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title
/// calls, and the call made of it later. Entries suffixed with `, no_coalesce`
/// mark the recording non-coalesceable (`Front::put_no_coalesce`) because they
/// require standalone list/cut/write/sync boundaries.
macro_rules! plain {
    (@emit_fn $op:ident $name:ident ($($a:ident: $t:ty),*)) => {
        extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        }
    };
    (@emit_fn $op:ident $name:ident ($($a:ident: $t:ty),*), no_coalesce) => {
        extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put_no_coalesce(Plain::$op as u64, &[$(Word::word($a)),*]);
        }
    };
    (@emit_fn $op:ident $name:ident ($($a:ident: $t:ty),*), sync_wait) => {
        extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put_sync_wait(Plain::$op as u64, &[$(Word::word($a)),*]);
        }
    };
    (@emit_fn $op:ident $name:ident ($addr:ident: $t0:ty, $a1:ident: $t1:ty, $a2:ident: $t2:ty, $flags:ident: $t3:ty), write32) => {
        extern "system" fn $name(this: This, $addr: $t0, $a1: $t1, $a2: $t2, $flags: $t3) {
            front(this).put_write32(
                Plain::$op as u64,
                &[Word::word($addr), Word::word($a1), Word::word($a2), Word::word($flags)],
                Word::word($addr),
            );
        }
    };
    (@emit_fn $op:ident $name:ident ($a0:ident: $t0:ty, $a1:ident: $t1:ty, $a2:ident: $t2:ty, $flags:ident: $t3:ty), write64) => {
        extern "system" fn $name(this: This, $a0: $t0, $a1: $t1, $a2: $t2, $flags: $t3) {
            front(this).put_write64(
                Plain::$op as u64,
                &[Word::word($a0), Word::word($a1), Word::word($a2), Word::word($flags)],
                Word::word($a0),
                Word::word($flags) as u32,
            );
        }
    };
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*) $(, $flag:ident)?;)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(plain!(@emit_fn $op $name ($($a: $t),*) $(, $flag)?);)*
        /// Whether `op` was one of them; made on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32), write32;
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32), write64;
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32), no_coalesce;
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32), no_coalesce;
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64), sync_wait;
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
// after(19) .. after(21): UAV clears and discards, recorded where the list has them (not in this line:
// its list table leaves those methods unimplemented, so they are not written down).
/// Coalesced list boundary: closes out per-list housekeeping (`query::close`,
/// `at_close`, `own_back`) and resets console-visible `draw::State` on the
/// SAME open `HostList` without calling D3D12 `Close`/`Reset`.
const COALESCE_RESET: u64 = after(22);

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A render target or depth view's record: as large as `RtvRecord` (the
/// title's view slots are 128 bytes apart).
const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a view slot the title passes (larger than a record).
        unsafe {
            std::ptr::copy_nonoverlapping(
                handle as *const u8,
                words.as_mut_ptr().cast(),
                size_of::<crate::descriptor::RtvRecord>(),
            )
        };
    }
    words
}

// ---------------------------------------------------------------------------
// The methods that write their calls down.

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

/// A block handed out by [`allocate_upload`]: ours until the list of ours
/// takes it (its stream's `UPLOAD`).
struct Upload(Vec<u8>, u64, u64);

/// Frees any `Box<Upload>` raw pointers left inside an untranslated word stream
/// (called from `Front::leave` and `Recording::drop` on unconsumed chunks so
/// `allocate_upload` lists can coalesce safely with zero leaks).
fn free_untranslated_uploads(stream: &[u64]) {
    let mut i = 0;
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        if op == UPLOAD && i + 1 < stream.len() {
            // SAFETY: created once by `allocate_upload`, never passed to `translate`.
            unsafe { drop(Box::from_raw(stream[i + 1] as *mut Upload)) };
        }
        i += 1 + len;
    }
}

/// As [`super::allocate_upload`]: the block is made now (the title writes
/// it at once); the list of ours keeps it and its state is told its range
/// in order.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let f = front(this);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || !f.active {
        // Not null: without the deferral a block is handed out whatever the
        // list's state, and the title reads through what it is given.
        f.unrecorded.push(block);
        return place;
    }
    // Moving the vector keeps its heap block at the exact same address `place`
    // across coalesced `group_words` merges. `translate` moves `block` into the
    // shared backing `List.uploads` (kept alive until the flight lands),
    // `draw::State::coalesce_reset` clears `upload_blocks` at list boundaries,
    // and `Front::leave` / `Recording::drop` call `free_untranslated_uploads`
    // if abandoned before translation.
    let upload = Box::new(Upload(block, place as u64, size));
    f.put(UPLOAD, &[Box::into_raw(upload) as u64]);
    static UPLOAD_COAL_HB: AtomicBool = AtomicBool::new(false);
    if !UPLOAD_COAL_HB.load(Relaxed) && !UPLOAD_COAL_HB.swap(true, Relaxed) {
        tracing::info!("deferred lists (v53): allocate_upload lists eligible for small-list coalescing");
    }
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}

/// `D3D12_BARRIER_GROUP` as the title builds it (`crate::barriers`): its
/// records' size by kind (global, texture, buffer).
#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
/// The most groups and records a call has (as `crate::barriers` reads them).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

/// The groups and their records copied: `(count, carried)`, then per group
/// its kind and count, then the records. Not carried (a group of a kind
/// unknown, too many): null groups, which `crate::barriers` takes as a full
/// barrier.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        // SAFETY: the title passes `count` groups.
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        gs.iter().all(|g| {
            group_record_size(g.kind).is_some() && (g.count == 0 || (!g.records.is_null() && g.count <= MOST_RECORDS))
        })
    };
    if !carried {
        front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]);
        return;
    }
    // SAFETY: as above.
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    const INLINE: usize = 8;
    if gs.len() <= INLINE {
        let mut args = [0u64; 2 + INLINE];
        let mut blobs = [&[][..]; INLINE];
        args[0] = u64::from(count);
        args[1] = 1;
        for (i, g) in gs.iter().enumerate() {
            args[2 + i] = u64::from(g.kind) | u64::from(g.count) << 32;
            let size = group_record_size(g.kind).unwrap_or(0);
            blobs[i] = bytes_of(g.records, size * g.count as usize);
        }
        front(this).put_with(BARRIER_GROUPS, &args[..2 + gs.len()], &blobs[..gs.len()]);
        return;
    }
    let mut heads: Vec<u64> = Vec::with_capacity(gs.len());
    let mut blobs: Vec<&[u8]> = Vec::with_capacity(gs.len());
    for g in gs {
        heads.push(u64::from(g.kind) | u64::from(g.count) << 32);
        let size = group_record_size(g.kind).unwrap_or(0);
        blobs.push(bytes_of(g.records, size * g.count as usize));
    }
    let mut args = vec![u64::from(count), 1];
    args.extend_from_slice(&heads);
    front(this).put_with(BARRIER_GROUPS, &args, &blobs);
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

/// A table bound: with the layout of the fill this thread made just before
/// (`crate::tablefill::noted`, taken now: it is this thread's).
fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    front(this).put(
        TABLE,
        &[u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32, handle, noted.unwrap_or(0)],
    );
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

/// A root shader resource or unordered access view: with the size the
/// engine's setter stored on this thread (`crate::rootsize`, taken now).
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(this).put(ROOT_VIEW, &[u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views 128 bytes apart.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

// ---------------------------------------------------------------------------
// The calls made of the words.

/// A slice of `count` `T`s encoded in `w` starting at word `from` (`w` is 8-byte aligned).
#[inline]
fn slice_at<T>(w: &[u64], from: usize, count: usize) -> &[T] {
    if count == 0 || from >= w.len() {
        return &[];
    }
    let avail = (w.len() - from) * size_of::<u64>();
    let n = count.min(avail / size_of::<T>());
    if n == 0 {
        return &[];
    }
    // SAFETY: `w` is 8-byte aligned (>= align_of::<T>() for all stream structs)
    // and `n * size_of::<T>() <= avail`.
    unsafe { std::slice::from_raw_parts(w[from..].as_ptr().cast(), n) }
}

/// Active host list + locked `draw::State` held across consecutive fast ops in
/// [`translate`], avoiding per-op `thin::for_external()` + `Mutex<draw::State>`
/// lock/unlock churn (`~228M` pairs/session in `v24` PGO).
struct HeldState<'a> {
    host: &'a crate::host::HostList,
    state: std::sync::MutexGuard<'a, crate::draw::State>,
    _memo: crate::descriptor::host::MemoScope,
    #[cfg(feature = "diagnostics")]
    started: std::time::Instant,
}

#[cfg(feature = "diagnostics")]
impl Drop for HeldState<'_> {
    fn drop(&mut self) {
        crate::copystat::recorded(self.started);
    }
}

#[cold]
#[inline(never)]
fn init_held<'slot, 'list>(slot: &'slot mut Option<HeldState<'list>>, list: This) -> Option<&'slot mut HeldState<'list>> {
    // SAFETY: `list` is a dedicated back `List` owned exclusively by this
    // translating thread for the duration of `translate`; `host` and `state`
    // are read through a shared reference while `slot` is `Some`, and `slot`
    // is always dropped before any slow op that may mutate `List`.
    let back: &'list List = unsafe { &*list.cast::<List>() };
    let host = back.host.as_ref()?;
    let state = back.state.lock().unwrap_or_else(|e| e.into_inner());
    let _memo = crate::descriptor::host::memo_scope(std::ptr::from_ref(host) as usize);
    *slot = Some(HeldState {
        host,
        state,
        _memo,
        #[cfg(feature = "diagnostics")]
        started: std::time::Instant::now(),
    });
    slot.as_mut()
}

#[inline(always)]
fn ensure_held<'slot, 'list>(slot: &'slot mut Option<HeldState<'list>>, list: This) -> Option<&'slot mut HeldState<'list>> {
    if slot.is_some() {
        return slot.as_mut();
    }
    init_held(slot, list)
}

/// Makes the calls of a stream on `list`: how many, and whether the last
/// one closed it. A recording let go of passes its calls over (all but
/// its reset and close, and the upload blocks it took).
fn translate(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    static HEARTBEAT: AtomicBool = AtomicBool::new(false);
    if !HEARTBEAT.load(Relaxed) && !HEARTBEAT.swap(true, Relaxed) {
        tracing::info!("list::thin (v64): inline ensure_held + atomic ON_STATE/LANES_FAST active");
    }
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = abandoned.load(Acquire);
    let mut held: Option<HeldState<'_>> = None;
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: shared reference to `uploads` (interior Mutex); does not alias `held`.
            unsafe { &*list.cast::<List>() }.uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
            if !skip
                && let Some(h) = ensure_held(&mut held, list)
            {
                h.state.upload_block(place, size);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        // Fast path: ops that only touch `(&HostList, &mut draw::State)` keep
        // `held` locked across the entire run without `for_external` or Mutex churn.
        let handled = match op {
            TABLE => {
                let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                let (handle, layout) = (w[1], noted.then_some(w[2]));
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_table_noted(compute, slot, handle, layout);
                }
                true
            }
            ROOT_VIEW => {
                let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                let (address, size) = (w[1], w[2]);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_view(compute, slot, address, size);
                }
                true
            }
            GRAPHICS_CONSTANTS => {
                let (slot, offset, count) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as u32);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_constants(false, slot, slice_at(w, 2, count as usize), offset);
                }
                true
            }
            COMPUTE_CONSTANTS => {
                let (slot, offset, count) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as u32);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_constants(true, slot, slice_at(w, 2, count as usize), offset);
                }
                true
            }
            n if n == Plain::GRAPHICS_CONSTANT as u64 => {
                let (slot, value, offset) = (
                    w.first().copied().unwrap_or(0) as u32,
                    w.get(1).copied().unwrap_or(0) as u32,
                    w.get(2).copied().unwrap_or(0) as u32,
                );
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_constants(false, slot, &[value], offset);
                }
                true
            }
            n if n == Plain::COMPUTE_CONSTANT as u64 => {
                let (slot, value, offset) = (
                    w.first().copied().unwrap_or(0) as u32,
                    w.get(1).copied().unwrap_or(0) as u32,
                    w.get(2).copied().unwrap_or(0) as u32,
                );
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_constants(true, slot, &[value], offset);
                }
                true
            }
            n if n == Plain::GRAPHICS_VIEW as u64 => {
                let (slot, address) = (w.first().copied().unwrap_or(0) as u32, w.get(1).copied().unwrap_or(0));
                #[cfg(feature = "diagnostics")]
                crate::writers::view(false, slot, address, false);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_view(false, slot, address, 0);
                }
                true
            }
            n if n == Plain::COMPUTE_VIEW as u64 => {
                let (slot, address) = (w.first().copied().unwrap_or(0) as u32, w.get(1).copied().unwrap_or(0));
                #[cfg(feature = "diagnostics")]
                crate::writers::view(true, slot, address, false);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_view(true, slot, address, 0);
                }
                true
            }
            n if n == Plain::SET_PIPELINE as u64 => {
                let pipeline = w.first().copied().unwrap_or(0) as This;
                crate::pipeline::bound(pipeline);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_pipeline(pipeline);
                }
                true
            }
            n if n == Plain::DRAW_INDEXED as u64 => {
                super::count_draw();
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.draw_indexed(
                        h.host,
                        w.first().copied().unwrap_or(0) as u32,
                        w.get(1).copied().unwrap_or(0) as u32,
                        w.get(2).copied().unwrap_or(0) as u32,
                        w.get(3).copied().unwrap_or(0) as i32,
                        w.get(4).copied().unwrap_or(0) as u32,
                    );
                }
                true
            }
            n if n == Plain::DRAW as u64 => {
                super::count_draw();
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.draw(
                        h.host,
                        w.first().copied().unwrap_or(0) as u32,
                        w.get(1).copied().unwrap_or(0) as u32,
                        w.get(2).copied().unwrap_or(0) as u32,
                        w.get(3).copied().unwrap_or(0) as u32,
                    );
                }
                true
            }
            n if n == Plain::DISPATCH as u64 => {
                super::count_dispatch();
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.dispatch(
                        h.host,
                        w.first().copied().unwrap_or(0) as u32,
                        w.get(1).copied().unwrap_or(0) as u32,
                        w.get(2).copied().unwrap_or(0) as u32,
                        false,
                    );
                }
                true
            }
            n if n == Plain::DISPATCH_X as u64 => {
                let flags = w.get(3).copied().unwrap_or(0) as u32;
                #[cfg(feature = "diagnostics")]
                {
                    *super::DISPATCH_X.lock().unwrap_or_else(|e| e.into_inner()).entry(flags).or_default() += 1;
                }
                super::count_dispatch();
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.dispatch(
                        h.host,
                        w.first().copied().unwrap_or(0) as u32,
                        w.get(1).copied().unwrap_or(0) as u32,
                        w.get(2).copied().unwrap_or(0) as u32,
                        flags & super::USE_THREAD_DIMENSIONS != 0,
                    );
                }
                true
            }
            n if n == Plain::DISPATCH_MESH as u64 => {
                let (x, y, z) = (
                    w.first().copied().unwrap_or(0) as u32,
                    w.get(1).copied().unwrap_or(0) as u32,
                    w.get(2).copied().unwrap_or(0) as u32,
                );
                super::count_draw();
                if y * z != 1 {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)");
                    });
                }
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.dispatch_mesh(h.host, x);
                }
                true
            }
            n if n == Plain::DISPATCH_MESH_X as u64 => {
                let x = w.first().copied().unwrap_or(0) as u32;
                let indirect = w.get(2).copied().unwrap_or(0);
                super::count_draw();
                if indirect != 0 {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
                } else if let Some(h) = ensure_held(&mut held, list) {
                    h.state.dispatch_mesh(h.host, x);
                }
                true
            }
            n if n == Plain::TOPOLOGY as u64 => {
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_topology(h.host, w.first().copied().unwrap_or(0) as u32);
                }
                true
            }
            n if n == Plain::STENCIL_REF as u64 => {
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_stencil_ref(h.host, w.first().copied().unwrap_or(0) as u32);
                }
                true
            }
            n if n == Plain::DEPTH_BOUNDS as u64 => {
                let min = Word::unword(w.first().copied().unwrap_or(0));
                let max = Word::unword(w.get(1).copied().unwrap_or(0));
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_depth_bounds(h.host, min, max);
                }
                true
            }
            n if n == Plain::QUAD_MASK as u64 => {
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_quad_mask(w.first().copied().unwrap_or(0));
                }
                true
            }
            VERTEX_BUFFERS => {
                let (start, count, given) = (w[0] as u32, (w[0] >> 32) as u32, w[1] != 0);
                if let Some(h) = ensure_held(&mut held, list) {
                    if !given {
                        h.state.clear_vertex_buffers(start, count);
                    } else {
                        h.state.set_vertex_buffers(start, slice_at(w, 2, count as usize));
                    }
                }
                true
            }
            INDEX_BUFFER => {
                let n = w.first().map_or(0, |&n| n as usize);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_index_buffer(slice_at::<IndexView>(w, 1, n).first());
                }
                true
            }
            VIEWPORTS => {
                let n = w.first().map_or(0, |&n| n as usize);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_viewports(h.host, slice_at(w, 1, n));
                }
                true
            }
            SCISSORS => {
                let n = w.first().map_or(0, |&n| n as usize);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_scissors(h.host, slice_at(w, 1, n));
                }
                true
            }
            BLEND_FACTOR => {
                let n = w.first().map_or(0, |&n| n as usize);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_blend_factor(h.host, slice_at::<[f32; 4]>(w, 1, n).first());
                }
                true
            }
            HEAPS => {
                let n = w.first().map_or(0, |&n| n as usize);
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_heaps(slice_at(w, 1, n));
                }
                true
            }
            TARGETS => {
                let n = w.first().map_or(0, |&n| n as usize).min(8);
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                if let Some(h) = ensure_held(&mut held, list) {
                    h.state.set_targets(h.host, &handles[..n], depth);
                }
                true
            }
            COALESCE_RESET => {
                static COALESCE_HARDENED_HB: AtomicBool = AtomicBool::new(false);
                if !COALESCE_HARDENED_HB.load(Relaxed) && !COALESCE_HARDENED_HB.swap(true, Relaxed) {
                    tracing::info!(
                        "deferred lists: hardened coalesce_reset active (rect_indirect_cache + indirect_epoch + query boundary)"
                    );
                }
                let pipeline = w.first().copied().unwrap_or(0) as This;
                if !pipeline.is_null() {
                    crate::pipeline::bound(pipeline);
                }
                if let Some(h) = ensure_held(&mut held, list) {
                    h.host.coalesce_boundary();
                    h.state.coalesce_reset(h.host, pipeline);
                }
                true
            }
            _ => false,
        };
        if handled {
            continue;
        }
        // Release `held` before any slow op that may lock `back.state` or mutate `List`.
        held = None;
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(list, n as u32, std::ptr::null());
                    continue;
                }
                let mut groups: Vec<Group> = Vec::with_capacity(n);
                let mut from = 2 + n;
                for k in 0..n {
                    let head = w[2 + k];
                    let (kind, count) = (head as u32, (head >> 32) as u32);
                    let bytes = group_record_size(kind).unwrap_or(0) * count as usize;
                    groups.push(Group { kind, count, records: at(w, from, bytes) });
                    from += bytes.div_ceil(8);
                }
                super::barrier_groups(list, n as u32, groups.as_ptr().cast());
            }
            CLEAR_RTV => {
                super::clear_rtv(list, w[1..].as_ptr() as u64, at_or(w, 1 + RECORD), n as u32, at(w, 1 + RECORD + 2, n));
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others
/// with the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    // (Kept as they are, written here so the table says so: they do not
    // touch the list.)
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (124, super::ignored_state as *const ()),
];

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        // 1,024 streams grown to the most a stream may be kept at: 48 MiB
        // without the ceiling.
        for _ in 0..1024 {
            pool.keep(Vec::with_capacity(16 * CHUNK));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        // Bigger than a stream is kept at: freed.
        let before = pool.streams.len();
        let mut pool2 = Pool::new();
        pool2.keep(Vec::with_capacity(16 * CHUNK + 1));
        assert!(pool2.streams.is_empty() && pool2.bytes == 0);
        // Taking gives the bytes back, and room for another.
        let s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.streams.len(), before - 1);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        pool.keep(s);
        assert_eq!(pool.streams.len(), before);
        assert!(pool.bytes <= POOL_BYTES);
    }

    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            pool.keep(Vec::with_capacity(chunk() + 256));
        }
        // The count, not the bytes, is what stops them (5 MiB < 8 MiB).
        assert_eq!(pool.streams.len(), 1024);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    /// Methods of the list table that a list written down may keep as they
    /// are: they do not touch the list's host side, or only for PIX (a
    /// front list has no host list, so its markers are logged only).
    fn kept_as_is() -> [*const (); 11] {
        [
            super::super::list_query as *const (),
            super::super::list_release as *const (),
            object::parent_device as *const (),
            super::super::list_type as *const (),
            super::super::ignored_state as *const (),
            super::super::driver_hint as *const (),
            super::super::set_marker as *const (),
            super::super::begin_event as *const (),
            super::super::end_event as *const (),
            super::super::insert_gpu_marker as *const (),
            super::super::insert_timing_marker as *const (),
        ]
    }

    /// Every method the list table implements is written down by a list
    /// whose calls are written down, or is one of [`kept_as_is`]: a method
    /// added to the table later and not written down would reach the front
    /// list, which has no host list, and its call would be lost.
    #[test]
    fn every_implemented_list_method_is_written_down_or_kept_on_purpose() {
        let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
        let kept = kept_as_is();
        for newer in [false, true] {
            let plain = super::super::list_table(newer);
            let thin = table(newer);
            for slot in 0..160 {
                if plain[slot] == missing[slot] {
                    assert_eq!(thin[slot], missing[slot], "slot {slot} (newer {newer}) is new in the thin table only");
                    continue;
                }
                if kept.contains(&plain[slot]) {
                    continue;
                }
                assert_ne!(
                    thin[slot], plain[slot],
                    "slot {slot} (newer {newer}): implemented by the list table but not written down (thin::MINE)"
                );
            }
        }
    }
}

#[cfg(test)]
mod table_lock_tests {
    use super::*;

    /// No lock of table `i` is held for writing.
    fn free(i: usize) -> bool {
        LOCKS[i][..lanes()].iter().all(|s| s.try_read().is_some())
    }

    #[test]
    fn a_rewrite_keeps_draws_from_the_tables_it_writes_and_no_others() {
        // Outside a rewrite nothing is taken.
        table_writing(6);
        assert!(free(6));
        let rewrite = Rewriting::begin();
        assert!(free(6) && free(9));
        table_writing(6);
        table_writing(6);
        assert!(!free(6) && free(9));
        // A second table of the same rewrite (a block's setter binding another).
        table_writing(9);
        assert!(!free(6) && !free(9));
        drop(rewrite);
        assert!(free(6) && free(9) && !rewriting());
    }
}

#[cfg(test)]
mod upload_tests {
    use super::super::*;

    fn closed_list() -> Box<List> {
        let mut list = Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: None,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            open_events: std::sync::Mutex::new(OpenEvents::default()),
            thin: thin::Front::default(),
        });
        list.thin.closed = true;
        list
    }

    /// A list closed (or never recorded) still gets a block, aligned and
    /// kept until its next reset, as without the deferral: the title reads
    /// through the pointer it is given.
    #[test]
    fn a_closed_list_still_gets_an_upload_block() {
        let list = closed_list();
        let this: This = (&*list as *const List).cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert_eq!(place as usize % 256, 0);
        // SAFETY: 100 bytes were handed out.
        unsafe { std::ptr::write_bytes(place, 0xab, 100) };
        assert_eq!(list.thin.unrecorded.len(), 1);
        assert!(list.thin.words.is_empty(), "nothing is written down on a closed list");
    }

    #[test]
    fn urgent_batch_promotes_in_submission_order_ahead_of_future_work() {
        use std::collections::VecDeque;
        use std::sync::Arc;

        let future_a = Arc::new(super::Recording::new(0));
        let future_b = Arc::new(super::Recording::new(0));
        let l0 = Arc::new(super::Recording::new(0));
        let l1 = Arc::new(super::Recording::new(0));
        let l2 = Arc::new(super::Recording::new(0));

        let mut ready = VecDeque::from([
            future_a.clone(),
            l2.clone(),
            future_b.clone(),
            l0.clone(),
            l1.clone(),
        ]);
        let moved = super::promote_urgent_in(&mut ready, &[l0.clone(), l1.clone(), l2.clone()]);
        assert_eq!(moved, 3);
        let order: Vec<*const super::Recording> = ready.iter().map(Arc::as_ptr).collect();
        assert_eq!(
            order,
            vec![
                Arc::as_ptr(&l0),
                Arc::as_ptr(&l1),
                Arc::as_ptr(&l2),
                Arc::as_ptr(&future_a),
                Arc::as_ptr(&future_b),
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn priority_inheritance_boosts_and_restores_worker_thread_priority() {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
            THREAD_PRIORITY_NORMAL,
        };

        let handle_and_ok = std::thread::spawn(|| {
            // SAFETY: pseudo-handle of this fresh test thread.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
            }
            super::worker_prio::register_current_worker();
            let (h, base) = super::worker_prio::current_worker();
            assert_ne!(h, 0, "worker handle must duplicate at NORMAL priority");
            assert_eq!(base, THREAD_PRIORITY_NORMAL);

            assert!(super::worker_prio::boost_handle(h));
            // SAFETY: pseudo-handle of this test thread.
            let boosted = unsafe { GetThreadPriority(GetCurrentThread()) };
            assert_eq!(boosted, THREAD_PRIORITY_HIGHEST);

            super::worker_prio::restore_handle(h, base);
            // SAFETY: pseudo-handle of this test thread.
            let restored = unsafe { GetThreadPriority(GetCurrentThread()) };
            assert_eq!(restored, THREAD_PRIORITY_NORMAL);

            // Clean up the test thread's duplicated handle.
            // SAFETY: owned duplicated handle created above.
            unsafe {
                let _ = CloseHandle(h as HANDLE);
            }
            true
        })
        .join()
        .expect("priority inheritance test thread must not panic");
        assert!(handle_and_ok);
    }

    #[test]
    fn coalesce_switch_defaults_on_and_respects_opt_out() {
        assert!(super::coalesce_switch(None));
        assert!(super::coalesce_switch(Some("1")));
        assert!(super::coalesce_switch(Some("on")));
        assert!(!super::coalesce_switch(Some("0")));
        assert!(!super::coalesce_switch(Some("off")));
        assert!(!super::coalesce_switch(Some("FALSE")));
        assert!(!super::coalesce_switch(Some("no")));
    }

    #[test]
    fn append_coalesced_stream_rewrites_reset_to_coalesce_reset_preserving_ops() {
        let mut a = vec![super::RESET | (1u64 << 16), 0x1111, super::Plain::TOPOLOGY as u64 | (1u64 << 16), 4];
        let b = vec![super::RESET | (1u64 << 16), 0x2222, super::Plain::STENCIL_REF as u64 | (1u64 << 16), 7];
        assert!(!super::is_strictly_empty_stream(&a));
        assert!(super::is_strictly_empty_stream(&[super::RESET | (1u64 << 16), 0x3333]));

        super::append_coalesced_stream(&mut a, &b);
        assert_eq!(
            a,
            vec![
                super::RESET | (1u64 << 16),
                0x1111,
                super::Plain::TOPOLOGY as u64 | (1u64 << 16),
                4,
                super::COALESCE_RESET | (1u64 << 16),
                0x2222,
                super::Plain::STENCIL_REF as u64 | (1u64 << 16),
                7,
            ]
        );
    }

    #[test]
    fn front_holds_small_direct_list_and_excludes_no_coalesce_and_compute() {
        let mut direct = super::Front::default();
        direct.begin(0, std::ptr::null());
        direct.put(super::Plain::TOPOLOGY as u64, &[4]);
        direct.close();
        assert!(direct.held_for_coalesce, "small direct list should be held for coalescing");
        assert!(direct.recording.is_none(), "held list should skip Recording allocation until batch submit");

        let mut synced_setup = super::Front::default();
        synced_setup.begin(0, std::ptr::null());
        synced_setup.put_sync_wait(super::Plain::SYNC_WAIT as u64, &[0, 0, 0, 0]);
        synced_setup.close();
        assert!(!synced_setup.held_for_coalesce, "one-time setup sync_wait list (resets <= 2) must stay standalone");
        assert!(synced_setup.recording.is_some());

        let mut synced_pooled = super::Front::default();
        for _ in 0..3 {
            synced_pooled.begin(0, std::ptr::null());
            synced_pooled.close();
        }
        synced_pooled.put_sync_wait(super::Plain::SYNC_WAIT as u64, &[0, 0, 0, 0]);
        synced_pooled.begin(0, std::ptr::null());
        synced_pooled.put_sync_wait(super::Plain::SYNC_WAIT as u64, &[0, 0, 0, 0]);
        synced_pooled.close();
        assert!(synced_pooled.held_for_coalesce, "pooled per-frame sync_wait list (resets > 2) should coalesce");

        let mut medium_early = super::Front::default();
        medium_early.begin(0, std::ptr::null());
        for _ in 0..100 {
            medium_early.put(super::Plain::TOPOLOGY as u64, &[4]);
        }
        assert!(medium_early.words.len() > super::coalesce_list_max() && medium_early.words.len() < super::CHUNK);
        assert!(medium_early.recording.is_none() && !medium_early.big_handed);
        medium_early.close();
        assert!(
            !medium_early.held_for_coalesce && medium_early.big_handed && medium_early.recording.is_some(),
            "medium direct list (> coalesce_list_max) must hand off immediately at close() for parallel translation"
        );

        let mut ts_write = super::Front::default();
        ts_write.begin(0, std::ptr::null());
        ts_write.put_write64(super::Plain::WRITE64 as u64, &[0x1000, 0, 0, 1], 0x1000, 1);
        ts_write.put_write64(super::Plain::WRITE64 as u64, &[0x1008, 0, 0, 2], 0x1008, 2);
        ts_write.close();
        assert!(ts_write.held_for_coalesce, "timestamp write64 lists (GPU/SYSTEM) should coalesce");

        // Non-waited write32 / write64 markers coalesce cleanly.
        let mut marker_write = super::Front::default();
        marker_write.begin(0, std::ptr::null());
        marker_write.put_write32(super::Plain::WRITE32 as u64, &[0x3000, 1, 0, 0], 0x3000);
        marker_write.put_write64(super::Plain::WRITE64 as u64, &[0x3008, 7, 0, 0], 0x3008, 0);
        marker_write.close();
        assert!(marker_write.held_for_coalesce, "non-waited write32/write64 markers should coalesce");

        // Waited value write32 / write64 stay standalone so cross-queue fence splits remain exact.
        super::waited_at(&super::ValueWait {
            address: 0x4000,
            comparison: 0,
            reference: 1,
            mask: None,
        });
        let mut val_write = super::Front::default();
        val_write.begin(0, std::ptr::null());
        val_write.put_write64(super::Plain::WRITE64 as u64, &[0x4000, 7, 0, 0], 0x4000, 0);
        val_write.close();
        assert!(!val_write.held_for_coalesce, "waited value write64 must stay standalone");
        assert!(val_write.recording.is_some());

        let mut val_write32 = super::Front::default();
        val_write32.begin(0, std::ptr::null());
        val_write32.put_write32(super::Plain::WRITE32 as u64, &[0x4000, 7, 0, 0], 0x4000);
        val_write32.close();
        assert!(!val_write32.held_for_coalesce, "waited value write32 must stay standalone");
        assert!(val_write32.recording.is_some());

        // Small `allocate_upload` direct lists coalesce (`held_for_coalesce`),
        // and `Front::leave` / `Recording::drop` free untranslated `Box<Upload>` cleanly.
        let mut upload_front = super::Front::default();
        upload_front.begin(0, std::ptr::null());
        let upload = Box::new(super::Upload(vec![0x5Au8; 64], 0x2000, 64));
        upload_front.put(super::UPLOAD, &[Box::into_raw(upload) as u64]);
        upload_front.close();
        assert!(upload_front.held_for_coalesce, "small allocate_upload direct list should coalesce");
        assert!(!super::is_strictly_empty_stream(&upload_front.words));
        upload_front.leave();
        assert!(upload_front.words.is_empty());

        // Dropping a Recording with an untranslated chunk containing UPLOAD frees it cleanly.
        let rec = super::Recording::new(0);
        {
            let upload = Box::new(super::Upload(vec![0xA5u8; 64], 0x3000, 64));
            let mut inner = super::held(&rec.inner);
            inner.chunks.push_back(vec![super::UPLOAD | (1u64 << 16), Box::into_raw(upload) as u64]);
        }
        drop(rec);

        let mut big = super::Front::default();
        big.begin(0, std::ptr::null());
        for _ in 0..200 {
            big.put(super::Plain::TOPOLOGY as u64, &[4]);
        }
        assert!(big.big_handed && big.recording.is_some(), "big direct list (>= CHUNK words) hands off mid-recording");

        let mut compute = super::Front::default();
        compute.begin(2, std::ptr::null());
        compute.put(super::Plain::DISPATCH as u64, &[1, 1, 1]);
        compute.close();
        assert!(!compute.held_for_coalesce, "compute list must not be held for coalescing");
        assert!(compute.recording.is_some());
        assert!(!super::Recording::new(0).coalesced);
        assert!(super::Recording::new_coalesced(0).coalesced);
    }

    #[test]
    fn submitted_lists_keeps_coalesced_recordings_alive_until_dropped() {
        let rec = std::sync::Arc::new(super::Recording::new_coalesced(0));
        let weak = std::sync::Arc::downgrade(&rec);
        let dummy_ptr = 0x1234usize as super::This;
        let batch = super::SubmittedLists {
            lists: vec![dummy_ptr],
            _keep: vec![rec],
        };
        assert_eq!(batch.as_slice(), &[dummy_ptr]);
        assert!(
            weak.upgrade().is_some(),
            "coalesced Recording must stay alive while SubmittedLists borrows its back pointer"
        );
        drop(batch);
        assert!(
            weak.upgrade().is_none(),
            "coalesced Recording must drop and recycle once SubmittedLists ends"
        );
    }

    #[test]
    fn pop_ready_other_skips_self_and_returns_other_recording() {
        use std::collections::VecDeque;
        let a = std::sync::Arc::new(super::Recording::new(0));
        let b = std::sync::Arc::new(super::Recording::new(0));
        a.queued.store(true, std::sync::atomic::Ordering::Release);
        b.queued.store(true, std::sync::atomic::Ordering::Release);
        let mut ready = VecDeque::from([a.clone(), b.clone()]);
        let stolen = super::pop_ready_other_in(&mut ready, &a).expect("must pop b while skipping self (a)");
        assert!(std::sync::Arc::ptr_eq(&stolen, &b));
        assert!(!b.queued.load(std::sync::atomic::Ordering::Acquire));
        assert!(super::pop_ready_other_in(&mut ready, &a).is_none(), "must not pop self when only self remains");
        assert_eq!(ready.len(), 1);
        assert!(std::sync::Arc::ptr_eq(&ready[0], &a));
    }

    #[test]
    fn fast_rw_gate_multithreaded_exclusion_and_no_lost_wakeup() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let gate = Arc::new(super::FastRwGate::new());
        let active_readers = Arc::new(AtomicUsize::new(0));
        let active_writers = Arc::new(AtomicUsize::new(0));
        let shared_a = Arc::new(AtomicUsize::new(0));
        let shared_b = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let mut readers = Vec::new();
        for _ in 0..6 {
            let g = gate.clone();
            let ar = active_readers.clone();
            let aw = active_writers.clone();
            let sa = shared_a.clone();
            let sb = shared_b.clone();
            let st = stop.clone();
            readers.push(std::thread::spawn(move || {
                let mut reads = 0usize;
                while !st.load(Ordering::Relaxed) || reads < 10_000 {
                    let _guard = g.read();
                    ar.fetch_add(1, Ordering::AcqRel);
                    assert_eq!(aw.load(Ordering::Acquire), 0, "reader observed active writer");
                    let a = sa.load(Ordering::Acquire);
                    let b = sb.load(Ordering::Acquire);
                    assert_eq!(a, b, "reader observed torn write: a={a} != b={b}");
                    ar.fetch_sub(1, Ordering::AcqRel);
                    reads += 1;
                    if reads >= 50_000 {
                        break;
                    }
                }
                reads
            }));
        }

        let mut writers = Vec::new();
        for w in 0..2usize {
            let g = gate.clone();
            let ar = active_readers.clone();
            let aw = active_writers.clone();
            let sa = shared_a.clone();
            let sb = shared_b.clone();
            writers.push(std::thread::spawn(move || {
                for i in 1..=2_000usize {
                    let _guard = g.write();
                    let prev_w = aw.fetch_add(1, Ordering::AcqRel);
                    assert_eq!(prev_w, 0, "two concurrent writers inside FastRwGate");
                    assert_eq!(ar.load(Ordering::Acquire), 0, "writer observed active reader");
                    let val = (w << 20) | i;
                    sa.store(val, Ordering::Release);
                    std::hint::spin_loop();
                    sb.store(val, Ordering::Release);
                    aw.fetch_sub(1, Ordering::AcqRel);
                }
            }));
        }

        for w in writers {
            w.join().expect("writer thread");
        }
        stop.store(true, Ordering::Release);
        for r in readers {
            assert!(r.join().expect("reader thread") >= 10_000);
        }
        assert_eq!(std::mem::size_of::<super::FastRwGate>(), 64);
    }

    #[test]
    fn locked_256_bitset_tracks_every_persistent_table_independently() {
        let mut bits = [0u64; 4];
        for t in [0usize, 63, 64, 125, 126, 127, 128, 191, 192, 255] {
            assert!(!super::locked_has(bits, t));
            bits = super::locked_set(bits, t);
            assert!(super::locked_has(bits, t));
        }
        assert!(!super::locked_has(bits, 1));
        assert!(!super::locked_has(bits, 129));
        assert!(!super::locked_has(bits, 254));
    }
}

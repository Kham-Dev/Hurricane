//! The engine's buffers: which bytes of the title's memory have a copy on the card (`docs/PC_RENDER.md`, "Memory").
//!
//! A buffer object of the engine's names bytes of the title's memory. Most are filled by the processor alone: once, when the object is
//! made, or between a lock and its unlock. The card gets a copy then, at the same address of its own space ([`Space`]). Memory in which both
//! are to see each other's writes at any time is shown to the card where it is, and nothing is ever copied. But only what was opened for that when it
//! was new ([`pieces`]). The dents of a car are such buffers in streamed memory: they get a copy when the engine has filled them ([`Buffers::filled`]).
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed}};
use std::sync::{Arc, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};

use super::changed::{self, Changed};
use super::files;
use super::slow::{self, On};
use super::space::{GRANULE, Space, Wants};
use crate::system::pieces;
use crate::title::get;

fn render_diag_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_RENDER_DIAG").ok().is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")))
}

/// Of the frames' data only the bytes a lock says were written go to the card (`LARP_PC_RENDER_WRITTEN_PARTS=0`: the whole buffer, as before).
fn parts_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PC_RENDER_WRITTEN_PARTS").is_ok_and(|v| v.trim() == "0"))
}

/// A buffer object of the engine's as it is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    address: u64,
    len: u64,
    bind: u16,
    flags: u16,
}

/// Its bind bit for constants: the object then has a view record of its own.
const CONSTANTS: u16 = 4;
/// The memory flags that say it lies inside another object's bytes.
const INSIDE: u16 = 0x2040;

impl Seen {
    /// # Safety
    /// `object` is a buffer or a texture object of the engine's, alive for the call.
    unsafe fn at(object: usize) -> Seen {
        // SAFETY: the caller's.
        unsafe {
            let bind = get::<u16>(object + 0xe);
            let len = u64::from(get::<u32>(object + 8)) * u64::from(get::<u16>(object + 0xc) & 0xfff);
            let memory = get::<u64>(object + 0x18);
            Seen {
                address: if memory == 0 && bind & CONSTANTS == 0 { get::<u64>(object + 0x38) } else { memory },
                // (What programs read as constants, vertices or indices the engine makes a multiple of 16.)
                len: if bind & 7 != 0 { len.next_multiple_of(16) } else { len },
                bind,
                flags: get::<u16>(object + 0x10),
            }
        }
    }

    fn texture(&self) -> bool {
        self.flags & 0x1f80 == 0x980
    }

    /// The bytes a lock says were written, counted from the first of the whole buffer: where they begin, and how many. Not of rows of texels or
    /// of a buffer inside another object's bytes, whose places are counted otherwise.
    fn written_part(&self, [begin, end]: [u64; 2]) -> Option<(u64, u64)> {
        (self.flags & INSIDE == 0 && !self.texture() && begin < end && end <= self.len).then(|| (begin, end - begin))
    }

    /// The processor and the card see each other's writes in this memory.
    fn coherent(&self) -> bool {
        self.flags & 3 >= 2
    }
}

/// Which bytes are held for which object.
#[derive(Default)]
struct Books {
    by_object: HashMap<usize, (u64, u64)>,
    by_address: BTreeMap<(u64, usize), u64>,
}

impl Books {
    fn insert(&mut self, object: usize, address: u64, len: u64) {
        self.by_object.insert(object, (address, len));
        self.by_address.insert((address, object), len);
    }
    fn remove(&mut self, object: usize) -> Option<(u64, u64)> {
        let (address, len) = self.by_object.remove(&object)?;
        self.by_address.remove(&(address, object));
        Some((address, len))
    }
}

const UNFIT_SLOTS: usize = 32;

struct UnfitSlot {
    key: AtomicU64,
    calls: AtomicU64,
    bytes: AtomicU64,
}

impl Default for UnfitSlot {
    fn default() -> Self {
        Self { key: AtomicU64::new(0), calls: AtomicU64::new(0), bytes: AtomicU64::new(0) }
    }
}

/// Lock-free open-addressed histogram of `(bind, flags, reason)` for buffers bypassed by diffing.
struct UnfitStats {
    slots: [UnfitSlot; UNFIT_SLOTS],
}

impl Default for UnfitStats {
    fn default() -> Self {
        Self { slots: std::array::from_fn(|_| UnfitSlot::default()) }
    }
}

impl UnfitStats {
    fn pack(bind: u16, flags: u16, reason: u8, gw_mask: u8) -> u64 {
        (1u64 << 48) | (u64::from(gw_mask) << 40) | (u64::from(bind) << 24) | (u64::from(flags) << 8) | u64::from(reason)
    }

    fn reason_name(code: u8) -> &'static str {
        match code {
            0 => "bind0",
            1 => "bindhi",
            2 => "coherent",
            3 => "noplaces",
            4 => "gpu_written",
            _ => "other",
        }
    }

    fn record(&self, bind: u16, flags: u16, reason: u8, gw_mask: u8, len: u64) {
        let key = Self::pack(bind, flags, reason, gw_mask);
        let start = ((usize::from(bind).wrapping_mul(31))
            ^ (usize::from(flags).wrapping_mul(17))
            ^ (usize::from(gw_mask).wrapping_mul(7))
            ^ usize::from(reason))
            & (UNFIT_SLOTS - 1);
        for probe in 0..UNFIT_SLOTS {
            let slot = &self.slots[(start + probe) & (UNFIT_SLOTS - 1)];
            let cur = slot.key.load(Acquire);
            if cur == key || (cur == 0 && slot.key.compare_exchange(0, key, AcqRel, Acquire).map_or_else(|actual| actual == key, |_| true)) {
                slot.calls.fetch_add(1, Relaxed);
                slot.bytes.fetch_add(len, Relaxed);
                return;
            }
        }
    }

    pub(super) fn top_summary(&self) -> String {
        let mut entries: Vec<(u64, u64, u16, u16, u8, u8)> = self
            .slots
            .iter()
            .filter_map(|s| {
                let k = s.key.load(Acquire);
                (k != 0).then(|| {
                    let bytes = s.bytes.load(Relaxed);
                    let calls = s.calls.load(Relaxed);
                    let gw_mask = ((k >> 40) & 0xff) as u8;
                    let bind = ((k >> 24) & 0xffff) as u16;
                    let flags = ((k >> 8) & 0xffff) as u16;
                    let reason = (k & 0xff) as u8;
                    (bytes, calls, bind, flags, reason, gw_mask)
                })
            })
            .collect();
        entries.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        entries.truncate(5);
        entries
            .into_iter()
            .map(|(bytes, calls, bind, flags, reason, gw_mask)| {
                if gw_mask != 0 {
                    format!("b={bind:#x}/f={flags:#x}/{}(gw={gw_mask:#x})={}MiB/{calls}x", Self::reason_name(reason), bytes >> 20)
                } else {
                    format!("b={bind:#x}/f={flags:#x}/{}={}MiB/{calls}x", Self::reason_name(reason), bytes >> 20)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

const BOOK_SHARDS: usize = 32;

#[inline]
fn book_shard(object: usize) -> usize {
    ((object >> 4) ^ (object >> 12)) & (BOOK_SHARDS - 1)
}

/// See the module.
pub(crate) struct Buffers {
    space: Arc<Space>,
    /// Sharded per-object registry eliminating global `RwLock` contention across worker threads.
    books: [RwLock<Books>; BOOK_SHARDS],
    /// Those shown where they lie, by object: address and bytes (sharded alongside `books`).
    in_place: [RwLock<HashMap<usize, (u64, u64)>>; BOOK_SHARDS],
    in_place_len: AtomicUsize,
    /// Shadow-diffing cache for recurring read-only buffer uploads.
    changed: Changed,
    /// Lock-free breakdown of unfit upload buckets (`bind`, `flags`, `reason`).
    unfit: UnfitStats,
    /// Is told of the view record a buffer of constants was made with (the device wrote it, not the function that says so for the others).
    constants: Box<dyn Fn(usize) + Send + Sync>,
    /// Is told of bytes that the card finds somewhere else from now on ([`Space::hold`]): views of them may be there already.
    moved: Box<dyn Fn(u64, u64) + Send + Sync>,
    counts: Counts,
    whys: Mutex<HashMap<String, u64>>,
}

#[derive(Default)]
struct Counts {
    made: AtomicU64,
    gone: AtomicU64,
    streamed_out: AtomicU64,
    shown: AtomicU64,
    /// Coherent ones that lie beside memory of the card's: they get a copy at each unlock.
    beside: AtomicU64,
    /// Coherent ones in memory that was not opened when it was new. They get copies, too.
    streamed: AtomicU64,
    /// Cumulative microseconds spent copying `gpu_written` buffers without diffing (`reason == 4`).
    gw_put_us: AtomicU64,
    /// Those in the block of the frames' data, which is the card's memory itself.
    framed: AtomicU64,
    nowhere: AtomicU64,
    unlocks: AtomicU64,
    in_place_unlocks: AtomicU64,
    parts: AtomicU64,
    bytes: AtomicU64,
    filled: AtomicU64,
    microseconds: AtomicU64,
}

/// Whether the processor may read all of the bytes, of which there are some.
///
/// Fast path checks the lock-free committed streamed-memory bitmap and permanent title pieces
/// before falling back to per-granule `ReadProcessMemory` probes (avoiding 1,000+ kernel
/// syscalls per frame during streaming bursts).
fn readable(address: u64, len: u64) -> bool {
    let Some(end) = address.checked_add(len) else {
        return false;
    };
    if let Some((_, start, size)) = crate::system::streamed::query_committed(address as usize)
        && (end as usize) <= start.saturating_add(size)
    {
        return true;
    }
    if let Some(piece) = pieces::around(address as usize)
        && (end as usize) <= piece.to
    {
        return true;
    }
    let next = (address + 1).next_multiple_of(GRANULE);
    std::iter::once(address).chain((next..end).step_by(GRANULE as usize)).all(|at| files::copied(at, &mut [0]))
}

impl Buffers {
    pub(crate) fn new(space: Arc<Space>, constants: Box<dyn Fn(usize) + Send + Sync>, moved: Box<dyn Fn(u64, u64) + Send + Sync>) -> Buffers {
        Buffers {
            space,
            books: std::array::from_fn(|_| RwLock::default()),
            in_place: std::array::from_fn(|_| RwLock::default()),
            in_place_len: AtomicUsize::new(0),
            changed: Changed::default(),
            unfit: UnfitStats::default(),
            constants,
            moved,
            counts: Counts::default(),
            whys: Mutex::default(),
        }
    }

    fn in_place_read(&self, object: usize) -> RwLockReadGuard<'_, HashMap<usize, (u64, u64)>> {
        self.in_place[book_shard(object)].read().unwrap_or_else(|e| e.into_inner())
    }

    fn in_place(&self, object: usize) -> RwLockWriteGuard<'_, HashMap<usize, (u64, u64)>> {
        self.in_place[book_shard(object)].write().unwrap_or_else(|e| e.into_inner())
    }

    fn books_read(&self, object: usize) -> RwLockReadGuard<'_, Books> {
        self.books[book_shard(object)].read().unwrap_or_else(|e| e.into_inner())
    }

    fn books(&self, object: usize) -> RwLockWriteGuard<'_, Books> {
        self.books[book_shard(object)].write().unwrap_or_else(|e| e.into_inner())
    }

    fn books_count(&self) -> usize {
        self.books.iter().map(|s| s.read().unwrap_or_else(|e| e.into_inner()).by_object.len()).sum()
    }

    #[cfg(test)]
    fn book_by_address_keys(&self) -> Vec<(u64, usize)> {
        let mut keys = Vec::new();
        for s in &self.books {
            keys.extend(s.read().unwrap_or_else(|e| e.into_inner()).by_address.keys().copied());
        }
        keys.sort_unstable();
        keys
    }

    fn why(&self, whole: &str) {
        let why = whole;
        // (Without its numbers, so that it is one reason.)
        let why = why.split(" at 0x").next().unwrap_or(why);
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 50 {
            tracing::warn!(whole, "PC renderer: a buffer the card does not get (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// What an object says, with the title's address of its memory (the processor finds the frames' data elsewhere).
    ///
    /// # Safety
    /// As [`Seen::at`].
    unsafe fn seen(&self, object: usize) -> Seen {
        // SAFETY: the caller's.
        let mut s = unsafe { Seen::at(object) };
        s.address = self.space.title_address(s.address);
        s
    }

    /// Copies the processor's bytes at `from` to where the card reads the title's `address`.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes.
    unsafe fn put(&self, address: u64, from: usize, len: u64) {
        // Ensure no queued older copy overwrites this newer synchronous copy.
        super::copies::none_left_in(address, len);
        // SAFETY: the caller's.
        unsafe { self.sent(address, from as *const u8, len) };
        self.changed.other(address, len);
    }

    unsafe fn sent(&self, address: u64, from: *const u8, len: u64) -> bool {
        // SAFETY: the caller's.
        let done = unsafe { self.space.write(address, from, len) };
        match &done {
            Ok(()) => _ = self.counts.bytes.fetch_add(len, Relaxed),
            Err(why) => self.why(why),
        }
        done.is_ok()
    }

    /// Dirty-range upload diffing for recurring CPU-written buffers, including `UAV` (`0x80`) and
    /// `CopyDst` (`0x100`) buffers as long as no GPU write (UAV descriptor, root UAV, copy or query
    /// destination) has ever touched their backing granules.
    unsafe fn put_again(&self, address: u64, from: usize, len: u64, full_addr: u64, full_len: u64, s: Seen) {
        /// VB (0x1) | IB (0x2) | CBV (0x4) | SRV (0x8) | UAV (0x80) | CopyDst (0x100).
        const DIFFABLE_BIND: u16 = 0x0f | 0x80 | 0x100;
        if !changed::enabled() || !Changed::takes(len as usize) {
            if from as u64 == address && unsafe { super::copies::takes(&self.space, address, len) } {
                self.changed.other(address, len);
                return;
            }
            return unsafe { self.put(address, from, len) };
        }
        let mut gw_mask = 0u8;
        let unfit_reason: Option<u8> = if s.bind == 0 {
            Some(0)
        } else if s.bind & !DIFFABLE_BIND != 0 {
            Some(1)
        } else if s.coherent() {
            Some(2)
        } else if s.bind & !0xf != 0 {
            gw_mask = self.space.gpu_written_mask(full_addr, full_len);
            (gw_mask != 0).then_some(4)
        } else {
            None
        };
        if unfit_reason.is_none() && s.bind & !0xf != 0 {
            static HEARTBEAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !HEARTBEAT.swap(true, Relaxed) {
                tracing::info!(
                    bind = format_args!("{:#x}", s.bind),
                    flags = format_args!("{:#x}", s.flags),
                    len,
                    "PC renderer: GPU-write-tracked dirty-range diffing active for 0x80/0x100 buffers"
                );
            }
        }
        let place = if unfit_reason.is_none() { self.space.places(address, len) } else { None };
        let Some(place) = place else {
            let reason = unfit_reason.unwrap_or(3);
            self.changed.unfit.fetch_add(len, Relaxed);
            let diag = render_diag_enabled() || super::prof::enabled() || crate::engine::frame_diag::enabled() || cfg!(test);
            if diag {
                self.unfit.record(s.bind, s.flags, reason, gw_mask, len);
            }
            if from as u64 == address && unsafe { super::copies::takes(&self.space, address, len) } {
                self.changed.other(address, len);
                return;
            }
            let t_gw = (diag && reason == 4).then(Instant::now);
            // SAFETY: caller's contract.
            let res = unsafe { self.put(address, from, len) };
            if let Some(t) = t_gw {
                self.counts.gw_put_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
            }
            return res;
        };
        super::copies::none_left_in(address, len);
        unsafe {
            self.changed.write(address, place, from as *const u8, len as usize, |at, ptr, n| {
                self.sent(address + at as u64, ptr, n as u64)
            });
        }
    }

    /// Whether a buffer both use lies in memory that was opened for the card when it was new. Opened later, by its address, a page of streamed memory
    /// would never go back to Windows, and what others write into it at that moment could be lost.
    fn may_be_shown(&self, s: &Seen) -> bool {
        /// How many are told of.
        const TOLD: u64 = 8;
        let yes = pieces::around(s.address as usize).is_some();
        if !yes && self.counts.streamed.fetch_add(1, Relaxed) < TOLD {
            tracing::info!("PC renderer: a buffer the processor and the card both use lies in streamed memory, and gets copies: {s:x?}");
        }
        yes
    }

    fn took(&self, began: Instant) {
        self.counts.microseconds.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Buffers, began.elapsed());
    }

    /// The engine made a buffer, or made it again; its first bytes are in its memory.
    ///
    /// # Safety
    /// `object` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn created(&self, object: usize) {
        let began = Instant::now();
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        self.let_go(object);
        self.counts.made.fetch_add(1, Relaxed);
        if self.space.in_arena(s.address) {
            self.space.in_place(s.address, s.len);
            self.counts.framed.fetch_add(1, Relaxed);
            return;
        }
        if s.texture() || s.len == 0 || !Space::holds(s.address, s.len) {
            self.counts.nowhere.fetch_add(1, Relaxed);
            if s.address != 0 && s.len != 0 && !s.texture() {
                self.why(&format!("a buffer past the space's end at {:#x}: {s:?}", s.address));
            }
            return;
        }
        let shown = if s.coherent() && self.may_be_shown(&s) {
            match self.space.show(s.address, s.len, Wants::Buffer) {
                Ok(true) => {
                    self.counts.shown.fetch_add(1, Relaxed);
                    if self.in_place(object).insert(object, (s.address, s.len)).is_none() {
                        self.in_place_len.fetch_add(1, Relaxed);
                    }
                    true
                }
                Ok(false) => {
                    self.counts.beside.fetch_add(1, Relaxed);
                    false
                }
                Err(why) => {
                    self.why(&why);
                    false
                }
            }
        } else {
            false
        };
        if !shown {
            match self.space.hold(s.address, s.len) {
                Ok(moved) => {
                    self.books(object).insert(object, s.address, s.len);
                    if readable(s.address, s.len) {
                        // SAFETY: just looked.
                        unsafe { self.put(s.address, s.address as usize, s.len) };
                    } else {
                        self.why("memory the processor cannot read");
                    }
                    if moved {
                        (self.moved)(s.address, s.len);
                    }
                }
                Err(why) => self.why(&why),
            }
        }
        if s.bind & CONSTANTS != 0 {
            // SAFETY: the caller's: such an object has its record's address there.
            let record = unsafe { get::<usize>(object + 0x38) };
            if record != 0 {
                (self.constants)(record);
            }
        }
        self.took(began);
    }

    /// The processor is through with writing, by the engine's record of its lock (before the engine's own function ends that).
    ///
    /// # Safety
    /// `lock` is a lock of the engine's (64 bytes), its object and the memory it hands out alive for the call.
    pub(crate) unsafe fn unlocked(&self, lock: usize) {
        const TO_READ: u8 = 1;
        let said_bytes = super::written::said();
        // SAFETY: the caller's.
        let (from, object, mode) = unsafe { (get::<usize>(lock), get::<usize>(lock + 0x30), get::<u8>(lock + 0x3c)) };
        if from == 0 || object == 0 || mode == TO_READ {
            return;
        }
        let began = Instant::now();
        let prof_t = super::prof::enter_top();
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        if self.space.in_arena(s.address) {
            // The lock says what was written only of a buffer that was handed out from its first byte; of anything else all is sent.
            let whole = !s.texture() && self.space.pointer(s.address) == Some(from as *mut u8);
            // SAFETY: the caller's.
            let part = whole.then(|| s.written_part(unsafe { get::<[u64; 2]>(lock + 0x20) })).flatten().filter(|_| parts_only());
            let (at, len) = part.unwrap_or((0, s.len));
            self.space.in_place(s.address + at, len);
            super::prof::exit_top(super::prof::BUFFERS, prof_t);
            return;
        }
        if s.texture() {
            // Rows of texels, which the card copies from where it has memory for them.
            // SAFETY: the caller's: the lock says how many bytes it handed out.
            let len = u64::from(unsafe { get::<u32>(lock + 0x18) });
            if len != 0 && self.space.backed(from as u64, len) {
                // SAFETY: the memory of the lock.
                unsafe { self.put(from as u64, from, len) };
            }
            super::prof::exit_top(super::prof::BUFFERS, prof_t);
            return;
        }
        if s.len == 0 || !Space::holds(s.address, s.len) {
            super::prof::exit_top(super::prof::BUFFERS, prof_t);
            return;
        }
        // SAFETY: the caller's: what was written, if the engine says it (from the first byte of the whole).
        let part = s.written_part(unsafe { get::<[u64; 2]>(lock + 0x20) });
        let inside = s.flags & INSIDE != 0;
        let (at, len, from_written) = match (part, said_bytes) {
            (Some((a, l)), _) => (a, l, false),
            (None, Some(bytes)) if !inside && !s.texture() => {
                let clamped = bytes.min(s.len);
                if clamped < s.len {
                    super::written::spared(s.len - clamped);
                }
                (0, clamped, true)
            }
            _ => (0, s.len, false),
        };
        self.counts.unlocks.fetch_add(1, Relaxed);
        self.counts.parts.fetch_add(u64::from(part.is_some() || from_written), Relaxed);
        // (Inside another object's bytes the pointer says where.)
        let address = if inside { from as u64 } else { s.address };
        let dst = address + at;
        let src = from + at as usize;
        // Fast-skip buffers whose backing granules are all shown in place at the exact same address:
        // the GPU already reads the title's live memory directly (`space::write` would be a no-op).
        if src as u64 == dst && self.space.all_shown(dst, len) {
            self.counts.in_place_unlocks.fetch_add(1, Relaxed);
            super::prof::exit_top(super::prof::BUFFERS, prof_t);
            return;
        }
        let check_len = if from_written { len } else { s.len };
        // SAFETY: the memory of the lock, or the part of it that was written.
        unsafe { self.put_again(dst, src, len, address, check_len, s) };
        super::prof::exit_top(super::prof::BUFFERS, prof_t);
        self.took(began);
    }

    /// The processor wrote a buffer's bytes without a lock (the engine's copies of vertices for its editor).
    ///
    /// # Safety
    /// As [`Self::created`].
    pub(crate) unsafe fn filled(&self, object: usize) {
        let held = self.books_read(object).by_object.get(&object).copied();
        if let Some((address, len)) = held {
            self.counts.filled.fetch_add(1, Relaxed);
            // SAFETY: the memory of a live buffer of the engine's.
            unsafe { self.put(address, address as usize, len) };
        }
    }

    /// The engine gives a buffer's memory up.
    pub(crate) fn released(&self, object: usize) {
        if self.let_go(object) {
            self.counts.gone.fetch_add(1, Relaxed);
        }
    }

    fn let_go(&self, object: usize) -> bool {
        if self.in_place_len.load(Relaxed) != 0 && self.in_place_read(object).contains_key(&object) {
            let both = self.in_place(object).remove(&object);
            if let Some((address, len)) = both {
                super::copies::none_left_in(address, len);
                self.in_place_len.fetch_sub(1, Relaxed);
                self.space.no_longer(address, len);
            }
        }
        if !self.books_read(object).by_object.contains_key(&object) {
            return false;
        }
        let held = self.books(object).remove(object);
        if let Some((address, len)) = held {
            super::copies::none_left_in(address, len);
            self.changed.other(address, len);
            self.space.let_go(address, len);
        }
        held.is_some()
    }

    /// Streamed memory goes back: the buffers that lie in it are gone, whatever becomes of their objects.
    pub(crate) fn streamed_out(&self, address: u64, len: u64) {
        let range_end = address + len.max(1);
        super::copies::none_left_in(address, len.max(1));
        let mut gone: Vec<(u64, u64)> = Vec::new();
        for shard in &self.books {
            let mut b = shard.write().unwrap_or_else(|e| e.into_inner());
            let objects: Vec<usize> = b.by_address.range((address, 0)..(range_end, 0)).map(|((_, object), _)| *object).collect();
            gone.extend(objects.into_iter().filter_map(|o| b.remove(o)));
        }
        if self.in_place_len.load(Relaxed) != 0 {
            let mut both: Vec<(u64, u64)> = Vec::new();
            let mut remaining = 0usize;
            for shard in &self.in_place {
                let mut ip = shard.write().unwrap_or_else(|e| e.into_inner());
                both.extend(ip.extract_if(|_, (a, _)| a.wrapping_sub(address) < len.max(1)).map(|(_, bytes)| bytes));
                remaining += ip.len();
            }
            self.in_place_len.store(remaining, Relaxed);
            both.into_iter().for_each(|(address, len)| self.space.no_longer(address, len));
        }
        self.counts.streamed_out.fetch_add(gone.len() as u64, Relaxed);
        for (address, len) in gone {
            self.changed.other(address, len);
            self.space.let_go(address, len);
        }
    }

    /// Every buffer there is, by address: its bytes, bind and memory flags, whether the card reads the title's own memory there, and for those
    /// that are meant to be read there what the system says of that memory.
    ///
    /// # Safety
    /// The engine makes and releases no buffer meanwhile (else a line is wrong).
    pub(crate) unsafe fn all(&self) -> String {
        let mut all: Vec<(u64, u64, usize, bool)> = Vec::new();
        for shard in &self.books {
            let b = shard.read().unwrap_or_else(|e| e.into_inner());
            all.extend(b.by_object.iter().map(|(&o, &(a, len))| (a, len, o, false)));
        }
        for shard in &self.in_place {
            let ip = shard.read().unwrap_or_else(|e| e.into_inner());
            all.extend(ip.iter().map(|(&o, &(a, len))| (a, len, o, true)));
        }
        all.sort_unstable();
        let mut text = String::new();
        for (address, len, object, meant) in all {
            // SAFETY: the caller's: an object that is alive.
            let s = unsafe { Seen::at(object) };
            let there = self.space.pointer(address) == Some(address as *mut u8);
            text += &format!("{address:#x} +{len:#x} object {object:#x} bind {:#x} flags {:#x} {}", s.bind, s.flags, if there { "title" } else { "card" });
            if meant {
                let mut m = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: a plain query into our own structure.
                unsafe { VirtualQuery(Some(address as *const _), &mut m, size_of_val(&m)) };
                text += &format!(
                    " MEANT allocation {:#x} region {:#x} +{:#x} protect {:#x} type {:#x}",
                    m.AllocationBase as usize, m.BaseAddress as usize, m.RegionSize, m.Protect.0, m.Type.0
                );
            }
            text.push('\n');
        }
        text
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let held = self.books_count();
        let unfit_top = self.unfit.top_summary();
        let unfit_note = if unfit_top.is_empty() {
            String::new()
        } else {
            format!(" gw_put={:.1}ms unfit_top=[{unfit_top}]", n(&c.gw_put_us) as f64 / 1000.0)
        };
        let written_note = super::written::line().map_or(String::new(), |l| format!(" {l}"));
        let copies_note = super::copies::line();
        format!(
            "buffers: {} made ({} shown in place, {} beside memory of the card's, {} in the frames' data, {} without memory), {} gone, {} streamed out, {held} held; {} unlocks ({} of a part, {} in place), \
             {} filled; {} MiB copied, {:.1} ms ({}{unfit_note}{written_note}; {copies_note}); {:?}",
            n(&c.made),
            n(&c.shown),
            n(&c.beside),
            n(&c.framed),
            n(&c.nowhere),
            n(&c.gone),
            n(&c.streamed_out),
            n(&c.unlocks),
            n(&c.parts),
            n(&c.in_place_unlocks),
            n(&c.filled),
            n(&c.bytes) >> 20,
            n(&c.microseconds) as f64 / 1000.0,
            self.changed.line(),
            self.whys.lock().unwrap_or_else(|e| e.into_inner()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    /// Memory at an address of the title's, for good.
    fn memory(at: usize, bytes: usize) -> usize {
        // SAFETY: a plain reservation of our own.
        let p = unsafe { VirtualAlloc(Some(at as *const _), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_eq!(p, at, "the place is free");
        p
    }

    fn put<T>(at: usize, value: T) {
        // SAFETY: memory of the test's.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    /// An engine's buffer: its bytes' address, count, stride, bind and memory flags.
    fn object(address: usize, count: u32, stride: u16, bind: u16, flags: u16) -> Box<[u64; 9]> {
        let o = Box::new([0u64; 9]);
        let at = o.as_ptr() as usize;
        put(at + 8, count);
        put(at + 0xc, stride);
        put(at + 0xe, bind);
        put(at + 0x10, flags);
        put(at + 0x18, address);
        o
    }

    fn lock(pointer: usize, object: usize, part: [u64; 2], mode: u8) -> Box<[u64; 8]> {
        let l = Box::new([0u64; 8]);
        let at = l.as_ptr() as usize;
        put(at, pointer);
        put(at + 0x20, part);
        put(at + 0x30, object);
        put(at + 0x3c, mode);
        l
    }

    #[test]
    fn unfit_stats_ranks_largest_buckets_lock_free() {
        let stats = UnfitStats::default();
        stats.record(0x0, 0x2, 0, 0, 4 << 20);
        stats.record(0x10, 0x0, 1, 0, 12 << 20);
        stats.record(0x10, 0x0, 1, 0, 8 << 20);
        stats.record(0x8, 0x3, 2, 0, 6 << 20);
        assert_eq!(
            stats.top_summary(),
            "b=0x10/f=0x0/bindhi=20MiB/2x, b=0x8/f=0x3/coherent=6MiB/1x, b=0x0/f=0x2/bind0=4MiB/1x"
        );
    }

    #[test]
    fn bytes_with_a_page_missing_are_not_read() {
        const AT: usize = 0x9_4e00_0000;
        const BYTES: usize = 4 * GRANULE as usize;
        // Memory behind the first, the second and the fourth page.
        // SAFETY: plain reservations of our own.
        unsafe {
            assert_eq!(VirtualAlloc(Some(AT as *const _), BYTES, MEM_RESERVE, PAGE_READWRITE) as usize, AT, "the place is free");
            for page in [0, 1, 3] {
                assert!(!VirtualAlloc(Some((AT + page * GRANULE as usize) as *const _), GRANULE as usize, MEM_COMMIT, PAGE_READWRITE).is_null());
            }
        }
        let (at, page) = (AT as u64, GRANULE);
        for (from, len, there) in [
            (0, 1, true),
            (0, 2 * page, true),
            (page - 1, 2, true),
            (8, 2 * page - 8, true),
            (8, 2 * page - 7, false),
            (2 * page - 1, 1, true),
            (2 * page - 1, 2, false),
            (2 * page, 16, false),
            (page, 3 * page, false),
            (3 * page, page, true),
            (3 * page + 5, page, false),
        ] {
            assert_eq!(readable(at + from, len), there, "{from:#x} +{len:#x}");
        }
        assert!(!readable(0x10, 16));
    }

    #[test]
    fn the_card_has_what_the_processor_wrote_as_long_as_the_buffer_lives() {
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_4000_0000;
        let m = memory(AT, 1 << 20);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let (told, went) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let buffers = Buffers::new(space.clone(), {
            let told = told.clone();
            Box::new(move |record| told.lock().unwrap().push(record))
        }, {
            let went = went.clone();
            Box::new(move |address, len| went.lock().unwrap().push((address, len)))
        });
        // SAFETY: the card's memory behind an address the test has backed.
        let on_card = |at: usize| unsafe { space.pointer(at as u64).expect("memory of the card's").cast::<u32>().read_unaligned() };
        let at = |o: &Box<[u64; 9]>| o.as_ptr() as usize;

        // Made with bytes in it, 20 of them rounded up to 32 (vertices).
        put(m + 0x100, [1u32, 2, 3, 4, 5]);
        let a = object(m + 0x100, 5, 4, 1, 0);
        // SAFETY: objects and locks of the test's, here and below.
        unsafe { buffers.created(at(&a)) };
        assert_eq!([0, 4, 16].map(|i| on_card(m + 0x100 + i)), [1, 2, 5]);
        assert_eq!(buffers.books(at(&a)).by_object[&at(&a)], ((m + 0x100) as u64, 32));
        // Written again, but the lock says only which part; then all of it; a lock to read changes nothing.
        put(m + 0x100, [10u32, 20, 30, 40, 50]);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [4, 12], 2).as_ptr() as usize) };
        assert_eq!([0, 4, 8, 12].map(|i| on_card(m + 0x100 + i)), [1, 20, 30, 4]);
        put(m + 0x100, [11u32, 21]);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [0, 0], 1).as_ptr() as usize) };
        assert_eq!(on_card(m + 0x100), 1);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [0, 0], 2).as_ptr() as usize) };
        assert_eq!([0, 4, 8].map(|i| on_card(m + 0x100 + i)), [11, 21, 30]);
        // Without a lock.
        put(m + 0x100, 12u32);
        unsafe { buffers.filled(at(&a)) };
        assert_eq!(on_card(m + 0x100), 12);

        // Memory both write is shown in place, if it was opened when it was new: nothing is copied, nothing is held.
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let new = pieces::new(1 << 20, 0).expect("a piece") + 0x2_0000;
        let b = object(new, 64, 4, 0, 2);
        unsafe { buffers.created(at(&b)) };
        put(new, 77u32);
        assert_eq!((on_card(new), space.pointer(new as u64).unwrap() as usize), (77, new));
        // Unlocking an in-place buffer fast-skips without inflating bytes copied or unfit counters.
        let before_bytes = buffers.counts.bytes.load(Relaxed);
        let before_unfit = buffers.changed.unfit.load(Relaxed);
        unsafe { buffers.unlocked(lock(new, at(&b), [0, 0], 2).as_ptr() as usize) };
        assert_eq!(buffers.counts.in_place_unlocks.load(Relaxed), 1);
        assert_eq!(buffers.counts.bytes.load(Relaxed), before_bytes);
        assert_eq!(buffers.changed.unfit.load(Relaxed), before_unfit);
        // Streamed memory was not: a copy when it is made and whenever the engine has filled it, and Windows gets the page back.
        let dents = object(m + 0x8_0000, 16, 4, 1, 2);
        put(m + 0x8_0000, 70u32);
        unsafe { buffers.created(at(&dents)) };
        put(m + 0x8_0000, 71u32);
        assert_eq!((space.is_shown((m + 0x8_0000) as u64), on_card(m + 0x8_0000)), (false, 70));
        unsafe { buffers.filled(at(&dents)) };
        assert_eq!((on_card(m + 0x8_0000), space.opened_by_address()), (71, 0));
        buffers.released(at(&dents));
        // SAFETY: memory of the test's that nobody has any more.
        unsafe { VirtualFree((m + 0x8_0000) as *mut _, 0x1_0000, MEM_DECOMMIT) }.expect("the page goes back");
        // Shown because a view of it came first: the buffer has the card's memory all the same, and who has views of it is told.
        let early = (m + 0x5_0000) as u64;
        assert_eq!(space.show(early, 64, Wants::Perhaps), Ok(true));
        let f = object(m + 0x5_0000, 16, 4, 0, 0);
        put(m + 0x5_0000, 8u32);
        unsafe { buffers.created(at(&f)) };
        assert_eq!((space.is_shown(early), on_card(m + 0x5_0000), std::mem::take(&mut *went.lock().unwrap())), (false, 8, vec![(early, 64)]));
        put(m + 0x5_0000, 9u32);
        assert_eq!(on_card(m + 0x5_0000), 8);
        buffers.released(at(&f));
        // The one both use goes, and nobody needs the title's memory there any more; made again it does.
        assert!(!space.may_go(new as u64));
        buffers.released(at(&b));
        assert!(space.may_go(new as u64));
        unsafe { buffers.created(at(&b)) };
        unsafe { buffers.created(at(&b)) };
        buffers.released(at(&b));
        assert!(space.may_go(new as u64) && went.lock().unwrap().is_empty());
        // Beside memory of the card's it gets a copy like the others.
        put(m + 0x200, 5u32);
        let c = object(m + 0x200, 4, 4, 0, 3);
        unsafe { buffers.created(at(&c)) };
        put(m + 0x200, 6u32);
        assert_eq!(on_card(m + 0x200), 5);
        unsafe { buffers.unlocked(lock(m + 0x200, at(&c), [0, 0], 2).as_ptr() as usize) };
        assert_eq!(on_card(m + 0x200), 6);

        // Constants: the record is passed on.
        let d = object(m + 0x3000, 4, 16, CONSTANTS, 0);
        put(at(&d) + 0x38, 0x1234usize);
        unsafe { buffers.created(at(&d)) };
        assert_eq!(*told.lock().unwrap(), [0x1234]);

        // Gone: by the engine's word, by streaming, and because the object was made again.
        let far = memory(AT + (32 << 20), 1 << 20);
        buffers.released(at(&a));
        buffers.released(at(&a));
        put(at(&d) + 0x18, far);
        unsafe { buffers.created(at(&d)) };
        assert_eq!(buffers.book_by_address_keys(), [((m + 0x200) as u64, at(&c)), (far as u64, at(&d))]);
        assert!(space.backed(far as u64, 64));
        buffers.streamed_out(far as u64, 0x1000);
        assert_eq!(buffers.books_count(), 1);
        buffers.released(at(&d));
        // (The memory goes some frames later, and only what nobody holds.)
        (0..10).for_each(|_| space.frame());
        assert!(space.backed((m + 0x200) as u64, 16) && !space.backed(far as u64, 16));
        // GPU-write-tracked diffing for 0x88 / 0x108 / 0x188 buffers:
        // clean CPU-written UAV/CopyDst buffers spare unchanged bytes after warmup, and once
        // `space.mark_gpu_written` fires on any granule of the buffer, diffing stops immediately
        // and the full CPU upload overwrites any GPU modifications cleanly.
        let uav_addr = m + 0x9_0000;
        let uav_len = 32_768usize;
        for i in 0..(uav_len / 4) {
            put(uav_addr + i * 4, 0xCAFE_0000u32 + i as u32);
        }
        let uav = object(uav_addr, (uav_len / 4) as u32, 4, 0x188, 0x168d);
        unsafe { buffers.created(at(&uav)) };
        let spared_before = buffers.changed.spared.load(Relaxed);
        for _ in 0..4 {
            unsafe { buffers.unlocked(lock(uav_addr, at(&uav), [0, 0], 2).as_ptr() as usize) };
        }
        assert!(buffers.changed.spared.load(Relaxed) >= spared_before + uav_len as u64, "clean 0x188 buffer should spare unchanged bytes");
        // Simulate a GPU shader modifying the card's copy while CPU bytes stay unchanged,
        // and mark the buffer GPU-written (as Views::buffer / Recorder / Transfer does).
        unsafe { space.pointer(uav_addr as u64).unwrap().cast::<u32>().write_unaligned(0xDEAD_BEEF) };
        space.mark_gpu_written((uav_addr + 0x4000) as u64, 4, Space::GPU_SRC_UAV_VIEW);
        assert!(space.any_gpu_written(uav_addr as u64, uav_len as u64));
        assert_eq!(space.gpu_written_mask(uav_addr as u64, uav_len as u64), Space::GPU_SRC_UAV_VIEW);
        let unfit_before = buffers.changed.unfit.load(Relaxed);
        unsafe { buffers.unlocked(lock(uav_addr, at(&uav), [0, 0], 2).as_ptr() as usize) };
        assert_eq!(on_card(uav_addr), 0xCAFE_0000, "GPU-written buffer must upload full CPU bytes");
        assert_eq!(buffers.changed.unfit.load(Relaxed), unfit_before + uav_len as u64);
        assert!(buffers.unfit.top_summary().contains("gpu_written(gw=0x1)"), "{}", buffers.unfit.top_summary());
        buffers.released(at(&uav));

        // An object whose memory cannot be read has some on the card all the same.
        let e = object(AT + (64 << 20), 4, 4, 0, 0);
        unsafe { buffers.created(at(&e)) };
        assert_eq!(buffers.whys.lock().unwrap().keys().cloned().collect::<Vec<_>>(), ["memory the processor cannot read"]);
        assert!(gpu.complaints().is_empty());
    }
}

//! Descriptor tables as the title describes them: what a table bound by
//! address holds, told where the title makes it.
//!
//! The title's unit is the fill. A flush that needs a table allocates it in
//! the context's transient page, fills it whole in one call
//! (`descriptor_table_fill`, `cctx_descriptor_table_fill_impl`: the table's
//! address and its layout) and binds it in the same call, on the same
//! thread. Nothing writes the table after the fill, and a table bound again
//! with no fill is the same table: the title forgets its cached tables at
//! every list begin and kick.
//! The front end detours both fill functions; after the
//! title's own fill each leaves a note for its thread ([`filled`]), which
//! the bind call of that very address takes ([`noted`]).
//!
//! The persistent tables of the title's global blocks are bound by address
//! with no fill before the bind. Each is a table object made once at the
//! title's init with its address and its layout (the same layout type), and
//! the objects stand in one array of the title's, read here once the title
//! has made them ([`persistent`]). Their entries are written only through
//! the device's `CopyDescriptorsSimple` (`crate::descriptor::copy_simple`),
//! which tells each write here ([`written`]): a table's count of writes is
//! what a list built from it stands under.
//!
//! A bind call's address is so described in one of two ways or not at all
//! ([`Described`]); the lists made from a description are `crate::draw`'s
//! (`State::table_lists`), which drops a draw that reads a table nothing
//! described: there is no derivation from title memory to fall back on.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{self, Relaxed},
};
use std::sync::{Mutex, OnceLock};

/// What describes a table bound by address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Described {
    /// Nothing: not the table of the thread's last fill, not a persistent
    /// table.
    #[default]
    None,
    /// The table of a fill, with the layout the fill was given (title data,
    /// `rage_desc_table_layout`).
    Transient(u64),
    /// Persistent table `i` of the title's array.
    Persistent(u32),
}

/// An entry's class in a layout: its run of words (shader resource views,
/// unordered access views, constant buffer views), in the order the title
/// lays them out. An entry of [`entries`] is its index in the table with
/// the class at [`CLASS_SHIFT`].
pub(crate) const SRV: u32 = 0;
pub(crate) const UAV: u32 = 1;
pub(crate) const CBV: u32 = 2;
pub(crate) const CLASS_SHIFT: u32 = 16;
/// The entry's index in the table.
pub(crate) const INDEX: u32 = 0xFFFF;

thread_local! {
    /// The thread's last fill no bind has taken: the table's address and
    /// its layout (0: none).
    static NOTE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// The title has filled the table at `table` (its CPU address, which is the
/// address its bind passes: the layer's heaps have one address for the CPU
/// and the GPU) whole, as `layout` lays it out. Called by the front end's
/// detour of each fill function after the function returned, on the thread
/// that filled; a fill with no bind after it (a table of no slots on a
/// compute flush) leaves a note the next fill replaces.
///
/// The transient fill reads the shader resource views' words by the count
/// at +11 and the unordered access views' by +13; the persistent tables'
/// writer adds +10 and +12 to those runs. A transient layout with either
/// set would be read in the wrong words by the title's own fill: counted,
/// and the first said.
pub fn filled(table: u64, layout: u64) {
    add(N::Fills, 1);
    if layout != 0 {
        // SAFETY: the layout the title's fill has just read, title data.
        let [a, b] = unsafe { [((layout + 10) as *const u8).read(), ((layout + 12) as *const u8).read()] };
        if a | b != 0 {
            add(N::OddLayouts, 1);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    layout = format_args!("{layout:#x}"),
                    "descriptor tables: a transient table's layout has bytes +10 or +12 set, which its fill does not read \
                     (said once; counted)"
                )
            });
        }
    }
    NOTE.set((table, layout));
}

/// The layout of the calling thread's last fill, if it filled the table at
/// `table`, which the thread binds now: the note is taken. A table with a
/// note is a table just filled, whatever was bound at its address before.
pub(crate) fn noted(table: u64) -> Option<u64> {
    let (at, layout) = NOTE.get();
    (at == table && layout != 0).then(|| {
        NOTE.set((0, 0));
        layout
    })
}

/// What describes `table`, bound with no fill of the calling thread's
/// before it: the persistent table at that address, else nothing.
pub(crate) fn unfilled(table: u64) -> Described {
    persistent().and_then(|p| p.at(table)).map_or(Described::None, Described::Persistent)
}

/// Reads the 8-byte header of a title `rage_desc_table_layout` at `layout + 8`
/// (`count: u16`, `u8@10`, `n_srv@11`, `u8@12`, `n_uav@13`, `u8@14`, `n_cbv@15`)
/// in a single load so callers can validate cached entries in O(1).
#[inline]
pub(crate) fn layout_header(layout: u64) -> u64 {
    // SAFETY: a layout the title's fill or table object names, title data that
    // lives as long as the program or the object using it (at least 24 bytes).
    unsafe { ((layout + 8) as *const u64).read_unaligned() }
}

const LAYOUT_CACHE_SLOTS: usize = 256;

struct CachedLayout {
    layout: u64,
    hdr: u64,
    persistent: bool,
    count: u32,
    entries: Box<[u32]>,
}

thread_local! {
    static LAYOUT_CACHE: RefCell<Vec<Option<CachedLayout>>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn layout_cache_idx(layout: u64) -> usize {
    (((layout >> 4) ^ (layout >> 12)) as usize) & (LAYOUT_CACHE_SLOTS - 1)
}

/// The size in slots of the table `described` describes, with its entries
/// put into `out` (each its index in the table, its class at
/// [`CLASS_SHIFT`]), read from its layout now (or served from the per-thread
/// layout cache when the layout pointer and 8-byte header match). None for no
/// description or no layout. An entry at or past the table's size is left out
/// (said once).
pub(crate) fn entries(described: Described, out: &mut Vec<u32>) -> Option<u32> {
    let (layout, persistent) = match described {
        Described::None => return None,
        Described::Transient(layout) => (layout, false),
        Described::Persistent(i) => (*persistent()?.layouts.get(i as usize)?, true),
    };
    if layout == 0 {
        return None;
    }
    let hdr = layout_header(layout);
    let slot_idx = layout_cache_idx(layout);
    let cached = LAYOUT_CACHE.with(|cell| {
        let cache = cell.borrow();
        if let Some(Some(hit)) = cache.get(slot_idx)
            && hit.layout == layout
            && hit.persistent == persistent
            && hit.hdr == hdr
        {
            out.extend_from_slice(&hit.entries);
            return Some(hit.count);
        }
        None
    });
    if let Some(count) = cached {
        static HB_CACHE: AtomicBool = AtomicBool::new(false);
        if !HB_CACHE.load(Relaxed) && !HB_CACHE.swap(true, Relaxed) {
            tracing::info!("tablefill: per-thread cached layout entries active");
        }
        return Some(count);
    }
    let count = u32::from(hdr as u16);
    let byte = |shift: u32| -> u32 { ((hdr >> shift) & 0xFF) as u32 };
    // The runs as the title's code that fills such a table reads them:
    // bytes 10,11,12,13,15 sit at bit offsets 16,24,32,40,56 in `hdr`.
    let runs = if persistent {
        [(SRV, byte(16) + byte(24)), (UAV, byte(32) + byte(40)), (CBV, byte(56))]
    } else {
        [(SRV, byte(24)), (UAV, byte(40)), (CBV, byte(56))]
    };
    let start_len = out.len();
    let mut at = layout + 24;
    out.reserve(runs.iter().map(|r| r.1 as usize).sum());
    for (class, n) in runs {
        for _ in 0..n {
            // SAFETY: as above, the layout's words.
            let word = unsafe { (at as *const u32).read_unaligned() };
            at += 4;
            let k = word >> 16 & 0x3FF;
            if k >= count {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        layout = format_args!("{layout:#x}"),
                        k,
                        count,
                        "descriptor tables: a layout names an entry past the table's size; left out (said once)"
                    )
                });
                continue;
            }
            out.push(k | class << CLASS_SHIFT);
        }
    }
    let built_slice: Box<[u32]> = out[start_len..].into();
    LAYOUT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.is_empty() {
            cache.resize_with(LAYOUT_CACHE_SLOTS, || None);
        }
        cache[slot_idx] = Some(CachedLayout { layout, hdr, persistent, count, entries: built_slice });
    });
    Some(count)
}

/// The front end's place of the title's array of persistent table objects
/// ([`persistent_tables`]): the array's address, its count, the address of
/// the byte that says they are made, and in an object the offsets of the
/// layout pointer and of the table's address.
static OBJECTS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

/// Where the title keeps its persistent tables: `count` pointers from
/// `array` to table objects, each with its layout pointer at `layout_at`
/// (the low two bits the table's root index) and its table's address at
/// `table_at`; an object is null for a block that has no layout. The title
/// makes them all in one call at its init and then sets the byte at `made`:
/// the array is read once that byte is set. Called by the front end before
/// the title runs.
pub fn persistent_tables(array: usize, count: usize, made: usize, layout_at: usize, table_at: usize) {
    for (slot, value) in OBJECTS.iter().zip([array, count, made, layout_at, table_at]) {
        slot.store(value, Relaxed);
    }
}

/// One persistent table.
#[derive(Clone, Copy)]
struct Table {
    start: u64,
    end: u64,
    index: u32,
}

/// Cache-line-isolated write counter for one persistent table so title-thread
/// descriptor writes (`written`) never false-share with `larp-list` workers
/// reading adjacent tables' counters in `draw::State::stand`.
#[repr(align(64))]
struct PaddedWrite(AtomicU64);

/// 256-byte (8-descriptor-slot) granularity for `Persistent::bits`.
const BITMAP_SHIFT: u32 = 8;
/// Cap the occupancy bitmap at 64 KiB (128 MiB address span).
const MAX_BITMAP_SPAN: u64 = 128 << 20;

thread_local! {
    /// Per-thread 1-slot MRU cache `(start, end, index)` for sequential
    /// `CopyDescriptorsSimple` writes targeting the same persistent table.
    static LAST_PERSISTENT: Cell<(u64, u64, u32)> = const { Cell::new((0, 0, 0)) };
}

/// The persistent tables, by address, and by its index in the title's
/// array each one's layout (0: no table there) and count of writes.
struct Persistent {
    tables: Vec<Table>,
    layouts: Box<[u64]>,
    writes: Box<[PaddedWrite]>,
    /// The first table's start and the last one's end.
    low: u64,
    high: u64,
    /// True when sorted `tables` are strictly pairwise disjoint (`w[0].end <= w[1].start`),
    /// gating the O(1) `LAST_PERSISTENT` single-table MRU fast path and `partition_point` seek.
    disjoint: bool,
    /// 256-byte-block occupancy bitmap over `[low, high)` (empty if the span
    /// exceeds [`MAX_BITMAP_SPAN`]), rejecting non-persistent writes in O(1).
    bits: Box<[u64]>,
}

impl Persistent {
    fn build(mut tables: Vec<Table>, layouts: Box<[u64]>, count: usize) -> Self {
        tables.sort_by_key(|t| t.start);
        let disjoint = tables.windows(2).all(|w| w[0].end <= w[1].start);
        let (low, high) = (
            tables.first().map_or(0, |t| t.start),
            tables.iter().map(|t| t.end).max().unwrap_or(0),
        );
        let bits = if !tables.is_empty() && high > low && high - low <= MAX_BITMAP_SPAN {
            let blocks = ((high - low - 1) >> BITMAP_SHIFT) as usize + 1;
            let mut bits = vec![0u64; blocks.div_ceil(64)].into_boxed_slice();
            for t in &tables {
                if t.end <= t.start {
                    continue;
                }
                let b0 = ((t.start - low) >> BITMAP_SHIFT) as usize;
                let b1 = ((t.end - 1 - low) >> BITMAP_SHIFT) as usize;
                let w0 = b0 >> 6;
                let w1 = b1 >> 6;
                let first_mask = !0u64 << (b0 & 63);
                let last_mask = !0u64 >> (63 - (b1 & 63));
                if w0 == w1 {
                    bits[w0] |= first_mask & last_mask;
                } else {
                    bits[w0] |= first_mask;
                    for w in &mut bits[w0 + 1..w1] {
                        *w = !0u64;
                    }
                    bits[w1] |= last_mask;
                }
            }
            bits
        } else {
            Box::default()
        };
        let writes = (0..count).map(|_| PaddedWrite(AtomicU64::new(0))).collect();
        Persistent { tables, layouts, writes, low, high, disjoint, bits }
    }

    /// The index of the table that begins at `table`.
    fn at(&self, table: u64) -> Option<u32> {
        let i = self.tables.partition_point(|t| t.start < table);
        self.tables.get(i).filter(|t| t.start == table).map(|t| t.index)
    }

    /// The count of writes into persistent table `i` so far (`Acquire` pairs
    /// with `Release` in `written` so readers observe committed descriptors).
    #[inline]
    fn writes_count(&self, i: u32) -> u64 {
        self.writes.get(i as usize).map_or(0, |w| w.0.load(Ordering::Acquire))
    }

    /// O(1) conservative bitmap test for whether `[dst, end)` (already checked
    /// to intersect `[self.low, self.high)`) may overlap any persistent table.
    #[inline]
    fn may_overlap(&self, dst: u64, end: u64) -> bool {
        if self.bits.is_empty() {
            return true;
        }
        let c_start = dst.max(self.low);
        let c_end = end.min(self.high);
        let b0 = ((c_start - self.low) >> BITMAP_SHIFT) as usize;
        let b1 = ((c_end - 1 - self.low) >> BITMAP_SHIFT) as usize;
        if b0 == b1 {
            return (self.bits[b0 >> 6] & (1u64 << (b0 & 63))) != 0;
        }
        let w0 = b0 >> 6;
        let w1 = b1 >> 6;
        let first_mask = !0u64 << (b0 & 63);
        let last_mask = !0u64 >> (63 - (b1 & 63));
        if w0 == w1 {
            return (self.bits[w0] & (first_mask & last_mask)) != 0;
        }
        if (self.bits[w0] & first_mask) != 0 || (self.bits[w1] & last_mask) != 0 {
            return true;
        }
        self.bits[w0 + 1..w1].iter().any(|&w| w != 0)
    }

    /// Visits every persistent table intersecting `[dst, end)` and returns
    /// `(start, end, index)` if tables are pairwise disjoint and a single table
    /// fully contains `[dst, end)`.
    #[inline]
    fn visit_overlapping(&self, dst: u64, end: u64, mut f: impl FnMut(&Table)) -> Option<(u64, u64, u32)> {
        let from = if self.disjoint {
            self.tables.partition_point(|t| t.start <= dst).saturating_sub(1)
        } else {
            0
        };
        let mut contained = None;
        for t in self.tables[from..].iter().take_while(|t| t.start < end) {
            if t.end > dst {
                f(t);
                if self.disjoint && t.start <= dst && end <= t.end {
                    contained = Some((t.start, t.end, t.index));
                }
            }
        }
        contained
    }

    #[cfg(test)]
    fn written_range(&self, dst: u64, len: u64) {
        if len == 0 {
            return;
        }
        let end = dst.saturating_add(len);
        if end <= self.low || dst >= self.high || !self.may_overlap(dst, end) {
            return;
        }
        let _ = self.visit_overlapping(dst, end, |t| {
            self.writes[t.index as usize].0.fetch_add(1, Ordering::Release);
        });
    }
}

static PERSISTENT: OnceLock<Persistent> = OnceLock::new();

/// The persistent tables, read from the title's array once the title has
/// made its objects; none before (or without the front end's place of it).
fn persistent() -> Option<&'static Persistent> {
    if let Some(p) = PERSISTENT.get() {
        return Some(p);
    }
    let [array, count, made, layout_at, table_at] = OBJECTS.each_ref().map(|a| a.load(Relaxed));
    // SAFETY: a byte of the title's image, which the front end placed.
    if array == 0 || count == 0 || made == 0 || unsafe { (made as *const u8).read_volatile() } == 0 {
        return None;
    }
    let mut tables = Vec::with_capacity(count);
    let mut layouts = vec![0u64; count].into_boxed_slice();
    for i in 0..count {
        // SAFETY: the title's array of `count` pointers, in its image.
        let object = unsafe { ((array + 8 * i) as *const usize).read_volatile() };
        if object == 0 {
            continue;
        }
        // SAFETY: a table object the title made, which lives until its
        // shutdown.
        let (layout, start) = unsafe {
            (((object + layout_at) as *const u64).read() & !3, ((object + table_at) as *const u64).read())
        };
        if layout == 0 || start == 0 {
            continue;
        }
        // SAFETY: the object's layout, title data.
        let slots = u64::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
        layouts[i] = layout;
        tables.push(Table {
            start,
            end: start.saturating_add(32u64.saturating_mul(slots)),
            index: i as u32,
        });
    }
    let p = PERSISTENT.get_or_init(|| Persistent::build(tables, layouts, count));
    static HB_FILTER: AtomicBool = AtomicBool::new(false);
    if !HB_FILTER.load(Relaxed) && !HB_FILTER.swap(true, Relaxed) {
        tracing::info!(
            tables = p.tables.len(),
            disjoint = p.disjoint,
            bitmap_bytes = p.bits.len() * 8,
            span_kb = p.high.saturating_sub(p.low) >> 10,
            "tablefill: O(1) bitmap filter, disjoint-guarded TLS MRU, Acquire/Release, and 64B-padded writes active"
        );
    }
    tracing::debug!(
        tables = p.tables.len(),
        "descriptor tables: the persistent ones read from the title's table objects, {:#x} to {:#x}",
        p.low,
        p.high
    );
    Some(p)
}

/// The count of writes into persistent table `i` so far.
#[inline]
pub(crate) fn writes(i: u32) -> u64 {
    PERSISTENT.get().map_or(0, |p| p.writes_count(i))
}

/// The device is about to write the view descriptors `[dst, dst + len)`
/// (bytes): in a rewrite of a global table, each persistent table they meet is
/// kept from draws until the rewrite ends.
#[inline]
pub(crate) fn will_write(dst: u64, len: u64) {
    if !crate::list::tables_rewriting() || len == 0 {
        return;
    }
    let end = dst.saturating_add(len);
    let (ms, me, mi) = LAST_PERSISTENT.get();
    if ms < me && dst >= ms && end <= me {
        crate::list::table_writing(mi);
        return;
    }
    will_write_slow(dst, end);
}

#[inline(never)]
fn will_write_slow(dst: u64, end: u64) {
    // Read now if no draw has yet: else a run's first rewrite takes no lock.
    let Some(p) = persistent() else {
        return;
    };
    if end <= p.low || dst >= p.high || !p.may_overlap(dst, end) {
        return;
    }
    if let Some(hit) = p.visit_overlapping(dst, end, |t| crate::list::table_writing(t.index)) {
        LAST_PERSISTENT.set(hit);
    }
}

/// The device wrote the view descriptors `[dst, dst + len)` (bytes): each
/// persistent table it meets has its count of writes moved. Returns `true`
/// if at least one persistent table overlapped and had its generation bumped.
#[inline]
pub(crate) fn written(dst: u64, len: u64) -> bool {
    let Some(p) = PERSISTENT.get() else {
        return false;
    };
    if len == 0 {
        return false;
    }
    let end = dst.saturating_add(len);
    if end <= p.low || dst >= p.high {
        return false;
    }
    let (ms, me, mi) = LAST_PERSISTENT.get();
    if ms < me && dst >= ms && end <= me {
        // Release pairs with Acquire in `writes` so table readers observe
        // descriptor writes committed before the generation bump (#5556).
        p.writes[mi as usize].0.fetch_add(1, Ordering::Release);
        return true;
    }
    if !p.may_overlap(dst, end) {
        return false;
    }
    written_slow(p, dst, end)
}

#[inline(never)]
fn written_slow(p: &Persistent, dst: u64, end: u64) -> bool {
    let mut bumped = false;
    if let Some(hit) = p.visit_overlapping(dst, end, |t| {
        p.writes[t.index as usize].0.fetch_add(1, Ordering::Release);
        bumped = true;
    }) {
        LAST_PERSISTENT.set(hit);
    }
    bumped
}

/// What is counted of tables' lists, since the start.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    /// Fills noted ([`filled`]).
    Fills,
    /// Lists built, of transient and of persistent tables, and the entries
    /// in them.
    BuiltTransient,
    BuiltPersistent,
    Entries,
    /// Of those entries, the ones named by their bytes' place in the heap
    /// view (`crate::draw`'s `bytes_word`); and the views made of such
    /// bytes at a bind, for a stage whose program takes the entry's word as
    /// a slot alone, and those of them for a program that takes every entry
    /// of the table so (a replacement shader, a table reached at a place
    /// the code computes).
    Bytes,
    ByteViews,
    ByteViewsEvery,
    /// Binds that found their table's list standing with nothing owed by
    /// the entries their stage reads, and of them those with no entry of
    /// the list owed (no entry read).
    Found,
    Skipped,
    /// Binds that made entries their stage reads readable, and those
    /// entries.
    Worked,
    WorkedEntries,
    /// Standing lists whose entries were taken again (a record's staged
    /// slot may have moved), whose entries' work became owed again (the
    /// host list's bits of buffer views or of texture views emptied), and
    /// whose entries of buffer objects' copies' work did (a write lock on
    /// an object opened).
    Retaken,
    Emptied,
    Opened,
    /// Lists copied forward into the scratch chunk a bind reads.
    Copied,
    /// Transient lists built from the list of the fill before at their
    /// root slot (`crate::draw`'s `State::stand`): those lists, the entries
    /// they carried from it, and the lists that kept its place (no word
    /// changed).
    Carries,
    Carried,
    CarriesInPlace,
    /// Diagnostics builds' check: carried entries
    /// whose word was found again as a build finds it, and those found
    /// another.
    #[cfg(feature = "diagnostics")]
    CarryCompared,
    #[cfg(feature = "diagnostics")]
    CarryDifferent,
    /// Of the carried words a build finds another for, not counted
    /// different: a slot of a set of views of per-frame memory that ended
    /// (the list's word shows the same view until the list ends).
    #[cfg(feature = "diagnostics")]
    CarrySetEnded,
    /// Root arguments at a bind (`crate::draw`'s `Sent`): tables, views and
    /// blocks of constants sent to the host list, and those not sent as the
    /// list had them.
    RootTables,
    RootTablesSame,
    RootViews,
    RootViewsSame,
    RootConstants,
    RootConstantsSame,
    /// Draws and dispatches dropped for a table nothing described.
    Dropped,
    /// Fills whose layout has +10 or +12 set.
    OddLayouts,
}

const COUNTS: usize = N::OddLayouts as usize + 1;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// A thread's counts not yet in [`TOTAL`], and how many were added since
/// they last went there.
struct Local {
    counts: [Cell<u64>; COUNTS],
    adds: Cell<u32>,
}

thread_local! {
    static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; COUNTS], adds: Cell::new(0) } };
}

/// A thread's counts go to the total after this many additions.
const TOGETHER: u32 = 256;

/// Counts `by` of `n`. The recording threads count at every bind of every
/// table, so each counts for itself and adds to the total [`TOGETHER`] at a
/// time (a report is short of what its threads still hold: under that many
/// additions each); and only where a report is printed (a diagnostics
/// build, or with the card's time). What is rare and says a premise is
/// wrong is counted at once, always.
#[inline(always)]
pub(crate) fn add(n: N, by: u64) {
    if matches!(n, N::Dropped | N::OddLayouts) {
        TOTAL[n as usize].fetch_add(by, Relaxed);
        return;
    }
    if !(cfg!(feature = "diagnostics") || crate::cardzones::times()) {
        return;
    }
    add_slow(n, by);
}

#[cold]
#[inline(never)]
fn add_slow(n: N, by: u64) {
    LOCAL.with(|l| {
        let c = &l.counts[n as usize];
        c.set(c.get() + by);
        l.adds.set(l.adds.get() + 1);
        if l.adds.get() == TOGETHER {
            l.adds.set(0);
            for (total, mine) in TOTAL.iter().zip(&l.counts) {
                match mine.replace(0) {
                    0 => {}
                    v => {
                        total.fetch_add(v, Relaxed);
                    }
                }
            }
        }
    });
}

/// The counts since the last call with `seen`, per frame.
fn since(seen: &Mutex<[u64; COUNTS]>, frames: f64) -> [f64; COUNTS] {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    std::array::from_fn(|i| {
        let now = TOTAL[i].load(Relaxed);
        let n = now.wrapping_sub(seen[i]);
        seen[i] = now;
        n as f64 / frames
    })
}

/// The counts as a report's text.
fn text(v: &[f64; COUNTS]) -> String {
    let at = |n: N| v[n as usize];
    format!(
        "{:.0} fills noted; lists built {:.0} of transient tables, {:.0} of persistent ones ({:.0} entries, {:.0} of \
         them views named by their bytes' place in the heap view; {:.1} views made of such bytes for a stage whose program \
         takes the entry as a slot alone, {:.1} of them for a program that takes every entry of the table so); binds of a standing list: {:.0} with nothing owed by the entries their stage reads ({:.0} of them with no entry of the \
         list owed: none read), {:.0} that made {:.0} entries readable; {:.0} standing lists taken again (a staged slot \
         may have moved), {:.0} with their entries' work owed again (bits emptied), {:.0} with their buffer objects' \
         entries' work owed again (a write lock on an object opened); {:.1} lists copied forward into a bind's scratch \
         chunk; {:.1} draws or dispatches dropped for a table nothing described; {:.1} fills whose layout has +10 or +12 \
         set; {:.0} transient lists built from the list of the fill before at their root slot, {:.0} entries carried \
         from it, {:.0} of those lists in its place (no word changed); root arguments at a bind, sent and not sent as \
         the host list had them: tables {:.0} and {:.0}, views {:.0} and {:.0}, blocks of constants {:.0} and {:.0}{}",
        at(N::Fills),
        at(N::BuiltTransient),
        at(N::BuiltPersistent),
        at(N::Entries),
        at(N::Bytes),
        at(N::ByteViews),
        at(N::ByteViewsEvery),
        at(N::Found),
        at(N::Skipped),
        at(N::Worked),
        at(N::WorkedEntries),
        at(N::Retaken),
        at(N::Emptied),
        at(N::Opened),
        at(N::Copied),
        at(N::Dropped),
        at(N::OddLayouts),
        at(N::Carries),
        at(N::Carried),
        at(N::CarriesInPlace),
        at(N::RootTables),
        at(N::RootTablesSame),
        at(N::RootViews),
        at(N::RootViewsSame),
        at(N::RootConstants),
        at(N::RootConstantsSame),
        carry_check_text(v),
    )
}

/// The check's counts, for [`text`].
fn carry_check_text(_v: &[f64; COUNTS]) -> String {
    #[cfg(feature = "diagnostics")]
    return format!(
        "; check: {:.0} carried words compared with the word a build finds, {:.3} different, {:.3} more a slot of \
         an ended set of views of per-frame memory",
        _v[N::CarryCompared as usize],
        _v[N::CarryDifferent as usize],
        _v[N::CarrySetEnded as usize],
    );
    #[cfg(not(feature = "diagnostics"))]
    String::new()
}

/// The diagnostics report's line (`crate::descriptor::host::drawstat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::debug!("  descriptor tables from the title's fills per frame: {}", text(&since(&SEEN, frames)));
}

/// Behind the report of the card's time (`LARP_CARD_TIMES`): the counts
/// since the last report, `frames` being the frames of that time.
pub(crate) fn report(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::info!(
        "descriptor tables from the title's fills (LARP_CARD_TIMES), per frame over {frames:.0} frames: {}",
        text(&since(&SEEN, frames))
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_layout_entries_match_direct_parse_and_invalidate_on_header_change() {
        #[repr(C, align(8))]
        struct MockLayout {
            pad0: [u8; 8],
            count: u16,
            p_srv: u8,
            n_srv: u8,
            p_uav: u8,
            n_uav: u8,
            pad14: u8,
            n_cbv: u8,
            pad16: [u8; 8],
            words: [u32; 4],
        }
        let mut layout = MockLayout {
            pad0: [0; 8],
            count: 8,
            p_srv: 0,
            n_srv: 2,
            p_uav: 0,
            n_uav: 1,
            pad14: 0,
            n_cbv: 1,
            pad16: [0; 8],
            words: [1u32 << 16, 3u32 << 16, 5u32 << 16, 7u32 << 16],
        };
        let ptr = std::ptr::from_ref(&layout) as u64;
        let mut out1 = Vec::new();
        assert_eq!(entries(Described::Transient(ptr), &mut out1), Some(8));
        assert_eq!(out1, [1 | SRV << CLASS_SHIFT, 3 | SRV << CLASS_SHIFT, 5 | UAV << CLASS_SHIFT, 7 | CBV << CLASS_SHIFT]);

        // Second call serves from per-thread cache.
        let mut out2 = Vec::new();
        assert_eq!(entries(Described::Transient(ptr), &mut out2), Some(8));
        assert_eq!(out2, out1);

        // Mutating the layout header invalidates the cached slot cleanly.
        layout.n_cbv = 0;
        let ptr2 = std::ptr::from_ref(&layout) as u64;
        assert_eq!(ptr2, ptr);
        let mut out3 = Vec::new();
        assert_eq!(entries(Described::Transient(ptr2), &mut out3), Some(8));
        assert_eq!(out3, [1 | SRV << CLASS_SHIFT, 3 | SRV << CLASS_SHIFT, 5 | UAV << CLASS_SHIFT]);
    }

    #[test]
    fn persistent_bitmap_and_visit_match_brute_force_across_boundaries() {
        let base = 0x1_0000_0000u64;
        // Disjoint tables: tiny (32B), unaligned across 256B blocks, multi-word (>16 KiB), far apart.
        let raw_tables = vec![
            Table { start: base + 0x0000, end: base + 0x0020, index: 0 },
            Table { start: base + 0x01e0, end: base + 0x0440, index: 1 },
            Table { start: base + 0x5000, end: base + 0xa800, index: 2 },
            Table { start: base + 0x10000, end: base + 0x10100, index: 3 },
        ];
        let p = Persistent::build(raw_tables.clone(), vec![0; 4].into_boxed_slice(), 4);
        assert!(!p.bits.is_empty());
        assert_eq!(p.low, base);
        assert_eq!(p.high, base + 0x10100);

        let probes: &[(u64, u64)] = &[
            (base, 32),
            (base + 0x20, 32),      // immediately after table 0 (same 256B block, exact check rejects)
            (base + 0x100, 32),     // empty 256B block (bitmap rejects in O(1))
            (base + 0x1c0, 64),     // straddles into table 1
            (base + 0x200, 32),     // strictly inside table 1
            (base + 0x440, 0x4bc0), // exact gap between table 1 and table 2
            (base + 0x400, 0x5100), // spans table 1 + gap + table 2
            (base + 0x5000, 0x5800), // exact table 2 (multi-word bitmap)
            (base + 0xb000, 0x4000), // empty multi-word gap between table 2 and table 3
            (base + 0x10000, 0x100), // exact table 3
            (base, 0x20000),        // spans entire range and past high
        ];

        for &(dst, len) in probes {
            let end = dst + len;
            let expected: Vec<u32> = raw_tables
                .iter()
                .filter(|t| t.start < end && t.end > dst)
                .map(|t| t.index)
                .collect();
            let may = p.may_overlap(dst, end);
            if !expected.is_empty() {
                assert!(may, "bitmap false negative for {dst:#x}..{end:#x}");
            }
            let mut got = Vec::new();
            let contained = if may {
                p.visit_overlapping(dst, end, |t| got.push(t.index))
            } else {
                None
            };
            assert_eq!(got, expected, "overlap mismatch for {dst:#x}..{end:#x}");
            let expected_contained = raw_tables
                .iter()
                .find(|t| t.start <= dst && end <= t.end)
                .map(|t| (t.start, t.end, t.index));
            assert_eq!(contained, expected_contained, "contained mismatch for {dst:#x}..{end:#x}");
        }

        // Empty gaps strictly away from table 256-byte blocks must be rejected by bitmap directly.
        assert!(!p.may_overlap(base + 0x0500, base + 0x0520));
        assert!(!p.may_overlap(base + 0xb000, base + 0xf000));

        // Span > MAX_BITMAP_SPAN gracefully disables bitmap while keeping exact visit_overlapping.
        let wide = Persistent::build(
            vec![
                Table { start: base, end: base + 64, index: 0 },
                Table { start: base + MAX_BITMAP_SPAN + 0x1000, end: base + MAX_BITMAP_SPAN + 0x1040, index: 1 },
            ],
            vec![0; 2].into_boxed_slice(),
            2,
        );
        assert!(wide.bits.is_empty());
        assert!(wide.may_overlap(base + 0x1000, base + 0x1020));
        let mut wide_hits = Vec::new();
        wide.visit_overlapping(base + MAX_BITMAP_SPAN + 0x1000, base + MAX_BITMAP_SPAN + 0x1020, |t| {
            wide_hits.push(t.index)
        });
        assert_eq!(wide_hits, vec![1]);
    }

    #[test]
    fn written_guards_zero_length_u64_saturation_overlapping_tables_and_release_acquire() {
        use std::sync::Arc;
        use std::thread;

        // Zero-length and u64::MAX saturation safety (#5556).
        let p = Persistent::build(
            vec![
                Table { start: 0x1000, end: 0x1100, index: 1 },
                Table { start: u64::MAX - 0x40, end: u64::MAX - 0x10, index: 0 },
            ],
            vec![0xdead_0001, 0xdead_0002].into_boxed_slice(),
            2,
        );
        assert!(p.disjoint);
        p.written_range(0x1000, 0);
        assert_eq!(p.writes_count(1), 0);
        p.written_range(u64::MAX - 0x20, 0x100);
        assert_eq!(p.writes_count(0), 1);
        assert_eq!(p.writes_count(1), 0);
        p.written_range(u64::MAX - 0x10, 0x100);
        assert_eq!(p.writes_count(0), 1);

        // Non-disjoint overlapping tables disable single-table MRU caching and visit every overlap.
        let overlap = Persistent::build(
            vec![
                Table { start: 0x2000, end: 0x2400, index: 0 },
                Table { start: 0x2100, end: 0x2200, index: 1 },
            ],
            vec![0; 2].into_boxed_slice(),
            2,
        );
        assert!(!overlap.disjoint);
        let mut hits = Vec::new();
        let mru = overlap.visit_overlapping(0x2120, 0x2140, |t| hits.push(t.index));
        assert!(mru.is_none(), "overlapping tables must never populate single-table MRU");
        assert_eq!(hits, vec![0, 1]);

        // Release/Acquire visibility between written_range and writes_count (#5556).
        let shared = Arc::new(Persistent::build(
            vec![Table { start: 0x4000, end: 0x4200, index: 0 }],
            vec![0xdead_0001].into_boxed_slice(),
            1,
        ));
        let descriptor = Arc::new(AtomicU64::new(0));
        let p_writer = Arc::clone(&shared);
        let d_writer = Arc::clone(&descriptor);
        let writer = thread::spawn(move || {
            for seq in 1..=64u64 {
                d_writer.store(seq, Relaxed);
                p_writer.written_range(0x4000, 32);
                thread::yield_now();
            }
        });
        let mut observed = 0u64;
        while observed < 64 {
            let w = shared.writes_count(0);
            if w > observed {
                let value = descriptor.load(Relaxed);
                assert!(value >= w, "observed stale descriptor {value} for generation {w}");
                observed = w;
            } else {
                thread::yield_now();
            }
        }
        writer.join().expect("writer thread completed");
    }
}

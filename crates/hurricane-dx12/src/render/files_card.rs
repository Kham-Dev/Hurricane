//! The card's side of the files' textures (`docs/PC_RENDER.md`, "The files' textures"): memory for them, the textures ([`Tex`]), room in which the
//! processor lays their rows out ([`Card::lay`]), and the queue that copies those ([`Worker`]).
//!
//! Nobody writes to such a texture once it can be seen. So it lies in the layout COMMON for good: the copying queue writes it there and every
//! program reads it there, without a barrier. Its memory is a stretch of a heap, in steps of 4 KiB for small textures and of 64 KiB for all
//! others. A stretch is looked for from the first heap on, so that the last ones run empty and can go. When much of the heaps is free and none is
//! empty, the textures of the emptiest move into the others ([`Card::choose`]): a texture is the same one wherever it lies ([`Tex`], [`Made`]).
//!
//! To make a texture takes the driver a twentieth of a millisecond, and play makes up to a thousand in a second: whenever levels come or go, and at
//! every change of the pictures the title draws in memory of its own. So one that nobody has any more stays for a while where it is, and serves as the
//! next one that would be made by the same description ([`Spares`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use larp_formats::texture::Layout;
use windows::Win32::Foundation::{E_OUTOFMEMORY, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::Interface;

use super::decode::{self, family, members, pc_format, typeless};
use super::fast::Map;
use super::files_tiles::{self as tiles, Key, Read, Rows};
use super::slow::{self, On};
use super::space::buffer_desc;
use crate::d3d::err;

/// Steps in which memory is dealt out: to textures whose finest level is small, and to all others.
const STEP: [u64; 2] = [4 << 10, 64 << 10];
/// Bytes of a heap for either. (A larger texture gets one of its own size.)
const HEAP: [u64; 2] = [4 << 20, 32 << 20];
/// A heap with nothing in it stays so long.
const KEPT: Duration = Duration::from_secs(5);
/// Maximum empty texture heaps returned to Windows per tidy pass (avoids multi-hundred-ms WDDM stalls on 8 GB GPUs).
const GONE_AT_ONCE: usize = 2;
/// Textures that move at a time, and their bytes; the same when the card is short of memory.
const MOVES: [(usize, u64); 2] = [(48, 8 << 20), (96, 16 << 20)];
/// A heap that is not empty after so long is used again, and left alone for a while.
const STUBBORN: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(20);
/// Candidate heaps tested for contiguous room in other heaps per compaction cycle.
const TRIES: usize = 4;
/// Thresholds for migrating Windows-evicted file textures into fresh local heaps ([`Card::fetch_back`]).
const OUTSIDE: u64 = 192 << 20;
const ROOM: u64 = 384 << 20;
/// Lower thresholds on <= 9 GiB GPUs so 128 MiB of Windows-evicted textures does not stay stuck over PCIe.
const OUTSIDE_SMALL: u64 = 128 << 20;
const ROOM_SMALL: u64 = 256 << 20;
const STEADY: Duration = Duration::from_secs(10);
/// Minimum cooldown between evicted-VRAM recovery passes so low-VRAM cards do not thrash repeatedly.
const APART: Duration = Duration::from_secs(300);
/// The card is short of memory when Windows lets us have less than so much more.
/// Textures nobody has any more stay for the next ones of their kind: so many bytes of them, for so long. (None while the card is short.)
const SPARE: u64 = 192 << 20;
const SPARE_FOR: Duration = Duration::from_secs(5);
/// Rows are laid out in buffers of so many bytes, of which there are so many while the card is busy with some.
const CHUNK: u64 = 16 << 20;
const CHUNKS: usize = 16;
/// Buffers for rows that nobody has used for a while go, but for these.
const CHUNKS_KEPT: usize = 2;
/// More than those stay for so long after they were last wanted. (While one plays something is always loaded: a pause would never come.)
const CHUNK_RESTS: Duration = Duration::from_secs(30);
/// Bytes of rows the card gets in one go, and maximum textures per regular copy list.
const AT_ONCE: u64 = 16 << 20;
const TEXTURES_AT_ONCE: usize = 256;

fn at_once() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("LARP_PC_FILES_AT_ONCE_MIB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(AT_ONCE, |m| m.clamp(1, 4096) << 20)
    })
}
/// Where the card wants a level's rows to begin.
const PLACEMENT: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;
const PITCH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
/// A texture the card has no room for waits so long for some, and so many bytes of rows wait so at the most.
const PATIENCE: Duration = Duration::from_secs(10);
const WAITING: u64 = 128 << 20;
/// How long the worker sleeps when there is nothing to do, and how often it tidies up.
const NAP: Duration = Duration::from_millis(100);
const TIDY: Duration = Duration::from_millis(250);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// Reuse only the device's answer to the allocation query. Each texture still
// gets a fresh placement and resource. Compare the entire descriptor on hits,
// even the fields that are constant in Tex::new. No driver call under a lock.
const SIZE_LIMIT: usize = 2048;
type SizeKey = (i32, u64, u32, u16, u16, i32, bool);

#[derive(Default)]
struct Sizes {
    entries: RwLock<Map<SizeKey, (D3D12_RESOURCE_DESC1, usize, u64)>>,
    hits: AtomicU64,
}

impl Sizes {
    fn query(
        &self,
        d: D3D12_RESOURCE_DESC1,
        try_small: bool,
        ask: impl Fn(&D3D12_RESOURCE_DESC1) -> D3D12_RESOURCE_ALLOCATION_INFO,
    ) -> (usize, u64, D3D12_RESOURCE_DESC1) {
        let key = (d.Dimension.0, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, try_small);
        if let Ok(entries) = self.entries.try_read()
            && let Some(&(original, kind, bytes)) = entries.get(&key)
            && original == d
        {
            self.hits.fetch_add(1, Relaxed);
            return (kind, bytes, D3D12_RESOURCE_DESC1 { Alignment: if kind == 0 { STEP[0] } else { 0 }, ..d });
        }

        let small = D3D12_RESOURCE_DESC1 { Alignment: STEP[0], ..d };
        let regular = D3D12_RESOURCE_DESC1 { Alignment: 0, ..d };
        let (kind, bytes, desc) = match try_small.then(|| ask(&small)) {
            Some(info) if info.Alignment == STEP[0] && info.SizeInBytes < HEAP[0] => (0, info.SizeInBytes, small),
            _ => (1, ask(&regular).SizeInBytes, regular),
        };
        if bytes != u64::MAX
            && bytes != 0
            && let Ok(mut entries) = self.entries.try_write()
            && entries.len() < SIZE_LIMIT
        {
            entries.insert(key, (d, kind, bytes));
        }
        (kind, bytes, desc)
    }
}

/// What nobody has of a heap (or of a stretch of addresses), in non-touching coalesced ranges.
#[derive(Clone, Default)]
pub(super) struct Stretches {
    free: BTreeMap<u64, u64>,
    /// Same ranges indexed by `(len, at)` for `O(log N)` best-fit allocation.
    by_length: BTreeSet<(u64, u64)>,
}

impl Stretches {
    pub(super) fn of(bytes: u64) -> Stretches {
        Stretches::between(0, bytes)
    }

    pub(super) fn between(at: u64, bytes: u64) -> Stretches {
        if bytes == 0 {
            return Stretches::default();
        }
        Stretches {
            free: BTreeMap::from([(at, bytes)]),
            by_length: BTreeSet::from([(bytes, at)]),
        }
    }

    pub(super) fn longest(&self) -> u64 {
        self.by_length.last().map_or(0, |&(len, _)| len)
    }

    pub(super) fn left(&self) -> u64 {
        self.free.values().sum()
    }

    fn with(&mut self, at: u64, len: u64) {
        self.free.insert(at, len);
        self.by_length.insert((len, at));
    }

    fn without(&mut self, at: u64) -> Option<u64> {
        let len = self.free.remove(&at)?;
        self.by_length.remove(&(len, at));
        Some(len)
    }

    /// The shortest free range that is at least `bytes` long, or its beginning.
    pub(super) fn take(&mut self, bytes: u64) -> Option<u64> {
        let &(len, at) = self.by_length.range((bytes, 0)..).next()?;
        self.without(at);
        if len > bytes {
            self.with(at + bytes, len - bytes);
        }
        Some(at)
    }

    pub(super) fn give(&mut self, at: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let (mut at, mut len) = (at, bytes);
        if let Some((&before, &its)) = self.free.range(..at).next_back()
            && before + its == at
        {
            self.without(before);
            (at, len) = (before, its + len);
        }
        if let Some(its) = self.without(at + len) {
            len += its;
        }
        self.with(at, len);
    }
}

/// What a texture is made by. One object is as good as another made by the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Like {
    dimension: i32,
    width: u64,
    height: u32,
    depth: u16,
    levels: u16,
    format: i32,
    /// Whether it may lie in the steps for small ones.
    small: bool,
}

/// Textures nobody has any more, with their memory, by what they were made by. (Each has a number: they go up in the order they came.)
struct Spares {
    all: HashMap<Like, VecDeque<(u64, ID3D12Resource)>>,
    came: BTreeMap<u64, (Like, Place, Instant)>,
    next: u64,
    bytes: u64,
    most: u64,
}

impl Spares {
    fn put(&mut self, like: Like, resource: ID3D12Resource, place: Place) {
        self.next += 1;
        self.bytes += place.bytes;
        self.came.insert(self.next, (like, place, Instant::now()));
        self.all.entry(like).or_default().push_back((self.next, resource));
    }

    fn remove(&mut self, number: u64) -> Option<(ID3D12Resource, Place)> {
        let (like, place, _) = self.came.remove(&number)?;
        self.bytes -= place.bytes;
        let its = self.all.get_mut(&like)?;
        let at = its.iter().position(|(n, _)| *n == number)?;
        let (_, resource) = its.remove(at)?;
        if its.is_empty() {
            self.all.remove(&like);
        }
        Some((resource, place))
    }

    /// The last that came of a kind, if its place is `good`.
    fn take(&mut self, like: &Like, good: impl FnOnce(&Place) -> bool) -> Option<(ID3D12Resource, Place)> {
        let number = self.all.get(like)?.back()?.0;
        good(&self.came.get(&number)?.1).then(|| self.remove(number)).flatten()
    }

    /// The oldest, if there are more than there may be.
    fn too_many(&mut self) -> Option<(ID3D12Resource, Place)> {
        let number = *self.came.first_key_value().filter(|_| self.bytes > self.most)?.0;
        self.remove(number)
    }

    /// Those that have been here for so long, and those whose place is not `good`.
    fn over(&mut self, long: Duration, good: impl Fn(&Place) -> bool) -> Vec<(ID3D12Resource, Place)> {
        let over: Vec<u64> = self.came.iter().filter(|(_, (_, place, since))| since.elapsed() >= long || !good(place)).map(|(&n, _)| n).collect();
        over.into_iter().filter_map(|n| self.remove(n)).collect()
    }
}

struct Heap {
    heap: ID3D12Heap,
    bytes: u64,
    used: u64,
    stretches: Stretches,
    /// What lies in it, by where it begins: allocated bytes and texture.
    of: BTreeMap<u64, (u64, Weak<Tex>)>,
    /// Nobody has anything of it since then.
    empty: Option<Instant>,
    /// It is to become empty, since then: nothing new goes into it.
    closing: Option<Instant>,
    /// That came to nothing, then.
    rests: Option<Instant>,
    /// Other heaps lacked contiguous stretches for what lies here then (blocks compaction only, not `fetch_back`).
    no_room: Option<Instant>,
    born: Instant,
    /// Resident once [`Card::resident`] reaches this fence value (0 if made resident synchronously).
    ready: u64,
}

impl Heap {
    /// Marks this heap closing and returns its textures largest-first so big allocations take big gaps first.
    fn close(&mut self) -> Vec<Weak<Tex>> {
        self.closing = Some(Instant::now());
        let mut all: Vec<_> = self.of.values().collect();
        all.sort_by_key(|&&(bytes, _)| std::cmp::Reverse(bytes));
        all.into_iter().map(|(_, tex)| tex.clone()).collect()
    }

    /// Cancels closing and rests this heap for a while.
    fn reopen(&mut self) {
        (self.closing, self.rests) = (None, Some(Instant::now()));
    }

    fn open(&self) -> bool {
        self.closing.is_none()
    }

    /// Whether an empty heap should be released now. When `short` (e.g. 8 GB card),
    /// keeps one standard-sized empty heap per kind for up to `KEPT` so new textures reuse it
    /// instead of thrashing `CreateHeap` / `Drop` every 250 ms.
    fn goes(&mut self, short: bool, spare: &mut bool) -> bool {
        let Some(empty) = self.empty else { return false };
        if empty.elapsed() >= KEPT {
            return true;
        }
        if !short {
            return self.closing.is_some();
        }
        if !std::mem::take(spare) {
            return true;
        }
        self.closing = None;
        false
    }
}

/// Checks whether the other open non-empty heaps actually have contiguous stretches for every
/// texture in heap `n` (largest first). Total free bytes across heaps is not enough: a 5 MiB
/// texture cannot fit into scattered 1 MiB holes, which previously forced a brand-new heap and
/// triggered an endless compaction loop on 8 GB cards.
fn finds_room(heaps: &[Option<Heap>], n: usize) -> bool {
    let Some(Some(from)) = heaps.get(n) else { return false };
    let mut all: Vec<u64> = from.of.values().map(|&(bytes, _)| bytes).collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    let mut others: Vec<(&Stretches, Option<Stretches>)> = heaps
        .iter()
        .enumerate()
        .filter(|&(o, _)| o != n)
        .filter_map(|(_, h)| h.as_ref())
        .filter(|h| h.open() && h.used > 0)
        .map(|h| (&h.stretches, None))
        .collect();
    all.into_iter().all(|bytes| {
        others.iter_mut().any(|(is, then)| {
            if then.as_ref().unwrap_or(is).longest() < bytes {
                return false;
            }
            then.get_or_insert_with(|| is.clone()).take(bytes).is_some()
        })
    })
}

/// Why a texture is relocating to another heap.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Moves {
    /// Compaction into existing non-empty heaps only (never creates a new heap).
    Together,
    /// Evicted VRAM recovery into fresh heaps born at or after `Instant`.
    Away(Instant),
}

#[derive(Clone, Copy)]
enum Back {
    /// Idle; remembers when the last recovery pass began so we respect the [`APART`] cooldown.
    No(Option<Instant>),
    Wanted(Instant, Option<Instant>),
    Moving(Instant, u64),
    Over(Instant, Instant, u64),
}

impl Default for Back {
    fn default() -> Self {
        Back::No(None)
    }
}

/// A stretch of a heap: of which kind and number, where, and how long.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    kind: usize,
    heap: usize,
    at: u64,
    bytes: u64,
    /// See [`Heap::ready`].
    ready: u64,
}

/// Where a texture lies. Its memory goes back when the last who holds this lets go: whoever shows the resource, or has it in a list, does.
pub(super) struct Made {
    card: Arc<Card>,
    pub(super) resource: ID3D12Resource,
    place: Place,
    like: Like,
}

impl Drop for Made {
    fn drop(&mut self) {
        // (Letting go of many takes a while: the worker does.)
        lock(&self.card.graves).push((self.resource.clone(), self.place, self.like));
    }
}

enum Stand {
    /// Not made yet, or there was no memory for it: it is tried again.
    New,
    There(Arc<Made>),
    /// The card has no such texture.
    Never,
}

/// A texture of the files' on the card, with the levels from one on.
pub(super) struct Tex {
    me: Weak<Tex>,
    card: Arc<Card>,
    desc: D3D12_RESOURCE_DESC1,
    casts: Vec<DXGI_FORMAT>,
    /// Bytes of its finest level.
    finest: u64,
    /// The file's level that is its first one, the first of the file's that is filled, and how many it has.
    pub(super) base: u32,
    pub(super) held: u32,
    pub(super) levels: u32,
    made: Mutex<Stand>,
    /// What fills it was given to the card. (It has its place before that. Only the [`Worker`] says so.)
    filled: AtomicBool,
    /// The books: nothing is missing in it.
    pub(super) whole: AtomicBool,
    /// Handles that have shown it. (Some do not any more.)
    pub(super) by: Mutex<Vec<u64>>,
}

impl Tex {
    /// For the levels of `key` from `first` on. The card is asked for it when somebody needs it.
    pub(super) fn new(card: &Arc<Card>, key: &Key, layout: &Layout, first: u32) -> Arc<Tex> {
        let l = &layout.desc;
        let held = first.min(l.mips - 1);
        let top = |n: u32| (n >> held).max(1);
        // (Some cards want whole blocks in the first level.)
        let broken = l.block > 1 && (!top(l.width).is_multiple_of(l.block) || !top(l.height).is_multiple_of(l.block));
        let base = if broken && !card.broken_blocks { 0 } else { held };
        let format = pc_format(key[8]);
        let casts = if typeless(format) { Vec::new() } else { members(format).filter(|&m| m != format).map(|m| DXGI_FORMAT(m as i32)).collect() };
        let depth = if tiles::volume(layout) { (l.depth >> base).max(1) } else { l.depth.max(1) };
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(key[0] as i32),
            Width: u64::from((l.width >> base).max(1)),
            Height: (l.height >> base).max(1),
            DepthOrArraySize: depth as u16,
            MipLevels: (l.mips - base) as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let finest = Rows::of(layout, base, 1).bytes();
        Arc::new_cyclic(|me| Tex {
            me: me.clone(),
            card: card.clone(),
            desc,
            casts,
            finest,
            base,
            held,
            levels: l.mips - base,
            made: Mutex::new(Stand::New),
            filled: AtomicBool::new(false),
            whole: AtomicBool::new(false),
            by: Mutex::default(),
        })
    }

    /// Where it lies now; it is made if it was not. `None`: the card would not (for want of memory, or [never](Tex::is_never)).
    pub(super) fn there(&self) -> Option<Arc<Made>> {
        let mut made = lock(&self.made);
        if let Stand::New = *made {
            *made = match self.make(None) {
                Ok(Some(m)) => Stand::There(m),
                Ok(None) => Stand::New,
                Err(stand) => stand,
            };
        }
        if let Stand::There(m) = &*made { Some(m.clone()) } else { None }
    }

    /// The card has no such texture, however much memory it has.
    pub(super) fn is_never(&self) -> bool {
        matches!(*lock(&self.made), Stand::Never)
    }

    /// Whether the card was given what fills it.
    pub(super) fn is_filled(&self) -> bool {
        self.filled.load(Relaxed)
    }

    /// Bytes of its memory (0 while it has none).
    pub(super) fn bytes(&self) -> u64 {
        if let Stand::There(m) = &*lock(&self.made) { m.place.bytes } else { 0 }
    }

    /// One in a new place, `Ok(None)` if compaction found no existing stretch, or how it stands without.
    fn make(&self, moves: Option<Moves>) -> Result<Option<Arc<Made>>, Stand> {
        let began = Instant::now();
        let made = self.placed(moves).map_err(|(stand, why)| {
            self.card.failed(&format!("a texture of a file's: {why}"));
            stand
        });
        let c = &self.card.counts;
        c.making.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Making, began.elapsed());
        if let Ok(Some(m)) = &made {
            c.made.fetch_add(1, Relaxed);
            c.alive.fetch_add(1, Relaxed);
            c.alive_bytes.fetch_add(m.place.bytes, Relaxed);
        }
        made.map(|opt| opt.map(Arc::new))
    }

    fn like(&self) -> Like {
        let d = &self.desc;
        let (dimension, format, small) = (d.Dimension.0, d.Format.0, self.finest <= STEP[1]);
        Like { dimension, width: d.Width, height: d.Height, depth: d.DepthOrArraySize, levels: d.MipLevels, format, small }
    }

    fn placed(&self, moves: Option<Moves>) -> Result<Option<Made>, (Stand, String)> {
        let like = self.like();
        if moves.is_none()
            && let Some((resource, place)) = self.card.spare(&like, &self.me)
        {
            self.card.counts.again.fetch_add(1, Relaxed);
            return Ok(Some(Made { card: self.card.clone(), resource, place, like }));
        }
        let device = &self.card.device;
        let (kind, bytes, desc) = self.card.sizes.query(self.desc, like.small, |desc| {
            // SAFETY: one live description for the duration of the query.
            unsafe { device.GetResourceAllocationInfo2(0, 1, desc, None) }
        });
        if bytes == u64::MAX {
            return Err((Stand::Never, format!("{:?}: no texture of a card's", self.desc)));
        }
        let Some((heap, place)) = self.card.take(kind, bytes, &self.me, moves).map_err(|why| (Stand::New, why))? else {
            return Ok(None);
        };
        let mut made: Option<ID3D12Resource> = None;
        let casts = (!self.casts.is_empty()).then_some(&self.casts[..]);
        // SAFETY: a stretch of a heap of ours that nobody else has; the description and the list live for the call.
        let created = unsafe { device.CreatePlacedResource2(&heap, place.at, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, casts, &mut made) };
        match (created, made) {
            (Ok(()), Some(resource)) => Ok(Some(Made { card: self.card.clone(), resource, place, like })),
            (created, _) => {
                self.card.give(place);
                let short = created.as_ref().is_err_and(|e| e.code() == E_OUTOFMEMORY);
                self.card.full.fetch_or(short, Relaxed);
                Err((if short { Stand::New } else { Stand::Never }, format!("{:?}: {created:?}", self.desc)))
            }
        }
    }

    /// The number the card has for a level (the file's) of a slice.
    fn part(&self, level: u32, slice: u32) -> Option<u32> {
        let own = level.checked_sub(self.base).filter(|&l| l < self.levels)?;
        let slices = if self.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(self.desc.DepthOrArraySize) };
        (slice < slices).then_some(own + slice * self.levels)
    }

    /// A view's words (`None`: of all there is) with the levels as this texture has them. `None`: the card has no such view of it.
    pub(super) fn view(&self, words: Option<&[u32; 10]>) -> Option<[u32; 10]> {
        let (dimension, depth) = (self.desc.Dimension, u32::from(self.desc.DepthOrArraySize));
        let volume = dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let own = self.desc.Format.0 as u32;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 10];
            (w[2], w[5]) = (D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, u32::MAX);
            w[1] = match dimension {
                D3D12_RESOURCE_DIMENSION_TEXTURE1D => 2,
                D3D12_RESOURCE_DIMENSION_TEXTURE3D => 8,
                _ => 4,
            };
            if depth > 1 && !volume {
                (w[1], w[7]) = (w[1] + 1, depth);
            }
            w
        });
        // (A view with other dimensions than the texture's takes the card down.)
        let clamp = match (dimension, w[1]) {
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 2) | (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8) => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 3) => 8,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 4) => 7,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 5) => 9,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 9) if depth >= 6 => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 10) if depth >= 6 => 8,
            _ => return None,
        };
        let asked = match pc_format(w[0]) {
            0 => own,
            f => f,
        };
        w[0] = (!typeless(asked) && family(asked) == family(own)).then_some(asked)?;
        let (first, count) = (w[4], w[5]);
        let begin = first.max(self.held).saturating_sub(self.base).min(self.levels - 1);
        if count != u32::MAX {
            w[5] = first.saturating_add(count).saturating_sub(self.base).saturating_sub(begin).clamp(1, self.levels - begin);
        }
        w[4] = begin;
        w[clamp] = (f32::from_bits(w[clamp]) - self.base as f32).max(0.0).to_bits();
        decode::part(&w, false, self.levels, depth, volume)?;
        Some(w)
    }
}

/// A buffer rows are laid out in: ordinary memory the card can read.
struct Chunk {
    resource: ID3D12Resource,
    cpu: usize,
    bytes: u64,
    /// When rows were begun in it last.
    taken: Mutex<Instant>,
}

#[derive(Default)]
struct Room {
    /// (Whoever has rows in one holds it: one only this list holds is free.)
    all: Vec<Arc<Chunk>>,
    /// The one rows are laid out in just now, and how much of it is taken.
    now: Option<(Arc<Chunk>, u64)>,
    used: Option<Instant>,
}

/// Rows for some levels and slices of a texture, kept until the card has copied them.
pub(super) struct Upload {
    chunk: Arc<Chunk>,
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    bytes: u64,
}

/// A texture to be filled, for a handle that shows it when it is.
pub(super) struct Job {
    pub(super) handle: u64,
    pub(super) into: Arc<Tex>,
    pub(super) uploads: Vec<Upload>,
    /// Levels it has in common with an older one: that, and the parts (its, ours).
    pub(super) kept: Option<(Arc<Tex>, Vec<(u32, u32)>)>,
    /// When its first bytes were there.
    pub(super) since: Instant,
}

struct Event(HANDLE);
// SAFETY: an event's handle, which any thread may use.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Event, String> {
        // SAFETY: a plain creation.
        unsafe { CreateEventW(None, false, false, None) }.map(Event).map_err(err("an event"))
    }
}

#[derive(Default)]
pub(super) struct Counts {
    /// (Of these, those that are one nobody had any more.)
    made: AtomicU64,
    again: AtomicU64,
    /// Microseconds.
    making: AtomicU64,
    failed: AtomicU32,
    alive: AtomicU64,
    alive_bytes: AtomicU64,
    lists: AtomicU64,
    uploaded: AtomicU64,
    parts: AtomicU64,
    parts_kept: AtomicU64,
    /// Times somebody had to wait for room to lay rows out in.
    waits: AtomicU64,
    read_back: AtomicU64,
    /// Textures that moved, their bytes, and heaps that were to become empty: did, did not, or lacked room elsewhere.
    moved: AtomicU64,
    moved_bytes: AtomicU64,
    emptied: AtomicU64,
    stubborn: AtomicU64,
    no_room: AtomicU64,
}

/// See the module.
pub(super) struct Card {
    device: ID3D12Device10,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The fence's last value. (Held while a list is sent: the values go up in the lists' order.)
    sent: Mutex<u64>,
    /// Textures in blocks may begin with a level that ends within one.
    broken_blocks: bool,
    sizes: Sizes,
    /// (Whoever wants both takes this before the heaps.)
    spares: Mutex<Spares>,
    heaps: Mutex<[Vec<Option<Heap>>; 2]>,
    /// True while a thread is creating a shared heap of this kind outside `heaps` (written under `heaps`).
    making: [AtomicBool; 2],
    heap_made: Condvar,
    /// Fence signalled by WDDM as `EnqueueMakeResident` completes for newly created heaps.
    resident: ID3D12Fence,
    asked: Mutex<u64>,
    graves: Mutex<Vec<(ID3D12Resource, Place, Like)>>,
    /// Textures that are to lie elsewhere.
    moves: Mutex<VecDeque<(Weak<Tex>, Moves)>>,
    /// Windows lets us have little more than we have.
    short: AtomicBool,
    /// Evicted VRAM recovery state and baseline residual bytes.
    back: Mutex<(Back, u64)>,
    /// It gave us no memory for a heap: nobody asks for another before the worker says so ([`Worker::next`]).
    full: AtomicBool,
    /// How long a texture waits for memory.
    patience: Mutex<Duration>,
    /// It has no memory at all.
    #[cfg(test)]
    none: AtomicBool,
    room: Mutex<Room>,
    /// What is to be done, and how many of the first ones somebody waits for.
    jobs: Mutex<(VecDeque<Job>, usize)>,
    /// Set when there is something to do; set when the card has come so far.
    woken: [Event; 2],
    adapter: Option<IDXGIAdapter3>,
    failures: Mutex<Vec<String>>,
    pub(super) counts: Counts,
}

/// Guards `Card::making[kind]` while a shared heap is created outside `Card::heaps`.
struct Making<'a>(&'a Card, usize);

impl Making<'_> {
    /// Call while holding `card.heaps`.
    fn one(card: &Card, kind: usize) -> Making<'_> {
        card.making[kind].store(true, Relaxed);
        Making(card, kind)
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        let heaps = lock(&self.0.heaps);
        self.0.making[self.1].store(false, Relaxed);
        drop(heaps);
        self.0.heap_made.notify_all();
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let sent = *lock(&self.sent);
        if sent > 0 {
            // SAFETY: our fence; without an event the call returns when it has come so far.
            let _ = unsafe { self.fence.SetEventOnCompletion(sent, HANDLE::default()) };
        }
        let asked = *lock(&self.asked);
        if asked > 0 {
            // SAFETY: our residency fence; wait for pending `EnqueueMakeResident` completions before teardown.
            let _ = unsafe { self.resident.SetEventOnCompletion(asked, HANDLE::default()) };
        }
    }
}

impl Card {
    pub(super) fn new(device: &ID3D12Device) -> Result<Arc<Card>, String> {
        // SAFETY: plain creations and queries.
        unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("the files' queue"))?;
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
            let asked = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32);
            let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid(device.GetAdapterLuid())).ok();
            Ok(Arc::new(Card {
                queue,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("the files' fence"))?,
                sent: Mutex::new(0),
                broken_blocks: asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool(),
                sizes: Sizes::default(),
                spares: Mutex::new(Spares { all: HashMap::new(), came: BTreeMap::new(), next: 0, bytes: 0, most: SPARE }),
                heaps: Mutex::default(),
                making: Default::default(),
                heap_made: Condvar::new(),
                resident: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("the heaps' fence"))?,
                asked: Mutex::new(0),
                graves: Mutex::default(),
                moves: Mutex::default(),
                short: AtomicBool::new(false),
                back: Mutex::default(),
                full: AtomicBool::new(false),
                patience: Mutex::new(PATIENCE),
                #[cfg(test)]
                none: AtomicBool::new(false),
                room: Mutex::default(),
                jobs: Mutex::default(),
                woken: [Event::new()?, Event::new()?],
                adapter,
                failures: Mutex::default(),
                counts: Counts::default(),
                device: device.cast().map_err(err("the device is no ID3D12Device10"))?,
            }))
        }
    }

    /// Counts what the card would not do, and says the first few.
    fn failed(&self, why: &str) {
        self.counts.failed.fetch_add(1, Relaxed);
        let mut all = lock(&self.failures);
        if all.len() < 12 && !all.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a file's texture");
            all.push(why.to_owned());
        }
    }

    /// A texture nobody has any more that was made by the same, with its place. (Not one in a heap that is to become empty.)
    fn spare(&self, like: &Like, of: &Weak<Tex>) -> Option<(ID3D12Resource, Place)> {
        let mut spares = lock(&self.spares);
        let mut heaps = lock(&self.heaps);
        let (resource, place) = spares.take(like, |p| heaps[p.kind].get(p.heap).is_some_and(|h| h.as_ref().is_some_and(|h| h.closing.is_none())))?;
        heaps[place.kind][place.heap].as_mut()?.of.insert(place.at, (place.bytes, of.clone()));
        Some((resource, place))
    }

    /// A texture goes for good, the resource before its place.
    fn free(&self, (resource, place): (ID3D12Resource, Place)) {
        drop(resource);
        self.give(place);
    }

    /// A stretch of a heap of this kind for a texture, and the heap.
    /// Returns `Ok(None)` when `moves == Some(Moves::Together)` and no existing non-empty heap has room.
    fn take(&self, kind: usize, bytes: u64, of: &Weak<Tex>, moves: Option<Moves>) -> Result<Option<(ID3D12Heap, Place)>, String> {
        #[cfg(test)]
        if self.none.load(Relaxed) {
            self.full.store(true, Relaxed);
            return Err("none, for a test".into());
        }
        let bytes = bytes.max(1).next_multiple_of(STEP[kind]);
        let size = HEAP[kind].max(bytes);
        let shared = size == HEAP[kind];
        let since = match moves {
            Some(Moves::Away(since)) => Some(since),
            _ => None,
        };
        let not_empty = moves == Some(Moves::Together);
        let mut heaps = lock(&self.heaps);
        loop {
            for (n, h) in heaps[kind].iter_mut().enumerate() {
                if let Some(h) = h
                    && h.closing.is_none()
                    && (!not_empty || h.used > 0)
                    && since.is_none_or(|s| h.born >= s)
                    && let Some(at) = h.stretches.take(bytes)
                {
                    h.empty = None;
                    h.used += bytes;
                    h.of.insert(at, (bytes, of.clone()));
                    return Ok(Some((h.heap.clone(), Place { kind, heap: n, at, bytes, ready: h.ready })));
                }
            }
            if not_empty {
                return Ok(None);
            }
            if self.full.load(Relaxed) {
                return Err("no memory for another heap".into());
            }
            if !shared || !self.making[kind].load(Relaxed) {
                break;
            }
            heaps = self.heap_made.wait(heaps).unwrap_or_else(PoisonError::into_inner);
        }
        // Release `heaps` before calling `CreateHeap` so other threads keep allocating from existing heaps.
        let making = shared.then(|| Making::one(self, kind));
        drop(heaps);
        let (heap, ready, born) = self.new_heap(size)?;
        let mut stretches = Stretches::of(size);
        let at = stretches.take(bytes).ok_or("a heap too short")?;
        let of = BTreeMap::from([(at, (bytes, of.clone()))]);
        let new = Some(Heap { heap: heap.clone(), bytes: size, used: bytes, stretches, of, empty: None, closing: None, rests: None, no_room: None, born, ready });
        let mut heaps = lock(&self.heaps);
        let n = match heaps[kind].iter().position(Option::is_none) {
            Some(n) => {
                heaps[kind][n] = new;
                n
            }
            None => {
                heaps[kind].push(new);
                heaps[kind].len() - 1
            }
        };
        drop(heaps);
        drop(making);
        Ok(Some((heap, Place { kind, heap: n, at, bytes, ready })))
    }

    /// Creates a texture heap asynchronously via `CREATE_NOT_RESIDENT` + `EnqueueMakeResident`
    /// so heavy WDDM paging does not stall allocation threads; falls back to synchronous `CreateHeap`.
    fn new_heap(&self, size: u64) -> Result<(ID3D12Heap, u64, Instant), String> {
        let born = Instant::now();
        let make = |more: D3D12_HEAP_FLAGS| {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: size,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED | more,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: a plain heap creation.
            unsafe { self.device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
        };
        let later = || {
            let heap = make(D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT).ok().flatten()?;
            self.comes(&heap).map(|ready| (heap, ready))
        };
        let (heap, ready) = match later() {
            Some(made) => made,
            None => {
                let heap = make(D3D12_HEAP_FLAG_NONE)
                    .inspect_err(|_| self.full.store(true, Relaxed))
                    .map_err(err("a heap for textures"))?
                    .ok_or("no heap for textures")?;
                (heap, 0)
            }
        };
        Ok((heap, ready, born))
    }

    /// Schedules asynchronous residency for a `CREATE_NOT_RESIDENT` heap and returns its fence value.
    fn comes(&self, heap: &ID3D12Heap) -> Option<u64> {
        let its = [Some(heap.cast::<ID3D12Pageable>().ok()?)];
        let mut asked = lock(&self.asked);
        // SAFETY: live heap and residency fence.
        unsafe { self.device.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_NONE, &its, &self.resident, *asked + 1) }.ok()?;
        *asked += 1;
        Some(*asked)
    }

    /// Highest residency fence value completed by WDDM.
    fn came(&self) -> u64 {
        // SAFETY: a plain fence query.
        unsafe { self.resident.GetCompletedValue() }
    }

    /// Whether the heap at `p` is still marked closing.
    fn closes(&self, p: Place) -> bool {
        lock(&self.heaps)[p.kind].get(p.heap).and_then(Option::as_ref).is_some_and(|h| h.closing.is_some())
    }

    /// A texture compacting out of `p` found no contiguous stretch elsewhere: reopen its heap.
    fn stays(&self, p: Place) {
        if let Some(Some(h)) = lock(&self.heaps)[p.kind].get_mut(p.heap)
            && h.closing.is_some()
        {
            h.reopen();
            self.counts.stubborn.fetch_add(1, Relaxed);
        }
    }

    fn give(&self, p: Place) {
        let mut heaps = lock(&self.heaps);
        if let Some(Some(h)) = heaps[p.kind].get_mut(p.heap) {
            h.stretches.give(p.at, p.bytes);
            h.of.remove(&p.at);
            h.used -= p.bytes;
            if h.used == 0 {
                h.empty = Some(Instant::now());
            }
        }
    }

    /// It has little room for anything, or none.
    fn is_short(&self) -> bool {
        self.short.load(Relaxed) || self.full.load(Relaxed)
    }

    /// The card has no memory for another texture from now on, or has some again; and so long one waits for it.
    #[cfg(test)]
    pub(super) fn has_none(&self, none: bool, patience: Duration) {
        self.none.store(none, Relaxed);
        *lock(&self.patience) = patience;
    }

    /// Somebody got no memory a moment ago.
    pub(super) fn is_full(&self) -> bool {
        self.full.load(Relaxed)
    }

    /// Chooses the emptiest heap of either kind to become empty, if much of the heaps is free and the others actually have contiguous
    /// stretches for every texture in it (`finds_room`). Then all of its textures move largest-first.
    fn choose(&self) {
        let short = self.is_short();
        let since = self.moving();
        let (mut moves, mut busy) = (Vec::new(), false);
        for (kind, heaps) in lock(&self.heaps).iter_mut().enumerate() {
            let (mut all, mut free, mut closing) = (0, 0, 0);
            for h in heaps.iter_mut().flatten() {
                if h.closing.is_some_and(|c| c.elapsed() >= STUBBORN) {
                    h.reopen();
                    self.counts.stubborn.fetch_add(1, Relaxed);
                }
                closing += usize::from(h.closing.is_some());
                if h.used > 0 {
                    all += h.bytes;
                    free += h.bytes - h.used;
                }
            }
            let rested = |h: &Heap| h.closing.is_none() && h.used > 0 && h.rests.is_none_or(|r| r.elapsed() >= REST);
            if let Some(since) = since {
                if closing == 0
                    && let Some(h) = heaps.iter_mut().flatten().filter(|h| h.born < since && rested(h)).min_by_key(|h| h.born)
                {
                    closing = 1;
                    moves.extend(h.close().into_iter().map(|t| (t, Moves::Away(since))));
                }
                busy |= closing > 0;
                continue;
            }
            if closing >= if short { 3 } else { 1 } || free < floor(kind, all, short) {
                continue;
            }
            let may = |h: &&Heap| fits_elsewhere(h, free) && rested(h) && h.no_room.is_none_or(|r| r.elapsed() >= REST);
            let mut may: Vec<_> = heaps.iter().enumerate().filter_map(|(n, h)| h.as_ref().filter(may).map(|h| (h.used, n))).collect();
            may.sort_unstable();
            for (_, n) in may.into_iter().take(TRIES) {
                let room = finds_room(heaps, n);
                let Some(h) = &mut heaps[n] else { continue };
                if room {
                    moves.extend(h.close().into_iter().map(|t| (t, Moves::Together)));
                    break;
                }
                h.no_room = Some(Instant::now());
                self.counts.no_room.fetch_add(1, Relaxed);
            }
        }
        lock(&self.moves).extend(moves);
        if since.is_some() && !busy {
            let mut back = lock(&self.back);
            if let (Back::Moving(started, outside), _) = *back {
                back.0 = Back::Over(Instant::now(), started, outside);
            }
        }
    }

    fn moving(&self) -> Option<Instant> {
        if let (Back::Moving(since, _), _) = *lock(&self.back) { Some(since) } else { None }
    }

    /// Migrates file textures into fresh local heaps once Windows has left significant VRAM evicted and headroom is steady.
    pub(super) fn fetch_back(&self, outside: u64, used: u64, room: u64) {
        if super::strayed::on_wine() {
            return;
        }
        let mut back = lock(&self.back);
        let (now, stayed) = *back;
        let (outside_min, room_min) = if super::card::is_small_vram() { (OUTSIDE_SMALL, ROOM_SMALL) } else { (OUTSIDE, ROOM) };
        if let Some(next) = fetch_back_step(now, stayed, outside, used, room, outside_min, room_min, Instant::now()) {
            match next.0 {
                Back::Moving(_, _) if !matches!(now, Back::Moving(_, _)) => {
                    tracing::info!("PC renderer: Windows evicted {} MiB of VRAM and headroom returned; migrating file textures into fresh local heaps", outside >> 20);
                }
                Back::No(_) if matches!(now, Back::Over(_, _, _)) => {
                    if let Back::Over(_, _, before) = now {
                        tracing::info!("PC renderer: evicted VRAM recovery finished ({} MiB -> {} MiB outside)", before >> 20, outside >> 20);
                    }
                    super::unseen::stayed(outside);
                }
                Back::No(_) if matches!(now, Back::Moving(_, _)) => {
                    tracing::info!("PC renderer: pausing evicted VRAM recovery as headroom tightened ({} of {} MiB used)", used >> 20, room >> 20);
                }
                _ => {}
            }
            *back = next;
        }
    }

    pub(super) fn luid(&self) -> windows::Win32::Foundation::LUID {
        // SAFETY: plain adapter LUID query on a live device.
        unsafe { self.device.GetAdapterLuid() }
    }

    /// Free bytes inside live texture heaps (plus spare pool) that background compaction can return to Windows.
    pub(super) fn reclaimable(&self) -> u64 {
        let short = self.is_short();
        let spares_bytes = lock(&self.spares).bytes;
        let heaps = lock(&self.heaps);
        let mut sum = spares_bytes;
        for (kind, heaps) in heaps.iter().enumerate() {
            let (mut all, mut free) = (0u64, 0u64);
            for h in heaps.iter().flatten() {
                all += h.bytes;
                free += h.bytes - h.used;
            }
            let excess = free.saturating_sub(floor(kind, all, short));
            if excess == 0 {
                continue;
            }
            if heaps.iter().flatten().any(|h| h.used == 0 || h.closing.is_some() || fits_elsewhere(h, free)) {
                sum += excess;
            }
        }
        sum
    }

    /// Some of the textures that are to move.
    fn next_moves(&self) -> Vec<(Arc<Tex>, Moves)> {
        let (most, mut bytes) = MOVES[usize::from(self.is_short())];
        let mut moves = lock(&self.moves);
        let mut some = Vec::new();
        while some.len() < most
            && bytes > 0
            && let Some((t, why)) = moves.pop_front()
        {
            if let Some(t) = t.upgrade() {
                bytes = bytes.saturating_sub(t.bytes());
                some.push((t, why));
            }
        }
        some
    }

    /// Bytes of the heaps, and how many of them nobody has.
    pub(super) fn memory(&self) -> (u64, u64) {
        let spares = lock(&self.spares);
        let heaps = lock(&self.heaps);
        heaps.iter().flatten().flatten().fold((0, spares.bytes), |(all, free), h| (all + h.bytes, free + h.bytes - h.used))
    }

    /// What Windows lets us have of the card's memory, and what we have.
    pub(super) fn budget(&self) -> Option<(u64, u64)> {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: a plain query into our own structure.
        unsafe { self.adapter.as_ref()?.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
        let was = self.short.load(Relaxed);
        let came = self.came();
        let pending: u64 = lock(&self.heaps).iter().flatten().flatten().filter(|h| h.ready > came).map(|h| h.bytes).sum();
        let used = info.CurrentUsage.saturating_add(pending);
        let short = super::card::is_short_now(was, used, info.Budget)
            || super::card::governor::tight()
            || super::unseen::is_in_the_way();
        self.short.store(short, Relaxed);
        Some((info.Budget, used))
    }

    fn chunk(&self, bytes: u64) -> Result<Arc<Chunk>, String> {
        // (Ordinary memory in the processor's caches: rows are laid out in no order the other kinds would like.)
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: a plain creation, mapped for as long as it lives.
        unsafe {
            let desc = buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE);
            self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).map_err(err("room for rows"))?;
            let resource = made.ok_or("no room for rows")?;
            resource.Map(0, None, Some(&mut cpu)).map_err(err("its mapping"))?;
            Ok(Arc::new(Chunk { resource, cpu: cpu as usize, bytes, taken: Mutex::new(Instant::now()) }))
        }
    }

    /// Room for rows: a buffer and where in it. `patient`: if there is none, it is waited for until the card has done some of its work. (Not by
    /// whoever has something the worker needs for that.)
    fn room(&self, bytes: u64, patient: bool) -> Result<(Arc<Chunk>, u64), String> {
        if bytes > CHUNK / 2 {
            return Ok((self.chunk(bytes)?, 0));
        }
        let mut waited = false;
        loop {
            {
                let mut room = lock(&self.room);
                room.used = Some(Instant::now());
                if let Some((chunk, taken)) = &mut room.now {
                    let at = taken.next_multiple_of(PLACEMENT);
                    if at + bytes <= chunk.bytes {
                        *taken = at + bytes;
                        return Ok((chunk.clone(), at));
                    }
                }
                room.now = None;
                let free = room.all.iter().find(|c| Arc::strong_count(c) == 1).cloned();
                // (Only for the card, and only while it has something to do.)
                let next = match free {
                    Some(c) => Some(c),
                    None if room.all.len() < CHUNKS || !patient || !self.busy() => {
                        let c = self.chunk(CHUNK)?;
                        room.all.push(c.clone());
                        Some(c)
                    }
                    None => None,
                };
                if let Some(c) = next {
                    *lock(&c.taken) = Instant::now();
                    room.now = Some((c.clone(), bytes));
                    return Ok((c, 0));
                }
            }
            if !waited {
                self.counts.waits.fetch_add(1, Relaxed);
                waited = true;
            }
            std::thread::sleep(Duration::from_micros(300));
        }
    }

    /// Whether the card, or the worker, has something of ours to do.
    fn busy(&self) -> bool {
        // SAFETY: a plain query.
        !lock(&self.jobs).0.is_empty() || unsafe { self.fence.GetCompletedValue() } < *lock(&self.sent)
    }

    /// Lays pieces (level, slice) of a read out for `to`. Also which of them could be.
    pub(super) fn lay(&self, to: &Tex, read: &Read<'_>, pieces: &[(u32, u32)]) -> Option<(Upload, Vec<(u32, u32)>)> {
        let mut bytes = 0u64;
        let rows: Vec<(u64, Rows)> = pieces
            .iter()
            .map(|&(level, _)| {
                let r = Rows::of(read.image, level - read.shift, PITCH);
                let at = bytes.next_multiple_of(PLACEMENT);
                bytes = at + r.bytes();
                (at, r)
            })
            .collect();
        let (chunk, at) = self.room(bytes, true).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: a stretch of a mapped buffer that is this call's alone.
        let memory = unsafe { std::slice::from_raw_parts_mut((chunk.cpu + at as usize) as *mut u8, bytes as usize) };
        let laid = read.lay(pieces, &rows, memory);
        let (mut parts, mut done) = (Vec::with_capacity(pieces.len()), Vec::with_capacity(pieces.len()));
        for ((&(level, slice), (from, r)), ok) in pieces.iter().zip(&rows).zip(laid) {
            if ok && let Some(part) = to.part(level, slice) {
                parts.push((part, r.footprint(to.desc.Format, at + from)));
                done.push((level, slice));
            }
        }
        Some((Upload { chunk, parts, bytes }, done))
    }

    /// Rows of nothing, for pieces whose bytes never came.
    pub(super) fn blank(&self, to: &Tex, layout: &Layout, pieces: &[(u32, u32)]) -> Option<Upload> {
        let most = pieces.iter().map(|&(level, _)| Rows::of(layout, level, PITCH).bytes()).max()?;
        let (chunk, at) = self.room(most, false).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: as in `lay`.
        unsafe { std::ptr::write_bytes((chunk.cpu + at as usize) as *mut u8, 0, most as usize) };
        let part = |&(level, slice): &(u32, u32)| Some((to.part(level, slice)?, Rows::of(layout, level, PITCH).footprint(to.desc.Format, at)));
        Some(Upload { chunk, parts: pieces.iter().filter_map(part).collect(), bytes: most })
    }

    /// The parts of two textures of one file that hold the same level of the same slice.
    pub(super) fn common(old: &Tex, new: &Tex, level: u32, slice: u32) -> Option<(u32, u32)> {
        (level >= old.held).then(|| Some((old.part(level, slice)?, new.part(level, slice)?))).flatten()
    }

    /// Asks for a texture to be filled. Those of one handle are done in the order they were asked for.
    pub(super) fn send(&self, job: Job) {
        lock(&self.jobs).0.push_back(job);
        // SAFETY: our event.
        let _ = unsafe { SetEvent(self.woken[0].0) };
    }

    /// Somebody waits for those of these handles: they go before all others, and by themselves. What one of them shows or takes levels over from may
    /// have been sent for another handle and wait here, too: that goes along, with all that handle was to have before it.
    pub(super) fn first(&self, its: &mut dyn FnMut(u64) -> bool) {
        let mut jobs = lock(&self.jobs);
        let (mut handles, mut textures) = (Vec::new(), Vec::new());
        let mut first = vec![false; jobs.0.len()];
        for (j, first) in jobs.0.iter().zip(&mut first).rev() {
            *first = handles.contains(&j.handle) || textures.contains(&Arc::as_ptr(&j.into)) || its(j.handle);
            if *first {
                handles.push(j.handle);
                textures.push(Arc::as_ptr(&j.into));
                textures.extend(j.kept.iter().map(|(old, _)| Arc::as_ptr(old)));
            }
        }
        let mut first = first.into_iter();
        jobs.1 = to_the_front(&mut jobs.0, |_| first.next().unwrap_or(false));
    }

    /// Jobs for one list.
    fn next(&self) -> Vec<Job> {
        let mut jobs = lock(&self.jobs);
        let first = std::mem::take(&mut jobs.1);
        let jobs = &mut jobs.0;
        if first > 0 {
            return jobs.drain(..first).collect();
        }
        let limit = at_once();
        let (mut n, mut bytes) = (0, 0);
        while n < jobs.len() && n < TEXTURES_AT_ONCE && bytes < limit {
            bytes += jobs[n].uploads.iter().map(|u| u.bytes).sum::<u64>();
            n += 1;
        }
        jobs.drain(..n).collect()
    }

    /// Sends a closed list, waiting on `self.resident` when any destination heap is still paging in.
    fn execute(&self, list: &ID3D12GraphicsCommandList7, ready: u64) -> Result<u64, String> {
        let list: ID3D12CommandList = list.cast().map_err(err("a list"))?;
        let mut sent = lock(&self.sent);
        if ready > self.came() {
            // SAFETY: our copy queue and residency fence signalled by WDDM.
            unsafe { self.queue.Wait(&self.resident, ready) }.map_err(err("the wait for a heap's memory"))?;
        }
        // SAFETY: a closed list of our own; whoever sends it keeps what it names until the fence has come so far.
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(list)]);
            self.queue.Signal(&self.fence, *sent + 1).map_err(err("the files' signal"))?;
        }
        *sent += 1;
        self.counts.lists.fetch_add(1, Relaxed);
        Ok(*sent)
    }

    fn list(&self) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7), String> {
        // SAFETY: plain creations.
        unsafe {
            let a: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("the files' allocator"))?;
            let l: ID3D12GraphicsCommandList7 = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None).map_err(err("the files' list"))?;
            Ok((a, l))
        }
    }

    /// The rows of a level (the file's) as the card has them, slice after slice without gaps. Waits for the card.
    pub(super) fn read(&self, from: &Tex, layout: &Layout, level: u32) -> Option<Vec<u8>> {
        let read = || -> Result<Vec<u8>, String> {
            let made = from.there().ok_or("no texture")?;
            let texture = &made.resource;
            let r = Rows::of(layout, level, PITCH);
            let step = r.bytes().next_multiple_of(PLACEMENT);
            let slices = tiles::slices(layout);
            let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = buffer_desc(step * u64::from(slices), D3D12_RESOURCE_FLAG_NONE);
            let mut to: Option<ID3D12Resource> = None;
            // SAFETY: a buffer with room for every slice's rows, read when the list that fills it has run.
            unsafe {
                self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to).map_err(err("a buffer to read"))?;
                let to = to.ok_or("no buffer to read")?;
                let (_allocator, list) = self.list()?;
                for slice in 0..slices {
                    let part = from.part(level, slice).ok_or("a level it does not have")?;
                    let rows = r.footprint(from.desc.Format, step * u64::from(slice));
                    list.CopyTextureRegion(&of_rows(&to, rows), 0, 0, 0, &of_part(texture, part), None);
                }
                list.Close().map_err(err("a list that reads"))?;
                let value = self.execute(&list, made.place.ready)?;
                self.fence.SetEventOnCompletion(value, HANDLE::default()).map_err(err("the wait for a read"))?;
                let mut p = std::ptr::null_mut();
                to.Map(0, None, Some(&mut p)).map_err(err("the mapping of a read"))?;
                let mut all = Vec::with_capacity((u64::from(r.row) * u64::from(r.rows * r.depth * slices)) as usize);
                for slice in 0..slices as usize {
                    for row in 0..(r.rows * r.depth) as usize {
                        all.extend_from_slice(std::slice::from_raw_parts(p.cast::<u8>().add(slice * step as usize + row * r.pitch as usize), r.row as usize));
                    }
                }
                self.counts.read_back.fetch_add(1, Relaxed);
                Ok(all)
            }
        };
        read().map_err(|why| self.failed(&format!("read back: {why}"))).ok()
    }

    pub(super) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (all, free) = self.memory();
        let (heaps, small) = {
            let h = lock(&self.heaps);
            (h[1].iter().flatten().count(), h[0].iter().flatten().count())
        };
        let room = lock(&self.room).all.len();
        let (spares, spare) = {
            let s = lock(&self.spares);
            (s.came.len(), s.bytes >> 20)
        };
        format!(
            "{} textures there with {} MiB in {heaps} heaps and {small} small ones ({} MiB, {} free); {} made in {:.0} ms ({} failed), {} of them out of ones nobody had any more, \
             of which there are {spares} with {spare} MiB; {} lists copied {} MiB in {} parts and {} \
             from older textures; {room} buffers for rows, {} waits for room; {} read back; {} moved with {} MiB, {} heaps emptied so, {} not ({} left for want of room elsewhere); {} MiB evicted by Windows",
            n(&c.alive),
            n(&c.alive_bytes) >> 20,
            all >> 20,
            free >> 20,
            n(&c.made),
            n(&c.making) as f64 / 1000.0,
            c.failed.load(Relaxed),
            n(&c.again),
            n(&c.lists),
            n(&c.uploaded) >> 20,
            n(&c.parts),
            n(&c.parts_kept),
            n(&c.waits),
            n(&c.read_back),
            n(&c.moved),
            n(&c.moved_bytes) >> 20,
            n(&c.emptied),
            n(&c.stubborn),
            n(&c.no_room),
            super::strayed::bytes() >> 20,
        )
    }
}

fn fetch_back_step(now: Back, stayed: u64, outside: u64, used: u64, room: u64, outside_min: u64, room_min: u64, at: Instant) -> Option<(Back, u64)> {
    let wanted = |stayed: u64| outside >= stayed + outside_min && used + room_min <= room;
    let abort = used + HEAP[1] > room;
    let next = match now {
        Back::No(last) if last.is_none_or(|prev| at.saturating_duration_since(prev) >= APART) && wanted(stayed) => {
            (Back::Wanted(at, last), stayed)
        }
        Back::No(last) => (Back::No(last), stayed.min(outside)),
        Back::Wanted(_, last) if !wanted(stayed) => (Back::No(last), stayed),
        Back::Wanted(since, _) if at.saturating_duration_since(since) >= STEADY => (Back::Moving(at, outside), stayed),
        Back::Moving(started, _) if abort => (Back::No(Some(started)), outside),
        Back::Over(ended, started, _) if at.saturating_duration_since(ended) >= STEADY => (Back::No(Some(started)), outside),
        _ => return None,
    };
    Some(next)
}

/// Puts those that are `so` before all others, either in the order they were in. How many there are.
pub(super) fn to_the_front<T>(all: &mut VecDeque<T>, mut so: impl FnMut(&T) -> bool) -> usize {
    let (mut first, others): (VecDeque<T>, VecDeque<T>) = std::mem::take(all).into_iter().partition(|t| so(t));
    let n = first.len();
    first.extend(others);
    *all = first;
    n
}

fn of_part(texture: &ID3D12Resource, part: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    location(texture, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part })
}
fn of_rows(buffer: &ID3D12Resource, rows: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> D3D12_TEXTURE_COPY_LOCATION {
    location(buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows })
}
fn location(resource: &ID3D12Resource, kind: D3D12_TEXTURE_COPY_TYPE, what: D3D12_TEXTURE_COPY_LOCATION_0) -> D3D12_TEXTURE_COPY_LOCATION {
    // SAFETY: the interface's own pointer, borrowed for a call during which the caller's lives.
    let borrowed = unsafe { std::mem::transmute::<usize, ManuallyDrop<Option<ID3D12Resource>>>(resource.as_raw() as usize) };
    D3D12_TEXTURE_COPY_LOCATION { pResource: borrowed, Type: kind, Anonymous: what }
}

/// What the card is through with.
pub(super) enum Done {
    Filled(Job),
    /// The texture lies elsewhere now: whoever shows it shows that.
    Moved(Arc<Tex>),
}

/// A list on its way: the fence's value when it is done, what it does, what it was recorded with, and all it names.
struct Flight {
    value: u64,
    jobs: Vec<Job>,
    moves: Vec<Move>,
    recorded: Recorded,
    _held: Vec<Arc<Made>>,
}

/// A texture on its way to another place.
struct Move {
    tex: Arc<Tex>,
    to: Arc<Made>,
    /// What is in it goes along, and it lies there only when the card is through with that. (Otherwise it lies there since it was sent, or by now in yet
    /// another place.)
    copied: bool,
}

type Recorded = (ID3D12CommandAllocator, ID3D12GraphicsCommandList7);

/// Whether COPY-queue global enhanced barriers are allowed on this GPU.
/// AMD Windows drivers can hang (`0x887A0006`) on COPY-queue `D3D12_BARRIER_TYPE_GLOBAL`,
/// so default OFF on AMD and split dependent `job.kept` copies across separate COPY lists instead
/// (`LARP_COPY_ENHANCED_BARRIER=1` overrides).
fn copy_enhanced_barrier_for(is_amd: bool, env: Option<&str>) -> bool {
    match env.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => !is_amd,
    }
}

fn copy_enhanced_barrier_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = copy_enhanced_barrier_for(
            super::card::is_amd(),
            std::env::var("LARP_COPY_ENHANCED_BARRIER").ok().as_deref(),
        );
        if !on {
            tracing::info!(
                "PC renderer: COPY-queue global enhanced barriers disabled on AMD (splitting dependent copy lists; LARP_COPY_ENHANCED_BARRIER=1 enables)"
            );
        }
        on
    })
}

/// Splits `jobs` into minimal ordered sub-batches so no `job.kept` reads from a texture
/// that was filled earlier in the same COPY command list.
fn split_dependent_copy_batches(jobs: Vec<Job>) -> Vec<Vec<Job>> {
    let mut batches: Vec<Vec<Job>> = Vec::new();
    let mut current: Vec<Job> = Vec::new();
    let mut written_in_batch: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for job in jobs {
        let depends_on_batch = job
            .kept
            .as_ref()
            .and_then(|(old, _)| old.there())
            .is_some_and(|old| written_in_batch.contains(&(Arc::as_ptr(&old) as usize)));
        if depends_on_batch && !current.is_empty() {
            batches.push(std::mem::take(&mut current));
            written_in_batch.clear();
        }
        if let Some(into) = job.into.there() {
            written_in_batch.insert(Arc::as_ptr(&into) as usize);
        }
        current.push(job);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

/// Highest residency fence value across all resources referenced by a copy command list.
fn last_ready<'a>(all: impl IntoIterator<Item = &'a Arc<Made>>) -> u64 {
    all.into_iter().map(|m| m.place.ready).max().unwrap_or(0)
}

/// Records the copies of some jobs; `held`: what lists that name it need to live.
fn fill(card: &Card, list: &ID3D12GraphicsCommandList7, jobs: &[Job], held: &mut Vec<Arc<Made>>, allow_global_barrier: bool) {
    let c = &card.counts;
    let mut written_in_list: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for job in jobs {
        // (What takes levels over from one that has nothing in it comes to nothing as well.)
        let hollow = job.kept.as_ref().is_some_and(|(old, _)| !old.is_filled());
        let Some(into) = job.into.there().filter(|_| !hollow) else { continue };
        if job.kept.is_some() || !job.uploads.is_empty() {
            job.into.filled.store(true, Relaxed);
        }
        // SAFETY: the list names textures and buffers the jobs and `held` hold, which are kept until it has run.
        unsafe {
            if let Some((old, parts)) = &job.kept
                && let Some(old) = old.there()
            {
                // Only synchronize when `old` was filled earlier in this same COPY command list.
                // On AMD (`!allow_global_barrier`), dependent jobs are split across separate COPY
                // lists instead so we never emit COPY-queue `D3D12_BARRIER_TYPE_GLOBAL`.
                if allow_global_barrier && written_in_list.contains(&(Arc::as_ptr(&old) as usize)) {
                    let b = [D3D12_GLOBAL_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_COPY,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                    }];
                    list.Barrier(&[D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_GLOBAL,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: b.as_ptr() },
                    }]);
                }
                for &(from, to) in parts {
                    list.CopyTextureRegion(&of_part(&into.resource, to), 0, 0, 0, &of_part(&old.resource, from), None);
                }
                c.parts_kept.fetch_add(parts.len() as u64, Relaxed);
                held.push(old);
            }
            for u in &job.uploads {
                for (part, rows) in &u.parts {
                    list.CopyTextureRegion(&of_part(&into.resource, *part), 0, 0, 0, &of_rows(&u.chunk.resource, *rows), None);
                }
                c.parts.fetch_add(u.parts.len() as u64, Relaxed);
                c.uploaded.fetch_add(u.bytes, Relaxed);
            }
        }
        written_in_list.insert(Arc::as_ptr(&into) as usize);
        held.push(into);
    }
}

impl Job {
    fn bytes(&self) -> u64 {
        self.uploads.iter().map(|u| u.bytes).sum()
    }

    /// It has to come after this one: it is for the same handle, or for the same texture, or takes levels over from that.
    fn is_behind(&self, one: &Job) -> bool {
        self.handle == one.handle || Arc::ptr_eq(&self.into, &one.into) || self.kept.as_ref().is_some_and(|(old, _)| Arc::ptr_eq(old, &one.into))
    }
}

/// Free bytes a heap kind leaves uncompacted before gentle background compaction starts
/// reclaiming empty heaps. Capped in absolute bytes so high-VRAM cards (16–24 GB) compact
/// steadily instead of accumulating gigabytes of holes until low-VRAM panic compaction trips.
pub(super) fn floor(kind: usize, all: u64, short: bool) -> u64 {
    let cap = if short { 8 } else { 16 } * HEAP[kind];
    let frac = all / if short { 16 } else { 8 };
    (2 * HEAP[kind]).max(frac.min(cap))
}

/// Whether `h`'s live textures can move into free stretches of the other heaps of its kind.
fn fits_elsewhere(h: &Heap, free: u64) -> bool {
    h.used <= h.bytes / 4 * 3 && h.used + h.used / 4 <= free - (h.bytes - h.used)
}

/// Adaptive cleanup cadence based on remaining DXGI local-VRAM headroom.
fn tidy_interval(headroom: Option<u64>) -> Duration {
    match headroom {
        Some(h) if h < (1024 << 20) => Duration::from_millis(25),
        Some(h) if h < (1536 << 20) => Duration::from_millis(50),
        Some(h) if h < (2048 << 20) => Duration::from_millis(100),
        _ => TIDY,
    }
}

/// The thread that sends textures to the card and says when they are there.
#[derive(Default)]
pub(super) struct Worker {
    flights: VecDeque<Flight>,
    idle: Vec<Recorded>,
    tidied: Option<Instant>,
    interval: Option<Duration>,
    /// Jobs whose textures the card had no room for, since when, and those behind them; and when they were tried the last time.
    waiting: VecDeque<(Instant, Job)>,
    tried: Option<Instant>,
}

impl Worker {
    /// Sends what is to be sent, and gives `done` every job the card is through with, in their order. Whether it tidied up.
    pub(super) fn turn(&mut self, card: &Card, done: &mut dyn FnMut(Done)) -> bool {
        loop {
            let jobs = self.next(card);
            if jobs.is_empty() {
                break;
            }
            // (What cannot be sent is over as well: its handle must not wait for it.)
            let allow_global_barrier = copy_enhanced_barrier_enabled();
            let batches = if allow_global_barrier {
                vec![jobs]
            } else {
                split_dependent_copy_batches(jobs)
            };
            for batch in batches {
                let mut held = Vec::new();
                match self.record(card, |list| {
                    fill(card, list, &batch, &mut held, allow_global_barrier);
                    last_ready(&held)
                }) {
                    Ok((value, recorded)) => self.flights.push_back(Flight { value, jobs: batch, moves: Vec::new(), recorded, _held: held }),
                    Err(why) => {
                        card.failed(&why);
                        self.land(card, u64::MAX, done);
                        batch.into_iter().for_each(|j| done(Done::Filled(j)));
                    }
                }
            }
        }
        if self.flights.len() < 2 {
            self.moves(card);
        }
        // SAFETY: a plain query. (A card that is gone says it is through with everything.)
        let reached = unsafe { card.fence.GetCompletedValue() };
        self.land(card, reached, done);
        let graves = std::mem::take(&mut *lock(&card.graves));
        for (resource, place, like) in graves {
            card.counts.alive.fetch_sub(1, Relaxed);
            card.counts.alive_bytes.fetch_sub(place.bytes, Relaxed);
            lock(&card.spares).put(like, resource, place);
        }
        loop {
            let one = lock(&card.spares).too_many();
            let Some(one) = one else { break };
            card.free(one);
        }
        // (At once if somebody got no memory, else adapt cadence to live VRAM headroom.)
        let interval = self.interval.unwrap_or(TIDY);
        let tidy = self.tidied.is_none_or(|t| t.elapsed() >= interval) || card.is_full();
        if tidy {
            self.tidied = Some(Instant::now());
            let headroom = card.budget().map(|(budget, used)| budget.saturating_sub(used));
            self.interval = Some(tidy_interval(headroom));
            Self::tidy(card);
        }
        tidy
    }

    /// Jobs for one list. One whose texture the card has no memory for stays here and is tried again now and then, and those that have to come behind it
    /// stay with it. (It goes all the same when that took too long, or when too many wait: then it comes to nothing.)
    fn next(&mut self, card: &Card) -> Vec<Job> {
        loop {
            let mut jobs: Vec<(Instant, Job)> = Vec::new();
            if self.tried.is_none_or(|t| t.elapsed() >= TIDY) {
                self.tried = Some(Instant::now());
                card.full.store(false, Relaxed);
                jobs.extend(self.waiting.drain(..));
            }
            jobs.extend(card.next().into_iter().map(|j| (Instant::now(), j)));
            if jobs.is_empty() {
                return Vec::new();
            }
            let patience = *lock(&card.patience);
            let mut waiting: u64 = self.waiting.iter().map(|(_, j)| j.bytes()).sum();
            let mut ready = Vec::new();
            for (since, j) in jobs {
                let has_time = since.elapsed() < patience && waiting + j.bytes() <= WAITING;
                if self.waiting.iter().any(|(_, w)| j.is_behind(w)) || has_time && j.into.there().is_none() && !j.into.is_never() {
                    waiting += j.bytes();
                    self.waiting.push_back((since, j));
                } else {
                    ready.push(j);
                }
            }
            if !ready.is_empty() {
                return ready;
            }
        }
    }

    /// Whether the card has nothing to do for us.
    #[cfg(test)]
    pub(super) fn idle(&self, card: &Card) -> bool {
        self.waiting.is_empty() && self.flights.is_empty() && lock(&card.jobs).0.is_empty() && lock(&card.moves).is_empty()
    }

    /// Sends some textures to other places.
    fn moves(&mut self, card: &Card) {
        let some = card.next_moves();
        if some.is_empty() {
            return;
        }
        // (Copies of whole textures nobody writes. What was in their places before is of no interest.)
        let (mut moves, mut held, mut copies) = (Vec::with_capacity(some.len()), Vec::with_capacity(some.len()), Vec::with_capacity(some.len()));
        for (t, why) in some {
            let Some(old) = t.there() else { continue };
            if why == Moves::Together && !card.closes(old.place) {
                continue;
            }
            let new = match t.make(Some(why)) {
                Ok(Some(new)) => new,
                Ok(None) if why == Moves::Together => {
                    card.stays(old.place);
                    continue;
                }
                _ => continue,
            };
            let copied = t.filled.load(Relaxed);
            if copied {
                copies.push((new.clone(), old.clone()));
            } else {
                // There is nothing to copy yet. What fills it may come before the card is through with this, and behind the copy it would be lost in the
                // old place: so it goes to the new one from now on.
                *lock(&t.made) = Stand::There(new.clone());
            }
            held.push(old);
            moves.push(Move { tex: t, to: new, copied });
        }
        if moves.is_empty() {
            return;
        }
        // SAFETY: two textures of one description each; both are held until the list has run.
        let copied = |list: &ID3D12GraphicsCommandList7| {
            copies.iter().for_each(|(new, old)| unsafe { list.CopyResource(&new.resource, &old.resource) });
            last_ready(held.iter().chain(moves.iter().map(|m| &m.to)))
        };
        match self.record(card, copied) {
            Ok((value, recorded)) => self.flights.push_back(Flight { value, jobs: Vec::new(), moves, recorded, _held: held }),
            Err(why) => card.failed(&why),
        }
    }

    /// Everything until the fence's value `reached` is done.
    fn land(&mut self, card: &Card, reached: u64, done: &mut dyn FnMut(Done)) {
        while let Some(f) = self.flights.front() {
            if f.value > reached {
                break;
            }
            if reached == u64::MAX {
                // SAFETY: our fence; without an event the call returns when it has come so far.
                let _ = unsafe { card.fence.SetEventOnCompletion(f.value, HANDLE::default()) };
            }
            let f = self.flights.pop_front().expect("just seen");
            f.jobs.into_iter().for_each(|j| done(Done::Filled(j)));
            for Move { tex, to, copied } in f.moves {
                card.counts.moved.fetch_add(1, Relaxed);
                card.counts.moved_bytes.fetch_add(to.place.bytes, Relaxed);
                if copied {
                    *lock(&tex.made) = Stand::There(to);
                }
                done(Done::Moved(tex));
            }
            self.idle.push(f.recorded);
        }
    }

    fn record(&mut self, card: &Card, what: impl FnOnce(&ID3D12GraphicsCommandList7) -> u64) -> Result<(u64, Recorded), String> {
        // SAFETY: a list of our own whose last run is over.
        unsafe {
            let (allocator, list) = match self.idle.pop() {
                Some((a, l)) => {
                    a.Reset().map_err(err("the files' allocator again"))?;
                    l.Reset(&a, None).map_err(err("the files' list again"))?;
                    (a, l)
                }
                None => card.list()?,
            };
            let ready = what(&list);
            list.Close().map_err(err("the files' list"))?;
            Ok((card.execute(&list, ready)?, (allocator, list)))
        }
    }

    /// Gives back what nobody has used for a while.
    fn tidy(card: &Card) {
        let mut gone = Vec::new();
        let (short, came) = (card.is_short(), card.came());
        let one_stays = card.moving().is_none()
            && !card.is_full()
            && !super::unseen::is_in_the_way()
            && !super::card::governor::urgent();
        'heaps: for (kind, heaps) in lock(&card.heaps).iter_mut().enumerate() {
            let mut spare = one_stays;
            for h in heaps {
                if gone.len() >= GONE_AT_ONCE {
                    break 'heaps;
                }
                let Some(is) = h.as_mut().filter(|h| h.ready <= came && h.empty.is_some()) else { continue };
                let mut one = spare && is.bytes == HEAP[kind];
                let had = one;
                card.counts.emptied.fetch_add(u64::from(is.closing.is_some()), Relaxed);
                if is.goes(short, &mut one) {
                    gone.extend(h.take());
                } else if had && !one {
                    spare = false;
                }
            }
        }
        card.choose();
        let over = {
            let mut spares = lock(&card.spares);
            let heaps = lock(&card.heaps);
            let good = |p: &Place| heaps[p.kind].get(p.heap).is_some_and(|h| h.as_ref().is_some_and(|h| h.closing.is_none()));
            spares.over(if short { Duration::ZERO } else { SPARE_FOR }, good)
        };
        over.into_iter().for_each(|one| card.free(one));
        let chunks = {
            let mut room = lock(&card.room);
            if room.used.is_some_and(|u| u.elapsed() >= KEPT) {
                room.now = None;
            }
            // (Rows go into the first that is free, so it is the last ones that rest.)
            let mut spare = room.all.len().saturating_sub(CHUNKS_KEPT);
            let mut gone = Vec::new();
            for n in (0..room.all.len()).rev() {
                let c = &room.all[n];
                if spare > 0 && Arc::strong_count(c) == 1 && lock(&c.taken).elapsed() >= CHUNK_RESTS {
                    gone.push(room.all.remove(n));
                    spare -= 1;
                }
            }
            gone
        };
        // (Outside the locks: it takes a while.)
        drop((gone, chunks));
    }

    /// Sleeps until there is something to do.
    pub(super) fn wait(&self, card: &Card) {
        if let Some(f) = self.flights.front() {
            // SAFETY: our fence and event.
            let _ = unsafe { card.fence.SetEventOnCompletion(f.value, card.woken[1].0) };
        }
        // SAFETY: our events.
        unsafe { WaitForMultipleObjects(&[card.woken[0].0, card.woken[1].0], false, NAP.as_millis() as u32) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::files_tiles::tests::{described, painted};
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn stretches_are_dealt_out_the_shortest_first_and_join_again() {
        let mut s = Stretches::of(100);
        assert_eq!((s.take(30), s.take(10), s.take(40), s.take(30)), (Some(0), Some(30), Some(40), None));
        s.give(0, 30);
        s.give(40, 40);
        // 0..30, 40..100: the shortest that is long enough.
        assert_eq!((s.longest(), s.take(25), s.take(5)), (60, Some(0), Some(25)));
        s.give(30, 10);
        assert_eq!((s.longest(), s.free.clone()), (70, BTreeMap::from([(30, 70)])));
        s.give(25, 5);
        s.give(0, 25);
        assert_eq!((s.longest(), s.free.clone()), (100, BTreeMap::from([(0, 100)])));
        assert_eq!(s.take(100), Some(0));
        assert_eq!((s.longest(), s.take(1)), (0, None));
    }

    fn settle(card: &Card, worker: &mut Worker) -> Vec<u64> {
        let mut done = Vec::new();
        loop {
            worker.turn(card, &mut |d| {
                if let Done::Filled(j) = d {
                    done.push(j.handle);
                }
            });
            if worker.idle(card) {
                return done;
            }
            worker.wait(card);
        }
    }

    /// Textures of the kinds there are in the files: filled by the copying queue in the layout they stay in, with levels of an older one, read back
    /// byte for byte, and their memory dealt out again; and the debug layer has nothing to say.
    #[test]
    fn textures_are_filled_and_read_back_as_they_were_painted() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        for (n, k) in [
            described(3, 512, 256, 1, 10, 98),
            described(3, 256, 256, 3, 9, 71),
            described(3, 60, 36, 1, 1, 28),
            described(3, 128, 128, 6, 8, 95),
            described(4, 64, 64, 32, 7, 28),
            described(3, 2048, 2048, 1, 12, 98),
        ]
        .into_iter()
        .enumerate()
        {
            let l = tiles::layout(&k).expect("a layout");
            let (tiled, painted) = painted(&l, 77 + n as u32);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            // The levels from 2 on by themselves (of what has as many), then all, for which those are taken over.
            let first = if l.desc.mips > 4 && !tiles::volume(&l) { 2 } else { 0 };
            let old = Tex::new(&card, &k, &l, first);
            let (upload, done) = card.lay(&old, &read, &read.pieces((first, l.desc.mips)).0).expect("room");
            assert_eq!(done.len() as u32, (l.desc.mips - first) * tiles::slices(&l));
            let now = Instant::now();
            card.send(Job { handle: 1, into: old.clone(), uploads: vec![upload], kept: None, since: now });
            let new = Tex::new(&card, &k, &l, 0);
            let kept: Vec<(u32, u32)> = (first..l.desc.mips).flat_map(|m| (0..tiles::slices(&l)).map(move |s| (m, s))).filter_map(|(m, s)| Card::common(&old, &new, m, s)).collect();
            let uploads = if first > 0 { vec![card.lay(&new, &read, &read.pieces((0, first)).0).expect("room").0] } else { Vec::new() };
            card.send(Job { handle: 2, into: new.clone(), uploads, kept: Some((old.clone(), kept)), since: now });
            assert_eq!(settle(&card, &mut worker), [1, 2]);
            for level in 0..l.desc.mips {
                let want: Vec<u8> = (0..tiles::slices(&l)).flat_map(|s| painted[&(level, s)].clone()).collect();
                assert_eq!(card.read(&new, &l, level).expect("read"), want, "level {level} of {k:?}");
                assert_eq!(card.read(&old, &l, level), (level >= first).then_some(want), "level {level} of the older one");
            }
            // Views, with the file's levels.
            let mut view = [0u32; 10];
            (view[1], view[2], view[4], view[5]) = (if tiles::volume(&l) { 8 } else { 4 }, 0x1688, 1, l.desc.mips - 1);
            if l.desc.mips > 1 {
                let w = old.view(Some(&view)).expect("a view");
                assert_eq!((w[0], w[4], w[5]), (k[8], 1u32.max(first) - first, l.desc.mips - first.max(1)));
            }
            assert!(new.view(None).is_some());
            view[1] = if tiles::volume(&l) { 4 } else { 8 };
            assert!(new.view(Some(&view)).is_none(), "other dimensions");
            view[1] = 9;
            assert_eq!(new.view(Some(&view)).is_some(), l.slices == 6 && !tiles::volume(&l), "a cube");
        }
        println!("{}", card.line());
        let (all, _) = card.memory();
        settle(&card, &mut worker);
        assert_eq!(card.memory(), (all, all), "all of it is free again");
        // (Four of the older ones were asked for the two levels they do not have.)
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 4 * 2), "{:?}", lock(&card.failures));
        println!("{:?}", card.budget());
    }

    /// A texture nobody has any more serves as the next one of its kind, and of no other; what it showed is gone then. It does not when its heap is to
    /// become empty, and goes when there are too many, or after a while.
    #[test]
    fn one_nobody_has_any_more_serves_as_the_next_of_its_kind() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 128, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let mut filled = |k: &Key, seed: u32| {
            let l = tiles::layout(k).expect("a layout");
            let (tiled, pieces) = painted(&l, seed);
            let t = Tex::new(&card, k, &l, 0);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let uploads = vec![card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0];
            card.send(Job { handle: 1, into: t.clone(), uploads, kept: None, since: Instant::now() });
            settle(&card, &mut worker);
            (t, pieces)
        };
        let at = |t: &Tex| t.there().expect("a texture").resource.as_raw() as usize;
        let again = || card.counts.again.load(Relaxed);
        let (one, _) = filled(&k, 1);
        let (two, _) = filled(&k, 2);
        let was = [at(&one), at(&two)];
        assert!(was[0] != was[1] && again() == 0);
        drop(one);
        // (Of another kind: one level fewer, and with other blocks.)
        let _others = [filled(&described(3, 256, 128, 1, 8, 98), 3), filled(&described(3, 256, 128, 1, 9, 71), 4)];
        assert_eq!(again(), 0);
        let (three, pieces) = filled(&k, 5);
        assert_eq!((at(&three), again()), (was[0], 1));
        for level in 0..l.desc.mips {
            assert!(card.read(&three, &l, level).expect("read") == pieces[&(level, 0)], "level {level}");
        }
        // In a heap that is to become empty.
        drop(two);
        settle(&card, &mut worker);
        let closing = |yes: bool| lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = yes.then(Instant::now));
        closing(true);
        let four = Tex::new(&card, &k, &l, 0);
        assert!(at(&four) != was[1] && again() == 1);
        closing(false);
        let five = Tex::new(&card, &k, &l, 0);
        assert_eq!((at(&five), again()), (was[1], 2));
        // Too many, and for too long.
        let there = || lock(&card.spares).came.len();
        lock(&card.spares).most = 2 * five.bytes();
        drop((three, four, five));
        let _ = worker.turn(&card, &mut |_| ());
        assert_eq!(there(), 2);
        let gone = lock(&card.spares).over(Duration::ZERO, |_| true);
        assert_eq!((gone.len(), there(), lock(&card.spares).bytes), (2, 0, 0));
        gone.into_iter().for_each(|one| card.free(one));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn what_somebody_waits_for_goes_first() {
        let mut all: VecDeque<u32> = (0..8).collect();
        assert_eq!((to_the_front(&mut all, |n| n % 3 == 2), all.make_contiguous().to_vec()), (2, vec![2, 5, 0, 1, 3, 4, 6, 7]));
        assert_eq!(to_the_front(&mut all, |_| false), 0);
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let k = described(3, 64, 64, 1, 1, 28);
        let l = tiles::layout(&k).expect("a layout");
        for handle in [1, 2, 3, 2, 4] {
            card.send(Job { handle, into: Tex::new(&card, &k, &l, 0), uploads: Vec::new(), kept: None, since: Instant::now() });
        }
        card.first(&mut |handle| handle == 2);
        let next = || card.next().iter().map(|j| j.handle).collect::<Vec<_>>();
        assert_eq!([next(), next(), next()], [vec![2, 2], vec![1, 3, 4], vec![]]);
    }

    /// What somebody waits for may be made of a texture that was sent for another handle and is not filled yet: that goes along, and all that goes before
    /// it.
    #[test]
    fn what_goes_first_takes_along_what_it_is_made_of() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 21);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let laid = |t: &Tex, levels: (u32, u32)| vec![card.lay(t, &read, &read.pieces(levels).0).expect("room").0];
        let send = |handle: u64, into: &Arc<Tex>, uploads: Vec<Upload>, kept: Option<(Arc<Tex>, Vec<(u32, u32)>)>| {
            card.send(Job { handle, into: into.clone(), uploads, kept, since: Instant::now() });
        };
        let of = |first: u32| Tex::new(&card, &k, &l, first);
        // Handle 1 has the coarse levels and then finer ones. Handle 2 found those on the card, and gets all; it is what somebody waits for.
        let (coarse, finer, all, other) = (of(5), of(3), of(0), of(0));
        let common = |old: &Tex, new: &Tex| (old.held..l.desc.mips).filter_map(|level| Card::common(old, new, level, 0)).collect::<Vec<_>>();
        send(3, &other, laid(&other, (0, l.desc.mips)), None);
        send(1, &coarse, laid(&coarse, (5, l.desc.mips)), None);
        send(1, &finer, laid(&finer, (3, 5)), Some((coarse.clone(), common(&coarse, &finer))));
        send(2, &finer, Vec::new(), None);
        send(2, &all, laid(&all, (0, 3)), Some((finer.clone(), common(&finer, &all))));
        send(1, &other, Vec::new(), None);
        card.first(&mut |handle| handle == 2);
        assert_eq!(settle(&card, &mut worker), [1, 1, 2, 2, 3, 1]);
        for level in 0..l.desc.mips {
            assert!(card.read(&all, &l, level).expect("read") == pieces[&(level, 0)], "level {level}");
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Many textures, most of which go again: those that are left move together, are the same as before, and the memory goes back.
    #[test]
    fn what_is_left_in_many_heaps_moves_into_few() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        lock(&card.spares).most = 0;
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 128, 128, 1, 8, 28)];
        let mut all = Vec::new();
        for n in 0..960u32 {
            let k = kinds[usize::from(n >= 160)];
            let l = tiles::layout(&k).expect("a layout");
            let t = Tex::new(&card, &k, &l, 0);
            // (A few are looked into later.)
            let shown = n % 40 == 7;
            let mut painted_ = BTreeMap::new();
            let mut uploads = Vec::new();
            if shown {
                let (tiled, pieces) = painted(&l, n);
                let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
                uploads.push(card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0);
                painted_ = pieces;
            }
            card.send(Job { handle: u64::from(n), into: t.clone(), uploads, kept: None, since: Instant::now() });
            all.push((t, l, painted_));
        }
        settle(&card, &mut worker);
        let (before, _) = card.memory();
        let was: Vec<Arc<Made>> = all.iter().filter(|(.., p)| !p.is_empty()).filter_map(|(t, ..)| t.there()).collect();
        // One of eight stays, among them those that are looked into.
        let mut n = 0;
        all.retain(|(.., p)| {
            n += 1;
            n % 8 == 0 || !p.is_empty()
        });
        let began = Instant::now();
        let mut moved = 0;
        while began.elapsed() < Duration::from_secs(8) {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
            // (What was shown is held for some frames in the game.)
            let (all, free) = card.memory();
            if was.is_empty() && all < before / 3 && free < all / 2 {
                break;
            }
            if began.elapsed() > Duration::from_secs(1) && !was.is_empty() {
                break;
            }
        }
        drop(was);
        while began.elapsed() < Duration::from_secs(8) && card.memory().0 >= before / 3 {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        println!("{} -> {} MiB, {moved} moved: {}", before >> 20, card.memory().0 >> 20, card.line());
        assert!(moved > 20 && card.memory().0 < before / 3, "{}", card.line());
        settle(&card, &mut worker);
        for (t, l, pieces) in all.iter().filter(|(.., p)| !p.is_empty()) {
            for level in 0..l.desc.mips {
                assert!(card.read(t, l, level).expect("read") == pieces[&(level, 0)], "level {level}");
            }
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// A texture has its place before the card fills it, and may have to leave that in between: what it is filled with then goes to where it lies next.
    #[test]
    fn one_that_moves_before_it_is_filled_is_filled_where_it_lies_then() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 11);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let same = |t: &Tex| (0..l.desc.mips).all(|level| card.read(t, &l, level).expect("read") == pieces[&(level, 0)]);
        for filled_before in [false, true] {
            // (As the thread that lays its rows out leaves it.)
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            let was = t.there().expect("a texture").place;
            let mut job = Some(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            if filled_before {
                card.send(job.take().expect("a job"));
                settle(&card, &mut worker);
            }
            // Its heap is to become empty, and the worker sends what lies there elsewhere; only then the rows come.
            lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = Some(Instant::now()));
            lock(&card.moves).push_back((Arc::downgrade(&t), Moves::Away(Instant::now())));
            worker.moves(&card);
            job.into_iter().for_each(|j| card.send(j));
            settle(&card, &mut worker);
            assert!(t.there().expect("a texture").place != was, "it lies elsewhere");
            assert!(same(&t), "filled before it moved: {filled_before}");
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// ... and may have to leave the next place as well, before the card is through with the first move: only the last place counts.
    #[test]
    fn one_that_moves_twice_before_it_is_filled_is_filled_where_it_stays() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 13);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let t = Tex::new(&card, &k, &l, 0);
        let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
        let place = || t.there().expect("a texture").place;
        let mut places = vec![place()];
        for _ in 0..2 {
            lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = Some(Instant::now()));
            lock(&card.moves).push_back((Arc::downgrade(&t), Moves::Away(Instant::now())));
            worker.moves(&card);
            places.push(place());
        }
        assert!(places[0] != places[1] && places[1] != places[2] && worker.flights.len() == 2, "{places:?}");
        // The card is through with the first move, and what fills the texture comes before the worker hears of the second.
        let first = worker.flights[0].value;
        // SAFETY: our fence; without an event the call returns when it has come so far.
        unsafe { card.fence.SetEventOnCompletion(first, HANDLE::default()) }.expect("the first move");
        worker.land(&card, first, &mut |_| ());
        assert_eq!(place(), places[2], "it stays where it was sent last");
        card.send(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
        settle(&card, &mut worker);
        assert_eq!(place(), places[2]);
        assert!((0..l.desc.mips).all(|level| card.read(&t, &l, level).expect("read") == pieces[&(level, 0)]));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Of an sRGB texture and one without a kind of numbers, views of every kind its bits are read as.
    #[test]
    fn a_texture_shows_as_any_of_its_family() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        for (format, views, not) in [(99, vec![98, 99, 0], 71), (70, vec![71, 72], 0), (29, vec![28, 29, 30], 24)] {
            let k = described(3, 64, 64, 1, 7, format);
            let t = Tex::new(&card, &k, &tiles::layout(&k).expect("a layout"), 1);
            let made = t.there().expect("a texture");
            let heap: ID3D12DescriptorHeap = {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() };
                // SAFETY: a plain creation.
                unsafe { gpu.device.CreateDescriptorHeap(&desc) }.expect("a heap")
            };
            let view = |f: u32| t.view(Some(&[f, 4, 0x1688, 0, 0, 7, 0, 0, 0, 0]));
            for f in views {
                let w = view(f).unwrap_or_else(|| panic!("{format} as {f}"));
                assert_eq!((w[4], w[5]), (0, 6));
                let desc = super::super::textures::as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&w);
                // SAFETY: a view of a live texture in a heap of ours.
                unsafe { gpu.device.CreateShaderResourceView(&made.resource, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart()) };
            }
            assert!(view(not).is_none(), "{format} as {not}");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn amd_disables_copy_queue_global_enhanced_barriers_by_default() {
        assert!(!copy_enhanced_barrier_for(true, None));
        assert!(copy_enhanced_barrier_for(false, None));
        assert!(copy_enhanced_barrier_for(true, Some("1")));
        assert!(!copy_enhanced_barrier_for(false, Some("0")));
    }

    #[test]
    fn a_heap_stays_when_the_others_have_no_stretch_for_what_is_in_it() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: HEAP[0],
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
            ..Default::default()
        };
        let make_heap = |stretches: Stretches, used: u64, sizes: &[u64]| {
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: test heap matching card layout.
            unsafe { gpu.device.CreateHeap(&desc, &mut heap) }.expect("heap");
            let of = sizes.iter().enumerate().map(|(i, &b)| (i as u64 * STEP[0], (b, Weak::new()))).collect();
            Some(Heap { heap: heap.unwrap(), bytes: HEAP[0], used, stretches, of, empty: None, closing: None, rests: None, no_room: None, born: Instant::now(), ready: 0 })
        };
        // Other heap has 1 MiB total free, split into 256 KiB holes (none fits a 512 KiB texture).
        let mut fragmented = Stretches::default();
        for i in 0..4u64 {
            fragmented.give(i * (512 << 10), 256 << 10);
        }
        let heaps = vec![
            make_heap(fragmented.clone(), HEAP[0] - (1 << 20), &[HEAP[0] - (1 << 20)]),
            make_heap(Stretches::of(HEAP[0] - (512 << 10)), 512 << 10, &[512 << 10]),
        ];
        assert!(!finds_room(&heaps, 1), "512 KiB texture cannot fit in 256 KiB holes");
        // Now give the other heap a single 512 KiB contiguous stretch -> fits!
        let mut contiguous = Stretches::default();
        contiguous.give(0, 512 << 10);
        let heaps_ok = vec![
            make_heap(contiguous, HEAP[0] - (512 << 10), &[HEAP[0] - (512 << 10)]),
            make_heap(Stretches::of(HEAP[0] - (512 << 10)), 512 << 10, &[512 << 10]),
        ];
        assert!(finds_room(&heaps_ok, 1), "512 KiB texture fits contiguous stretch");
        // Verify short-VRAM keeps 1 empty heap and releases a second empty heap.
        let mut h1 = make_heap(Stretches::of(HEAP[0]), 0, &[]).unwrap();
        h1.empty = Some(Instant::now());
        h1.closing = Some(Instant::now());
        let mut h2 = make_heap(Stretches::of(HEAP[0]), 0, &[]).unwrap();
        h2.empty = Some(Instant::now());
        let mut spare = true;
        assert!(!h1.goes(true, &mut spare) && !spare && h1.closing.is_none());
        assert!(h2.goes(true, &mut spare));
        drop(card);
    }

    #[test]
    fn fetch_back_respects_300s_cooldown_between_recovery_passes() {
        let t0 = Instant::now();
        let room = 8 << 30;
        let used = 4 << 30;
        let outside = OUTSIDE + (64 << 20);
        // First trigger enters Wanted, then Moving after STEADY.
        let (b, stayed) = fetch_back_step(Back::No(None), 0, outside, used, room, OUTSIDE, ROOM, t0).unwrap();
        assert!(matches!(b, Back::Wanted(_, None)));
        let t_move = t0 + STEADY;
        let (b, stayed) = fetch_back_step(b, stayed, outside, used, room, OUTSIDE, ROOM, t_move).unwrap();
        assert!(matches!(b, Back::Moving(_, _)));
        // Finish recovery -> Back::Over -> Back::No(Some(t_move)) after STEADY.
        let t_over = t_move + Duration::from_secs(5);
        let (b, stayed) = fetch_back_step(Back::Over(t_over, t_move, outside), stayed, 0, used, room, OUTSIDE, ROOM, t_over + STEADY).unwrap();
        assert!(matches!(b, Back::No(Some(_))));
        // Before APART (300 s) elapses, even fresh large eviction stays in Back::No(Some(_)).
        let (b_cool, _) = fetch_back_step(b, stayed, outside, used, room, OUTSIDE, ROOM, t_move + Duration::from_secs(120)).unwrap();
        assert!(matches!(b_cool, Back::No(Some(_))));
        // Once APART (300 s) elapses, a new eviction recovery pass can start.
        let (b_ready, _) = fetch_back_step(b, stayed, outside, used, room, OUTSIDE, ROOM, t_move + APART).unwrap();
        assert!(matches!(b_ready, Back::Wanted(_, Some(_))));
        // Small-VRAM thresholds catch 128 MiB evictions with 256 MiB headroom.
        let (b_small, _) = fetch_back_step(Back::No(None), 0, OUTSIDE_SMALL, room - ROOM_SMALL, room, OUTSIDE_SMALL, ROOM_SMALL, t0).unwrap();
        assert!(matches!(b_small, Back::Wanted(_, None)));
    }
}

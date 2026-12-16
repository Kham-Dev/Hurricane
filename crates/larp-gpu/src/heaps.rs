//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// A zeroed heap's size ([`Kind::Zeroed`]), and its largest piece. Smaller
/// than the others because a piece is never taken twice, so one live copy
/// retains its heap until every piece cut from that heap drops.
const ZEROED_HEAP: u64 = 16 << 20;
const ZEROED_MOST: u64 = 4 << 20;
/// Never-used room maintained ahead by [`refill_zeroed`]; refilled whenever
/// available never-used room falls below half of this target.
const ZEROED_ROOM: u64 = 128 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

#[inline]
fn heap_size(kind: Kind) -> u64 {
    if kind == Kind::Zeroed { ZEROED_HEAP } else { HEAP }
}

#[inline]
fn max_piece(kind: Kind) -> u64 {
    if kind == Kind::Zeroed { ZEROED_MOST } else { MOST }
}

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// The card's memory, for buffers that must start zeroed (host copies of
    /// title memory, `Host::zeroed_uav_buffer`): created without
    /// `D3D12_HEAP_FLAG_CREATE_NOT_ZEROED` so D3D12 guarantees zeroed bytes,
    /// and a cut piece is never reused (`dead` until the heap empties).
    Zeroed = 4,
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if matches!(self, Kind::Card | Kind::Zeroed) {
            crate::hostmem::Place::Card
        } else {
            crate::hostmem::Place::Pc
        }
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// Bytes of pieces given back that are never taken again ([`Kind::Zeroed`]).
    dead: u64,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == HEAP
    }
}

/// Retry cooldown after transient `E_OUTOFMEMORY` on heap creation (#4620).
const HEAP_RETRY_MS: u64 = 1_000;

#[inline]
fn pool_blocked(refused: bool, cooling_until: u64, now_ms: u64) -> bool {
    refused || (cooling_until != 0 && now_ms < cooling_until)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeapFailure {
    Cooling,
    Permanent,
    AlreadyRefused,
}

fn record_heap_failure(refused: &mut bool, cooling_until: &mut u64, is_oom: bool, now_ms: u64) -> HeapFailure {
    if *refused {
        return HeapFailure::AlreadyRefused;
    }
    if is_oom {
        *cooling_until = now_ms.saturating_add(HEAP_RETRY_MS);
        HeapFailure::Cooling
    } else {
        *refused = true;
        *cooling_until = 0;
        HeapFailure::Permanent
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// Said once: no more heaps of this kind can be made.
    refused: bool,
    /// Temporary backoff deadline (`now_ms`) after transient `E_OUTOFMEMORY`.
    cooling_until: u64,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: Mutex<[Pool; 5]> = Mutex::new([
    Pool { heaps: Vec::new(), refused: false, cooling_until: 0 },
    Pool { heaps: Vec::new(), refused: false, cooling_until: 0 },
    Pool { heaps: Vec::new(), refused: false, cooling_until: 0 },
    Pool { heaps: Vec::new(), refused: false, cooling_until: 0 },
    Pool { heaps: Vec::new(), refused: false, cooling_until: 0 },
]);

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Zeroed heaps released since the start (all cut pieces back), and zeroed
/// buffers placed.
static ZEROED_RELEASED: AtomicU64 = AtomicU64::new(0);
static ZEROED_PLACED: AtomicU64 = AtomicU64::new(0);
/// A background thread making zeroed heaps ahead is running ([`refill_zeroed`]).
static ZEROED_REFILLING: AtomicBool = AtomicBool::new(false);

fn pools() -> std::sync::MutexGuard<'static, [Pool; 5]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `LARP_ZEROED_COPIES` allows placing zero-initialized host copies
/// (`Shadow::uploaded_copy`, `card_for`) in pooled 16 MiB zeroed heaps
/// (default ON; `0`/`off`/`false`/`no` opts out).
fn zeroed_switch(value: Option<&str>) -> bool {
    !matches!(
        value.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(crate) fn zeroed_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_ZEROED_COPIES").ok();
        let on = zeroed_switch(raw.as_deref());
        tracing::info!(
            enabled = on,
            heap_mb = ZEROED_HEAP >> 20,
            max_piece_mb = ZEROED_MOST >> 20,
            headroom_mb = ZEROED_ROOM >> 20,
            "heaps (v60): zeroed 16 MiB pooled heaps for host buffer copies (LARP_ZEROED_COPIES)"
        );
        on
    })
}

/// Pure lifecycle rule for [`Kind::Zeroed`] heap release: a zeroed heap is
/// released once every byte ever cut from it has returned (`dead >= cut`) and
/// less than one quarter of the heap remains unused.
#[inline]
fn should_release_zeroed(heap_bytes: u64, free_bytes: u64, dead: u64) -> bool {
    let cut = heap_bytes.saturating_sub(free_bytes);
    dead >= cut && free_bytes < heap_bytes / 4
}

/// Never-used bytes currently available across all [`Kind::Zeroed`] heaps.
fn zeroed_room() -> u64 {
    pools()[Kind::Zeroed as usize].heaps.iter().flatten().map(|h| h.free_bytes).sum()
}

/// Keeps [`ZEROED_ROOM`] of never-used zeroed heap headroom prepared off the
/// hot recording thread whenever remaining room drops below half, gated on
/// `cardmem::may_place` so smaller-VRAM GPUs stay within their budget.
fn refill_zeroed() {
    if ZEROED_REFILLING.load(Ordering::Relaxed) || zeroed_room() >= ZEROED_ROOM / 2 {
        return;
    }
    {
        let pool = &pools()[Kind::Zeroed as usize];
        if pool_blocked(pool.refused, pool.cooling_until, crate::host::now_ms()) {
            return;
        }
    }
    if ZEROED_REFILLING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("larp-zeroed-refill".into()).spawn(|| {
        let started = std::time::Instant::now();
        let mut made = 0usize;
        while zeroed_room() < ZEROED_ROOM && made < 16 {
            if !crate::cardmem::may_place(ZEROED_HEAP) {
                break;
            }
            let Some(host) = crate::host::host() else { break };
            if make(&host.device, Kind::Zeroed, 0).is_none() {
                break;
            }
            made += 1;
        }
        ZEROED_REFILLING.store(false, Ordering::Release);
        if made > 0 {
            let held = pools()[Kind::Zeroed as usize].heaps.iter().flatten().count();
            tracing::info!(
                heaps = made,
                ms = format_args!("{:.1}", started.elapsed().as_secs_f64() * 1e3),
                held,
                held_mb = held as u64 * (ZEROED_HEAP >> 20),
                placed = ZEROED_PLACED.load(Ordering::Relaxed),
                released = ZEROED_RELEASED.load(Ordering::Relaxed),
                "heaps (v60): zeroed heaps pre-warmed in background (LARP_ZEROED_COPIES)"
            );
        }
    });
    if spawned.is_err() {
        ZEROED_REFILLING.store(false, Ordering::Release);
    }
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (&at, &n) = h.free.iter().find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            return Some((h.heap.clone(), i, at));
        }
        if pool_blocked(pool.refused, pool.cooling_until, crate::host::now_ms()) {
            return None;
        }
    }
    make(device, kind, len)
}

/// Creates a new heap of `kind` outside `POOLS`, optionally cutting its first
/// `len` bytes (`0` for background pre-warming), and installs it under `POOLS`.
#[track_caller]
fn make(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    {
        let pool = &pools()[kind as usize];
        if pool_blocked(pool.refused, pool.cooling_until, crate::host::now_ms()) {
            return None;
        }
    }
    let size = heap_size(kind);
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card | Kind::Zeroed => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        // Note: `D3D12_HEAP_FLAG_CREATE_NOT_ZEROED` is deliberately omitted so
        // D3D12 guarantees zero-initialized memory for `Kind::Zeroed`.
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let is_oom = made
        .as_ref()
        .err()
        .is_some_and(|e| e.code() == windows::core::HRESULT(crate::object::E_OUTOFMEMORY));
    let Some(heap) = made.ok().and(heap) else {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        match record_heap_failure(&mut pool.refused, &mut pool.cooling_until, is_oom, crate::host::now_ms()) {
            HeapFailure::Cooling => {
                static OOM_ONCE: std::sync::Once = std::sync::Once::new();
                OOM_ONCE.call_once(|| {
                    tracing::warn!(
                        kind = kind as usize,
                        retry_ms = HEAP_RETRY_MS,
                        "heap of placed buffers: transient E_OUTOFMEMORY; cooling down for 1 s before retrying (said once)"
                    );
                });
            }
            HeapFailure::Permanent => {
                tracing::warn!(
                    kind = kind as usize,
                    "no heap for placed buffers: buffers of this kind are committed from now on"
                );
            }
            HeapFailure::AlreadyRefused => {}
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    crate::residency::set_heap(
        device,
        &heap,
        match kind {
            Kind::Card => crate::residency::Priority::Critical,
            Kind::Zeroed => crate::residency::Priority::Elevated,
            _ => crate::residency::Priority::Low,
        },
    );
    crate::host::name(&heap, || {
        if kind == Kind::Zeroed {
            "a zeroed heap of placed copies".into()
        } else {
            "a heap of placed buffers".into()
        }
    });
    let mut free = BTreeMap::new();
    if size > len {
        free.insert(len, size - len);
    }
    let made = Heap { heap: heap.clone(), free, free_bytes: size - len, dead: 0 };
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back"). For [`Kind::Zeroed`], freed pieces are never reused; the
/// heap is released once every cut piece returns and under a quarter remains
/// unused.
fn put_back(kind: usize, heap: usize, mut at: u64, mut len: u64) {
    if kind == Kind::Zeroed as usize {
        let released = {
            let mut pools = pools();
            let pool = &mut pools[kind];
            let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
            h.dead += len;
            if should_release_zeroed(ZEROED_HEAP, h.free_bytes, h.dead) {
                pool.heaps[heap].take()
            } else {
                None
            }
        };
        if let Some(h) = released {
            crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Card, ZEROED_HEAP);
            ZEROED_RELEASED.fetch_add(1, Ordering::Relaxed);
            COUNT[3].fetch_add(1, Ordering::Relaxed);
            drop(h);
        }
        return;
    }
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        let other_empty = || pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
        if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && other_empty() {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    // Dropped outside the lock: the host's release of the heap.
    if let Some(h) = released {
        let place = if kind == Kind::Card as usize { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc };
        crate::hostmem::heap_of_pieces_gone(place, HEAP);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > max_piece(kind) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    if kind == Kind::Zeroed {
        refill_zeroed();
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    if kind == Kind::Zeroed {
        ZEROED_PLACED.fetch_add(1, Ordering::Relaxed);
        static HB_ZEROED: AtomicBool = AtomicBool::new(false);
        if !HB_ZEROED.load(Ordering::Relaxed) && !HB_ZEROED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                first_size = len,
                "heaps (v60): first zeroed host buffer copy placed from pooled 16 MiB heap"
            );
        }
    }
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
pub(crate) fn zeroed_released_count() -> u64 {
    ZEROED_RELEASED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeroed_switch_defaults_on_and_honors_opt_out() {
        assert!(zeroed_switch(None));
        assert!(zeroed_switch(Some("1")));
        assert!(zeroed_switch(Some("on")));
        assert!(!zeroed_switch(Some("0")));
        assert!(!zeroed_switch(Some("off")));
        assert!(!zeroed_switch(Some("false")));
        assert!(!zeroed_switch(Some("NO")));
    }

    #[test]
    fn zeroed_heap_release_rule_requires_all_cut_dead_and_under_quarter_unused() {
        // 16 MiB heap, 4 MiB unused (exactly 1/4) -> stay alive to drain remaining 4 MiB.
        assert!(!should_release_zeroed(ZEROED_HEAP, ZEROED_HEAP / 4, 12 << 20));
        // 16 MiB heap, 3 MiB unused (< 1/4), 13 MiB cut:
        // - 12 MiB dead -> 1 MiB still live -> MUST NOT release.
        assert!(!should_release_zeroed(ZEROED_HEAP, 3 << 20, 12 << 20));
        // - 13 MiB dead -> all cut pieces back -> MUST release.
        assert!(should_release_zeroed(ZEROED_HEAP, 3 << 20, 13 << 20));
        // 16 MiB heap, 0 MiB unused, all 16 MiB dead -> MUST release.
        assert!(should_release_zeroed(ZEROED_HEAP, 0, ZEROED_HEAP));
        // Fresh untouched heap (16 MiB unused, 0 cut, 0 dead) -> MUST NOT release.
        assert!(!should_release_zeroed(ZEROED_HEAP, ZEROED_HEAP, 0));
    }

    #[test]
    fn transient_oom_cools_down_instead_of_permanently_disabling_heaps() {
        let mut refused = false;
        let mut cooling_until = 0u64;

        // Transient E_OUTOFMEMORY sets a 1 s retry window without setting `refused`.
        assert_eq!(record_heap_failure(&mut refused, &mut cooling_until, true, 5_000), HeapFailure::Cooling);
        assert!(!refused);
        assert_eq!(cooling_until, 5_000 + HEAP_RETRY_MS);
        assert!(pool_blocked(refused, cooling_until, 5_999));
        assert!(!pool_blocked(refused, cooling_until, 6_000));

        // Non-OOM failure permanently disables the pool.
        assert_eq!(record_heap_failure(&mut refused, &mut cooling_until, false, 6_000), HeapFailure::Permanent);
        assert!(refused);
        assert!(pool_blocked(refused, cooling_until, 99_999));
        assert_eq!(record_heap_failure(&mut refused, &mut cooling_until, true, 99_999), HeapFailure::AlreadyRefused);
    }
}

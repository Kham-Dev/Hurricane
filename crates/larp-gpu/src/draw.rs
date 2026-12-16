//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use larp_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::tablefill::Described;

const ROOT_CONSTANTS_INLINE: usize = 16;

/// Inline-backed storage for D3D12 root 32-bit constants (`<= 16` dwords
/// inline with zero heap allocation or `Drop`, spilling to `Vec<u32>` only
/// when a root parameter exceeds 16 dwords).
#[derive(Debug, Clone)]
enum RootConstants {
    Inline { buf: [u32; ROOT_CONSTANTS_INLINE], len: u8 },
    Heap(Vec<u32>),
}

impl RootConstants {
    #[inline]
    fn empty() -> Self {
        Self::Inline { buf: [0; ROOT_CONSTANTS_INLINE], len: 0 }
    }

    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn write_at(&mut self, offset: usize, values: &[u32]) {
        let end = offset + values.len();
        match self {
            Self::Inline { buf, len } if end <= ROOT_CONSTANTS_INLINE => {
                let old = usize::from(*len);
                if offset > old {
                    buf[old..offset].fill(0);
                }
                buf[offset..end].copy_from_slice(values);
                if end > old {
                    *len = end as u8;
                }
            }
            Self::Inline { buf, len } => {
                let old = usize::from(*len);
                let mut v = Vec::with_capacity(end);
                v.extend_from_slice(&buf[..old]);
                v.resize(end, 0);
                v[offset..end].copy_from_slice(values);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => {
                if v.len() < end {
                    v.resize(end, 0);
                }
                v[offset..end].copy_from_slice(values);
            }
        }
    }
}

impl std::ops::Deref for RootConstants {
    type Target = [u32];

    #[inline]
    fn deref(&self) -> &[u32] {
        self.as_slice()
    }
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(RootConstants),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): whether [`CAST_USE`]
    /// was touched during the previous bind so empty binds (>99.9%) skip
    /// `RefCell::borrow_mut` + `Vec::clear`.
    static CAST_USE_DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 12] = [
    // PS_BakeDecorations_*
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // PS_DecorationBlend_* (one-time character decoration passes, #335)
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // One-time env BRDF / area light / hair phase LUT integration (e4d137db, #335):
    // dropped once, these targets stay zeroed (black skin, crushed interiors).
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    let host_pointers: Vec<usize> = heaps
        .iter()
        .map(|heap| std::ptr::from_ref(heap.host().unwrap()) as usize)
        .collect();
    {
        let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.get_or_insert_with(Default::default);
        for &at in &host_pointers {
            picks.entry(at).or_insert_with(Picks::default);
        }
    }
    drop(heaps);
    let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
    for &at in &host_pointers {
        assert!(
            !guard.as_ref().is_some_and(|picks| picks.contains_key(&at)),
            "a destroyed heap's picks must go"
        );
    }
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    hud_radar_group: u8,
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    /// Reused output for the HUD's projected scissors; avoids one Vec allocation per draw.
    hud_scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`larp_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's.
    /// Cached `(list_id, heaps, gpu)` for `heap_buffers` ([0]) and `view_shifts` ([1]).
    heap_tables: [(u64, [usize; 2], u64); 2],
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// `descriptor::stage::seq()` when `root_uav_slots` was first populated on
    /// this host list; checked at `coalesce_reset` so recreated title buffers
    /// never reuse a stale copy across coalesced command lists.
    root_uav_seq: u64,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: crate::host::FastMap<u32, Box<Built>>,
    /// Direct-indexed fast path for persistent table indices `< PERSISTENT_FAST_LIMIT`,
    /// avoiding `110.8M` `FastMap` hash lookups per session (`v24` PGO).
    persistent_fast: Vec<Option<Box<Built>>>,
    /// Indices currently populated in `persistent_fast`, so `tables_done()` /
    /// `clear()` touch only active entries.
    persistent_fast_used: Vec<u32>,
    /// Recycled [`Built`] allocations for [`State::persistent`], capped so
    /// idle lists do not retain per-table scratch buffers indefinitely.
    built_pool: Vec<Box<Built>>,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// Inline 4-byte-aligned bump-pointer scratch slab for `SLOT_TABLES`
    /// descriptor-slot lists, avoiding `HostList::scratch` Mutex locks and
    /// 256-byte padding on every table bind.
    table_slab: TableSlab,
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// Per-list cache of SRV slot words made by [`State::view_entry`]
    /// for immutable placed fed-heap buffer records, keyed by
    /// `(heap_key, record_i, record_generation) -> (slot_word, only_held, list_refresh_key)`.
    /// When `only_held` is true (fed-heap/owned `Shadow`), the hold lasts the
    /// entire `HostList` regardless of `refresh_key`. Cleared in `tables_done()`,
    /// `State::clear()`, and whenever `stage::moved()` advances.
    byte_views: crate::host::FastMap<(usize, u32, u32), (u32, bool, (u64, u64))>,
    /// `descriptor::stage::moved()` stamp at which `byte_views` entries were
    /// captured; any advance invalidates `byte_views` so moved staged slots are
    /// never reused.
    byte_views_moved: u64,
    /// Per-list cache of raw SRV slots created for non-fed `Constants::At`
    /// views (`(heap_key, buffer_raw, offset, rounded_size) -> single_slot`).
    /// Eliminates duplicate `CreateShaderResourceView` (`HostHeap::raw_at`)
    /// and dynamic-slot churn across draws; cleared in `tables_done()` / `clear()`.
    const_views: crate::host::FastMap<(usize, usize, u64, u64), u32>,
    /// Per-list cache of scratch-filled CPU `table_constants` slots
    /// (`(heap_key, refresh_key, address, size) -> single_slot`), avoiding
    /// duplicate `scratch_view` + `defer_fill` + `HostHeap::raw_at` when the
    /// same CPU constant range is bound repeatedly within a list epoch.
    scratch_const_views: crate::host::FastMap<(usize, (u64, u64), u64, u32), u32>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    /// Heap-boxed table-list scratch vectors swapped out via one 8-byte `Option::take`
    /// per bind instead of `std::mem::take` + `drop_glue` on 5 individual `Vec`s.
    table_scratch: Option<Box<TableScratch>>,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// Cached zero-GS `TOPO(19)` expanded indirect argument buffer for the
    /// current `(refresh_key, indirect_epoch, kind, stride, max, arguments, count)`.
    rect_indirect_cache: Option<RectIndirectCache>,
    /// While a stage's tables are walked (`State::bind`): true when the current
    /// stage's shader cannot store to buffers (`!Translated::stores`). Stored
    /// inline on `State` instead of `thread_local!` (eliminates 223M TLS ops).
    stage_no_stores: bool,
}

/// Cached zero-GS expanded indirect argument record on the current host list.
struct RectIndirectCache {
    refresh_key: (u64, u64),
    indirect_epoch: u64,
    kind: u32,
    stride: u32,
    max: u32,
    arguments: u64,
    count: Option<u64>,
    buffer: ID3D12Resource,
    offset: u64,
    dst_stride: u32,
}
// SAFETY: D3D12 resources are free-threaded COM objects.
unsafe impl Send for RectIndirectCache {}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own set calls (which empty the note): the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
type InputKey = ((u64, u64), u64, u64, u32);

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 256;

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot); bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::seq`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// 256-bit occupancy mask (`4 * 64 == MEMO_SLOTS`) so `clear()` visits only
    /// populated slots instead of scanning all 256 slots on every seq/list reset.
    occupied: [u64; MEMO_SLOTS / 64],
    /// Slots that hold an answer.
    filled: usize,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
}

impl Memo {
    fn clear(&mut self) {
        if self.filled > 0 {
            for (word_idx, word) in self.occupied.iter_mut().enumerate() {
                let mut bits = *word;
                *word = 0;
                let base = word_idx << 6;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    self.slots[base + bit] = None;
                    bits &= bits - 1;
                }
            }
            self.filled = 0;
        }
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<&std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        // Bytes of the fed heap: its one copy, which every title buffer in
        // the heap answers with and no change replaces
        // (`crate::descriptor::host::fed_bytes`): no lookup, nothing kept,
        // borrowed directly with zero `Arc` refcount traffic across cores.
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            static HEARTBEAT: std::sync::Once = std::sync::Once::new();
            HEARTBEAT.call_once(|| {
                tracing::info!(
                    memo_slots = MEMO_SLOTS,
                    "draw: zero-clone Memo::find active (borrowed fed/memo Shadow refs)"
                );
            });
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed);
        }
        // Before the find: a change it does not see moves the count after.
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 56) as usize & (MEMO_SLOTS - 1);
        if self.slots[i].as_ref().is_some_and(|(a, l, _)| *a == address && *l == len) {
            let shadow = &self.slots[i].as_ref().expect("checked hit").2;
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow);
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len)?;
        if self.slots[i].is_none() {
            self.filled += 1;
        }
        self.occupied[i >> 6] |= 1u64 << (i & 63);
        self.slots[i] = Some((address, len, found));
        self.slots[i].as_ref().map(|e| &e.2)
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none: any change since empties
    /// it), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// Direct-index ceiling for [`State::persistent_fast`] (title uses ~108 persistent tables).
const PERSISTENT_FAST_LIMIT: usize = 256;

/// Heap-boxed scratch vectors for [`State::bind`] / [`State::table_lists`],
/// moved by a single pointer swap rather than per-`Vec` `std::mem::take`.
#[derive(Default)]
struct TableScratch {
    made: Vec<(u8, u32)>,
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
    viewed: Vec<(u32, ResourceType, Option<(u32, u32)>)>,
}

impl TableScratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let TableScratch { made, words, starts, selected, viewed } = self;
        made.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
        viewed.reuse();
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, addresses, constants, rtvs } = self;
        values.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_batch(&mut self.dynamic);
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        self.memo.clear();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        self.rect_indirect_cache = None;
        // The staged slots its lists named may be given back.
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        crate::descriptor::release_dynamic_batch(&mut self.dynamic);
        self.held.clear();
        self.root_uav_slots.clear();
        self.root_uav_seq = 0;
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        self.table_slots.iter_mut().flatten().for_each(SlotTable::reuse);
        for i in self.persistent_fast_used.drain(..) {
            if let Some(mut b) = self.persistent_fast[i as usize].take() {
                b.reuse();
                if self.built_pool.len() < BUILT_POOL_MOST {
                    self.built_pool.push(b);
                }
            }
        }
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.singles.1.clear();
        self.table_slab.clear();
        self.list_views.clear();
        self.byte_views.clear();
        self.byte_views_moved = 0;
        self.const_views.clear();
        self.scratch_const_views.clear();
        self.tables_gone = true;
    }
}

/// Size of each scratch slab carved from [`HostList::scratch_view`] for
/// `SLOT_TABLES` descriptor-slot lists (64 KiB = 16,384 `u32` words per slab).
const TABLE_SLAB_BYTES: usize = 64 << 10;

/// Inline 4-byte-aligned bump-pointer scratch slab for [`State::place`].
/// `SLOT_TABLES` reads one `ByteAddressBuffer` SRV from byte 0 (`align = 4`),
/// so packing consecutive lists at 4-byte alignment avoids per-table
/// `HostList::scratch` mutex acquisitions and 256-byte CBV alignment padding.
#[derive(Default)]
struct TableSlab {
    list_id: u64,
    heap_key: usize,
    chunk: usize,
    base_offset: u64,
    base_ptr: Option<std::ptr::NonNull<u8>>,
    used: usize,
    cap: usize,
    view: u32,
}

// SAFETY: `base_ptr` points into persistently mapped host upload scratch memory
// kept alive by the owning `HostList` until `State::reset` / `State::drop_tables`,
// which clear `TableSlab` before or when the list's scratch chunks can be reused.
unsafe impl Send for TableSlab {}

impl TableSlab {
    fn clear(&mut self) {
        self.list_id = 0;
        self.heap_key = 0;
        self.chunk = 0;
        self.base_offset = 0;
        self.base_ptr = None;
        self.used = 0;
        self.cap = 0;
        self.view = 0;
    }

    /// Bumps `bytes` (non-zero multiple of 4) from the active slab if
    /// `(list_id, heap_key)` matches and enough space remains.
    #[inline]
    fn alloc(&mut self, list_id: u64, heap_key: usize, bytes: usize) -> Option<(usize, u64, *mut u32)> {
        if bytes == 0 || self.list_id != list_id || self.heap_key != heap_key || self.chunk == 0 {
            return None;
        }
        let base = self.base_ptr?;
        let next = self.used.checked_add(bytes)?;
        if next > self.cap {
            return None;
        }
        let at = self.used;
        self.used = next;
        // SAFETY: `at + bytes <= self.cap` and `base` covers `self.cap` mapped
        // bytes inside the active scratch chunk, aligned to 4 bytes (`bytes` is `4 * n`).
        let ptr = unsafe { base.as_ptr().add(at) }.cast::<u32>();
        Some((self.chunk, self.base_offset + at as u64, ptr))
    }
}

/// A table slot index. `tablefill::INDEX` is the complete index field in
/// an entry, so the byte-slot lists need no wider integer.
type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Counts`]) is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too.
#[derive(Default)]
struct Built {
    /// It holds a list.
    made: bool,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// The table's size in slots.
    count: u32,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// How many of `entries` are [`OWED`], and which, a bit by the entry's
    /// slot of the table.
    owed: u32,
    /// Conservative bitmask of [`Lasts`] values present among `entries`
    /// (`1 << (lasts as u8)`), letting standing tables prove `counts != now`
    /// affects zero entries in O(1).
    lasts_mask: u8,
    owing: Vec<u64>,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// True if any non-constant word in `words` carries a non-zero `SLOT_SHIFT_MASK`.
    has_shifts: bool,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<TableSlot>,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// Cached `TableSlab` copy of `words` with every `bytes` entry resolved to
    /// a host SRV slot (for `table_plan.every_slot` stages), avoiding repeated
    /// per-draw table copies and `self.put()` writes across standing binds.
    every_words: Vec<u32>,
    every_chunk: usize,
    every_offset: u64,
    every_replaced: bool,
    every_valid: bool,
    /// A transient table's, for a build from the list of the fill before
    /// at this root slot ([`State::stand`]): whether a list stood here when
    /// the fill now bound was bound ([`State::set_table`]), the layout the
    /// list was built from, and by entry the 32 bytes of the record its
    /// word was found from (none past the heap's end).
    prior: bool,
    layout: u64,
    layout_hdr: u64,
    records: Vec<Option<[u64; 4]>>,
    /// The entries and the bytes' slots of the list before, while a build
    /// reads them (kept for their room).
    before: Vec<u32>,
    before_bytes: Vec<TableSlot>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
}

impl Reads<'_> {
    #[inline]
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    #[inline]
    fn has(&self, k: u32) -> bool {
        self.names(k) || (!self.picks.is_empty() && self.picks.binary_search(&k).is_ok())
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
///
/// `used`: the slot was set or its list built since its list was last
/// emptied ([`SlotTable::reuse`]): the empty at a list's end skips the
/// slots no bind of the list touched, whose lists, behind boxes of their
/// own, are empty already.
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    used: bool,
    built: Box<Built>,
}

/// Max capacity kept per vector inside a [`Built`] across list resets.
/// Raised from 4 KiB to 32 KiB so `Built::records` (40 B/entry) stays cached
/// across resets for typical descriptor tables instead of reallocating every list.
const BUILT_KEEP_BYTES: usize = 32 << 10;
/// Max recycled [`Built`] boxes kept per idle [`State`].
const BUILT_POOL_MOST: usize = 8;

fn reuse_built_vec<T>(v: &mut Vec<T>) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > BUILT_KEEP_BYTES {
        *v = Vec::new();
    } else {
        v.clear();
    }
}

impl Built {
    /// Empties the built list and drops oversized per-vector capacities so
    /// idle command lists do not retain megabytes of descriptor-table scratch.
    fn reuse(&mut self) {
        self.made = false;
        self.prior = false;
        self.owed = 0;
        self.lasts_mask = 0;
        self.every_valid = false;
        reuse_built_vec(&mut self.entries);
        reuse_built_vec(&mut self.owing);
        reuse_built_vec(&mut self.at);
        reuse_built_vec(&mut self.words);
        reuse_built_vec(&mut self.every_words);
        reuse_built_vec(&mut self.bytes);
        reuse_built_vec(&mut self.records);
        reuse_built_vec(&mut self.before);
        reuse_built_vec(&mut self.before_bytes);
        reuse_built_vec(&mut self.found);
    }
}

impl SlotTable {
    /// Its list emptied ([`Built::reuse`]); nothing to do where it was not
    /// used since it was last emptied.
    fn reuse(&mut self) {
        if std::mem::take(&mut self.used) {
            self.built.reuse();
        }
    }

    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.built.reuse();
    }
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;
/// In an entry of [`Built::entries`]: the entry's word holds a staged view slot
/// inside `stage_bounds` (`Own::None`, non-null); lets `read_entry` hit `Seen`
/// directly without re-decoding the record or hashing `carried_check` while
/// `built.counts.moved == now.moved`.
const STAGED: u32 = 1 << 26;
/// In an entry of [`Built::entries`]: set alongside [`STAGED`] when the staged
/// view is a texture view (`Quick::texture` / `Taken::is_texture()`).
const STAGED_TEX: u32 = 1 << 25;

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied (a mirrored copy, a texture); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
}

impl Lasts {
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            _ => Lasts::Counts,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, what the word is, and whether the word is a staged slot (and texture).
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
    staged: bool,
    staged_tex: bool,
}

#[derive(Clone, Copy)]
struct BindListsCtx<'a> {
    heap: &'a crate::descriptor::Heap,
    host: &'a crate::descriptor::host::HostHeap,
    heap_key: usize,
    staged_here: bool,
    stage_bounds: Option<(u32, u32)>,
    /// Preloaded `(start, end)` bounds of `host`'s fed-heap view once initialized.
    hv_bounds: Option<(u64, u64)>,
    /// True once `list` holds `heapfeed::FED`, letting fed-heap `bytes_word` and
    /// `table_constants` skip `copy_holding` / `owned_use` / `hold_copy`.
    fed_held: bool,
    /// Hoisted `stage::now()` (`frame::current() + 1`) shared across all table
    /// entries in this draw/dispatch bind.
    stage_now: u64,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// Standing table's cached `every_slot` slot-view copy (`Built::every_words`).
    Every(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    named: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]).
#[derive(Clone, Copy)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read | Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin(&mut self, list: &HostList, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in the
    /// current list, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    ///
    /// Callers sync `refreshes_now` / `textures_now` / `objects_now` once per
    /// bind (and `textures_now` whenever `readable()` returns `None`, which
    /// covers every texture UAV write and alias copy), keeping this a pure
    /// bitset check with zero per-entry atomic loads.
    #[inline(always)]
    fn ready(&self, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            (kind == ResourceType::Srv && self.texture.test(n)).then_some(Lasts::Counts)
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                Some(Lasts::List)
            } else if self.write.test(n) {
                Some(Lasts::Counts)
            } else {
                None
            }
        } else if self.owned_read.test(n) {
            Some(Lasts::List)
        } else if self.object_read.test(n) {
            Some(Lasts::Opening)
        } else if self.read.test(n) {
            Some(Lasts::Counts)
        } else {
            None
        }
    }

    /// Slot `n`'s view was made readable in the current list, `steady` so.
    #[inline]
    fn made_ready(&mut self, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read => self.read.set(n),
            Steady::Any => {
                // (A view of nothing is a texture view to `quick` too.)
                self.read.set(n);
                self.write.set(n);
                self.texture.set(n);
            }
            Steady::Texture => self.texture.set(n),
        }
    }

    fn refreshes_now(&mut self, list: &HostList) {
        let epoch = list.refresh_key().1;
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn textures_now(&mut self, list: &HostList) {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    #[inline(always)]
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    #[cold]
    #[inline(never)]
    fn grow_for(&mut self, at: usize) {
        self.words.resize(at + 1, 0);
    }

    #[inline(always)]
    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.grow_for(at);
        }
        let w = &mut self.words[at];
        if *w == 0 {
            self.set.push(at as u32);
        }
        *w |= 1 << (n % 64);
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
const LIST_MOST: u32 = 1 << 14;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// None where a program was declared to write it (the card's bytes are not
/// the system copy's) or with no scratch memory: the copy on the card is
/// kept.
fn piece_constants(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        #[cfg(feature = "diagnostics")]
        crate::host::CARD_CONSTANTS[10].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        #[cfg(feature = "diagnostics")]
        crate::host::CARD_CONSTANTS[11].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    Some(Constants::At(buffer.to_owned(), offset))
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// Already materialized into a dynamic raw SRV slot of this list
    /// (`State::scratch_const_views`): zero `scratch_view`, `defer_fill`,
    /// COM clone, or `CreateShaderResourceView`.
    CachedSlot(u32),
    /// At this byte of a buffer of the host's, on 256 bytes with room for
    /// the view: a raw view is made of them at a slot of the list's own
    /// (deduplicated through `State::const_views`).
    At(ID3D12Resource, u64),
    /// Newly allocated CPU scratch fill (`list.scratch_view` + `defer_fill`):
    /// materialized into a single slot and recorded in `State::scratch_const_views`.
    ScratchNew(ID3D12Resource, u64),
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
#[allow(clippy::too_many_arguments)]
fn table_constants(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    heap_key: usize,
    memo: &mut Memo,
    scratch_const_views: &crate::host::FastMap<(usize, (u64, u64), u64, u32), u32>,
    address: u64,
    size: u32,
    hv_bounds: &mut Option<(u64, u64)>,
    fed_held: &mut bool,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // Fast path: once this list already holds the fed heap and `heap_view`
    // bounds are known, any 16-byte-aligned constant range inside `hv_bounds`
    // maps directly to `Constants::InHeap` with zero atomic loads or `Memo`/`Shadow` traffic.
    #[cfg(not(feature = "diagnostics"))]
    if *fed_held
        && let Some(units) = crate::descriptor::host::HostHeap::heap_view_in(*hv_bounds, address, size)
    {
        return Some(Constants::InHeap(units));
    }
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            *fed_held = true;
            if hv_bounds.is_none() {
                *hv_bounds = host.heap_view_bounds();
            }
            #[cfg(feature = "diagnostics")]
            crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on 256 bytes with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::At(shadow.buffer.clone(), offset));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On 256 bytes with the
    // view's room they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        #[cfg(not(feature = "diagnostics"))]
        let _ = which;
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            #[cfg(feature = "diagnostics")]
            if address.is_multiple_of(256) {
                crate::host::CARD_CONSTANTS[7].fetch_add(1, Ordering::Relaxed);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                #[cfg(feature = "diagnostics")]
                crate::host::CARD_CONSTANTS[8].fetch_add(1, Ordering::Relaxed);
                if let Some(at) = piece_constants(list, address, size) {
                    #[cfg(feature = "diagnostics")]
                    crate::host::CARD_CONSTANTS[9].fetch_add(1, Ordering::Relaxed);
                    return Some(at);
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[which + 1].fetch_add(1, Ordering::Relaxed);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[which + 2].fetch_add(1, Ordering::Relaxed);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[which].fetch_add(1, Ordering::Relaxed);
            return Some(Constants::At(shadow.buffer.clone(), offset));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        thread_local! {
            static RECENT: [std::cell::Cell<Option<u64>>; 32] = const { [const { std::cell::Cell::new(None) }; 32] };
        }
        static NAMED_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        let key = address >> 16;
        if !NAMED_FULL.load(Ordering::Relaxed)
            && RECENT.with(|recent| {
                let index = (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 59) as usize;
                recent[index].replace(Some(key)) != Some(key)
            })
        {
            let first = {
                let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
                let first = named.len() < 32 && !named.contains(&key);
                if first {
                    named.push(key);
                    if named.len() == 32 {
                        NAMED_FULL.store(true, Ordering::Relaxed);
                    }
                }
                first
            };
            if first {
                let (start, len) = shadow.span();
                tracing::debug!(
                    "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                     the copy of {start:#x}+{len:#x}",
                    address - start,
                );
            }
        }
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::At(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(&shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(&shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && shadow.owned()
        && let Some(at) = on_card(&shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let key = (heap_key, list.refresh_key(), address, size);
    if let Some(&slot) = scratch_const_views.get(&key) {
        return Some(Constants::CachedSlot(slot));
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    Some(Constants::ScratchNew(buffer.to_owned(), offset))
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

/// Draws recorded on the host GPU so far, from the lists closed so far
/// ([`ListDrawCounts`]).
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// One list's draws, dispatches and drops since its last close, added into
/// the totals ([`drawn`], [`dispatched`], [`take_dropped`]) when it closes.
/// Totals bumped on every draw would be one cache line that every recording
/// thread pulls back and forth; a list's own counts sit on a line of their
/// own that only its recording thread writes.
///
/// A D3D12 list is not free-threaded: one thread records it at a time, and
/// whatever hands it to another thread orders the two. So a bump is a load
/// and a store, not a locked add: no two bumps of one list overlap.
///
/// What a reader of the totals sees: a list's counts at its first reading
/// after the list's close, none before. A list is closed before it is
/// submitted, so at a present the totals hold every list submitted for that
/// frame. A reader on a timer (the frame line, the profiler's plots) can
/// read while a list is still being recorded and then counts it one reading
/// later. No count is lost or counted twice: sums over readings are exact.
#[repr(align(64))]
pub(crate) struct ListDrawCounts {
    drawn: AtomicU64,
    dispatched: AtomicU64,
    dropped: AtomicU64,
}

impl ListDrawCounts {
    pub(crate) const fn new() -> Self {
        Self { drawn: AtomicU64::new(0), dispatched: AtomicU64::new(0), dropped: AtomicU64::new(0) }
    }

    /// Bumps a counter only the list's recording thread writes.
    #[inline]
    fn bump(counter: &AtomicU64) {
        counter.store(counter.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    }

    /// A draw (or mesh dispatch) run on the host.
    #[inline]
    pub(crate) fn drew(&self) {
        Self::bump(&self.drawn);
    }

    /// A dispatch run on the host.
    #[inline]
    pub(crate) fn dispatched(&self) {
        Self::bump(&self.dispatched);
    }

    /// A draw, mesh dispatch or dispatch recorded but not run on the host.
    #[inline]
    pub(crate) fn dropped(&self) {
        Self::bump(&self.dropped);
    }

    /// The counts since the last take (drawn, dispatched, dropped), zeroed.
    fn take(&self) -> [u64; 3] {
        [&self.drawn, &self.dispatched, &self.dropped].map(|c| c.swap(0, Ordering::Relaxed))
    }

    /// Adds the counts into `totals` (drawn, dispatched, dropped) and zeroes them.
    fn flush_into(&self, totals: [&AtomicU64; 3]) {
        for (total, n) in totals.into_iter().zip(self.take()) {
            if n != 0 {
                total.fetch_add(n, Ordering::Relaxed);
            }
        }
    }

    /// Adds the counts into the totals and zeroes them: at the list's close,
    /// on the thread that closes it, and when the list is dropped.
    pub(crate) fn flush(&self) {
        self.flush_into([&DRAWN, &DISPATCHED, &DROPPED]);
    }
}

impl Drop for ListDrawCounts {
    /// A list dropped with counts not yet flushed (never closed since its
    /// last draws) still has them in the totals.
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod list_draw_counts_tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::ListDrawCounts;

    fn totals() -> [AtomicU64; 3] {
        [const { AtomicU64::new(0) }; 3]
    }

    fn read(t: &[AtomicU64; 3]) -> [u64; 3] {
        t.each_ref().map(|c| c.load(Ordering::Relaxed))
    }

    #[test]
    fn list_draws_reach_the_total_at_close() {
        let t = totals();
        let list = ListDrawCounts::new();
        for _ in 0..5 {
            list.drew();
        }
        for _ in 0..3 {
            list.dispatched();
        }
        list.dropped();
        list.dropped();
        // Nothing reaches the totals before the close.
        assert_eq!(read(&t), [0, 0, 0]);
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [5, 3, 2], "drawn, dispatched, dropped after the first close");
        // A second close with nothing new adds nothing; a reused list adds
        // only what it recorded since.
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [5, 3, 2], "a close with no new draws adds nothing");
        list.drew();
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [6, 3, 2], "only the draws since the last close are added");
    }

    #[test]
    fn lists_closed_on_many_threads_sum_to_every_draw() {
        const THREADS: u64 = 8;
        const DRAWS: u64 = 10_000;
        let t = totals();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    let list = ListDrawCounts::new();
                    for i in 0..DRAWS {
                        list.drew();
                        if i % 10 == 0 {
                            list.dropped();
                        }
                    }
                    list.flush_into(t.each_ref());
                });
            }
        });
        assert_eq!(read(&t), [THREADS * DRAWS, 0, THREADS * DRAWS / 10]);
    }

    /// Shared total bumped by every thread per draw against a per-list count
    /// flushed once at close. Run:
    /// `cargo test --release -p larp-gpu list_draw_counts_throughput -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark: run with --release --ignored --nocapture"]
    fn list_draw_counts_throughput() {
        use std::hint::black_box;
        use std::time::Instant;
        const THREADS: usize = 8;
        const DRAWS: u64 = 20_000_000;
        let shared = AtomicU64::new(0);
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    for _ in 0..DRAWS {
                        black_box(&shared).fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        let shared_ms = start.elapsed().as_secs_f64() * 1e3;
        assert_eq!(shared.load(Ordering::Relaxed), THREADS as u64 * DRAWS);

        let t = totals();
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    let list = ListDrawCounts::new();
                    for _ in 0..DRAWS {
                        black_box(&list).drew();
                    }
                    list.flush_into(t.each_ref());
                });
            }
        });
        let list_ms = start.elapsed().as_secs_f64() * 1e3;
        assert_eq!(read(&t)[0], THREADS as u64 * DRAWS);
        let per = |ms: f64| ms * 1e6 / (THREADS as f64 * DRAWS as f64);
        println!(
            "{THREADS} threads x {DRAWS} draws: shared atomic {shared_ms:.1} ms ({:.2} ns/draw), \
             per-list counts {list_ms:.1} ms ({:.2} ns/draw), {:.1}x",
            per(shared_ms),
            per(list_ms),
            shared_ms / list_ms
        );
    }
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed.
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked<T = crate::shadow::Shadow> {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<T>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

impl<T> Picked<T> {
    fn same(&self, other: &Self) -> bool {
        self.entry == other.entry
            && self.watch == other.watch
            && match (&self.copy, &other.copy) {
                (None, None) => true,
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.0, &b.0) && a.1 == b.1 && a.2 == b.2,
                _ => false,
            }
    }
}

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for.
struct Picks<T = crate::shadow::Shadow> {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked<T>>,
    /// (entry, slot) of the slots whose record names a table entry.
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    /// The slots of each watched range.
    by_watch: crate::host::FastMap<(u64, u64), std::collections::BTreeSet<u32>>,
    /// Spatial bucket index (1 MiB buckets) of active keys in `by_watch` with
    /// `end - start <= WATCH_LARGE`, so per-frame `heap_buffers` change checks
    /// visit only buckets overlapping `changes` instead of scanning all tens of
    /// thousands of watched ranges.
    by_bucket: std::collections::BTreeMap<u64, crate::host::FastSet<(u64, u64)>>,
    /// Active keys in `by_watch` with `end - start > WATCH_LARGE` (typically a
    /// tiny handful such as the graphics heap).
    large_watches: crate::host::FastSet<(u64, u64)>,
    /// Reusable scratch set for deduplicating watched ranges visited across
    /// multiple buckets or disjoint `changes` intervals in [`Picks::slots_meeting`],
    /// avoiding fresh per-pass heap allocations.
    seen_watches: crate::host::FastSet<(u64, u64)>,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    spans: crate::host::FastMap<usize, Span<T>>,
    /// The slots whose view reads a copy.
    views: u32,
    /// Cached snapshot of `(shadow, min_from, max_to)` for every entry in
    /// `spans`. Adding/removing a copy or moving an outer endpoint clears
    /// the cache immediately (#4726). A pass already using the old slice owns
    /// its own reference.
    published: Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
}

impl<T> Default for Picks<T> {
    fn default() -> Self {
        Self {
            passes: 0,
            seq: 0,
            ended: 0,
            #[cfg(feature = "diagnostics")]
            cursor: 0,
            slots: Default::default(),
            by_entry: Default::default(),
            by_watch: Default::default(),
            by_bucket: Default::default(),
            large_watches: Default::default(),
            seen_watches: Default::default(),
            spans: Default::default(),
            views: 0,
            published: None,
        }
    }
}

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end.
struct Span<T = crate::shadow::Shadow> {
    shadow: std::sync::Arc<T>,
    from: std::collections::BTreeMap<u64, u32>,
    to: std::collections::BTreeMap<u64, u32>,
    min_from: u64,
    max_to: u64,
}

/// Returns true when a heap-pass slot was NOT written since the last pass,
/// its previously watched range `[watch.0, watch.1)` now overlaps a GPU-owned
/// (`taken`) buffer (e.g. a newly sized UAV buffer after a renderer reset,
/// #3064), and no registered buffer covers that range. Skipping `host.mirror`
/// and `buffer_copy_watched` for such untouched pre-reset slots avoids
/// creating/refreshing stale 4 MiB loose windows over GPU-owned memory; if the
/// title writes the slot again (`was_written == true`), it mirrors normally.
fn should_skip_stale_taken_slot(
    was_written: bool,
    watch: (u64, u64),
    touches_taken: impl FnOnce() -> bool,
    has_registered: impl FnOnce() -> bool,
) -> bool {
    if was_written || watch.1 <= watch.0 {
        return false;
    }
    touches_taken() && !has_registered()
}

/// Shared deferral check across all `State::heap_buffers` paths (parallel,
/// serial, and diagnostics sweep): skips untouched pre-reset slots overlapping
/// GPU-taken memory and logs a one-time diagnostic heartbeat when triggered.
fn defer_taken_heap_slot(
    picks: &mut Picks,
    slot: u32,
    written_slots: &[u32],
    handle: Option<u64>,
) -> bool {
    let was_written = written_slots.binary_search(&slot).is_ok();
    let deferred = picks.defer_taken(
        slot,
        was_written,
        |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize),
        |from, to| crate::shadow::keep_mirror(from, to - from),
        || {
            matches!(
                handle.and_then(crate::descriptor::view),
                Some(crate::descriptor::View::Placed(_, resource, _)) if resource[0] == 1
            )
        },
    );
    if deferred {
        static STALE_TAKEN_HB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !STALE_TAKEN_HB.swap(true, Ordering::Relaxed) {
            tracing::info!(
                slot,
                "draw: deferred untouched pre-reset heap slot overlapping GPU-taken buffer (first)"
            );
        }
    }
    deferred
}

#[cfg(test)]
mod stale_taken_slot_tests {
    use super::{Picked, Picks, should_skip_stale_taken_slot};
    use std::sync::Arc;

    #[test]
    fn skips_untouched_slot_overlapping_taken_without_registered_buffer() {
        assert!(should_skip_stale_taken_slot(false, (0x1000, 0x2000), || true, || false));
    }

    #[test]
    fn preserves_actively_written_slot_without_checking_taken() {
        let mut checked_taken = false;
        let mut checked_reg = false;
        let skip = should_skip_stale_taken_slot(
            true,
            (0x1000, 0x2000),
            || {
                checked_taken = true;
                true
            },
            || {
                checked_reg = true;
                false
            },
        );
        assert!(!skip);
        assert!(!checked_taken);
        assert!(!checked_reg);
    }

    #[test]
    fn preserves_slot_when_registered_buffer_covers_range() {
        assert!(!should_skip_stale_taken_slot(false, (0x1000, 0x2000), || true, || true));
    }

    #[test]
    fn preserves_slot_when_range_does_not_touch_taken_without_locking_buffers() {
        let mut checked_reg = false;
        let skip = should_skip_stale_taken_slot(
            false,
            (0x1000, 0x2000),
            || false,
            || {
                checked_reg = true;
                false
            },
        );
        assert!(!skip);
        assert!(!checked_reg);
    }

    #[test]
    fn skipped_slot_keeps_its_watch_without_retaining_a_copy_and_rechecks_on_rewrite_or_registration() {
        let mut picks = Picks::<u32>::default();
        let watch = (0x3000, 0x4000);
        picks.update(7, Some(Picked { copy: Some((Arc::new(1), watch.0, watch.1)), watch, entry: None }));
        assert_eq!(picks.published_spans().len(), 1);
        for _ in 0..2 {
            assert!(picks.defer_taken(7, false, |from, to| (from, to) == watch, |_, _| false, || unreachable!()));
            assert!(picks.published_spans().is_empty());
            assert_eq!(picks.views, 0);
            assert_eq!(picks.slots[&7].watch, watch);
        }
        assert!(!picks.defer_taken(7, true, |_, _| unreachable!(), |_, _| unreachable!(), || unreachable!()));
        assert!(!picks.defer_taken(7, false, |_, _| true, |_, _| true, || unreachable!()));
    }

    #[test]
    fn table_backed_placed_slot_defers_only_while_the_record_still_names_a_live_placed_buffer() {
        let watch = (0x3000, 0x4000);
        let mut picks = Picks::<u32>::default();
        picks.update(7, Some(Picked { copy: None, watch, entry: Some(4) }));
        assert!(picks.by_entry.contains(&(4, 7)));
        assert!(picks.defer_taken(7, false, |_, _| true, |_, _| false, || true));
        assert!(!picks.defer_taken(7, false, |_, _| true, |_, _| false, || false));
        picks.update(7, None);
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    // The address map, heap cache and incremental change log are process-wide.
    fn isolated(name: &str) -> bool {
        const CHILD: &str = "LARP_TEST_HEAP_WATCH_CHILD";
        if std::env::var(CHILD).as_deref() == Ok(name) {
            return true;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", &format!("draw::stale_taken_slot_tests::{name}"), "--include-ignored", "--nocapture"])
            .env(CHILD, name)
            .output()
            .expect("the test binary started again");
        let report = String::from_utf8_lossy(&out.stdout);
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        assert!(
            out.status.success() && report.contains("test result: ok. 1 passed;"),
            "{report}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        false
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn reused_watch_refreshes_the_new_mapping_on_later_frames() {
        if !isolated("reused_watch_refreshes_the_new_mapping_on_later_frames") {
            return;
        }
        if crate::host::host().is_none() {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        }
        const PAGE: usize = 1 << 16;
        let mut source = vec![0x31u8; 2 * PAGE];
        let start = source.as_mut_ptr() as usize;
        let watch = (start as u64, (start + source.len()) as u64);
        let mut picks = Picks::<crate::shadow::Shadow>::default();
        let lookup = || crate::shadow::find(watch.0, watch.1 - watch.0).expect("registered mirror");
        let publish = |copy| Some(Picked { copy: Some((copy, watch.0, watch.1)), watch, entry: None });
        let check = |copy: &crate::shadow::Shadow, expected: &[u8]| {
            assert_eq!(copy.span(), (watch.0, expected.len() as u64));
            assert!(!copy.carded());
            let mut mapped = std::ptr::null_mut();
            // SAFETY: the isolated test owns this CPU-visible buffer. No GPU
            // work is queued, and the checked span covers the complete read.
            unsafe {
                copy.buffer.Map(0, None, Some(&mut mapped)).unwrap();
                let actual = std::slice::from_raw_parts(mapped.cast::<u8>(), expected.len());
                let mismatch = actual.iter().zip(expected).position(|(a, b)| a != b);
                copy.buffer.Unmap(0, None);
                assert_eq!(mismatch, None, "first differing byte");
            }
        };
        crate::shadow::register(1, watch.0, source.len() as u64);
        let old = lookup();
        assert_eq!(old.update(start, source.len()), source.len());
        check(&old, &source);
        picks.update(7, publish(old.clone()));
        crate::shadow::unregister(1, watch.0);
        assert!(crate::regions::take(start, source.len()));
        let taken = |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize);
        let registered = |from, to| crate::shadow::keep_mirror(from, to - from);
        assert!(picks.defer_taken(7, false, taken, registered, || unreachable!()));
        assert!(picks.published_spans().is_empty());
        let seq = crate::descriptor::stage::seq();
        crate::wcheap::released(start, 0);
        let mut slots = Vec::new();
        picks.name_changed(&mut slots, crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap());
        assert_eq!(slots, [7]);
        crate::shadow::register(2, watch.0, source.len() as u64);
        assert!(!picks.defer_taken(slots[0], false, taken, registered, || unreachable!()));
        picks.update(slots[0], publish(lookup()));
        source.fill(0x52);
        for (frame, page, byte) in [(1, 0, 0x64), (2, 1, 0x89), (3, 0, 0xab)] {
            source[page * PAGE..(page + 1) * PAGE].fill(byte);
            let spans = picks.published_spans();
            assert_eq!(spans.len(), 1);
            let (copy, from, to) = &spans[0];
            assert!(!Arc::ptr_eq(copy, &old));
            assert_eq!((*from, *to), watch);
            assert!(!copy.unwatched() || copy.whole_due(frame));
            assert_eq!(copy.update(*from as usize, (to - from) as usize), source.len());
            check(copy, &source);
        }
        check(&old, &vec![0x31; source.len()]);
        crate::shadow::unregister(2, watch.0);
    }

    #[test]
    fn a_watch_crossing_the_pieces_base_must_not_defer() {
        if !isolated("a_watch_crossing_the_pieces_base_must_not_defer") {
            return;
        }
        let base = 0x7000_0000u64;
        let size = crate::pieces::LARGE;
        assert!(!crate::shadow::keep_mirror(base - 1, 2));
        crate::pieces::open(base as usize, size as usize);
        assert!(!crate::shadow::keep_mirror(base - 1, 1));
        assert!(crate::shadow::keep_mirror(base - 1, 2));
        assert!(!crate::pieces::meets_reservation(base + 1, base + 1));
        assert!(!crate::pieces::meets_reservation(base + 2, base + 1));
        assert!(crate::regions::take(base as usize - 16, 16));
        let mut picks = Picks::<u32>::default();
        for (slot, end) in [(7, base), (8, base + 1)] {
            let watch = (base - 16, end);
            picks.update(slot, Some(Picked { copy: Some((Arc::new(slot), watch.0, watch.1)), watch, entry: None }));
            let deferred = picks.defer_taken(
                slot,
                false,
                |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize),
                |from, to| crate::shadow::keep_mirror(from, to - from),
                || unreachable!(),
            );
            assert_eq!(deferred, slot == 7, "watch ending at {end:#x}");
        }
        assert_eq!(*picks.published_spans()[0].0, 8);
        assert!(crate::shadow::keep_mirror(base + size - 1, 2));
        assert!(!crate::shadow::keep_mirror(base + size, 1));
        assert!(!crate::shadow::keep_mirror(u64::MAX, 2));
        assert!(crate::shadow::find(base - 1, 2).is_none());
        assert_eq!(crate::regions::untake(base as usize - 16), Some(base as usize));
    }

    #[test]
    fn a_reused_heap_and_buffer_do_not_inherit_the_released_watch() {
        if !isolated("a_reused_heap_and_buffer_do_not_inherit_the_released_watch") {
            return;
        }
        let heap = 0x5071;
        let start = 0x5771_0000_3000usize;
        let watch = (start as u64, start as u64 + 64);
        let taken = |from: u64, to: u64| crate::regions::touches_taken(from as usize, (to - from) as usize);
        let registered = |from, to| crate::shadow::keep_mirror(from, to - from);
        assert!(crate::regions::take(start, 64));
        {
            let mut guard = super::HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default).entry(heap).or_default();
            picks.update(7, Some(Picked { copy: None, watch, entry: None }));
            assert!(picks.defer_taken(7, false, taken, registered, || unreachable!()));
        }
        super::forget_heap_at(heap);
        crate::wcheap::released(start, 0);
        assert!(crate::regions::take(start, 32));
        {
            let mut guard = super::HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.as_mut().expect("the cache was created").entry(heap).or_default();
            assert!(!picks.defer_taken(7, false, taken, registered, || unreachable!()));
            picks.update(7, Some(Picked { copy: None, watch, entry: None }));
            assert!(!picks.defer_taken(7, true, taken, registered, || unreachable!()));
            assert!(picks.defer_taken(7, false, taken, registered, || unreachable!()));
        }
        crate::wcheap::released(start, 0);
        super::forget_heap_at(heap);
    }

    #[test]
    fn released_taken_range_names_the_deferred_slot_on_the_next_incremental_pass() {
        if !isolated("released_taken_range_names_the_deferred_slot_on_the_next_incremental_pass") {
            return;
        }
        // The shadow table row can already be gone when the title releases the ownership range.
        let start = 0x5771_0000_2000usize;
        let watch = (start as u64 - 16, start as u64 + 32);
        let mut picks = Picks::<u32>::default();
        picks.update(7, Some(Picked { copy: Some((Arc::new(1), watch.0, watch.1)), watch, entry: None }));
        picks.update(8, Some(Picked { copy: None, watch: (watch.1, watch.1 + 32), entry: None }));
        assert!(crate::regions::take(start, 16));
        let taken = |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize);
        assert!(picks.defer_taken(
            7,
            false,
            taken,
            |from, to| crate::shadow::keep_mirror(from, to - from),
            || unreachable!(),
        ));
        assert!(picks.published_spans().is_empty());
        let seq = crate::descriptor::stage::seq();
        crate::wcheap::released(start, 0);
        let changes = crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap();
        let mut slots = Vec::new();
        picks.name_changed(&mut slots, changes);
        assert_eq!(slots, [7]);
        for slot in slots {
            if !picks.defer_taken(slot, false, taken, |_, _| unreachable!(), || unreachable!()) {
                picks.update(slot, Some(Picked { copy: Some((Arc::new(2), watch.0, watch.1)), watch, entry: None }));
            }
        }
        let spans = picks.published_spans();
        assert_eq!(spans.len(), 1);
        assert_eq!((*spans[0].0, spans[0].1, spans[0].2), (2, watch.0, watch.1));
    }
}

/// Monotonic per-frame gate for [`State::heap_buffers`]: `0` means no pass has
/// been claimed yet and `frame + 1` stamps `frame`, so out-of-order recorder
/// arrivals (`11, 10, 11`) cannot regress the gate and re-admit a frame.
/// `saturating_add(1)` gives both `u64::MAX - 1` and `u64::MAX` the stamp
/// `u64::MAX`, which is admitted once.
///
/// Once the winning recorder finishes the pass (`completed >= stamp`), all
/// subsequent calls in the same frame return `None` lock-free via a single
/// `Acquire` load. While the winning recorder is actively mirroring bindless
/// buffer descriptors (`host.mirror`), same-frame sibling recorders wait on
/// `WHOLE_PASS` so they cannot submit Group 0 ahead of half-mirrored bindless
/// descriptors; once the winner releases `WHOLE_PASS` after publishing
/// `completed`, waiting siblings observe `completed >= stamp` and return `None`.
struct HeapPass<'a> {
    completed: &'a AtomicU64,
    stamp: u64,
    _lock: std::sync::MutexGuard<'a, ()>,
}

impl<'a> HeapPass<'a> {
    fn begin(completed: &'a AtomicU64, lock: &'a Mutex<()>, frame: u64) -> Option<Self> {
        let stamp = frame.saturating_add(1);
        if completed.load(Ordering::Acquire) >= stamp {
            return None;
        }
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        (completed.load(Ordering::Acquire) < stamp).then_some(Self {
            completed,
            stamp,
            _lock: guard,
        })
    }

    fn finish(self) {
        self.completed.fetch_max(self.stamp, Ordering::Release);
    }
}

/// Per host view heap: what each slot's buffer view reads, kept from pass to
/// pass ([`Picks`]). A heap's entry is dropped with the heap
/// ([`forget_heap`]). Without that, entries for destroyed heaps outlive them
/// for the run, and a recycled `HostHeap` address would reuse stale passes,
/// slots, spans and copies — the stale state is the worse half of the bug.
static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

/// Drops the per-heap buffer-view cache when a title descriptor heap's
/// `HostHeap` is destroyed (`crate::descriptor::Heap::drop`).
pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    forget_heap_at(std::ptr::from_ref(host) as usize);
}

/// [`forget_heap`] by the address `heap_buffers` keys `Picks` by.
fn forget_heap_at(host_ptr: usize) {
    // Take the entry out under the lock and drop it after: a large view
    // heap's `Picks` holds tens of thousands of entries and `Arc<Shadow>`s,
    // and every recording thread passes through this mutex.
    let gone = HEAP_PICKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|kept| kept.remove(&host_ptr));
    drop(gone);
}

/// Bucket granularity (1 MiB) and large-range threshold (4 MiB) for `Picks::by_bucket`.
const WATCH_BUCKET_SHIFT: u32 = 20;
const WATCH_LARGE: u64 = 4 << WATCH_BUCKET_SHIFT;

impl<T> Picks<T> {
    fn index_watch(&mut self, watch: (u64, u64)) {
        let (start, end) = watch;
        if end <= start {
            return;
        }
        if end - start > WATCH_LARGE {
            self.large_watches.insert(watch);
        } else {
            let b0 = start >> WATCH_BUCKET_SHIFT;
            let b1 = (end - 1) >> WATCH_BUCKET_SHIFT;
            for b in b0..=b1 {
                self.by_bucket.entry(b).or_default().insert(watch);
            }
        }
    }

    fn unindex_watch(&mut self, watch: (u64, u64)) {
        let (start, end) = watch;
        if end <= start {
            return;
        }
        if end - start > WATCH_LARGE {
            self.large_watches.remove(&watch);
        } else {
            let b0 = start >> WATCH_BUCKET_SHIFT;
            let b1 = (end - 1) >> WATCH_BUCKET_SHIFT;
            for b in b0..=b1 {
                let empty = if let Some(set) = self.by_bucket.get_mut(&b) {
                    set.remove(&watch);
                    set.is_empty()
                } else {
                    false
                };
                if empty {
                    self.by_bucket.remove(&b);
                }
            }
        }
    }

    /// Appends every slot whose watched range meets any range in `changes`
    /// (which must be sorted and disjoint, as returned by [`joined`]),
    /// visiting each matching watched range at most once (matching the prior
    /// linear scan so `out` and `why[2]` are never inflated by multi-bucket or
    /// multi-change duplicates).
    fn slots_meeting(&mut self, changes: &[(u64, u64)], out: &mut Vec<u32>) {
        if changes.is_empty() || self.by_watch.is_empty() {
            return;
        }
        for &watch in &self.large_watches {
            if meets(changes, watch)
                && let Some(at) = self.by_watch.get(&watch)
            {
                out.extend(at.iter().copied());
            }
        }
        if self.by_bucket.is_empty() {
            return;
        }
        // Single-range, single-bucket fast path: `by_bucket[b0]` is a set and
        // is disjoint from `large_watches`, so every matching watch is already
        // visited at most once without touching `seen_watches`.
        if let &[(c_start, c_end)] = changes {
            if c_end <= c_start {
                return;
            }
            let b0 = c_start >> WATCH_BUCKET_SHIFT;
            let b1 = (c_end - 1) >> WATCH_BUCKET_SHIFT;
            if b0 == b1 {
                if let Some(set) = self.by_bucket.get(&b0) {
                    for &watch in set {
                        if watch.0 < c_end
                            && watch.1 > c_start
                            && let Some(at) = self.by_watch.get(&watch)
                        {
                            out.extend(at.iter().copied());
                        }
                    }
                }
                return;
            }
        }
        self.seen_watches.clear();
        for &(c_start, c_end) in changes {
            if c_end <= c_start {
                continue;
            }
            let b0 = c_start >> WATCH_BUCKET_SHIFT;
            let b1 = (c_end - 1) >> WATCH_BUCKET_SHIFT;
            if b0 == b1 {
                if let Some(set) = self.by_bucket.get(&b0) {
                    for &watch in set {
                        if watch.0 < c_end
                            && watch.1 > c_start
                            && self.seen_watches.insert(watch)
                            && let Some(at) = self.by_watch.get(&watch)
                        {
                            out.extend(at.iter().copied());
                        }
                    }
                }
            } else {
                for (_, set) in self.by_bucket.range(b0..=b1) {
                    for &watch in set {
                        if watch.0 < c_end
                            && watch.1 > c_start
                            && self.seen_watches.insert(watch)
                            && let Some(at) = self.by_watch.get(&watch)
                        {
                            out.extend(at.iter().copied());
                        }
                    }
                }
            }
        }
    }

    /// An untouched placed view over GPU-owned memory keeps its watch for the next
    /// change or release, but no copy for the heap pass to refresh.
    fn defer_taken(
        &mut self,
        slot: u32,
        written: bool,
        touches_taken: impl FnOnce(u64, u64) -> bool,
        has_registered: impl FnOnce(u64, u64) -> bool,
        live_table_placed: impl FnOnce() -> bool,
    ) -> bool {
        let Some(pick) = self.slots.get(&slot) else { return false };
        let (from, to) = pick.watch;
        if !should_skip_stale_taken_slot(written, pick.watch, || touches_taken(from, to), || has_registered(from, to)) {
            return false;
        }
        // Large placed addresses can require a table entry. An ended entry or a
        // resource-backed view must still go through the ordinary mirror path.
        if pick.entry.is_some() && !live_table_placed() {
            return false;
        }
        if pick.copy.is_some() {
            self.update(slot, Some(Picked { copy: None, watch: pick.watch, entry: pick.entry }));
        }
        true
    }

    fn name_changed(&mut self, slots: &mut Vec<u32>, changes: Vec<(u64, u64)>) {
        if changes.is_empty() {
            return;
        }
        let changes = joined(changes);
        self.slots_meeting(&changes, slots);
    }

    fn take(&mut self, slot: u32) -> Option<Picked<T>> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some((shadow, from, to)) = &was.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                let mut from_removed = false;
                if let Some(n) = span.from.get_mut(from) {
                    *n -= 1;
                    if *n == 0 {
                        span.from.remove(from);
                        from_removed = true;
                    }
                }
                let mut to_removed = false;
                if let Some(n) = span.to.get_mut(to) {
                    *n -= 1;
                    if *n == 0 {
                        span.to.remove(to);
                        to_removed = true;
                    }
                }
                if span.from.is_empty() {
                    self.spans.remove(&key);
                    self.published = None;
                } else {
                    if from_removed && *from == span.min_from {
                        span.min_from = *span.from.keys().next().unwrap();
                        self.published = None;
                    }
                    if to_removed && *to == span.max_to {
                        span.max_to = *span.to.keys().next_back().unwrap();
                        self.published = None;
                    }
                }
                self.views -= 1;
            }
        }
        let emptied = if let Some(at) = self.by_watch.get_mut(&was.watch) {
            at.remove(&slot);
            if at.is_empty() {
                self.by_watch.remove(&was.watch);
                true
            } else {
                false
            }
        } else {
            false
        };
        if emptied {
            self.unindex_watch(was.watch);
        }
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked<T>) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some((shadow, from, to)) = &picked.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                *span.from.entry(*from).or_default() += 1;
                *span.to.entry(*to).or_default() += 1;
                if *from < span.min_from {
                    span.min_from = *from;
                    self.published = None;
                }
                if *to > span.max_to {
                    span.max_to = *to;
                    self.published = None;
                }
            } else {
                let mut from_map = std::collections::BTreeMap::new();
                from_map.insert(*from, 1);
                let mut to_map = std::collections::BTreeMap::new();
                to_map.insert(*to, 1);
                self.spans.insert(
                    key,
                    Span { shadow: shadow.clone(), from: from_map, to: to_map, min_from: *from, max_to: *to },
                );
                self.published = None;
            }
            self.views += 1;
        }
        let watch = picked.watch;
        let is_new = match self.by_watch.entry(watch) {
            std::collections::hash_map::Entry::Occupied(mut o) => {
                o.get_mut().insert(slot);
                false
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                let mut set = std::collections::BTreeSet::new();
                set.insert(slot);
                v.insert(set);
                true
            }
        };
        if is_new {
            self.index_watch(watch);
        }
        self.slots.insert(slot, picked);
    }

    /// Updates `slot` to `now`, skipping all index/span mutations when nothing
    /// changed.
    fn update(&mut self, slot: u32, now: Option<Picked<T>>) {
        match (self.slots.get(&slot), now.as_ref()) {
            (None, None) => return,
            (Some(was), Some(next)) if was.same(next) => return,
            _ => {}
        }
        self.take(slot);
        if let Some(now) = now {
            self.put(slot, now);
        }
    }

    /// Returns the cached snapshot of `(shadow, min_from, max_to)` for every
    /// copy in `spans`, rebuilding only when a span was added, removed, or
    /// changed its outer endpoints.
    fn published_spans(&mut self) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
        let snapshot = self.published.get_or_insert_with(|| {
            let built: Vec<_> =
                self.spans.values().map(|span| (span.shadow.clone(), span.min_from, span.max_to)).collect();
            std::sync::Arc::from(built)
        });
        snapshot.clone()
    }

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked<T>>, alive: bool, now: Option<&Picked<T>>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

/// `ranges` in order, those that meet joined.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut write = 0;
    for read in 0..ranges.len() {
        let (start, end) = ranges[read];
        if write > 0 && start <= ranges[write - 1].1 {
            ranges[write - 1].1 = ranges[write - 1].1.max(end);
        } else {
            ranges[write] = (start, end);
            write += 1;
        }
    }
    ranges.truncate(write);
    ranges
}

#[cfg(test)]
mod joined_in_place_tests {
    use super::joined;

    #[test]
    fn joins_overlapping_adjacent_and_nested_ranges_in_place() {
        let mut ranges = Vec::with_capacity(16);
        ranges.extend([
            (20, 30),
            (10, 20),
            (12, 15),
            (35, 40),
            (35, 38),
            (50, 60),
        ]);
        let capacity = ranges.capacity();

        let joined = joined(ranges);

        assert_eq!(joined, [(10, 30), (35, 40), (50, 60)]);
        assert_eq!(joined.capacity(), capacity);
    }

    #[test]
    fn joins_empty_ranges_without_allocating() {
        let ranges = Vec::new();
        let joined = joined(ranges);
        assert!(joined.is_empty());
    }
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far, from the lists closed so far
/// ([`ListDrawCounts`]).
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
fn root_view(list: &HostList, memo: &mut Memo, address: u64, size: u64) -> Option<u64> {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let shadow = memo.find(address, 1, Asker::RootCbv)?;
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        shadow.refresh(list, address, len, ask);
        return Some(gpu);
    }
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        if let Some(gpu) = list.card_constants(shadow, address, len) {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
            return Some(gpu);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let (gpu, to) = list.scratch(len)?;
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    Some(gpu)
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
fn view_bias(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    offset_of: impl FnOnce(u64) -> Option<u64>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    offset_of(address).map_or(0, |o| (o & 15) as u32)
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, size: u64, len: u64) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    shadow.refresh(list, address, len, Ask::sizeless(Who::RootSrv));
}

/// The address a root view reads: `resolved`, where the title's view came to in a host copy,
/// or with none a buffer of zeros (`zeros` makes it, so it is asked only then), what a null
/// view reads. A root view left unset is undefined.
fn root_source(resolved: Option<u64>, zeros: impl FnOnce() -> Option<u64>) -> Option<u64> {
    resolved.or_else(zeros)
}

/// Binds host address `gpu` as the root view of `kind` (`Arg::Srv` or
/// `Arg::Cbv`) at `param`, or with none the buffer of zeros
/// (`crate::shadow::zeros`, 64 KiB: the most a constant buffer view reads).
/// False if there is nothing to bind.
fn root_at(
    sent: &mut Sent,
    list: &HostList,
    kind: Arg,
    gpu: Option<u64>,
    param: u32,
    compute: bool,
) -> bool {
    let Some(gpu) = root_source(gpu, crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, kind, gpu) };
    true
}

/// The bytes of a vertex or index buffer view of `size` bytes that the host
/// copy ending `left` bytes past the view's address can back: the whole
/// view unless the copy ends first (a streamed piece's copy answers its
/// address whatever length was asked, `crate::shadow::found`), as a view
/// longer than its buffer is invalid on the host. 0: nothing to read.
fn backed_view_size(size: u32, left: u64) -> u32 {
    u32::try_from(left).map_or(size, |left| size.min(left))
}

/// The size an index buffer view of `size` bytes is bound with ([`backed_view_size`]), or
/// `None`: the copy has no bytes at its address (whatever size the title set: the address may
/// lie past the copy's end), which no indexed draw can read. A view the title set to no bytes
/// at an address inside the copy stays one.
fn index_view_size(size: u32, left: u64) -> Option<u32> {
    if left == 0 {
        return None;
    }
    Some(backed_view_size(size, left))
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// One root parameter's argument as the host list has it.
#[derive(Default)]
struct Had {
    /// 0 while not known, else the [`Arg`].
    kind: u8,
    /// A view's address or a table's handle.
    value: u64,
    /// A block of constants.
    words: Vec<u32>,
}

const USER_DATA_STACK_DWORDS: usize = 64;

/// Backing storage for `State::bind`'s `user_data` dwords: stack-allocated up
/// to `USER_DATA_STACK_DWORDS`, falling back to `Scratch::values` above that
/// threshold to avoid heap traffic on the common path.
enum UserDataValues {
    Stack { buf: [u32; USER_DATA_STACK_DWORDS], len: usize },
    Heap(Vec<u32>),
}

impl UserDataValues {
    #[inline]
    fn take(dwords: usize, scratch: &mut Vec<u32>) -> Self {
        if dwords <= USER_DATA_STACK_DWORDS {
            Self::Stack { buf: [0; USER_DATA_STACK_DWORDS], len: dwords }
        } else {
            let mut v = std::mem::take(scratch);
            v.clear();
            v.resize(dwords, 0);
            Self::Heap(v)
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u32] {
        match self {
            Self::Stack { buf, len } => &mut buf[..*len],
            Self::Heap(v) => v.as_mut_slice(),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Stack { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn put_back(self, scratch: &mut Vec<u32>) {
        if let Self::Heap(v) = self {
            *scratch = v;
        }
    }
}

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
#[derive(Default)]
struct Sent {
    had: [Vec<Had>; 2],
}

impl Sent {
    /// A root signature was set at the bind point: none of its arguments is
    /// known.
    fn begin(&mut self, compute: bool) {
        self.had[usize::from(compute)].iter_mut().for_each(|h| h.kind = 0);
    }

    fn forget(&mut self, compute: bool, param: u32) {
        if let Some(h) = self.had[usize::from(compute)].get_mut(param as usize) {
            h.kind = 0;
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_at(had: &mut Vec<Had>, param: usize) -> &mut Had {
        had.resize_with(param + 1, Had::default);
        &mut had[param]
    }

    #[inline(always)]
    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        let idx = param as usize;
        if idx < had.len() {
            &mut had[idx]
        } else {
            Self::grow_at(had, idx)
        }
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let had = self.at(compute, param);
        if (had.kind, had.value) == (kind as u8, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            return;
        }
        (had.kind, had.value) = (kind as u8, value);
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list;
        // SAFETY: the caller's.
        unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants use Sent::constants"),
            }
        }
    }

    /// Update the same per-list state used by begin and forget, returning
    /// the word range the caller must write at this bind point.
    fn update_constants(&mut self, compute: bool, param: u32, values: &[u32]) -> std::ops::Range<usize> {
        let had = self.at(compute, param);
        let previous = (had.kind == Arg::Constants as u8).then_some(had.words.as_slice());
        let range = constant_span(previous, values);
        if range.is_empty() {
            return range;
        }
        had.kind = Arg::Constants as u8;
        let changed = &values[range.clone()];
        if had.words.len() == values.len() {
            had.words[range.clone()].copy_from_slice(changed);
        } else {
            had.words.clear();
            had.words.extend_from_slice(values);
        }
        range
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let range = self.update_constants(compute, param, values);
        if range.is_empty() {
            add(N::RootConstantsSame, 1);
            return;
        }
        let changed = &values[range.clone()];
        add(N::RootConstants, 1);
        let (l, count, offset) = (&list.list, changed.len() as u32, range.start as u32);
        // SAFETY: the caller covers the parameter. Words outside the span are
        // already set on this list for this signature and bind point.
        unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            }
        }
    }
}

// D3D12 preserves untouched root constants. Keep one call even when
// unchanged words separate the first and last changed word.
fn constant_span(old: Option<&[u32]>, new: &[u32]) -> std::ops::Range<usize> {
    let Some(old) = old.filter(|v| v.len() == new.len()) else {
        return 0..new.len();
    };
    if old == new {
        return 0..0;
    }
    let first = old.iter().zip(new).position(|(a, b)| a != b).unwrap();
    let tail = old[first + 1..]
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    first..new.len() - tail
}
#[cfg(test)]
mod names_the_same_tests {
    use super::{OWED, names_the_same, sized_for};
    use crate::tablefill::{CBV, CLASS_SHIFT, SRV, UAV};

    fn entry(k: u32, class: u32) -> u32 {
        k | class << CLASS_SHIFT
    }

    #[test]
    fn the_same_entries_with_a_record_each_carry() {
        let now = [entry(0, SRV), entry(1, SRV), entry(4, UAV), entry(7, CBV)];
        // (The list before keeps its entries' other bits: they are not the shape.)
        let before =
            [entry(0, SRV) | OWED, entry(1, SRV), entry(4, UAV) | 1 << 30, entry(7, CBV)];
        assert!(names_the_same(&now, &before, 4));
        assert!(names_the_same(&[], &[], 0));
    }

    #[test]
    fn another_index_class_or_length_does_not_carry() {
        let now = [entry(0, SRV), entry(1, SRV)];
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(2, SRV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(1, UAV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV)], 2));
    }

    /// Issue 3844: seven entries and seven before them, with six records,
    /// was built from the list before and wrote a seventh record.
    #[test]
    fn a_list_before_short_of_records_does_not_carry() {
        let now: Vec<u32> = (0..7).map(|k| entry(k, SRV)).collect();
        assert!(!names_the_same(&now, &now, 6));
        assert!(!names_the_same(&now, &now, 8));
        assert!(names_the_same(&now, &now, 7));
    }

    /// The words and the places are read and written by an entry's index
    /// in the same build: a list before whose sizes are not a whole build's
    /// for the table does not carry either.
    #[test]
    fn words_or_places_of_another_size_do_not_carry() {
        assert!(sized_for(7, 7, 7));
        assert!(sized_for(0, 1, 1));
        assert!(!sized_for(7, 6, 6));
        assert!(!sized_for(7, 8, 8));
        assert!(!sized_for(7, 7, 6));
        assert!(!sized_for(0, 0, 0));
    }

    #[test]
    fn walked_packs_staged_bits_without_colliding_with_shape_own_owed_or_lasts() {
        use super::{Entry, Lasts, Own, STAGED, STAGED_TEX, Seen, Steady, walked};
        use larp_shader::ResourceType;

        let base = entry(42, SRV);
        let staged_tex_e = walked(
            base,
            &Entry { word: 100, owed: true, lasts: Lasts::Counts, own: Own::None, staged: true, staged_tex: true },
        );
        assert!(names_the_same(&[base], &[staged_tex_e], 1));
        assert_eq!(Own::of(staged_tex_e), Own::None);
        assert_eq!(Lasts::of(staged_tex_e), Lasts::Counts);
        assert_ne!(staged_tex_e & OWED, 0);
        assert_ne!(staged_tex_e & STAGED, 0);
        assert_ne!(staged_tex_e & STAGED_TEX, 0);

        // Re-walking into a non-staged Own::View entry must clear STAGED and STAGED_TEX.
        let view_e = walked(
            staged_tex_e,
            &Entry { word: 200, owed: false, lasts: Lasts::Opening, own: Own::View, staged: false, staged_tex: false },
        );
        assert!(names_the_same(&[base], &[view_e], 1));
        assert_eq!(Own::of(view_e), Own::View);
        assert_eq!(Lasts::of(view_e), Lasts::Opening);
        assert_eq!(view_e & OWED, 0);
        assert_eq!(view_e & (STAGED | STAGED_TEX), 0);

        // Pure bitset Seen::ready / made_ready transitions.
        let mut seen = Seen::default();
        assert_eq!(seen.ready(5, ResourceType::Srv, true), None);
        seen.made_ready(5, Steady::Texture);
        assert_eq!(seen.ready(5, ResourceType::Srv, true), Some(Lasts::Counts));
        assert_eq!(seen.ready(5, ResourceType::Uav, true), None);

        seen.made_ready(9, Steady::Held { writes: true });
        assert_eq!(seen.ready(9, ResourceType::Srv, false), Some(Lasts::List));
        assert_eq!(seen.ready(9, ResourceType::Uav, false), Some(Lasts::List));

        seen.made_ready(12, Steady::Object);
        assert_eq!(seen.ready(12, ResourceType::Srv, false), Some(Lasts::Opening));
        assert_eq!(seen.ready(12, ResourceType::Uav, false), None);

        seen.made_ready(15, Steady::Any);
        assert_eq!(seen.ready(15, ResourceType::Srv, true), Some(Lasts::Counts));
        assert_eq!(seen.ready(15, ResourceType::Srv, false), Some(Lasts::Counts));
        assert_eq!(seen.ready(15, ResourceType::Uav, false), Some(Lasts::Counts));
    }
}

#[cfg(test)]
mod constant_span_tests {
    use super::{State, constant_span};

    #[test]
    fn root_changes_and_list_reset_invalidate_cached_words() {
        let mut state = State::default();
        let a = [1, 2, 3, 4];
        let b = [1, 9, 3, 4];
        // Stand in only for the D3D12 call. Use the real signature cache,
        // invalidation operations and range selection on both bind points.
        state.bind_root_if_changed(false, 1, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..4);
        state.bind_root_if_changed(false, 1, || panic!("same signature rebound"));
        assert_eq!(state.sent.update_constants(false, 0, &b), 1..2);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..0);

        // An isolated word write invalidates just its parameter.
        state.sent.forget(false, 0);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..0);

        // A graphics signature change leaves the compute arguments intact.
        state.bind_root_if_changed(false, 2, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 1..2);
        state.host_compute_lost();
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..0);

        // Reset and reuse the same list, signatures and values.
        state.reset(std::ptr::null());
        state.bind_root_if_changed(false, 2, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
    }

    #[test]
    fn root_invalidation_and_constant_span() {
        let a = [1, 2, 3, 4, 5, 6];
        let b = [1, 7, 3, 8, 5, 6];
        assert_eq!(constant_span(None, &a), 0..6);
        assert_eq!(constant_span(Some(&a[..3]), &a), 0..6);
        assert_eq!(constant_span(Some(&a), &a), 0..0);
        assert_eq!(constant_span(Some(&a), &b), 1..4);
    }
    #[test]
    fn changing_constants_reconstruct_every_word() {
        let mut seed = 23u64;
        for len in 1..=64 {
            let mut old = vec![0; len];
            for i in 0..500 {
                let mut new = old.clone();
                for _ in 0..i % 9 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    new[(seed >> 32) as usize % len] = seed as u32;
                }
                let r = constant_span((i % 13 != 0).then_some(old.as_slice()), &new);
                if i % 13 == 0 {
                    assert_eq!(r, 0..len);
                }
                old[r.clone()].copy_from_slice(&new[r]);
                assert_eq!(old, new);
            }
        }
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Records the expansion of a checked range of whole rectangles.
/// Returns false for a piece address with no live piece at recording time.
///
/// # Safety
/// The list must own writable scratch at `to` for twice `vertex_len` bytes
/// through every submission. A non-piece source must be a checked title buffer.
unsafe fn defer_rect_read(
    list: &HostList,
    from: u64,
    vertex_len: u64,
    to: usize,
    stride: usize,
    elements: Vec<(u32, u32)>,
) -> bool {
    let (from, piece) = crate::pieces::readable_piece(from, vertex_len, crate::pieces::Reader::Rects);
    if crate::pieces::holds(from, 1) {
        return false;
    }
    let (from, len) = (from as usize, vertex_len as usize);
    list.defer_host_read(from as *const u8, len, move || {
        // Wait for mapping changes before taking the pieces lock.
        let _mapped = crate::watch::title_memory_reading(from, len);
        // SAFETY: the caller checked the doubled size and owns the scratch through submission.
        let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len * 2) };
        if let Some(piece) = piece {
            // Deferred reads execute serially on the submitting thread. Grow its
            // snapshot outside STATE, then recheck ownership under the copy lock.
            thread_local! {
                static SNAPSHOT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            let copied = SNAPSHOT.with_borrow_mut(|src| {
                if src.len() < len {
                    // A stale or padded range must not grow the snapshot.
                    piece.with_source(from, len, || Some(()))?;
                    src.resize(len, 0);
                }
                piece.with_source(from, len, || {
                    crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), len).then_some(())
                })?;
                // Expansion only needs the snapshot, so release can proceed now.
                crate::primitive::expand_rects(&src[..len], dst, stride, elements.iter().copied());
                Some(())
            });
            if copied.is_none() {
                dst.fill(0);
                crate::pieces::rects_gone();
            }
            return;
        }
        // SAFETY: the caller checked the title buffer and its mapping is held.
        let src = unsafe { std::slice::from_raw_parts(from as *const u8, len) };
        crate::primitive::expand_rects(src, dst, stride, elements.iter().copied());
    });
    true
}

/// The scratch (or vertex-range) size `rects * factor * stride`, refusing
/// overflow instead of wrapping: a wrapped size would hand the GPU a tiny
/// buffer for a huge draw.
fn rects_scratch_len(rects: u64, factor: u64, stride: u64) -> Option<u64> {
    rects.checked_mul(factor)?.checked_mul(stride)
}

/// Whether a list can be built from the list before it ([`State::stand`]):
/// the layout, read now, names the same entries in the same order (each
/// its index and class), and the list before holds a record for each. The
/// last is the list's own invariant, and a list that breaks it is built
/// whole: a build from it would read and write records it does not have.
fn names_the_same(entries: &[u32], before: &[u32], records: usize) -> bool {
    const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;
    entries.len() == before.len()
        && records == entries.len()
        && entries.iter().zip(before).all(|(e, old)| (e ^ old) & SHAPE == 0)
}

/// Whether the words of the list before, and the places of their entries,
/// are sized as a whole build sizes them for a table of `count` slots (a
/// word and a place for each slot, one of each for an empty table). A build
/// from the list before reads and writes both by an entry's index, so a
/// list whose sizes are others is built whole, as one short of records is.
fn sized_for(count: u32, words: usize, at: usize) -> bool {
    words == count.max(1) as usize && at == words
}

/// Whether the vertex range `[first, first + count)` fits a buffer of `size`
/// bytes at `stride` bytes per vertex. The sum is taken in u64: added in u32,
/// `first + count` wraps, and a wrapped range would hand the GPU a tiny
/// vertex span for a huge draw.
fn vertices_fit(first: u32, count: u32, stride: u64, size: u64) -> bool {
    let last = u64::from(first) + u64::from(count);
    match last.checked_mul(stride) {
        Some(len) => len <= size,
        None => false,
    }
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    fn bind_root_if_changed(&mut self, compute: bool, root: usize, set: impl FnOnce()) {
        if self.host_roots[usize::from(compute)] != root {
            set();
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
    }

    pub(crate) fn reset(&mut self, pipeline: This) {
        self.clear();
        self.pipeline = pipeline as usize;
    }

    /// Resets console-visible command-list state at a coalesced list boundary
    /// (`list::thin` `COALESCE_RESET`) while keeping the underlying host
    /// `ID3D12GraphicsCommandList` open and preserving resources/caches owned
    /// by commands already recorded on `list` (`dynamic`, `held`, `live`,
    /// `seen`, `persistent*`, `table_slab`, `byte_views`, `host_pipeline`,
    /// `host_roots`, `sent`, `host_heaps`, `heap_tables`).
    pub(crate) fn coalesce_reset(&mut self, list: &HostList, pipeline: This) {
        use crate::host::Reuse;
        self.hud_radar_group = 0;
        self.pipeline = pipeline as usize;
        self.heaps = [0; 2];
        self.graphics.reuse();
        self.compute.reuse();
        self.vertex = [VertexView::default(); 32];
        self.index = IndexView::default();
        self.targets.reuse();
        self.depth = 0;
        self.targets_key = 0;
        self.depth_state = 0;
        self.targets_noted = None;
        self.topology = 0;
        self.topology_set = false;
        self.target_handles.reuse();
        self.depth_handle = 0;
        let pass_left = list.pass_state_left();
        if pass_left {
            self.host_pipeline = 0;
            self.host_roots = [0; 2];
            self.host_heaps = [0; 2];
        }
        if (self.targets_set || pass_left) && !list.is_compute() {
            self.targets_set = false;
            // Fresh D3D12 command lists start with no RTVs or DSV bound.
            // SAFETY: an open DIRECT host command list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        } else {
            self.targets_set = false;
        }
        self.target_views.reuse();
        self.depth_view = None;
        self.viewports.reuse();
        self.scissors.reuse();
        self.hud_scissors.reuse();
        if self.blend.take().is_some() {
            // Fresh D3D12 command lists default to blend factor (0, 0, 0, 0).
            crate::draw::blend_factor(list, Some(&[0.0, 0.0, 0.0, 0.0]));
        }
        if let Some(reference) = self.stencil.take()
            && reference != 0
        {
            crate::draw::stencil_ref(list, 0);
        }
        if let Some([min, max]) = self.depth_bounds.take()
            && (min != 0.0 || max != 1.0)
        {
            crate::draw::depth_bounds(list, 0.0, 1.0);
        }
        self.quad_mask = None;
        self.quad_classed = None;
        self.quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            self.quad_unused = false;
        }
        self.reset_coalesce_caches(crate::descriptor::stage::seq());
    }

    fn reset_coalesce_caches(&mut self, stage_seq: u64) {
        use crate::host::Reuse;
        self.table_slots.iter_mut().flatten().for_each(SlotTable::forget);
        if !self.root_uav_slots.is_empty() && self.root_uav_seq != stage_seq {
            self.root_uav_slots.reuse();
            self.root_uav_seq = 0;
        }
        self.upload_blocks.reuse();
        self.scratch_const_views.reuse();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.reuse();
        self.rect_indirect_cache = None;
        self.stage_no_stores = false;
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        let State {
            hud_radar_group,
            pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            viewports,
            scissors,
            hud_scissors,
            blend,
            stencil,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_roots,
            sent: _,
            host_heaps,
            heap_tables,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            root_uav_seq,
            table_slots,
            persistent,
            persistent_fast,
            persistent_fast_used,
            built_pool,
            lent,
            singles,
            table_slab,
            list_views,
            byte_views,
            byte_views_moved,
            const_views,
            scratch_const_views,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            table_scratch,
            memo,
            input_vertex,
            input_index,
            input_copies,
            rect_indirect_cache,
            stage_no_stores,
        } = self;
        crate::descriptor::release_dynamic_batch(dynamic);
        *hud_radar_group = 0;
        *pipeline = 0;
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        viewports.reuse();
        scissors.reuse();
        hud_scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *heap_tables = [(0, [0; 2], 0); 2];
        dynamic.reuse();
        held.reuse();
        live.end();
        seen.clear();
        root_uav_slots.reuse();
        *root_uav_seq = 0;
        // (Kept with bounded vectors' room: a list reset forgets them.)
        table_slots.iter_mut().flatten().for_each(SlotTable::forget);
        for i in persistent_fast_used.drain(..) {
            if let Some(mut b) = persistent_fast[i as usize].take() {
                b.reuse();
                if built_pool.len() < BUILT_POOL_MOST {
                    built_pool.push(b);
                }
            }
        }
        for (_, mut b) in persistent.drain() {
            b.reuse();
            if built_pool.len() < BUILT_POOL_MOST {
                built_pool.push(b);
            }
        }
        persistent.reuse();
        if let Some(b) = lent.as_mut() {
            b.reuse();
        }
        singles.0 = 0;
        singles.1.reuse();
        table_slab.clear();
        list_views.reuse();
        byte_views.reuse();
        *byte_views_moved = 0;
        const_views.reuse();
        scratch_const_views.reuse();
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        if let Some(ts) = table_scratch.as_mut() {
            ts.clear();
        }
        memo.clear();
        *input_vertex = None;
        *input_index = None;
        input_copies.reuse();
        *rect_indirect_cache = None;
        *stage_no_stores = false;
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the buffer of `list`'s upload memory that holds the block's bytes,
    /// the offset of `address` there, its host GPU address and the bytes
    /// of the block from there on. The bytes are filled when the list is
    /// submitted, once per block and host list.
    fn upload_view(&mut self, list: &HostList, address: u64) -> Option<(ID3D12Resource, u64, u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(block.len)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (buffer, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((buffer.clone(), offset + into, gpu + into, block.len - into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    fn cache_topology(&mut self, topology: u32) -> bool {
        if self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if self.cache_topology(topology) {
            emit_topology(list, topology);
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    /// A draw with the bound pipeline whose quad sample mask enables no pixel
    /// and whose first stage stores nothing: it is not recorded (no pixel of
    /// it exists, and its vertices leave nothing behind).
    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.translated().stores || s.translated().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `p` itself otherwise, and while the variant is being made
    /// or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        self.heap_tables = Default::default();
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        self.set_table_noted(compute, slot, handle, crate::tablefill::noted(handle));
    }

    /// [`Self::set_table`] with the fill noted taken already
    /// (`crate::tablefill::noted`, on the thread that filled it: a list
    /// written down is translated on another, `crate::list::thin`).
    pub(crate) fn set_table_noted(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>) {
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        at.used = true;
        if let Some(layout) = noted {
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        static HB_INLINE_CONSTANTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !HB_INLINE_CONSTANTS.load(Ordering::Relaxed) && !HB_INLINE_CONSTANTS.swap(true, Ordering::Relaxed) {
            tracing::info!(
                inline_dwords = ROOT_CONSTANTS_INLINE,
                "draw (v57): inline Root::Constants storage active (zero heap alloc/drop <= 16 dwords)"
            );
        }
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(RootConstants::empty()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            c.write_at(offset as usize, values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        let mut changed = false;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i)
                && *slot != *v
            {
                *slot = *v;
                changed = true;
            }
        }
        if changed {
            self.input_vertex = None;
        } else if !views.is_empty() {
            static HB_VB_DEDUP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !HB_VB_DEDUP.load(Ordering::Relaxed) && !HB_VB_DEDUP.swap(true, Ordering::Relaxed) {
                tracing::info!("draw: redundant vertex/index buffer bind deduplication active");
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let mut changed = false;
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            if *slot != VertexView::default() {
                *slot = VertexView::default();
                changed = true;
            }
        }
        if changed {
            self.input_vertex = None;
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let next = view.copied().unwrap_or_default();
        if self.index != next {
            self.input_index = None;
            self.index = next;
        }
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then.
    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        let collect_rr = crate::rr::gbuffer::active();
        let mut gb_slots = if collect_rr { Vec::with_capacity(self.target_views.len()) } else { Vec::new() };
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                if collect_rr {
                    gb_slots.push((0, 0));
                }
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            if collect_rr {
                let fmt = record.desc().map_or(0, |d| d.Format.0 as u32);
                gb_slots.push((record.resource as usize, fmt));
            }
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let mut gb_depth_fmt = 0u32;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            let dd = record.depth_desc();
            gb_depth_fmt = dd.as_ref().map_or(0, |d| d.Format.0 as u32);
            self.depth_state = depth_state(texture, dd.as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, dd.as_ref()))
        });
        if collect_rr {
            crate::rr::gbuffer::bound(&gb_slots, self.depth, gb_depth_fmt);
        }
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        if !list.is_compute() {
            // SAFETY: an open DIRECT list; the views were just made.
            unsafe {
                list.list.OMSetRenderTargets(
                    rtvs.len() as u32,
                    (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                    false,
                    dsv.as_ref().map(std::ptr::from_ref),
                )
            };
        }
        self.scratch.rtvs = rtvs;
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    fn cache_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) -> bool {
        if !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return false;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        true
    }

    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if self.cache_viewports(viewports) {
            crate::draw::viewports(list, viewports);
        }
    }

    fn cache_scissors(&mut self, rects: &[RECT]) -> bool {
        if !self.scissors.is_empty() && rects_eq(&self.scissors, rects) {
            return false;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        true
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        if self.cache_scissors(rects) {
            crate::draw::scissors(list, rects);
        }
    }

    fn cache_blend_factor(&mut self, factor: Option<&[f32; 4]>) -> bool {
        if let (Some(prev), Some(next)) = (self.blend, factor)
            && f32_array_eq(&prev, next)
        {
            return false;
        }
        self.blend = factor.copied();
        true
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if self.cache_blend_factor(factor) {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if self.cache_stencil_ref(reference) {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_depth_bounds(&mut self, min: f32, max: f32) -> bool {
        if let Some(prev) = self.depth_bounds
            && f32_array_eq(&prev, &[min, max])
        {
            return false;
        }
        self.depth_bounds = Some([min, max]);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if self.cache_depth_bounds(min, max) {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    fn set_again(&mut self, list: &HostList) {
        self.rect_indirect_cache = None;
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        if list.is_compute() {
            // `D3D12_COMMAND_LIST_TYPE_COMPUTE` rejects OM/RS/IA graphics commands
            // (including `OMSetRenderTargets(0, None, ...)`). Only compute roots/PSO/heaps
            // need rebinding after a `cut()` or `end_at_write()` split.
            static HB_COMPUTE_SET_AGAIN: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !HB_COMPUTE_SET_AGAIN.load(Ordering::Relaxed)
                && !HB_COMPUTE_SET_AGAIN.swap(true, Ordering::Relaxed)
            {
                tracing::info!(
                    "draw (v56.1): skipped graphics OMSetRenderTargets/RS/IA replay on COMPUTE list split"
                );
            }
            return;
        }
        if self.targets_set {
            self.targets_viewed(list);
        } else {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            // SAFETY: an open DIRECT list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if self.topology_set {
            emit_topology(list, self.topology);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => {
                    let byte_off = (handle - heap.start) as u32;
                    // Host no-wrap invariant relied on by `larp-shader`'s pre-shifted
                    // `RootType::Table` base offset (`total <= 0x0100_0000`).
                    debug_assert!(
                        byte_off <= u32::MAX - 0x0100_0000,
                        "descriptor table byte offset {byte_off:#x} risks u32 wrap with 16 MiB static table offset"
                    );
                    byte_off
                }
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// A user-data dword the host computes for a translated shader
    /// (`larp_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use larp_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
            USER_ZERO,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // Added to the row of every other user-data read (`USER_ZERO`).
        if kind == USER_ZERO {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| {
                crate::descriptor::host::find_in_list(a, 1).map(|s| s.offset(a))
            });
        }
        if kind.wrapping_sub(larp_shader::emit::sites::USER_RTAS) < u32::from(larp_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader
            // does not read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            return false;
        }
        self.prepare_with(list, p, indexed)
    }

    /// [`State::prepare_for`] when the caller has already resolved `p` and
    /// validated its kind (avoids repeating `is_skipped` and `host_pipeline`
    /// lookups on the indirect path).
    fn prepare_with(&mut self, list: &HostList, p: &HostPipeline, indexed: bool) -> bool {
        if p.rects != crate::pipeline::host::RectMode::None && self.topology != RECTANGLES {
            // Its geometry stage or zero-GS expansion assumes rectangle lists.
            once!("rectangle pipeline: drawn with another topology");
        }
        let p = self.quad_pipeline(p);
        if !self.bind(list, p, false) {
            return false;
        }
        if !self.input_buffers(list, p.slots, indexed) {
            return false;
        }
        self.targets_used(list);
        if self.depth != 0 && self.depth_state != DEPTH_READ && self.targets.is_empty() {
            list.local_shadow.drawn(list, self.depth, p);
        }
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        true
    }

    /// The vertex buffers the pipeline's input layout reads (`slots`) and,
    /// for an indexed draw, the index buffer, on the host list, each brought
    /// up to date when the list is submitted. Recorded where the title set
    /// them anew or what a recording rests on moved ([`InputKey`]); a draw
    /// that finds both as recorded notes its use of the copies and records
    /// nothing. False if the index buffer has no host copy (the draw is
    /// dropped).
    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        let l = &list.list;
        // Before the finds: a change they do not see moves the count after.
        let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted. For non-uploaded buffers in release
        // builds, `refresh()` already stamped `used` in this frame (`vertex_key` /
        // `index_key` include `frame::current()`), so `used_by` is a no-op.
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands && (cfg!(feature = "diagnostics") || shadow.uploaded()) {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            // Whether every slot the layout reads got its host copy (one
            // without is asked again by the next draw).
            let mut whole = true;
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                    whole = false;
                    continue;
                };
                let size = backed_view_size(v.size, shadow.left(v.address));
                if size == 0 {
                    // No bytes of the copy at the address: left unbound, asked again by the next
                    // draw.
                    once!(
                        "vertex buffer view: left unbound, its host copy has no bytes at the view's address"
                    );
                    whole = false;
                    continue;
                }
                if size < v.size {
                    once!("vertex buffer view: cut to the bytes its host copy has");
                }
                shadow.refresh(
                    list,
                    v.address,
                    u64::from(size),
                    Ask::sized(Who::Vertex, u64::from(size)),
                );
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: size,
                    StrideInBytes: v.stride,
                };
                self.input_copies.push((false, shadow.clone(), v.address, u64::from(size)));
            }
            // SAFETY: an open list; the views name live host buffers.
            unsafe {
                if count > 0 {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            // An indexed draw needs its index buffer, so a copy with no bytes there drops the draw
            // (a vertex slot, above, is left unbound).
            let Some(size) = index_view_size(v.size, shadow.left(v.address)) else {
                once!(
                    "index buffer view: dropped the draw, its host copy has no bytes at the view's address"
                );
                return false;
            };
            if size < v.size {
                once!("index buffer view: cut to the bytes its host copy has");
            }
            shadow.refresh(
                list,
                v.address,
                u64::from(size),
                Ask::sized(Who::Index, u64::from(size)),
            );
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
            self.input_copies.push((true, shadow.clone(), v.address, u64::from(size)));
            self.input_index = Some(index_key);
        }
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = larp_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        // Scope thread-local weak shadow lookups (`descriptor::host::find_in_list`)
        // to this list while binding this draw/dispatch (zero TLS traffic when off).
        let _memo = crate::descriptor::host::copy_memo()
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
        let l = &list.list;
        if CAST_USE_DIRTY.replace(false) {
            CAST_USE.with_borrow_mut(CastUse::clear);
        }
        static HB_V61_BIND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !HB_V61_BIND.load(Ordering::Relaxed) && !HB_V61_BIND.swap(true, Ordering::Relaxed) {
            tracing::info!("draw (v61): lazy CAST_USE_DIRTY clear, hoisted HeldState::memo_scope, and Picks #4726 active");
        }
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0usize;
            for &h in &self.heaps {
                if h != 0
                    && let Some(host_heap) = crate::descriptor::heap(h as This).host()
                {
                    list.keep(&host_heap.heap);
                    if n < heaps.len() {
                        heaps[n] = Some(host_heap.heap.clone());
                        n += 1;
                    }
                }
            }
            // SAFETY: an open list and shader-visible heaps.
            unsafe { l.SetDescriptorHeaps(&heaps[..n]) };
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        self.bind_root_if_changed(compute, root, || {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
        });
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            // `keep_pipeline` keeps `pso` and `root` under one lock and
            // reports whether `pso` is bound on this list for the first time
            // since reset (tracked separately from `kept_ids` so an earlier
            // `keep` cannot hide a pipeline from hang/TDR reports).
            if list.keep_pipeline(&p.pso, &p.root) {
                list.used_pipeline_arc(&p.name_arc);
            }
        }
        // Hoist per-bind view-heap lookup, staging bounds, and `Live` / `Seen`
        // epoch synchronization once across all stages (VS/MS/PS) in this draw.
        let mut bind_ctx: Option<BindListsCtx<'_>> = None;
        for stage in &p.stages {
            let t = stage.translated();
            let plan = &stage.plan;
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            if plan.memory && !plan.structures {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            self.stage_no_stores = !t.stores;
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let mut ts = self.table_scratch.take().unwrap_or_default();
            ts.made.clear();
            let mut lists_ok = true;
            let list_view = if plan.lists {
                match self.table_lists(list, t, plan, compute, &mut ts, &mut bind_ctx) {
                    Some(view) => Some(view),
                    None => {
                        lists_ok = false;
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                self.sampler_tables(list, &plan.table_used, compute);
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            self.stage_no_stores = false;
            if !lists_ok {
                self.table_scratch = Some(ts);
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = t.stores;
            if writes {
                list.bump_indirect_epoch();
                self.rect_indirect_cache = None;
            }
            // Title memory by address: what the shader finds it by.
            let memory = if plan.memory {
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && t.stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    self.table_scratch = Some(ts);
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                let mut values_buf = UserDataValues::take(dwords as usize, &mut self.scratch.values);
                let values = values_buf.as_mut_slice();
                for u in &t.host.user_data {
                    if u.root == RootType::Other(larp_shader::emit::USER_VIEW_BIAS) {
                        let roots = if compute { &self.compute } else { &self.graphics };
                        values[u.index as usize] = view_bias(roots, &self.upload_blocks, u.slot, |a| {
                            self.memo.find(a, 1, Asker::ViewBias).map(|s| s.offset(a))
                        });
                        continue;
                    }
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let listed = if u.root == RootType::Table {
                        ts.made.iter().find(|m| m.0 == u.slot)
                    } else {
                        None
                    };
                    values[u.index as usize] = match listed {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                // SAFETY: an open list; `values_buf` covers the parameter.
                unsafe { self.sent.constants(list, compute, param, values_buf.as_slice()) };
                values_buf.put_back(&mut self.scratch.values);
            }
            self.table_scratch = Some(ts);
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; larp_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == larp_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        }
                        continue;
                    }
                    if srv && larp_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's
                        // query traces (`crate::rt`).
                        let k = u32::from(slot - larp_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        // SAFETY: an open list; the structure lives while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_TABLES {
                        // Ours: the stage's table lists, a one-view table of
                        // the scratch chunk that holds them.
                        if let Some(handle) = list_view {
                            // SAFETY: an open list; the slot is in the bound
                            // view heap and the list holds the chunk.
                            unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!("view heap: a shader picks buffers from one that is not set");
                                // A root view left unset is undefined: zeros.
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_SHIFTS {
                        // Ours, not the title's: the bytes each raw buffer
                        // view of the bound view heap begins before the
                        // title's view, which the shader adds to its offsets.
                        match self.view_shifts(list) {
                            // SAFETY: an open list; the list holds the table.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!(
                                    "view heap: a shader reads buffers through one that is not set"
                                );
                                // A root view left unset is undefined: zeros.
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        // A root view left unset is undefined: zeros.
                        let kind = if srv { Arg::Srv } else { Arg::Cbv };
                        if !root_at(&mut self.sent, list, kind, None, param, compute) {
                            return false;
                        }
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        // The shader adds the bytes a raw view begins early by.
                        let gpu = self.root_srv(list, address, size, plan.biased(slot));
                        if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    // A constant buffer view inside a block the list handed
                    // out: the block's bytes (on 256 bytes of it only).
                    let block = self
                        .upload_view(list, address)
                        .map(|(_, _, gpu, _)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    let gpu = block.or_else(|| root_view(list, &mut self.memo, address, size));
                    if gpu.is_none() {
                        // No host copy of the address, or no scratch memory for its bytes.
                        once!(
                            slot,
                            "root view: a constant buffer view reads memory with no host copy"
                        );
                    }
                    if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                        return false;
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if crate::rt::is_positions_slot(slot) {
                    // Ours: the positions' pool, or the instance array of the top level bound
                    // to structure view k (`crate::rt`; a replacement that declares positions).
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays[k],
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    // SAFETY: an open list; the pool lives as long as the process, the array
                    // while the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::sites::SLOT_RT_COUNTS {
                    // Ours: comparison mode's counters (`crate::rt`).
                    let Some(gpu) = crate::rt::counters() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE_DIRTY.get() && CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::descriptor::host::find_in_list(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    let offset = s.offset(*a);
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`larp_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                if self.root_uav_slots.is_empty() {
                    self.root_uav_seq = crate::descriptor::stage::seq();
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`larp_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv(&mut self, list: &HostList, address: u64, size: u64, biased: bool) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if self.in_upload_block(address) {
            let Some((_, offset, gpu, _)) = self.upload_view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let Some(s) = self.memo.find(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            refresh_root_srv(list, &s, address, size, s.left(address));
            (s.gpu(address), s.offset(address))
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    /// `LARP_FAST_HEAP_TABLES=0` disables the early `(list.id(), heaps)` cache
    /// check in `heap_buffers` and `view_shifts` (default: on).
    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`larp_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// Binds the buffer of zeros of a view heap's tables
    /// (`crate::shadow::heap_table_zeros`) as the root SRV at `param`, for a
    /// shader that reads buffers through a view heap when none is set: every
    /// stride and shift reads 0 (no buffer). False if there is nothing to
    /// bind.
    fn bind_heap_table_zeros(&mut self, list: &HostList, param: u32, compute: bool) -> bool {
        let Some(gpu) = crate::shadow::heap_table_zeros() else {
            return false;
        };
        // SAFETY: an open list; the buffer of zeros lives as long as the process.
        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = larp_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked {
            return Some(gpu);
        }
        self.heap_tables[0] = asked;
        // The sweep is once per list, but every bound table must live until
        // execution, including a second heap bound after the first sweep.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame.
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static COMPLETED: AtomicU64 = AtomicU64::new(0);
        static WHOLE_PASS: Mutex<()> = Mutex::new(());
        let frame = crate::frame::current();
        let Some(pass) = HeapPass::begin(&COMPLETED, &WHOLE_PASS, frame) else {
            return Some(gpu);
        };
        static HEAP_PASS_HB: std::sync::Once = std::sync::Once::new();
        HEAP_PASS_HB.call_once(|| {
            tracing::info!(
                "draw (v60): synchronized HeapPass active with 2^18 stage/ended logs + slow-pass monitor"
            );
        });
        let started = std::time::Instant::now();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        // The counts before anything is resolved: what this pass finds
        // shows every change and release up to them, and a later one names
        // its slots at the next pass.
        let seq = crate::descriptor::stage::seq();
        let ended = crate::descriptor::ended_count();
        let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
        let entries = crate::descriptor::ended_in(picks.ended, ended);
        let mut slots = host.buffer_changes();
        let mut written_slots = slots.clone();
        written_slots.sort_unstable();
        written_slots.dedup();
        let mut why = [0u64; 5];
        let all = match (picks.passes, changes, entries) {
            (1.., Some(changes), Some(entries)) => {
                let written = slots.len();
                for entry in entries {
                    slots.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
                }
                let released = slots.len();
                picks.name_changed(&mut slots, changes);
                why[0] = written as u64;
                why[1] = (released - written) as u64;
                why[2] = (slots.len() - released) as u64;
                false
            }
            _ => {
                slots.extend(host.buffer_slots());
                slots.extend(picks.slots.keys().copied());
                true
            }
        };
        slots.sort_unstable();
        slots.dedup();
        if all {
            why[3] = slots.len() as u64;
        }
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        // In a diagnostics build, the sweep: a share of the heap's buffer
        // slots at every pass, named or not, so that each is looked at once
        // in `SWEEP_PASSES` passes. It checks the events above: a slot it
        // finds changed that none of them named is counted and said
        // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
        // (One run: none found in 45 reports, 16,000 slots swept a frame.)
        // Without it a slot is looked at when an event names it, and at no
        // other time.
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        // Whether the device was there before the pass: a view that removes
        // it is named below.
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
        #[cfg(not(feature = "diagnostics"))]
        const PARALLEL_MIRROR_MIN_SLOTS: usize = 8192;
        #[cfg(not(feature = "diagnostics"))]
        {
            static SERIAL_HB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if slots.len() >= 512 && !SERIAL_HB.load(Ordering::Relaxed) && !SERIAL_HB.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    threshold = PARALLEL_MIRROR_MIN_SLOTS,
                    slots = slots.len(),
                    "draw (v73): inline single-thread heap_buffers mirror active (< 8192 slots; avoids per-frame CreateThread / LoaderLock stalls with overlay hooks)"
                );
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let parallel_workers = if slots.len() >= PARALLEL_MIRROR_MIN_SLOTS {
            std::thread::available_parallelism()
                .map(|n| (n.get() / 2).clamp(1, 6))
                .unwrap_or(1)
        } else {
            1
        };
        #[cfg(not(feature = "diagnostics"))]
        if parallel_workers > 1 {
            let mut slot_handles: Vec<(u32, Option<u64>)> = Vec::with_capacity(slots.len());
            for &i in &slots {
                if host.buffer_slot_held(i) {
                    continue;
                }
                let handle = heap.handle(i);
                if defer_taken_heap_slot(picks, i, &written_slots, handle) {
                    continue;
                }
                slot_handles.push((i, handle));
            }
            if !slot_handles.is_empty() {
                static PAR_HB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !PAR_HB.load(Ordering::Relaxed) && !PAR_HB.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        workers = parallel_workers,
                        slots = slot_handles.len(),
                        "draw (v73): parallel heap_buffers mirror pass active for mega slot bursts (>= 8192)"
                    );
                }
                let chunk_size = slot_handles.len().div_ceil(parallel_workers);
                let mut results: Vec<Vec<(u32, Option<Picked>)>> = std::thread::scope(|s| {
                    let handles: Vec<_> = slot_handles
                        .chunks(chunk_size)
                        .map(|chunk| {
                            s.spawn(move || {
                                let mut out = Vec::with_capacity(chunk.len());
                                for (local_n, &(index, handle)) in chunk.iter().enumerate() {
                                    if host.buffer_slot_held(index) {
                                        continue;
                                    }
                                    let view = handle.and_then(|handle| host.mirror(index, handle, true));
                                    if view.is_none() && host.buffer_slot_held(index) {
                                        continue;
                                    }
                                    let now = match (&view, handle) {
                                        (Some(view), Some(handle)) => {
                                            if local_n % 64 == 63
                                                && !GONE.load(Ordering::Relaxed)
                                                && let Some(why) = crate::descriptor::host::device_removed()
                                            {
                                                if !GONE.swap(true, Ordering::Relaxed) {
                                                    let last: Vec<String> = chunk[local_n - 63..=local_n]
                                                        .iter()
                                                        .filter_map(|&(i, h)| {
                                                            crate::descriptor::view(h?).map(|v| format!("{i}: {v:?}"))
                                                        })
                                                        .map(|s| s.chars().take(200).collect())
                                                        .collect();
                                                    tracing::error!(
                                                        why,
                                                        slot = index,
                                                        "host device: removed while buffer views of the heap were made; one of: {last:#?}"
                                                    );
                                                    crate::host::log_removal_context();
                                                }
                                            }
                                            crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                                                let copy = found.map(|((shadow, address, len), _)| {
                                                    (shadow.shared(), address, address + len)
                                                });
                                                Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                                            })
                                        }
                                        _ => None,
                                    };
                                    out.push((index, now));
                                }
                                out
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
                });
                for batch in results.drain(..) {
                    for (index, now) in batch {
                        picks.update(index, now);
                    }
                }
            }
        } else {
            for (n, &index) in slots.iter().enumerate() {
                if host.buffer_slot_held(index) {
                    continue;
                }
                let handle = heap.handle(index);
                if defer_taken_heap_slot(picks, index, &written_slots, handle) {
                    continue;
                }
                let view = handle.and_then(|handle| host.mirror(index, handle, true));
                if view.is_none() && host.buffer_slot_held(index) {
                    continue;
                }
                let now = match (&view, handle) {
                    (Some(view), Some(handle)) => {
                        // Every 64 views while the device lives (a cheap query).
                        if alive
                            && n % 64 == 63
                            && let Some(why) = crate::descriptor::host::device_removed()
                        {
                            alive = false;
                            GONE.store(true, Ordering::Relaxed);
                            let last: Vec<String> = slots[n - 63..=n]
                                .iter()
                                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                                .map(|s| s.chars().take(200).collect())
                                .collect();
                            tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                            crate::host::log_removal_context();
                        }
                        // The copy the slot shows (`buffer_copy`), not the one
                        // the view's range alone would find.
                        crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                            let copy = found.map(|((shadow, address, len), _)| {
                                (shadow.shared(), address, address + len)
                            });
                            Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                        })
                    }
                    _ => None,
                };
                picks.update(index, now);
            }
        }
        #[cfg(feature = "diagnostics")]
        for (n, &index) in slots.iter().enumerate() {
            if host.buffer_slot_held(index) {
                continue;
            }
            // For a slot of the sweep's share: whether the title wrote it
            // since the pass began, and the counts now. Taken before the
            // look, which may make a copy itself.
            #[cfg(feature = "diagnostics")]
            let swept = (n >= named)
                .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
            let handle = heap.handle(index);
            if defer_taken_heap_slot(picks, index, &written_slots, handle) {
                continue;
            }
            let view = handle.and_then(|handle| host.mirror(index, handle, true));
            if view.is_none() && host.buffer_slot_held(index) {
                continue;
            }
            let now = match (&view, handle) {
                (Some(view), Some(handle)) => {
                    // Every 64 views while the device lives (a cheap query).
                    if alive
                        && n % 64 == 63
                        && let Some(why) = crate::descriptor::host::device_removed()
                    {
                        alive = false;
                        GONE.store(true, Ordering::Relaxed);
                        let last: Vec<String> = slots[n - 63..=n]
                            .iter()
                            .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                            .map(|s| s.chars().take(200).collect())
                            .collect();
                        tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                        crate::host::log_removal_context();
                    }
                    // The copy the slot shows (`buffer_copy`), not the one
                    // the view's range alone would find.
                    crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                        let copy = found.map(|((shadow, address, len), _)| {
                            #[cfg(feature = "diagnostics")]
                            if host.shows(index, &shadow.buffer) == Some(false) {
                                HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                            }
                            (shadow.shared(), address, address + len)
                        });
                        Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                    })
                }
                _ => None,
            };
            #[cfg(feature = "diagnostics")]
            if let Some((written, seq_then, ended_then)) = swept
                && let before = picks.slots.get(&index)
                && let Some(what) = Picks::unheard(before, view.is_some(), now.as_ref())
                && !written
            {
                // Named since the pass began, for the next pass: by a
                // change of the copies of its memory, or by a release that
                // ended its view. (A log that lost some counts as naming.)
                let watches = [before.map(|p| p.watch), now.as_ref().map(|p| p.watch)];
                let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                    let told = joined(told);
                    watches.iter().flatten().any(|watch| meets(&told, *watch))
                });
                let released = crate::descriptor::ended_in(ended, ended_then)
                    .is_none_or(|gone| before.and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry)));
                if !changed && !released {
                    HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                        const WHAT: [&str; 5] = [
                            "its view had ended",
                            "its memory has no copy any more",
                            "its memory has a copy where it had none",
                            "its memory has another copy",
                            "its view reads another range of the same copy",
                        ];
                        let text: String =
                            view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                        tracing::warn!(
                            slot = index,
                            found = WHAT[what],
                            watched = ?before.map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                            entry = ?before.and_then(|p| p.entry),
                            view = %text,
                            "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                             first 32 are said)"
                        );
                    }
                }
            }
            picks.update(index, now);
        }
        // Per host copy, the span its picked views cover ([`Picks`]' own).
        let views = picks.views;
        let pass_num = picks.passes;
        let spans = picks.published_spans();
        // Refresh can defer work on the list. Let heap destruction acquire
        // HEAP_PICKS independently of that work.
        drop(kept);
        // Memory that is not write-watched is copied whole by every refresh
        // (and must be refreshed every frame so streamed geometry is never
        // drawn from stale buffers). Each copy tracks its own monotonic
        // last-refreshed frame stamp (`Shadow::whole_due`) so an unwatched
        // copy is refreshed at most once per strictly newer frame without
        // keeping a map of past copy IDs.
        if !spans.is_empty() {
            list.mark_heap_views();
        }
        for (shadow, from, to) in spans.iter() {
            if shadow.unwatched() && !shadow.whole_due(frame) {
                continue;
            }
            shadow.refresh(list, *from, to - from, Ask::sized(Who::HeapViews, to - from));
        }
        pass.finish();
        let elapsed_us = started.elapsed().as_micros() as u64;
        if (all && pass_num > 1) || elapsed_us >= 25_000 {
            static SLOW_OR_ALL: AtomicU64 = AtomicU64::new(0);
            if SLOW_OR_ALL.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    frame,
                    pass = pass_num,
                    all,
                    slots = slots.len(),
                    spans = spans.len(),
                    written = why[0],
                    released = why[1],
                    changed = why[2],
                    ms = format_args!("{:.2}", elapsed_us as f64 / 1e3),
                    "draw (v60): slow or full-walk heap_buffers pass"
                );
            }
        }
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(spans.len() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(elapsed_us, Ordering::Relaxed);
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        // The first pass and every growth of the set by half.
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = spans.len(),
                mb = spans.iter().map(|s| s.2 - s.1).sum::<u64>() >> 20,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        self.rect_indirect_cache = None;
        if crate::pipeline::is_skipped(self.pipeline as This) {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The console's structure builder never runs (`crate::bvh`): reached only with its
        // calls not hooked.
        if crate::pipeline::is_builder(self.pipeline as This) {
            list.draw_counts.dropped();
            once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why_of(
                self.pipeline as This,
                "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
            );
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "dispatch: dropped, no host pipeline"
            );
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("dispatch: dropped, with a graphics pipeline");
            return;
        }
        if !self.bind(list, p, true) {
            list.draw_counts.dropped();
            return;
        }
        self.observe_rr_dispatch(p);
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        list.bump_indirect_epoch();
        match group_base(p) {
            Some((param, dword)) if x > crate::indirect::PART => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list.SetComputeRoot32BitConstant(param, base, dword);
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list.SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
            }
            // SAFETY: an open list with everything set.
            _ => unsafe { list.list.Dispatch(x, y, z) },
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        list.draw_counts.dispatched();
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `LARP_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. Of a dispatch only that is read.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.offset(address), what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `LARP_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`larp_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= larp_shader::emit::sites::SLOT_RTAS {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&larp_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.rect_indirect_cache = None;
        if self.masked_out() {
            return;
        }
        // More than 65,535 groups in a dimension is undefined on the host
        // (D3D12's limit); cut to that, said once.
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = if self.prepare_for(list, false, true) {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("mesh {x}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("mesh"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || format!("mesh {x}"));
            list.bump_indirect_epoch();
            // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList6) with everything set.
            unsafe { list.list7.DispatchMesh(x, 1, 1) };
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
            true
        } else {
            false
        };
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    fn probe_view_words(
        &self,
        compute: bool,
        slot: u8,
        table_offset_dwords: u32,
        byte_offset: u64,
        count: usize,
    ) -> Vec<u32> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return Vec::new();
        };
        let Some(view) = crate::descriptor::view(table + u64::from(table_offset_dwords) * 4) else {
            return Vec::new();
        };
        let want = (count * 4) as u64;
        let addr = match view {
            View::Constant(addr, size) => {
                if byte_offset + want > u64::from(size) {
                    return Vec::new();
                }
                addr
            }
            View::Placed(_, resource, desc) => {
                const BUFFER: u32 = 1;
                let size = u64::from(resource[4]) | (u64::from(resource[5]) << 32);
                if resource[0] != BUFFER || byte_offset + want > size {
                    return Vec::new();
                }
                u64::from(desc[10]) | (u64::from(desc[11]) << 32)
            }
            _ => match crate::descriptor::host::buffer_range(&view) {
                Some((addr, size)) if byte_offset + want <= size => addr,
                _ => return Vec::new(),
            },
        };
        let mut bytes = vec![0u8; count * 4];
        if !addr.checked_add(byte_offset).is_some_and(|at| crate::host::read_into(at as *const u8, &mut bytes)) {
            return Vec::new();
        }
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    fn resolve_table_resource(&self, compute: bool, slot: u8, offset_dwords: u32) -> Option<usize> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        let view = crate::descriptor::view(table + u64::from(offset_dwords) * 4)?;
        let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
        match view {
            View::Shader(r, _) | View::Unordered(r, ..) => Some(r),
            _ => None,
        }
    }

    fn observe_rr_dispatch(&self, p: &HostPipeline) {
        if !crate::rr::ready() {
            return;
        }
        if p.stages.iter().any(|s| s.shader.hash == "71883e40620a567a") {
            let words = self.probe_view_words(true, 1, 152, 0, 120);
            if !words.is_empty() {
                crate::rr::note_view(&words);
            }
        }
        if p.stages.iter().any(|s| s.shader.hash == "63381c3250b287fa")
            && let Some(resource) = self.resolve_table_resource(true, 1, 56)
        {
            crate::rr::note_hit_distance(resource);
        }
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, u.kind, &view, None, !self.stage_no_stores);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    /// The view tables the stage of `t` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. `plan`: the
    /// stage's tables, as its host pipeline laid them out.
    fn table_lists<'a>(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        ts: &mut TableScratch,
        bind_ctx: &mut Option<BindListsCtx<'a>>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        ts.words.clear();
        ts.starts.clear();
        let lists = (&mut ts.words, &mut ts.starts, &mut ts.selected, &mut ts.viewed);
        let handle = self.stage_lists(list, t, plan, compute, &mut ts.made, lists, bind_ctx);
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    /// [`State::table_lists`], with the bind's vectors: the words of the
    /// stage's own lists, where it reads each table's list, the entries a
    /// table selects.
    ///
    /// A table's list is built at the first bind that reads it and found at
    /// later ones ([`State::stand`]). The stage reads it as it is, unless it
    /// is shown the unsigned twin of a view at an entry (`crate::halves`),
    /// reads an entry named by its bytes' place that its program does not
    /// take so ([`bytes_word`]), or names or selects an entry at or past the
    /// table's size: then it reads a list of its own, made at this bind, the
    /// table's with the twins and those entries' views in place and the null
    /// slot past the table's end.
    ///
    /// The stage reads its lists through one raw view of a scratch chunk: a
    /// list that lies in another chunk than the bind's is copied into it,
    /// its words only, and lies there from then on.
    #[allow(clippy::too_many_arguments)]
    fn stage_lists<'a>(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
        (words, starts, selected, viewed): (
            &mut Vec<u32>,
            &mut Vec<Placed>,
            &mut Vec<u32>,
            &mut Vec<(u32, ResourceType, Option<(u32, u32)>)>,
        ),
        bind_ctx: &mut Option<BindListsCtx<'a>>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        if bind_ctx.is_none() {
            let Some(heap) = (match self.heaps[0] {
                0 => None,
                h => Some(crate::descriptor::heap(h as This)),
            }) else {
                once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
                return None;
            };
            let host = heap.host()?;
            let heap_key = std::ptr::from_ref(heap) as usize;
            let staged_here = crate::descriptor::stage::region_in(&host.heap);
            let stage_bounds = if staged_here { crate::descriptor::stage::region_bounds() } else { None };
            let hv_bounds = host.heap_view_bounds();
            let fed_held = list.has_held_fed();
            let stage_now = crate::descriptor::stage::now();
            // Live from here, before any look at a staged view
            // (`crate::descriptor::stage::Live`): what the lists name and
            // made readable stands while the state stays live.
            let live = self.live.begin();
            self.seen.begin(list, live);
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            static HB_BIND_CTX: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !HB_BIND_CTX.load(Ordering::Relaxed) && !HB_BIND_CTX.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    "draw: SLOT_TABLES inline 2-bit shift packing active (lock-free heartbeat, texture shift skip)"
                );
                tracing::info!(
                    "draw: hoisted BindListsCtx (hv_bounds/fed_held/stage_now) & zero-atomic fed bytes_word/table_constants active"
                );
            }
            *bind_ctx = Some(BindListsCtx {
                heap,
                host,
                heap_key,
                staged_here,
                stage_bounds,
                hv_bounds,
                fed_held,
                stage_now,
            });
        }
        let ctx = bind_ctx.as_mut().expect("initialized above");
        let BindListsCtx { heap, host, heap_key, staged_here, .. } = *ctx;
        // The counts the lists stand under, before any record's slot is
        // loaded: `moved` is re-sampled per stage (another worker may evict a
        // staged slot concurrently), while `buffers`/`textures`/`objects` are
        // synced once per bind and on any texture write inside `readable()`.
        let now = Counts {
            moved: crate::descriptor::stage::moved(),
            buffers: self.seen.buffers_emptied,
            textures: self.seen.textures_emptied,
            objects: self.seen.objects_emptied,
        };
        if !t.host.half_views.is_empty() {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        for table_plan in &plan.tables {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            // Standing table fast path (both persistent and transient): when
            // `built` already stands under current `now` with `owed == 0` and
            // this stage reads zero half/indexed entries, emit `Placed` directly
            // without swapping `self.lent` or entering `stand()`.
            // For persistent tables, hold `table_reading(i)` (`FastRwGate`,
            // L1-local atomic) across the `writes` check so a concurrent
            // `copy_simple` global-table rewrite (which writes null first and
            // bumps `writes` after) can never be observed mid-rewrite (VFX V2).
            #[cfg(not(feature = "diagnostics"))]
            if matches!(described, Described::Persistent(_) | Described::Transient(_))
                && table_plan.half_dwords.is_empty()
                && table_plan.indexed.is_empty()
                && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST)
            {
                let _table_fast = match described {
                    Described::Persistent(i) => crate::list::table_reading(i),
                    _ => None,
                };
                let list_id = list.id();
                let live_serial = self.live.serial();
                let part = self.part;
                let (at, expected_writes, built_opt) = match described {
                    Described::Persistent(i) => {
                        let w = crate::tablefill::writes(i);
                        (At::Persistent(i), w, self.persistent_mut_existing(i))
                    }
                    Described::Transient(_) => {
                        let b = self.table_slots[usize::from(compute)]
                            .get_mut(usize::from(slot))
                            .map(|s| s.built.as_mut());
                        (At::Slot(slot), 0, b)
                    }
                    Described::None => unreachable!(),
                };
                if let Some(built) = built_opt
                    && built.made
                    && built.part == part
                    && built.list == list_id
                    && built.live == live_serial
                    && built.heap == heap_key
                    && built.owed == 0
                    && built.writes == expected_writes
                    && !built.counts_stale(now)
                {
                    let reach = (table_plan.named.len() as u32)
                        .max(table_plan.halves.last().map_or(0, |&k| k + 1));
                    let len = built.words.len();
                    if reach as usize <= len {
                        static HB_STAND_FAST: std::sync::atomic::AtomicBool =
                            std::sync::atomic::AtomicBool::new(false);
                        if !built.bytes.is_empty()
                            && table_plan.every_slot
                            && built.every_valid
                            && built.every_replaced == t.replaced
                        {
                            built.counts = now;
                            if !HB_STAND_FAST.load(Ordering::Relaxed)
                                && !HB_STAND_FAST.swap(true, Ordering::Relaxed)
                            {
                                tracing::info!(
                                    "draw (v59): standing persistent (FastRwGate-locked) + transient zero-swap fast path active"
                                );
                            }
                            crate::tablefill::add(crate::tablefill::N::Found, 1);
                            crate::tablefill::add(crate::tablefill::N::Skipped, 1);
                            if crate::cardzones::times() {
                                let reads = Reads {
                                    named: &table_plan.named,
                                    bits: &table_plan.named_bits,
                                    picks: &table_plan.halves,
                                };
                                let mut every_count = 0u64;
                                for &k in &built.bytes {
                                    if reads.has(u32::from(k)) {
                                        every_count += 1;
                                    }
                                }
                                if every_count != 0 {
                                    crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, every_count);
                                }
                            }
                            starts.push(Placed {
                                slot,
                                source: Source::Every(at),
                                len: built.every_words.len(),
                                chunk: built.every_chunk,
                                offset: built.every_offset,
                            });
                            continue;
                        }
                        let strip_shifts = t.replaced && built.has_shifts;
                        let needs_byte_views = !built.bytes.is_empty()
                            && (table_plan.every_slot || !table_plan.slot_bits.is_empty());
                        if !strip_shifts && !needs_byte_views {
                            built.counts = now;
                            if !HB_STAND_FAST.load(Ordering::Relaxed)
                                && !HB_STAND_FAST.swap(true, Ordering::Relaxed)
                            {
                                tracing::info!(
                                    "draw (v59): standing persistent (FastRwGate-locked) + transient zero-swap fast path active"
                                );
                            }
                            crate::tablefill::add(crate::tablefill::N::Found, 1);
                            crate::tablefill::add(crate::tablefill::N::Skipped, 1);
                            starts.push(Placed {
                                slot,
                                source: Source::Table(at),
                                len,
                                chunk: built.chunk,
                                offset: built.offset,
                            });
                            continue;
                        }
                    }
                }
            }
            // (Not while the title rewrites that table: `crate::list::thin`.)
            let _table = match described {
                Described::Persistent(i) => crate::list::table_reading(i),
                _ => None,
            };
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, picks };
            let lent = self.lent.take().unwrap_or_default();
            let mut built = std::mem::replace(self.built_mut(compute, at), lent);
            let stood = self.stand(
                list,
                ctx,
                (table, first, described),
                now,
                reads,
                &mut built,
            );
            self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
            stood?;
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            let built = self.built_ref(compute, at);
            let len = built.words.len();
            // Fast path for `every_slot` stages binding a standing table that has
            // fed-heap `bytes` entries: reuse the table's cached slot-view copy in
            // `TableSlab` across draws instead of calling `view_entry` and copying
            // `built.words` on every draw.
            if !built.bytes.is_empty()
                && table_plan.every_slot
                && table_plan.half_dwords.is_empty()
                && reach as usize <= len
            {
                if built.every_valid && built.every_replaced == t.replaced {
                    if cfg!(feature = "diagnostics") || crate::cardzones::times() {
                        let mut every_count = 0u64;
                        for &k in &built.bytes {
                            if reads.has(u32::from(k)) {
                                every_count += 1;
                            }
                        }
                        if every_count != 0 {
                            crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, every_count);
                        }
                    }
                    static HB_EVERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !HB_EVERY.load(Ordering::Relaxed) && !HB_EVERY.swap(true, Ordering::Relaxed) {
                        tracing::info!("draw: cached standing every_slot TableSlab reuse active");
                    }
                    starts.push(Placed {
                        slot,
                        source: Source::Every(at),
                        len: built.every_words.len(),
                        chunk: built.every_chunk,
                        offset: built.every_offset,
                    });
                    #[cfg(feature = "diagnostics")]
                    if let Some(placed) = starts.last() {
                        for &(dword, end, computed) in &table_plan.constant_reads {
                            let k = (dword / 8) as usize;
                            let word = self.built_ref(compute, at).every_words.get(k).copied();
                            if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                                && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                            {
                                let place = (std::ptr::from_ref(t) as usize, slot, dword);
                                crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                            }
                        }
                        let _ = placed;
                    }
                    continue;
                }
                // Populate the standing `every_slot` cache if every `built.bytes`
                // entry is an SRV (the universal fed-heap case).
                viewed.clear();
                let mut all_srv = true;
                let mut every_count = 0u64;
                for &k in &built.bytes {
                    let k_usize = usize::from(k);
                    if reads.has(u32::from(k)) {
                        every_count += 1;
                    }
                    if let Some(&idx) = built.at.get(k_usize)
                        && let Some(entry_i) = usize::from(idx).checked_sub(1)
                        && let Some(&entry) = built.entries.get(entry_i)
                    {
                        let kind = entry_kind(entry);
                        if kind != ResourceType::Srv {
                            all_srv = false;
                            break;
                        }
                        let preloaded = built
                            .records
                            .get(entry_i)
                            .copied()
                            .flatten()
                            .and_then(|raw| {
                                ((raw[0] as u32) == crate::descriptor::VIEW_TAG)
                                    .then_some(((raw[0] >> 32) as u32, raw[1] as u32))
                            });
                        viewed.push((u32::from(k), kind, preloaded));
                    }
                }
                if all_srv && !viewed.is_empty() {
                    if every_count != 0 {
                        crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, every_count);
                    }
                    let mut ew = std::mem::take(&mut self.built_mut(compute, at).every_words);
                    ew.clear();
                    ew.extend_from_slice(&self.built_ref(compute, at).words);
                    if t.replaced {
                        for w in &mut ew {
                            if *w & larp_shader::emit::CONSTANTS_IN_HEAP == 0 {
                                *w &= larp_shader::emit::SLOT_INDEX_MASK;
                            }
                        }
                    }
                    let mut all_held = true;
                    for &(k, kind, preloaded) in viewed.iter() {
                        let Some((word, held)) =
                            self.view_entry(list, host, heap_key, staged_here, table + u64::from(k) * 32, kind, preloaded)
                        else {
                            self.built_mut(compute, at).every_words = ew;
                            return None;
                        };
                        all_held &= held;
                        if let Some(w) = ew.get_mut(k as usize) {
                            *w = if t.replaced && word & larp_shader::emit::CONSTANTS_IN_HEAP == 0 {
                                word & larp_shader::emit::SLOT_INDEX_MASK
                            } else {
                                word
                            };
                        }
                    }
                    let Some((chunk, offset)) = self.put(list, heap_key, host, &ew) else {
                        self.built_mut(compute, at).every_words = ew;
                        return None;
                    };
                    let ew_len = ew.len();
                    let b = self.built_mut(compute, at);
                    b.every_words = ew;
                    b.every_chunk = chunk;
                    b.every_offset = offset;
                    b.every_replaced = t.replaced;
                    b.every_valid = all_held;
                    starts.push(Placed {
                        slot,
                        source: Source::Every(at),
                        len: ew_len,
                        chunk,
                        offset,
                    });
                    #[cfg(feature = "diagnostics")]
                    for &(dword, end, computed) in &table_plan.constant_reads {
                        let k = (dword / 8) as usize;
                        let word = self.built_ref(compute, at).every_words.get(k).copied();
                        if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                            && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                        {
                            let place = (std::ptr::from_ref(t) as usize, slot, dword);
                            crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                        }
                    }
                    continue;
                }
            }
            // The entries named by their bytes' place that the stage reads
            // and whose word its program takes as a slot alone
            // (`slot_views`): each with the class the layout names it as.
            // (None where the program takes no entry so, with no look at
            // each: most stages.)
            viewed.clear();
            if !built.bytes.is_empty() && (table_plan.every_slot || !table_plan.slot_bits.is_empty()) {
                for &k in &built.bytes {
                    let k_usize = usize::from(k);
                    let slot_wanted = table_plan.every_slot
                        || table_plan
                            .slot_bits
                            .get(k_usize >> 6)
                            .is_some_and(|w| w & (1u64 << (k_usize & 63)) != 0);
                    if !slot_wanted || !reads.has(u32::from(k)) {
                        continue;
                    }
                    if let Some(&idx) = built.at.get(k_usize)
                        && let Some(entry_i) = usize::from(idx).checked_sub(1)
                        && let Some(&entry) = built.entries.get(entry_i)
                    {
                        let preloaded = built
                            .records
                            .get(entry_i)
                            .copied()
                            .flatten()
                            .and_then(|raw| {
                                ((raw[0] as u32) == crate::descriptor::VIEW_TAG)
                                    .then_some(((raw[0] >> 32) as u32, raw[1] as u32))
                            });
                        viewed.push((u32::from(k), entry_kind(entry), preloaded));
                    }
                }
            }
            let strip_shifts = t.replaced && built.has_shifts;
            if !strip_shifts && table_plan.half_dwords.is_empty() && viewed.is_empty() && reach as usize <= len {
                starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
            } else {
                // The entries at which the shader is shown the unsigned twin of
                // a 16-bit float or signed view (`crate::halves`).
                let twins = if table_plan.half_dwords.is_empty() {
                    Vec::new()
                } else {
                    half_twins(heap, &self.live, table, &table_plan.half_dwords)
                };
                if !strip_shifts && twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                    starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
                } else {
                    if reach > built.count {
                        once!(
                            slot,
                            reach,
                            count = built.count,
                            "table entry: a stage names or selects one at or past the table's size, it reads the null \
                             slot"
                        );
                    }
                    let start = words.len();
                    words.extend_from_slice(&built.words);
                    words.resize(start + len.max(reach as usize), host.title_null());
                    if t.replaced {
                        for w in &mut words[start..] {
                            if *w & larp_shader::emit::CONSTANTS_IN_HEAP == 0 {
                                *w &= larp_shader::emit::SLOT_INDEX_MASK;
                            }
                        }
                    }
                    // Each twin made readable as the kind the layout names its
                    // entry as. A place the layout does not name has no twin:
                    // the title wrote no record there, and it reads the null
                    // slot as in the table's list.
                    if !twins.is_empty() {
                        let kinds: Vec<Option<ResourceType>> = twins
                            .iter()
                            .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                            .collect();
                        crate::halves::add(crate::halves::N::Fresh, 1);
                        for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                            let Some(kind) = kind else {
                                continue;
                            };
                            let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                            if let Some(w) = words.get_mut(start + *k as usize) {
                                *w = if t.replaced && word & larp_shader::emit::CONSTANTS_IN_HEAP == 0 {
                                    word & larp_shader::emit::SLOT_INDEX_MASK
                                } else {
                                    word
                                };
                            }
                        }
                    }
                    if table_plan.every_slot {
                        crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                    }
                    for &(k, kind, preloaded) in viewed.iter() {
                        let (word, _) =
                            self.view_entry(list, host, heap_key, staged_here, table + u64::from(k) * 32, kind, preloaded)?;
                        if let Some(w) = words.get_mut(start + k as usize) {
                            *w = if t.replaced && word & larp_shader::emit::CONSTANTS_IN_HEAP == 0 {
                                word & larp_shader::emit::SLOT_INDEX_MASK
                            } else {
                                word
                            };
                        }
                    }
                    starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
                }
            }
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Every(at) => self.built_ref(compute, at).every_words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
        }
        // A stage that reads no view table here still reads its view.
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        // The stage's own lists, together.
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        // One chunk: that of the stage's own lists, written just now, else
        // that of the first table's list. Lists elsewhere are copied into
        // room taken for them together; if that room is in another chunk
        // (the list's scratch memory has gone on to its next), that chunk
        // is the bind's and the rest follow: three rounds at most, the
        // lists in the first chunk, then those in the second.
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
        for _ in 0..3 {
            let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
            if away == 0 {
                break;
            }
            let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
            let mut at = 0;
            for p in starts.iter_mut().filter(|p| p.chunk != target) {
                {
                    let from: &[u32] = match p.source {
                        Source::Table(table) => &self.built_ref(compute, table).words,
                        Source::Every(table) => &self.built_ref(compute, table).every_words,
                        Source::Own(start) => &words[start..start + p.len],
                    };
                    // SAFETY: room for `away` words at `to`, of the list's
                    // scratch memory, which nothing else writes; `at` and
                    // the list's length are within it.
                    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                }
                (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                match p.source {
                    Source::Table(table) => {
                        let built = self.built_mut(compute, table);
                        (built.chunk, built.offset) = (p.chunk, p.offset);
                        crate::tablefill::add(crate::tablefill::N::Copied, 1);
                    }
                    Source::Every(table) => {
                        let built = self.built_mut(compute, table);
                        (built.every_chunk, built.every_offset) = (p.chunk, p.offset);
                        crate::tablefill::add(crate::tablefill::N::Copied, 1);
                    }
                    Source::Own(_) => {}
                }
                at += p.len;
            }
            target = chunk;
        }
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Every(table) => &self.built_ref(compute, table).every_words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(
                    list_words,
                    |word| {
                        let slot = if word & larp_shader::emit::BYTES_IN_HEAP == 0 {
                            word & larp_shader::emit::SLOT_INDEX_MASK
                        } else {
                            word
                        };
                        host.cpu(slot).ptr
                    },
                    || program_of(self.pipeline, t),
                );
            }
        }
        let view = if target != 0
            && self.table_slab.chunk == target
            && self.table_slab.heap_key == heap_key
            && self.table_slab.list_id == list.id()
            && starts.iter().all(|p| p.chunk == target)
        {
            self.table_slab.view
        } else {
            match self.list_views.get(&(heap_key, target)) {
                Some(&view) if starts.iter().all(|p| p.chunk == target) => view,
                _ => {
                    once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                    return None;
                }
            }
        };
        if !lone {
            made.extend(starts.iter().map(|p| {
                let byte_off = (p.offset * 8) as u32;
                // Host no-wrap invariant relied on by `larp-shader`'s pre-shifted
                // `RootType::Table` base offset (`total <= 0x0100_0000`).
                debug_assert!(
                    byte_off <= u32::MAX - 0x0100_0000,
                    "staged table byte offset {byte_off:#x} risks u32 wrap with 16 MiB static table offset"
                );
                (p.slot, byte_off)
            }));
        }
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        ctx: &mut BindListsCtx<'_>,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let BindListsCtx { heap, host, heap_key, staged_here, stage_bounds, stage_now, .. } = *ctx;
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        if !stands {
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let from_before_candidate = std::mem::take(&mut built.prior)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            let layout_hdr = if layout != 0 { tablefill::layout_header(layout) } else { 0 };
            let in_place = from_before_candidate
                && layout_hdr == built.layout_hdr
                && built.records.len() == built.entries.len()
                && sized_for(built.count, built.words.len(), built.at.len());
            built.made = false;
            std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            built.bytes.clear();
            let (count, from_before) = if in_place {
                static HB_INPLACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !HB_INPLACE.load(Ordering::Relaxed) && !HB_INPLACE.swap(true, Ordering::Relaxed) {
                    tracing::info!("draw: in-place from_before stand + cached tablefill + zero-reread view_from_raw active");
                }
                (built.count, true)
            } else {
                std::mem::swap(&mut built.entries, &mut built.before);
                built.entries.clear();
                let count = tablefill::entries(described, &mut built.entries)?;
                if from_before_candidate
                    && built.entries.len() == built.before.len()
                    && (built.records.len() != built.entries.len()
                        || !sized_for(count, built.words.len(), built.at.len()))
                {
                    // (Issue 3844: such a build wrote a record past the end.)
                    once!(
                        entries = built.entries.len(),
                        records = built.records.len(),
                        words = built.words.len(),
                        at = built.at.len(),
                        count,
                        "descriptor tables: the list before is short of a record, a word or a place for some entry; built whole (said once)"
                    );
                }
                let from_before = from_before_candidate
                    && count == built.count
                    && names_the_same(&built.entries, &built.before, built.records.len())
                    && sized_for(count, built.words.len(), built.at.len());
                (count, from_before)
            };
            if !from_before {
                built.words.clear();
                built.words.resize(count.max(1) as usize, host.title_null());
                let needed_at = built.words.len();
                if built.at.len() < needed_at {
                    built.at.resize(needed_at, 0);
                } else {
                    built.at.truncate(needed_at);
                }
                built.records.clear();
                built.records.reserve(built.entries.len());
            }
            // What lasted until a count that moved is owed again by a
            // carried entry, as by a standing list's below.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            // Whether a word is another than the list before had there (the
            // draws recorded before read that list where it lies).
            let mut changed = !from_before;
            let mut every_dirty = !from_before;
            let mut has_shifts = false;
            let word_has_shift = |w: u32| {
                (w & larp_shader::emit::CONSTANTS_IN_HEAP) == 0 && (w & larp_shader::emit::SLOT_SHIFT_MASK) != 0
            };
            let (mut carried, mut next_bytes) = (0u64, 0);
            let is_transient = matches!(described, Described::Transient(_));
            static HEARTBEAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !HEARTBEAT.load(Ordering::Relaxed) && !HEARTBEAT.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    "draw (v56): direct 32-byte transient record load + AVX2 record_eq_u64 + L1 prefetch active"
                );
            }
            if from_before {
                let words = built.words.len().div_ceil(64);
                built.found.resize(words, 0);
                built.found.fill(0);
            } else {
                built.found.clear();
            }
            built.reset_owing();
            const ENTRY_SHAPE: u32 = tablefill::INDEX | 3 << tablefill::CLASS_SHIFT;
            let entries_len = built.entries.len();
            for i in 0..entries_len {
                if is_transient && i + 2 < entries_len {
                    let next_k = built.entries[i + 2] & tablefill::INDEX;
                    if title(next_k).is_some() {
                        crate::descriptor::prefetch_record(handle(next_k));
                    }
                }
                let raw_entry = built.entries[i];
                let e = if in_place { raw_entry & ENTRY_SHAPE } else { raw_entry };
                let k = e & tablefill::INDEX;
                let slot = k as TableSlot;
                // Transient tables are filled once by the title's `descriptor_table_fill`
                // and never mutated by layer `writing(handle)` guards, so skip `Stripe`
                // seqlock polling on the 99.4% transient path; keep seqlock on persistent tables.
                let record = title(k).map(|_| {
                    if is_transient {
                        crate::descriptor::read_transient_record_u64(handle(k))
                    } else {
                        crate::descriptor::read_record_u64(handle(k))
                    }
                });
                // The entry of the list before, if its word was found from
                // this very record; and whether its word names bytes by
                // their place (the slots of those are in the entries' order).
                let same_record = from_before
                    && matches!(
                        (&built.records[i], &record),
                        (Some(prev), Some(curr)) if crate::descriptor::record_eq_u64(prev, curr)
                    );
                let before = same_record.then(|| if in_place { raw_entry } else { built.before[i] });
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                next_bytes += usize::from(was_bytes);
                // Carried: a staged view's slot or the null slot, bytes'
                // place, the place of constants the card reads in place.
                let carries = |old: u32| match Own::of(old) {
                    Own::None => true,
                    Own::Place => was_bytes || built.words[k as usize] & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                    Own::View | Own::Refused => false,
                };
                let kept = match before {
                    Some(old) if carries(old) => {
                        #[cfg(feature = "diagnostics")]
                        self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                        let carried_e = match Lasts::of(old) {
                            Lasts::Counts if emptied => old | OWED,
                            Lasts::Opening if opened => old | OWED,
                            _ => old,
                        };
                        has_shifts |= word_has_shift(built.words[k as usize]);
                        built.entries[i] = carried_e;
                        built.note_owed(carried_e);
                        if was_bytes {
                            built.bytes.push(slot);
                        }
                        carried += 1;
                        continue;
                    }
                    // A single slot of the list's own with a view of the
                    // record: taken again for the same record, as at a walk
                    // again. (A constant view's bytes are taken anew.)
                    Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                    _ => None,
                };
                if from_before {
                    built.found[k as usize / 64] |= 1 << (k % 64);
                }
                let staged = record.and_then(crate::descriptor::staged_record_from_raw);
                let entry = match staged.and_then(|r| {
                    bytes_word_record_fast(list, host, r, &mut ctx.hv_bounds, &mut ctx.fed_held)
                }) {
                    Some(word) => {
                        built.bytes.push(slot);
                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, staged: false, staged_tex: false }
                    }
                    None => {
                        self.list_entry(
                            list,
                            title(k),
                            host,
                            heap_key,
                            staged_here,
                            stage_bounds,
                            &mut ctx.hv_bounds,
                            &mut ctx.fed_held,
                            stage_now,
                            handle(k),
                            entry_kind(e),
                            reads.has(k),
                            kept,
                            Some(staged),
                            record,
                        )?
                    }
                };
                has_shifts |= word_has_shift(entry.word);
                changed |= entry.word != built.words[k as usize];
                // A fed-heap view replaced at the same byte address with a
                // different length/stride produces the same `entry.word`, so
                // invalidate `every_valid` whenever any `Own::Place` or prior
                // bytes entry is rebuilt.
                if was_bytes || entry.own == Own::Place {
                    every_dirty = true;
                }
                built.words[k as usize] = entry.word;
                built.at[k as usize] = i as u16 + 1;
                if from_before {
                    built.records[i] = record;
                } else {
                    built.records.push(record);
                }
                let walked_e = walked(e, &entry);
                built.entries[i] = walked_e;
                built.note_owed(walked_e);
            }
            built.has_shifts = has_shifts;
            if changed {
                built.every_valid = false;
                (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
            } else if every_dirty {
                built.every_valid = false;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.layout_hdr, built.made) =
                (now, count, layout, layout_hdr, true);
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            if !from_before {
                return Some(());
            }
            tablefill::add(N::Carries, 1);
            tablefill::add(N::Carried, carried);
            tablefill::add(N::CarriesInPlace, u64::from(!changed));
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            // Always clear `every_valid` even when only `built.bytes` staged
            // slots moved (`built.words` keeps byte offsets for `bytes`, so
            // `changed` can stay `false` while `every_words` holds a moved slot).
            let had_every = built.every_valid;
            built.every_valid = false;
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            let mut has_shifts = false;
            let word_has_shift = |w: u32| {
                (w & larp_shader::emit::CONSTANTS_IN_HEAP) == 0 && (w & larp_shader::emit::SLOT_SHIFT_MASK) != 0
            };
            built.reset_owing();
            for i in 0..built.entries.len() {
                let e = built.entries[i];
                let k = e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run.)
                if built.bytes.contains(&(k as TableSlot)) {
                    has_shifts |= word_has_shift(built.words[k as usize]);
                    built.note_owed(e);
                    continue;
                }
                let prev_word = built.words[k as usize];
                let kept = match Own::of(e) {
                    Own::None => None,
                    own => Some((own, prev_word)),
                };
                let entry = self.list_entry(
                    list,
                    title(k),
                    host,
                    heap_key,
                    staged_here,
                    stage_bounds,
                    &mut ctx.hv_bounds,
                    &mut ctx.fed_held,
                    stage_now,
                    handle(k),
                    entry_kind(e),
                    reads.has(k),
                    kept,
                    None,
                    None,
                );
                let Some(entry) = entry else {
                    built.made = false;
                    built.every_valid = false;
                    return None;
                };
                has_shifts |= word_has_shift(entry.word);
                changed |= entry.word != prev_word;
                built.words[k as usize] = entry.word;
                let walked_e = walked(e, &entry);
                built.entries[i] = walked_e;
                built.note_owed(walked_e);
            }
            built.has_shifts = has_shifts;
            if had_every && !changed {
                static HB_EVERY_MOVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !HB_EVERY_MOVED.load(Ordering::Relaxed) && !HB_EVERY_MOVED.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        bytes = built.bytes.len(),
                        "draw (v60): invalidated standing every_valid on stage::moved() with unchanged base words"
                    );
                }
            }
            if changed {
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(());
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            built.reset_owing();
            for i in 0..built.entries.len() {
                let mut e = built.entries[i];
                match Lasts::of(e) {
                    Lasts::Counts if emptied => e |= OWED,
                    Lasts::Opening if opened => e |= OWED,
                    _ => {}
                }
                built.entries[i] = e;
                built.note_owed(e);
            }
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(());
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        let mut worked = 0;
        let mut work = |state: &mut Self, built: &mut Built, k: u32| {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            let word = built.words[k as usize];
            worked += 1;
            // Fast path: `built.counts.moved == now.moved` guarantees staged
            // slots in `built.words` have not moved, so an already-seen slot
            // can hit `Seen::ready` directly without decoding `built.records[i]`
            // or rehashing `carried_check`.
            #[cfg(not(feature = "diagnostics"))]
            if e & STAGED != 0 {
                let slot = word & larp_shader::emit::SLOT_INDEX_MASK;
                if let Some(n) = crate::descriptor::stage::numbered_in(stage_bounds, slot)
                    && state.seen.named.test(n)
                    && let Some(lasts) = state.seen.ready(n, entry_kind(e), e & STAGED_TEX != 0)
                {
                    static HB_READ_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !HB_READ_FAST.load(Ordering::Relaxed) && !HB_READ_FAST.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            "draw: zero-rehash read_entry + single-pass stage::probe + hoisted bind/Seen epochs active"
                        );
                    }
                    count_view(Sight::Repeat);
                    built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                    built.lasts_mask |= 1u8 << (lasts as u8);
                    built.owed -= 1;
                    built.owing[k as usize / 64] &= !(1 << (k % 64));
                    return;
                }
            }
            let preloaded = built.records.get(i).copied().flatten();
            if let Some(lasts) = state.read_entry(
                list,
                title(k),
                stage_bounds,
                stage_now,
                word,
                handle(k),
                entry_kind(e),
                preloaded,
            ) {
                built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                built.lasts_mask |= 1u8 << (lasts as u8);
                built.owed -= 1;
                built.owing[k as usize / 64] &= !(1 << (k % 64));
            }
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                work(self, built, at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k) && built.owes(k) && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
                work(self, built, k);
            }
        }
        built.found.clear();
        if !stands {
            // (A list just built: not a bind of a standing list.)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
        }
        Some(())
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, handle)
        } else {
            let mut hv_bounds = host.heap_view_bounds();
            let mut fed_held = list.has_held_fed();
            self.list_entry(
                list,
                title,
                host,
                heap_key,
                staged_here,
                crate::descriptor::stage::region_bounds(),
                &mut hv_bounds,
                &mut fed_held,
                crate::descriptor::stage::now(),
                handle,
                entry_kind(old),
                false,
                None,
                None,
                None,
            )
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = crate::descriptor::staged_record(handle);
        let clean_slot = word & larp_shader::emit::SLOT_INDEX_MASK;
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(clean_slot) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`].
    #[allow(clippy::too_many_arguments)]
    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        stage_bounds: Option<(u32, u32)>,
        stage_now: u64,
        word: u32,
        handle: u64,
        kind: ResourceType,
        preloaded: Option<[u64; 4]>,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        let slot = (word & larp_shader::emit::BYTES_IN_HEAP == 0)
            .then_some(word & larp_shader::emit::SLOT_INDEX_MASK);
        if let Some(slot) = slot
            && let Some(r) = match preloaded {
                Some(raw) => crate::descriptor::staged_record_from_raw(raw),
                None => crate::descriptor::staged_record(handle),
            }
        {
            let probed = stage::probe(&r);
            if let Some(q) = probed.quick()
                && q.index == slot
                && let Some(n) = stage::numbered_in(stage_bounds, slot)
            {
                if self.seen.named.test(n)
                    && let Some(lasts) = self.seen.ready(n, kind, q.texture)
                {
                    #[cfg(feature = "diagnostics")]
                    self.repeat_checked(list, &r, !q.texture);
                    count_view(Sight::Repeat);
                    return Some(lasts);
                }
                if let Some(taken) = probed.find_at(&r, &self.live, stage_now)
                    && taken.index() == slot
                {
                    let steady = readable(list, kind, taken.view(), Some(&taken), !self.stage_no_stores);
                    return match steady {
                        Some(steady) if self.seen.named.test(n) => {
                            self.seen.made_ready(n, steady);
                            Some(steady.lasts())
                        }
                        None => {
                            self.seen.textures_now(list);
                            None
                        }
                        _ => None,
                    };
                }
            }
        }
        match crate::descriptor::view(handle) {
            Some(View::Constant(..)) | None => Some(Lasts::List),
            Some(view) => {
                let steady = readable(list, kind, &view, None, !self.stage_no_stores);
                if steady.is_none() {
                    self.seen.textures_now(list);
                }
                steady.map(Steady::lasts)
            }
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    #[inline]
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => {
                let at = &mut self.table_slots[usize::from(compute)][usize::from(slot)];
                at.used = true;
                &mut at.built
            }
            At::Persistent(i) => {
                let idx = i as usize;
                let pool = &mut self.built_pool;
                if idx < PERSISTENT_FAST_LIMIT {
                    if self.persistent_fast.len() <= idx {
                        self.persistent_fast.resize_with(idx + 1, || None);
                    }
                    let slot = &mut self.persistent_fast[idx];
                    if slot.is_none() {
                        static HB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                        if !HB.load(Ordering::Relaxed) && !HB.swap(true, Ordering::Relaxed) {
                            tracing::info!(
                                fast_limit = PERSISTENT_FAST_LIMIT,
                                built_keep_kb = BUILT_KEEP_BYTES >> 10,
                                "draw: O(1) persistent_fast, Box<TableScratch>, zero-drop twins, and zero-resize Built::records active"
                            );
                        }
                        *slot = Some(pool.pop().unwrap_or_default());
                        self.persistent_fast_used.push(i);
                    }
                    slot.as_mut().unwrap()
                } else {
                    self.persistent.entry(i).or_insert_with(|| pool.pop().unwrap_or_default())
                }
            }
        }
    }

    /// Mutable access to an already-populated persistent table's `Built`, if any.
    #[cfg(not(feature = "diagnostics"))]
    #[inline]
    fn persistent_mut_existing(&mut self, i: u32) -> Option<&mut Built> {
        let idx = i as usize;
        if idx < PERSISTENT_FAST_LIMIT {
            self.persistent_fast.get_mut(idx).and_then(Option::as_deref_mut)
        } else {
            self.persistent.get_mut(&i).map(Box::as_mut)
        }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    #[inline]
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                let idx = i as usize;
                if idx < PERSISTENT_FAST_LIMIT {
                    self.persistent_fast[idx].as_deref().unwrap()
                } else {
                    &self.persistent[&i]
                }
            }
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory or a free slot.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        let bytes = n.checked_mul(4)?;
        let list_id = list.id();
        if let Some(hit) = self.table_slab.alloc(list_id, heap_key, bytes) {
            return Some(hit);
        }
        let alloc_bytes = if bytes > 0 && bytes <= TABLE_SLAB_BYTES { TABLE_SLAB_BYTES } else { bytes };
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `HostList::scratch_view`.)
        let Some((buffer, offset, _, to)) = list.scratch_view(alloc_bytes as u64) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        let view = match self.list_views.get(&(heap_key, chunk)) {
            Some(&view) => view,
            None => {
                let view = self.single(heap_key, host)?;
                // SAFETY: a live buffer.
                let width = unsafe { buffer.GetDesc() }.Width;
                if host.raw_at(view, &buffer, 0, width).is_none() {
                    self.singles.1.push(view);
                    return None;
                }
                self.list_views.insert((heap_key, chunk), view);
                view
            }
        };
        if bytes > 0 && bytes <= TABLE_SLAB_BYTES {
            static LOGGED_SLAB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !LOGGED_SLAB.load(std::sync::atomic::Ordering::Relaxed)
                && !LOGGED_SLAB.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                tracing::info!(slab_bytes = TABLE_SLAB_BYTES, "draw: 64 KiB TableSlab 4-byte bump allocator active");
            }
            self.table_slab = TableSlab {
                list_id,
                heap_key,
                chunk,
                base_offset: offset,
                base_ptr: std::ptr::NonNull::new(to),
                used: bytes,
                cap: alloc_bytes,
                view,
            };
        }
        Some((chunk, offset, to.cast()))
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset.
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        stage_bounds: Option<(u32, u32)>,
        hv_bounds: &mut Option<(u64, u64)>,
        fed_held: &mut bool,
        stage_now: u64,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
        preloaded: Option<Option<crate::descriptor::Record>>,
        raw_record: Option<[u64; 4]>,
    ) -> Option<Entry> {
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(feature = "diagnostics")]
        let constant_made_kind = drawstat::CONSTANTS_MADE;
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind, constant_made_kind) = (0, 0, 0, 0, 0, 0);
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        if title.is_none() {
            count(null_kind);
            return Some(Entry {
                word: host.title_null(),
                owed: false,
                lasts: Lasts::List,
                own: Own::None,
                staged: false,
                staged_tex: false,
            });
        }
        let record = match preloaded {
            Some(r) => r,
            None => crate::descriptor::staged_record(handle),
        };
        // Single-pass staging probe: if already named by this list and ready
        // (or unread by this stage), return immediately; otherwise hand the
        // already-verified probe to `Probe::take` to avoid rehashing/re-indexing.
        let probed = if staged_here {
            record.as_ref().map(stage::probe)
        } else {
            None
        };
        if let Some(p) = &probed
            && let Some(q) = p.quick()
            && let Some(n) = stage::numbered_in(stage_bounds, q.index)
            && self.seen.named.test(n)
        {
            let ready = self.seen.ready(n, kind, q.texture);
            if ready.is_some() || !read {
                #[cfg(feature = "diagnostics")]
                if let Some(r) = &record {
                    self.repeat_checked(list, r, read && !q.texture);
                }
                count_view(if q.carried { Sight::Carried } else { Sight::Table });
                count_view(Sight::Repeat);
                count(staged_kind);
                as_constants();
                let lasts = ready.unwrap_or(Lasts::Counts);
                let word = if q.texture { q.index } else { pack_slot(host, q.index) };
                return Some(Entry {
                    word,
                    owed: ready.is_none(),
                    lasts,
                    own: Own::None,
                    staged: true,
                    staged_tex: q.texture,
                });
            }
        }
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        let stage_stores = !self.stage_no_stores;
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if read { readable(list, kind, view, staged, stage_stores) } else { None }
        };
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match (record, probed) {
            (Some(r), Some(p)) => match p.take_at(&r, &self.live, stage_now) {
                Got::Staged(taken) => {
                    // What its making noted (a structured view read raw).
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let index = taken.index();
                    let n = stage::numbered_in(stage_bounds, index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    match n {
                        Some(n) if self.seen.named.test(n) => count_view(Sight::Repeat),
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                        }
                    }
                    let texture = taken.is_texture();
                    debug_assert_eq!(texture, crate::descriptor::host::is_texture_view(taken.view()));
                    // (A view whose making noted something is made
                    // readable at every use: the note is counted so.)
                    let existing = n.and_then(|n| self.seen.ready(n, kind, texture));
                    let ready = if existing.is_some() {
                        existing
                    } else {
                        let steady = after(taken.view(), Some(&taken));
                        if read && steady.is_none() {
                            self.seen.textures_now(list);
                        }
                        if let Some(steady) = steady
                            && let Some(n) = n
                            && why == 0
                        {
                            self.seen.made_ready(n, steady);
                            self.seen.ready(n, kind, texture)
                        } else {
                            None
                        }
                    };
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    let word = if texture { index } else { pack_slot(host, index) };
                    return Some(Entry {
                        word,
                        owed: ready.is_none(),
                        lasts,
                        own: Own::None,
                        staged: n.is_some(),
                        staged_tex: n.is_some() && texture,
                    });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    null_read(&view);
                    let word = match kept_as(Own::Refused) {
                        Some(word) => word,
                        None => {
                            let index = self.single(heap_key, host)?;
                            host.make_null_for(index, &view);
                            pack_slot(host, index)
                        }
                    };
                    let steady = after(&view, None);
                    if read && steady.is_none() {
                        self.seen.textures_now(list);
                    }
                    count(single_kind);
                    as_constants();
                    return Some(Entry {
                        word,
                        owed: steady.is_none(),
                        lasts: lasts_of(steady),
                        own: Own::Refused,
                        staged: false,
                        staged_tex: false,
                    });
                }
                Got::Gone => None,
            },
            (record, _) => {
                let view = match raw_record {
                    Some(raw) => crate::descriptor::view_from_raw(raw),
                    None => crate::descriptor::view(handle),
                };
                if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
        };
        let constants = |word: u32| {
            Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, staged: false, staged_tex: false })
        };
        // A constant view's place, kept: its bytes were asked for when it was
        // made.
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            count(constant_kind);
            return constants(word);
        }
        match view {
            // The null constant view (no address, or no bytes): the
            // console's view of no bytes reads zeros, so does the raw view
            // the shader reads it through. (A raw view of its scratch would
            // hold no fewer than four bytes, which no fill writes.)
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                drawstat::add(drawstat::CONSTANTS_NULL, 1);
                constants(index)
            }
            // A constant view: where its constants lie, for the shader's
            // raw loads (`larp_shader::emit::SLOT_TABLES`).
            Some(View::Constant(address, size)) => match table_constants(
                list,
                host,
                heap_key,
                &mut self.memo,
                &self.scratch_const_views,
                address,
                size,
                hv_bounds,
                fed_held,
            ) {
                Some(Constants::InHeap(units)) => {
                    count(constant_kind);
                    // Diagnostics: the bytes kept for the compare once the
                    // list has run (`crate::constcheck`); and an entry the
                    // layout names as another kind of view, which reads the
                    // null slot for this dword.
                    #[cfg(feature = "diagnostics")]
                    {
                        list.heap_constants(address, size, self.pipeline);
                        drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                    }
                    constants(larp_shader::emit::CONSTANTS_IN_HEAP | units)
                }
                Some(Constants::CachedSlot(index)) => {
                    static HB_CONST_CACHE: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !HB_CONST_CACHE.load(Ordering::Relaxed) && !HB_CONST_CACHE.swap(true, Ordering::Relaxed) {
                        tracing::info!("draw (v59): per-list const_views + scratch_const_views raw_at cache active");
                    }
                    count(constant_kind);
                    constants(index)
                }
                Some(Constants::At(buffer, offset)) => {
                    let rounded = u64::from(size).next_multiple_of(256);
                    let key = (heap_key, buffer.as_raw() as usize, offset, rounded);
                    let index = if let Some(&cached) = self.const_views.get(&key) {
                        static HB_CONST_CACHE: std::sync::atomic::AtomicBool =
                            std::sync::atomic::AtomicBool::new(false);
                        if !HB_CONST_CACHE.load(Ordering::Relaxed) && !HB_CONST_CACHE.swap(true, Ordering::Relaxed) {
                            tracing::info!("draw (v59): per-list const_views + scratch_const_views raw_at cache active");
                        }
                        cached
                    } else {
                        // (With the room a constant buffer view of them had:
                        // each source holds them on 256 bytes.)
                        let (index, made_live) = self.raw_constant_slot(heap_key, host, &buffer, offset, rounded)?;
                        if made_live {
                            self.const_views.insert(key, index);
                            count(constant_made_kind);
                        }
                        index
                    };
                    count(constant_kind);
                    constants(index)
                }
                Some(Constants::ScratchNew(buffer, offset)) => {
                    let rounded = u64::from(size).next_multiple_of(256);
                    let (index, made_live) = self.raw_constant_slot(heap_key, host, &buffer, offset, rounded)?;
                    if made_live {
                        self.scratch_const_views
                            .insert((heap_key, list.refresh_key(), address, size), index);
                        count(constant_made_kind);
                    }
                    count(constant_kind);
                    constants(index)
                }
                None => {
                    count(null_kind);
                    Some(Entry {
                        word: host.title_null(),
                        owed: false,
                        lasts: Lasts::List,
                        own: Own::None,
                        staged: false,
                        staged_tex: false,
                    })
                }
            },
            Some(view) => {
                let word = match kept_as(Own::View) {
                    Some(word) => word,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        if matches!(view, View::Sampler(_) | View::ConsoleSampler(_))
                            || crate::descriptor::host::is_texture_view(&view)
                        {
                            index
                        } else {
                            pack_slot(host, index)
                        }
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                if read && steady.is_none() {
                    self.seen.textures_now(list);
                }
                count(single_kind);
                as_constants();
                Some(Entry {
                    word,
                    owed: steady.is_none(),
                    lasts: lasts_of(steady),
                    own: Own::View,
                    staged: false,
                    staged_tex: false,
                })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry {
                    word: host.title_null(),
                    owed: false,
                    lasts: Lasts::List,
                    own: Own::None,
                    staged: false,
                    staged_tex: false,
                })
            }
        }
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    #[allow(clippy::too_many_arguments)]
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        preloaded: Option<(u32, u32)>,
    ) -> Option<(u32, bool)> {
        if handle == 0 {
            return Some((host.title_null(), true));
        }
        let (i, generation) = match preloaded {
            Some(pair) => pair,
            None => {
                let [tag, i, generation] = crate::descriptor::read_record::<3>(handle);
                if tag != crate::descriptor::VIEW_TAG {
                    return Some((host.title_null(), true));
                }
                (i, generation)
            }
        };
        let cacheable = kind == ResourceType::Srv && crate::descriptor::is_placed_record(generation);
        let moved_now = if cacheable {
            let m = crate::descriptor::stage::moved();
            if self.byte_views_moved != m {
                if !self.byte_views.is_empty() {
                    static HB_BV_MOVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !HB_BV_MOVED.load(Ordering::Relaxed) && !HB_BV_MOVED.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            cleared = self.byte_views.len(),
                            "draw (v60): invalidated per-list byte_views cache on stage::moved()"
                        );
                    }
                    self.byte_views.clear();
                }
                self.byte_views_moved = m;
            }
            m
        } else {
            0
        };
        if cacheable
            && let Some(&(word, only_held, cached_rkey)) = self.byte_views.get(&(heap_key, i, generation))
        {
            static HEARTBEAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !HEARTBEAT.load(std::sync::atomic::Ordering::Relaxed)
                && !HEARTBEAT.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                tracing::info!("draw: per-list fed-heap view_entry SRV cache active");
            }
            if only_held {
                return Some((word, true));
            }
            let rkey = list.refresh_key();
            if cached_rkey != rkey {
                if let Some(view) = crate::descriptor::view_at(i, generation)
                    && readable(list, kind, &view, None, !self.stage_no_stores).is_none()
                {
                    self.seen.textures_now(list);
                }
                self.byte_views.insert((heap_key, i, generation), (word, false, rkey));
            }
            return Some((word, false));
        }
        if cacheable && staged_here {
            if let crate::descriptor::stage::Got::Staged(taken) =
                crate::descriptor::stage::take_fed_placed(i, generation, &self.live)
            {
                let index = taken.index();
                let word = if taken.is_texture() { index } else { pack_slot(host, index) };
                let steady = readable(list, kind, taken.view(), Some(&taken), !self.stage_no_stores);
                if steady.is_none() {
                    self.seen.textures_now(list);
                }
                let only_held = matches!(steady, Some(Steady::Held { .. }));
                if matches!(steady, Some(Steady::Held { .. } | Steady::Read))
                    && crate::descriptor::stage::moved() == moved_now
                {
                    self.byte_views
                        .insert((heap_key, i, generation), (word, only_held, list.refresh_key()));
                }
                if taken.made {
                    crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
                }
                return Some((word, only_held));
            }
        }
        let Some(view) = crate::descriptor::view_at(i, generation) else {
            return Some((host.title_null(), true));
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        let word = if crate::descriptor::host::is_texture_view(&view) {
            index
        } else {
            pack_slot(host, index)
        };
        let steady = readable(list, kind, &view, None, !self.stage_no_stores);
        if steady.is_none() {
            self.seen.textures_now(list);
        }
        let only_held = matches!(steady, Some(Steady::Held { .. }));
        if cacheable && matches!(steady, Some(Steady::Held { .. } | Steady::Read)) {
            self.byte_views
                .insert((heap_key, i, generation), (word, only_held, list.refresh_key()));
        }
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some((word, only_held))
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through, shown as `twin`, its unsigned twin (`crate::halves`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        if readable(list, kind, view, None, !self.stage_no_stores).is_none() {
            self.seen.textures_now(list);
        }
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(if crate::descriptor::host::is_texture_view(twin) {
            index
        } else {
            pack_slot(host, index)
        })
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// Allocates a dynamic slot and binds a raw buffer view, recycling the slot
    /// and falling back to `null_constants` when view creation is refused.
    fn raw_constant_slot(
        &mut self,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        buffer: &ID3D12Resource,
        offset: u64,
        rounded: u64,
    ) -> Option<(u32, bool)> {
        let index = self.single(heap_key, host)?;
        if host.raw_at(index, buffer, offset, rounded).is_none() {
            self.singles.1.push(index);
            return self.null_constants(heap_key, host).map(|null_idx| (null_idx, false));
        }
        Some((index, true))
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if self.singles.0 != heap_key {
            self.singles = (heap_key, Vec::new());
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With frame generation (`crate::hudless`), before a draw into one
    /// colour target without depth: if the target is one the title
    /// presents, the draw is told there, where the colour without the
    /// interface is copied in front of the title's interface composite.
    /// `triangle`: one triangle, one instance (the composite's shape).
    /// Only copies and barriers are recorded; the target is moved back to
    /// a render target by the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::hudless::wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        // Zero-GS rectangle pipelines expand counts `3 -> 6` directly into a
        // triangle list without VB expansion; GS rectangle pipelines draw the
        // title's 3 vertices as they are; others fall back to CPU VB expansion.
        let rect_mode = self.rect_mode();
        let cpu_rects = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::None;
        let expand_rects = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles;
        let ran = ready && (!cpu_rects || self.rectangles(list, vertices, first));
        if cpu_rects {
            // (the expansion set vertex buffers of its own on the host list)
            self.input_vertex = None;
        }
        if ran {
            let (count, from) = if cpu_rects {
                (crate::indirect::expand_rect_vertices(vertices), 0)
            } else if expand_rects {
                (
                    crate::indirect::expand_rect_vertices(vertices),
                    crate::indirect::expand_rect_vertices(first),
                )
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            let hud = self.hud_viewport();
            let frontend = hud.or_else(|| if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None });
            if let Some(viewport) = hud { self.set_hud_scissors(list, viewport); }
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            if hud.is_some() { scissors(list, &self.scissors); }
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
        }
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    /// How the bound pipeline completes `RECTANGLES` (`HostPipeline::rects`).
    fn rect_mode(&self) -> crate::pipeline::host::RectMode {
        crate::pipeline::host_pipeline(self.pipeline as This)
            .map_or(crate::pipeline::host::RectMode::None, |p| p.rects)
    }

    /// Draw the legacy frontend projection on its authored canvas (Darner / DexNom).
    fn set_hud_scissors(&mut self, list: &HostList, viewport: D3D12_VIEWPORT) {
        map_hud_scissors_into(&mut self.hud_scissors, &self.scissors, viewport);
        scissors(list, &self.hud_scissors);
    }

    fn hud_viewport(&mut self) -> Option<D3D12_VIEWPORT> {
        if !crate::hud_layout::active() {
            return None;
        }
        let &[target] = self.targets.as_slice() else { return None };
        let resource = crate::resource::host_copy_made(target as This)?;
        // SAFETY: the shared host copy remains live for this query.
        let desc = unsafe { resource.texture.GetDesc() };
        let [viewport] = self.viewports.as_slice() else { return None };
        if (desc.Width, desc.Height, desc.Format.0) != (3840, 2160, 28)
            || (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 3840.0, 2160.0)
        {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // A stencil quad begins the radar background group. Identify its
        // geometry as well as its shader, since menus use the same shader.
        if pipeline.stages.iter().any(|s| s.shader.hash == "2372f66e8b65736f") {
            self.hud_radar_group = (|| {
                let Root::Table(table) = self.roots_ref(false).first()? else { return None };
                let View::Constant(address, 768) = crate::descriptor::view(*table)? else { return None };
                let mut bytes = [0u8; 16];
                if !crate::host::read_into(address as *const u8, &mut bytes) { return None; }
                let x = f32::from_le_bytes(bytes[..4].try_into().ok()?);
                let translation = f32::from_le_bytes(bytes[12..].try_into().ok()?);
                Some((x - 0.3229167).abs() < 0.0001 && (translation + 0.97083336).abs() < 0.0001)
            })().is_some_and(|matched| matched) as u8;
        }
        let minimap = (|| {
            if !pipeline.stages.iter().any(|s| s.shader.hash == "67e814f3c3be6dac")
                || !pipeline.stages.iter().any(|s| s.shader.hash == "46447d58f4954cd1")
            {
                return None;
            }
            let Root::Table(table) = self.roots_ref(false).first()? else { return None };
            let View::Shader(source, _) = crate::descriptor::view(*table)? else { return None };
            let source = crate::resource::host_copy_made(source as This)?;
            // SAFETY: the shared host copy remains live for this query.
            let source = unsafe { source.texture.GetDesc() };
            // The isolated radar surface observed in the retail Series X capture.
            Some((source.Width, source.Height, source.Format.0) == (994, 624, 87))
        })().unwrap_or(false);
        let radar_group = self.hud_radar_group != 0;
        if minimap {
            // The adjacent clock and mouse glyph are submitted after the
            // radar texture, until the next stencil group starts.
            self.hud_radar_group = 2;
        }
        crate::hud_layout::viewport(*viewport, minimap || radar_group)
    }

    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        let &(width, height) = larp_core::NATIVE_OUTPUT.get()?;
        if self.depth != 0 {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, width as f32, height as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let (start, end) = p.input_ranges[slot as usize];
            if start == end {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            // A product that overflows u64 is refused, not wrapped: a
            // wrapped size would hand the GPU a tiny buffer for a huge
            // draw.
            let (Some(vertex_len), Some(scratch_len)) = (
                rects_scratch_len(rects, 3, stride),
                rects_scratch_len(rects, 6, stride),
            ) else {
                once!(slot, "rectangles: scratch size overflows, not drawn");
                return false;
            };
            // The view's `SizeInBytes` is u32: a scratch that does not fit
            // in u32 would truncate there, so the view would not describe
            // the bytes the CPU filled. Refused before any allocation.
            if scratch_len > u64::from(u32::MAX) {
                once!(slot, "rectangles: scratch size exceeds u32, not drawn");
                return false;
            }
            if v.address == 0
                || stride == 0
                || !vertices_fit(first, count, stride, u64::from(v.size))
                || crate::shadow::find(from, vertex_len).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, vertex_len as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, vertex_len as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(scratch_len) else {
                return false;
            };
            let elements: Vec<(u32, u32)> = p.inputs[usize::from(start)..usize::from(end)]
                .iter()
                .map(|e| (e.offset, e.format))
                .collect();
            // SAFETY: the list owns the scratch allocation for all submissions.
            if !unsafe { defer_rect_read(list, from, vertex_len, to as usize, stride as usize, elements) } {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage or
        // expanded directly for zero-GS vertex replacements (which take no VB/IB).
        let rect_mode = self.rect_mode();
        let expand_rects = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles;
        let lost = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::None;
        if lost {
            once!("rectangles: indexed ones not drawn");
        }
        if crate::hudless::wanted() {
            self.before_shown_target(list, false);
        }
        let ran = !lost && self.prepare(list, !expand_rects);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            let hud = self.hud_viewport();
            if let Some(viewport) = hud {
                self.set_hud_scissors(list, viewport);
                viewports(list, &[viewport]);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                if expand_rects {
                    list.list.DrawInstanced(
                        crate::indirect::expand_rect_vertices(indices),
                        instances,
                        crate::indirect::expand_rect_vertices(first),
                        first_instance,
                    )
                } else {
                    list.list
                        .DrawIndexedInstanced(indices, instances, first, base, first_instance)
                }
            };
            if hud.is_some() {
                scissors(list, &self.scissors);
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
        }
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // (done: nothing of it exists)
        if kind != DISPATCH && self.masked_out() {
            return true;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed either by a zero-GS vertex replacement
        // (`RectMode::ExpandTriangles`, where `indirect::expand_rect_draw`
        // scales `3 -> 6` vertices per rectangle) or by the pipeline's
        // geometry stage (`RectMode::GeometryShader`).
        let rect_mode = p.rects;
        let expand_rects = self.topology == RECTANGLES
            && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles
            && matches!(kind, DRAW | INDEXED);
        let made_rects = rect_mode == crate::pipeline::host::RectMode::None
            && kind == DRAW
            && self.topology == RECTANGLES
            && p.inputs.is_empty();
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES
                    || made_rects
                    || rect_mode != crate::pipeline::host::RectMode::None)
                    && !p.compute
                    && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        enum IndirectShadow {
            #[cfg(not(feature = "diagnostics"))]
            Static(&'static std::sync::Arc<crate::shadow::Shadow>),
            Owned(std::sync::Arc<crate::shadow::Shadow>),
        }
        impl std::ops::Deref for IndirectShadow {
            type Target = std::sync::Arc<crate::shadow::Shadow>;
            #[inline(always)]
            fn deref(&self) -> &Self::Target {
                match self {
                    #[cfg(not(feature = "diagnostics"))]
                    Self::Static(s) => s,
                    Self::Owned(s) => s,
                }
            }
        }
        let find_indirect = |memo: &mut Memo, addr: u64, bytes: u64| -> Option<IndirectShadow> {
            #[cfg(not(feature = "diagnostics"))]
            if let Some(fed) = crate::heapfeed::copy_holding(addr, bytes) {
                static HB_IND_FED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !HB_IND_FED.load(Ordering::Relaxed) && !HB_IND_FED.swap(true, Ordering::Relaxed) {
                    tracing::info!("draw (v59): zero-clone fed-heap Shadow borrow in execute_indirect active");
                }
                return Some(IndirectShadow::Static(fed));
            }
            memo.find(addr, bytes, Asker::Indirect).cloned().map(IndirectShadow::Owned)
        };
        let Some(args) = find_indirect(&mut self.memo, arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match find_indirect(&mut self.memo, at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let offset = args.offset(arguments);
        // A dispatch by a program that takes the number of its first group,
        // which may have more groups than the host runs in one dimension:
        // in parts if its program's record can pass that
        // (`crate::indirect::bounded` says no), else as the title made it.
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            group_base(p)
        } else {
            None
        };
        let exempt = based
            .and(p.stages.first())
            .and_then(|stage| crate::indirect::bounded(stage.shader.hash.as_str()));
        let parts = based
            .filter(|_| exempt.is_none() && has_host_signature(DISPATCH, crate::indirect::PART_BYTES as u32));
        let (clamped, at, exec_kind, exec_stride) = {
            args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
            if let Some((s, at)) = &counter {
                s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
            }
            let mut ran_compute = false;
            let resolved = if expand_rects {
                let refresh_key = list.refresh_key();
                let indirect_epoch = list.indirect_epoch();
                let cached = self.rect_indirect_cache.as_ref().filter(|c| {
                    c.refresh_key == refresh_key
                        && c.indirect_epoch == indirect_epoch
                        && c.kind == kind
                        && c.stride == stride
                        && c.max == max
                        && c.arguments == arguments
                        && c.count == count
                });
                if let Some(c) = cached {
                    Some((Some(c.buffer.clone()), c.offset, DRAW, c.dst_stride))
                } else {
                    let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                    match crate::indirect::expand_rect_draw(
                        list,
                        (&args.buffer, offset),
                        count_arg,
                        kind,
                        stride,
                        max,
                    ) {
                        Some((buf, off, dst_stride)) => {
                            if max > 0 {
                                ran_compute = true;
                            }
                            self.rect_indirect_cache = Some(RectIndirectCache {
                                refresh_key,
                                indirect_epoch,
                                kind,
                                stride,
                                max,
                                arguments,
                                count,
                                buffer: buf.clone(),
                                offset: off,
                                dst_stride,
                            });
                            Some((Some(buf), off, DRAW, dst_stride))
                        }
                        None => None,
                    }
                }
            } else if parts.is_some() {
                ran_compute = true;
                crate::indirect::bound_split(list, (&args.buffer, offset))
                    .map(|(b, o)| (Some(b), o, kind, stride))
            } else if kind == MESH && max != 0 && crate::indirect::mesh_guard_enabled() {
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                ran_compute = true;
                match crate::indirect::bound_mesh(list, (&args.buffer, offset), stride, max, count_arg) {
                    Some((b, o)) => {
                        static LOGGED: std::sync::Once = std::sync::Once::new();
                        LOGGED.call_once(|| {
                            tracing::info!("indirect mesh guard active (LARP_GUARD_MESH_INDIRECT)");
                        });
                        Some((Some(b), o, kind, stride))
                    }
                    None => {
                        static SAID: std::sync::Once = std::sync::Once::new();
                        SAID.call_once(|| {
                            tracing::warn!(
                                stride,
                                max,
                                "indirect mesh guard: record set could not be clamped; running as submitted (said once)"
                            );
                        });
                        Some((None, offset, kind, stride))
                    }
                }
            } else {
                Some((None, offset, kind, stride))
            };
            let Some((clamped, at, exec_kind, exec_stride)) = resolved else {
                why("not bounded (no clamp, or arguments not 4-byte aligned)");
                return false;
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            // Diagnostics: whether a record executed as made by its count's
            // bound asks more than the host runs.
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                let bounded_ref = clamped.as_ref().unwrap_or(&args.buffer);
                crate::indirect::record_check(list, (bounded_ref, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            // (A clamp, rect expansion, or check bound its own compute pipeline and root.)
            if ran_compute || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            // Where the record is in what the execution reads: in the
            // scratch buffer, or in the host copy itself.
            (clamped, at, exec_kind, exec_stride)
        };
        let bounded = clamped.as_ref().unwrap_or(&args.buffer);
        if !matches!(exec_kind, DRAW | INDEXED | DISPATCH | MESH) || !has_host_signature(exec_kind, exec_stride) {
            why("no host signature");
            return false;
        }
        let ran = match exec_kind {
            DRAW | INDEXED => self.prepare_with(list, p, exec_kind == INDEXED),
            MESH => self.prepare_with(list, p, false),
            DISPATCH => self.bind(list, p, true),
            _ => false,
        };
        if !ran {
            why("prepare failed");
            return false;
        }
        // Any dispatch/mesh or storing draw could modify indirect buffers read later.
        if matches!(kind, DISPATCH | MESH) || p.stages.iter().any(|s| s.translated().stores) {
            list.bump_indirect_epoch();
            self.rect_indirect_cache = None;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if parts.is_some() || expand_rects {
                    Err("rewritten into the scratch buffer: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        if kind == DISPATCH {
            self.observe_rr_dispatch(p);
        }
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        if let Some((param, dword)) = parts {
            with_host_signature(DISPATCH, crate::indirect::PART_BYTES as u32, |signature| unsafe {
                for part in 0..crate::indirect::SPLIT {
                    list.list.SetComputeRoot32BitConstant(param, part * crate::indirect::PART, dword);
                    let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                    list.list.ExecuteIndirect(signature, 1, bounded, at, None, 0);
                }
                list.list.SetComputeRoot32BitConstant(param, 0, dword);
            });
            self.sent.forget(true, param);
        } else {
            with_host_signature(exec_kind, exec_stride, |signature| unsafe {
                list.list.ExecuteIndirect(
                    signature,
                    max,
                    bounded,
                    at,
                    counter.as_ref().map(|(s, _)| &s.buffer),
                    counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                )
            });
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            list.draw_counts.dispatched();
        } else {
            list.draw_counts.drew();
        }
        true
    }
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// Where a compute pipeline's program takes the number of its first thread
/// group (`larp_shader::emit::USER_GROUP_BASE`): the root parameter of
/// its user data and the dword in it.
fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let base = RootType::Other(larp_shader::emit::USER_GROUP_BASE);
    let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
    Some((param, word.index))
}

type HostSignatures = Vec<((u32, u32), ID3D12CommandSignature)>;

// Each thread keeps the host command signatures it asked for: the global lock
// is taken only on a thread's first ask of a `(kind, stride)` pair.
thread_local! {
    static HOST_SIGNATURES: std::cell::RefCell<HostSignatures> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Ensures the host command signature for `(kind, stride)` exists in this
/// thread's cache without cloning its COM interface.
fn has_host_signature(kind: u32, stride: u32) -> bool {
    if HOST_SIGNATURES.with_borrow(|m| m.iter().any(|(k, _)| *k == (kind, stride))) {
        return true;
    }
    let Some(signature) = host_signature_made(kind, stride) else {
        return false;
    };
    HOST_SIGNATURES.with_borrow_mut(|m| m.push(((kind, stride), signature)));
    true
}

/// Runs `f` with a borrowed reference to the cached host command signature
/// for `(kind, stride)` in a single TLS lookup (zero COM `AddRef`/`Release`
/// per indirect call).
fn with_host_signature<R>(kind: u32, stride: u32, f: impl FnOnce(&ID3D12CommandSignature) -> R) -> Option<R> {
    let mut f = Some(f);
    let hit = HOST_SIGNATURES.with_borrow_mut(|m| {
        if let Some((k, s)) = m.first()
            && *k == (kind, stride)
        {
            return Some(f.take().unwrap()(s));
        }
        if let Some(pos) = m.iter().position(|(k, _)| *k == (kind, stride)) {
            m.swap(0, pos);
            return Some(f.take().unwrap()(&m[0].1));
        }
        None
    });
    if let Some(res) = hit {
        return Some(res);
    }
    let signature = host_signature_made(kind, stride)?;
    let res = f.take().unwrap()(&signature);
    HOST_SIGNATURES.with_borrow_mut(|m| {
        m.push(((kind, stride), signature));
        let last = m.len() - 1;
        if last > 0 {
            m.swap(0, last);
        }
    });
    Some(res)
}

/// [`host_signature`], from the signatures every thread shares.
fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// For the table at `table`, the entries among the shader's half places
/// there (`halves`, their dwords, `HostShader::half_views`) whose view has
/// an unsigned twin (`crate::halves::twin`): (entry, view, twin). Each half
/// place's view is counted by its format (`crate::halves::looked`).
fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        // (An entry past the heap's end has no record: the list names the null slot.)
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
    twins
}

/// Packs host view-heap slot `index` with its raw-view alignment shift
/// (`0, 4, 8, or 12`) in bits 28..29 of a `SLOT_TABLES` word so translated
/// shaders read table-buffer shifts inline without loading `t<SLOT_SHIFTS>`.
#[inline(always)]
fn pack_slot(host: &crate::descriptor::host::HostHeap, index: u32) -> u32 {
    larp_shader::emit::pack_table_slot(index, host.shift_of(index))
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
#[inline(always)]
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

/// Fast path of [`bytes_word_record`] using hoisted `BindListsCtx` heap-view
/// bounds and fed-heap hold state: avoids per-entry `heap_view` atomics,
/// `heapfeed::copy_holding`, `Shadow::refresh`, `Shadow::owned_use`, and
/// `HostList::hold_copy` once the list already holds the fed heap.
#[inline]
fn bytes_word_record_fast(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    r: crate::descriptor::Record,
    hv_bounds: &mut Option<(u64, u64)>,
    fed_held: &mut bool,
) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(&r)?;
    #[cfg(not(feature = "diagnostics"))]
    if *fed_held
        && let Some(units) = crate::descriptor::host::HostHeap::heap_view_in(*hv_bounds, at, len)
    {
        return Some(larp_shader::emit::BYTES_IN_HEAP | units);
    }
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    *fed_held = true;
    if hv_bounds.is_none() {
        *hv_bounds = host.heap_view_bounds();
    }
    Some(larp_shader::emit::BYTES_IN_HEAP | units)
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
#[inline]
fn bytes_word_record(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    r: crate::descriptor::Record,
) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(&r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(larp_shader::emit::BYTES_IN_HEAP | units)
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn bytes_word(list: &HostList, host: &crate::descriptor::host::HostHeap, handle: u64) -> Option<u32> {
    bytes_word_record(list, host, crate::descriptor::staged_record(handle)?)
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]), how long
/// the work done stands ([`Lasts`]), and whether it is a staged view slot
/// ([`STAGED`] / [`STAGED_TEX`]).
#[inline(always)]
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT | STAGED | STAGED_TEX)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
        | if found.staged { STAGED } else { 0 }
        | if found.staged_tex { STAGED_TEX } else { 0 }
}

impl Built {
    /// Clears `owing`, `owed`, and `lasts_mask` ahead of an inline entry walk.
    #[inline]
    fn reset_owing(&mut self) {
        let words = self.words.len().div_ceil(64);
        self.owing.resize(words, 0);
        self.owing.fill(0);
        self.owed = 0;
        self.lasts_mask = 0;
    }

    /// Marks `e`'s slot in `owing` and increments `owed` if `e` carries [`OWED`],
    /// and records `e`'s [`Lasts`] kind in `lasts_mask`.
    #[inline]
    fn note_owed(&mut self, e: u32) {
        self.lasts_mask |= 1u8 << ((e >> LASTS_SHIFT) & 3);
        if e & OWED != 0 {
            let k = (e & crate::tablefill::INDEX) as usize;
            self.owing[k / 64] |= 1 << (k % 64);
            self.owed += 1;
        }
    }

    /// True if `now` requires retaking or re-owing any entry of this standing list.
    #[cfg_attr(feature = "diagnostics", allow(dead_code))]
    #[inline(always)]
    fn counts_stale(&self, now: Counts) -> bool {
        if self.counts == now {
            return false;
        }
        if self.counts.moved != now.moved {
            return true;
        }
        let emptied = (self.counts.buffers, self.counts.textures) != (now.buffers, now.textures);
        let opened = self.counts.objects != now.objects;
        (emptied && (self.lasts_mask & (1u8 << (Lasts::Counts as u8)) != 0))
            || (opened && (self.lasts_mask & (1u8 << (Lasts::Opening as u8)) != 0))
    }

    /// Whether the entry at slot `k` of the table is owed.
    #[inline(always)]
    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
    stage_stores: bool,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // Shaders' writes through it stay in the buffer, with nothing to
        // declare: the fed heap. Through any other copy they are declared at
        // every use.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if stage_stores {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    // Declared inside the texture arms so buffer views avoid initializing and
    // running `drop_glue<Option<TextureSide>>`.
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let asked;
            let side = match kept {
                Some(kept) => &kept.side,
                None => {
                    asked = crate::descriptor::host::TextureSide::of(view, placed.is_some());
                    &asked
                }
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast
                    && (CAST_USE_DIRTY.get() || cfg!(feature = "diagnostics"))
                    && {
                        #[cfg(feature = "diagnostics")]
                        CAST_USE_DIRTY.set(true);
                        CAST_USE.with_borrow_mut(|c| c.read(*resource))
                    };
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let asked;
            let side = match kept {
                Some(kept) => &kept.side,
                None => {
                    asked = crate::descriptor::host::TextureSide::of(view, placed.is_some());
                    &asked
                }
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => list.holds_twin(twin),
                    None => {
                        CAST_USE_DIRTY.set(true);
                        CAST_USE.with_borrow_mut(|c| c.wrote(*resource));
                    }
                }
            }
        }
        view_kind if is_staged_placed_texture_srv(view_kind.0, view_kind.1, kept.is_some()) => {
            // `placed_texture(view)` already resolved cast/alias/created
            // textures into `View::Shader` above; any remaining staged placed
            // texture SRV (`kept.is_some()`, tracked in `RANGED_PLACED`) is a
            // read-only `texevents`/`mips` texture whose `readable()` work is a
            // no-op until a staged change marks `kept.met` and bumps `MOVED`.
            // Returning `Steady::Texture` clears `OWED` so standing tables and
            // `Seen::ready` skip 75k+/frame redundant `read_entry`/`readable`
            // re-walks.
            static HB_PLACED_STEADY: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !HB_PLACED_STEADY.load(Ordering::Relaxed)
                && !HB_PLACED_STEADY.swap(true, Ordering::Relaxed)
            {
                tracing::info!("draw (v59): placed-texture Steady::Texture fast path active");
            }
            steady = Some(Steady::Texture);
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

/// Whether `view` (after `placed_texture` resolution) is a staged placed
/// non-buffer texture SRV whose `readable()` work is a no-op until a staged
/// change at its address invalidates `RANGED_PLACED` and increments `MOVED`.
#[inline(always)]
fn is_staged_placed_texture_srv(view: &View, kind: ResourceType, has_kept: bool) -> bool {
    const BUFFER: u32 = 1;
    has_kept
        && kind == ResourceType::Srv
        && matches!(view, View::Placed(false, resource, _) if resource[0] != BUFFER)
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // Read through the kernel, not in place.
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list (ignored on compute lists).
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    if list.is_compute() {
        return;
    }
    // SAFETY: an open DIRECT list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    if list.is_compute() {
        return;
    }
    // SAFETY: an open DIRECT list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    if list.is_compute() {
        return;
    }
    // SAFETY: an open DIRECT list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    if list.is_compute() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open DIRECT list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    if list.is_compute() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        // SAFETY: an open DIRECT list7 (inherits ID3D12GraphicsCommandList1) on a device that supports depth bounds.
        unsafe { list.list7.OMSetDepthBounds(min, max) };
    }
}

fn emit_topology(list: &HostList, topology: u32) {
    if list.is_compute() {
        return;
    }
    let host = match topology {
        RECTANGLES => 4,
        TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
            once!(topology, "topology: a console topology is drawn as a triangle list");
            4
        }
        t => t,
    };
    // SAFETY: an open DIRECT list.
    unsafe {
        list.list
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
    };
}

fn f32_array_eq<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

fn rects_eq(a: &[RECT], b: &[RECT]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom)
}

#[cfg(test)]
mod fixed_state_tests {
    use super::*;

    #[test]
    fn f32_array_eq_is_bitwise_exact() {
        assert!(f32_array_eq(&[0.0, 1.0, -0.0, 2.5], &[0.0, 1.0, -0.0, 2.5]));
        assert!(!f32_array_eq(&[0.0, 1.0], &[-0.0, 1.0]));
        assert!(f32_array_eq(&[f32::NAN], &[f32::NAN]));
    }

    #[test]
    fn viewports_eq_checks_length_and_all_fields() {
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        assert!(viewports_eq(&[vp], &[vp]));
        assert!(!viewports_eq(&[vp], &[vp, vp]));
        let mut neg_zero = vp;
        neg_zero.TopLeftX = -0.0;
        assert!(!viewports_eq(&[vp], &[neg_zero]));
        let mut diff_depth = vp;
        diff_depth.MaxDepth = 0.5;
        assert!(!viewports_eq(&[vp], &[diff_depth]));
    }

    #[test]
    fn empty_viewport_and_scissor_updates_are_never_suppressed() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

        // Empty cache + empty update must always emit (not suppressed).
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));

        // Non-empty update emits once, then deduplicates.
        assert!(state.cache_viewports(&[vp]));
        assert!(!state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(!state.cache_scissors(&[rect]));

        // Bitwise difference (-0.0 vs +0.0) must emit.
        let mut neg_vp = vp;
        neg_vp.TopLeftX = -0.0;
        assert!(state.cache_viewports(&[neg_vp]));
        assert!(!state.cache_viewports(&[neg_vp]));

        // Explicit empty update after non-empty must emit, clear cache, and let next non-empty emit.
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[vp]));

        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[rect]));
    }

    #[test]
    fn pipeline_switch_and_clear_preserve_and_reset_cached_fixed_state() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let blend = [1.0, 0.5, 0.25, 1.0];

        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));

        // Pipeline switch keeps fixed-function cache intact for subsequent deduplication.
        state.set_pipeline(0xDEAD_BEEF as crate::object::This);
        assert!(!state.cache_topology(4));
        assert!(!state.cache_viewports(&[vp]));
        assert!(!state.cache_scissors(&[rect]));
        assert!(!state.cache_blend_factor(Some(&blend)));
        assert!(!state.cache_stencil_ref(0x7F));
        assert!(!state.cache_depth_bounds(0.1, 0.9));

        // State::clear() (on list reset) invalidates every fixed-function cache entry.
        state.clear();
        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_fixed_state_cache_and_qi() {
        use std::hint::black_box;
        use std::time::Instant;

        const CALLS: usize = 12_000;
        let mut state = State::default();
        let vp_a = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let vp_b = D3D12_VIEWPORT { Width: 1280.0, Height: 720.0, ..vp_a };
        let rect_a = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let rect_b = RECT { left: 0, top: 0, right: 1280, bottom: 720 };

        let t0 = Instant::now();
        let mut emitted = 0usize;
        for i in 0..CALLS {
            // ~22% unique changes (every ~9th call), ~78% duplicates matching observed frame traffic.
            let changed = i % 9 == 0;
            let vp = if changed && (i / 9) % 2 == 1 { vp_b } else { vp_a };
            let rect = if changed && (i / 9) % 2 == 1 { rect_b } else { rect_a };
            emitted += usize::from(state.cache_topology(if changed && (i / 9) % 2 == 1 { 3 } else { 4 }));
            emitted += usize::from(state.cache_viewports(black_box(&[vp])));
            emitted += usize::from(state.cache_scissors(black_box(&[rect])));
            emitted += usize::from(state.cache_stencil_ref(if changed && (i / 9) % 2 == 1 { 1 } else { 0 }));
            emitted += usize::from(state.cache_depth_bounds(0.0, if changed && (i / 9) % 2 == 1 { 0.5 } else { 1.0 }));
        }
        let us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        println!(
            "fixed_state_cache ({} setter checks across 5 states = {} total): {us:.1} us ({:.2} ns/check), emitted={emitted}",
            CALLS,
            CALLS * 5,
            (us * 1000.0) / (CALLS * 5) as f64
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A view the copy backs whole keeps its size; one the copy ends inside
    /// is cut to the copy's end; one at the end reads nothing. The sizes
    /// are the title's, the room is the copy's: `left` above `u32::MAX`
    /// must not wrap to a small one.
    #[test]
    fn a_vertex_or_index_view_is_cut_to_its_host_copy() {
        // (size the title set, bytes the copy has from the address, the view's size)
        for (size, left, expected) in [
            (64, 4096, 64),
            (64, 65, 64),
            (64, 64, 64),
            (64, 63, 63),
            (64, 1, 1),
            (64, 0, 0),
            (0, 4096, 0),
            (u32::MAX, u64::from(u32::MAX), u32::MAX),
            (u32::MAX, u64::from(u32::MAX) - 1, u32::MAX - 1),
            (u32::MAX, u64::from(u32::MAX) + 1, u32::MAX),
            (64, 1 << 40, 64),
            (64, u64::MAX, 64),
        ] {
            assert_eq!(
                backed_view_size(size, left),
                expected,
                "size {size}, left {left}"
            );
        }
    }

    /// An index view the copy backs is bound cut to it; one at the copy's
    /// end drops the draw; one the title set to no bytes is kept as it is.
    #[test]
    fn an_index_view_with_no_bytes_behind_it_drops_the_draw() {
        assert_eq!(index_view_size(64, 4096), Some(64));
        assert_eq!(index_view_size(64, 10), Some(10));
        assert_eq!(index_view_size(64, 0), None);
        // No bytes of the copy at the address, whatever size the title set: an address past
        // the copy's end makes `Shadow::owned_use` compute `start + len - address` below zero.
        assert_eq!(index_view_size(0, 0), None);
        assert_eq!(index_view_size(u32::MAX, 0), None);
        assert_eq!(index_view_size(0, 4096), Some(0));
        assert_eq!(index_view_size(0, 1), Some(0));
    }

    /// What `root_at` and `bind_heap_table_zeros` send the host list: an unresolved view of
    /// either kind the buffer of zeros (the heap tables bind their own,
    /// `heap_table_zeros`), a resolved one its address.
    #[test]
    #[ignore = "requires D3D12; a real list, no title"]
    fn unresolved_root_views_and_heap_tables_bind_their_buffers_of_zeros() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no D3D12 device");
            return;
        };
        let list = host.new_list().expect("a host list");
        // Root parameters 0 to 4: a constant buffer view or a shader resource view each.
        let kinds = [
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
        ];
        let mut register = 0;
        let params = kinds.map(|kind| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    // One register each: declarations of a kind may not overlap.
                    ShaderRegister: {
                        register += 1;
                        register
                    },
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            ..Default::default()
        };
        // SAFETY: the description points at the live parameters; the blob's bytes are used
        // before it is dropped; the list is open and keeps the signature it is set.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, bytes).unwrap();
            list.list.SetGraphicsRootSignature(&root);
            list.keep(&root);
        }
        let zeros = crate::shadow::zeros().expect("a buffer of zeros");
        let tables = crate::shadow::heap_table_zeros().expect("a buffer of table zeros");
        assert_ne!(zeros, tables);
        let mut state = Box::<State>::default();
        let bound = |state: &State, param: usize| {
            let had = &state.sent.had[0][param];
            (had.kind, had.value)
        };
        assert!(root_at(&mut state.sent, &list, Arg::Cbv, None, 1, false));
        assert_eq!(bound(&state, 1), (Arg::Cbv as u8, zeros));
        assert!(root_at(&mut state.sent, &list, Arg::Srv, None, 2, false));
        assert_eq!(bound(&state, 2), (Arg::Srv as u8, zeros));
        // A resolved view: an address in a live buffer, on 256 bytes (inside the buffer of zeros).
        let resolved = zeros + 256;
        assert!(root_at(
            &mut state.sent,
            &list,
            Arg::Cbv,
            Some(resolved),
            3,
            false
        ));
        assert_eq!(bound(&state, 3), (Arg::Cbv as u8, resolved));
        assert!(state.bind_heap_table_zeros(&list, 4, false));
        assert_eq!(bound(&state, 4), (Arg::Srv as u8, tables));
    }

    /// A root view the title's address does not resolve reads the buffer of
    /// zeros; one it resolves keeps its address and never makes the buffer
    /// of zeros.
    #[test]
    fn an_unresolved_root_view_reads_zeros_and_a_resolved_one_does_not() {
        const ZEROS: u64 = 0xDEAD_0000;
        const RESOLVED: u64 = 0x1_2345_6700;
        assert_eq!(root_source(None, || Some(ZEROS)), Some(ZEROS));
        assert_eq!(root_source(Some(RESOLVED), || Some(ZEROS)), Some(RESOLVED));
        // No buffer of zeros to be had: nothing to bind.
        assert_eq!(root_source(None, || None), None);
        // A resolved view does not ask for the buffer of zeros.
        assert_eq!(
            root_source(Some(RESOLVED), || unreachable!(
                "a resolved view needs no zeros"
            )),
            Some(RESOLVED)
        );
    }

    /// cargo test --locked -p larp-gpu --lib deferred_rect_release_cost -- --ignored --nocapture
    /// The other range stays disjoint so every submission copies a live source.
    /// Include the release lookup and any lock wait, excluding sample collection.
    #[test]
    #[ignore = "CPU benchmark with a concurrent piece release"]
    fn deferred_rect_release_cost() {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        for (len, runs) in [(48, 30_000), (4096 * 48, 200)] {
            let src = vec![0x37; len];
            let mut dst = vec![0u8; len * 2];
            let range = PieceRange::new();
            range.place(&src);
            let (list, _log) = mock_host_list();
            // SAFETY: both buffers outlive the list and the destination has six vertices per rect.
            assert!(unsafe { defer_rect_read(&list, ADDRESS, len as u64, dst.as_mut_ptr() as usize, 16, vec![]) });
            for _ in 0..100 {
                submit_deferred(&list);
            }
            let start = Barrier::new(2);
            let done = AtomicBool::new(false);
            let (per_read, mut waits) = std::thread::scope(|scope| {
                let waiter = scope.spawn(|| {
                    let mut waits = Vec::new();
                    start.wait();
                    while !done.load(Ordering::Relaxed) {
                        let at = Instant::now();
                        crate::pieces::released(0, 1);
                        waits.push(at.elapsed().as_nanos() as u64);
                    }
                    waits
                });
                start.wait();
                let at = Instant::now();
                for _ in 0..runs {
                    submit_deferred(&list);
                }
                let ns = at.elapsed().as_nanos() / runs;
                done.store(true, Ordering::Relaxed);
                (ns, waiter.join().unwrap())
            });
            assert!(dst.iter().all(|&b| b == 0x37));
            assert!(!waits.is_empty());
            waits.sort_unstable();
            let n = waits.len();
            eprintln!("bytes={len} read_ns={per_read} releases={n} p99_ns={} p999_ns={} max_ns={}",
                waits[n * 99 / 100], waits[n * 999 / 1000], waits[n - 1]);
        }
    }

    #[test]
    fn deferred_rect_read_checks_the_recorded_owner_on_each_submission() {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let mut src = [0x11u8; 64];
        let mut dst = [0xAAu8; 96];
        let range = PieceRange::new();
        range.place(&src);
        let (list, _log) = mock_host_list();
        // SAFETY: the destination outlives the list and holds six 16-byte vertices.
        assert!(unsafe { defer_rect_read(&list, ADDRESS + 16, 48, dst.as_mut_ptr() as usize, 16, vec![]) });
        src[16..].fill(0x33);
        submit_deferred(&list);
        assert_eq!(dst, [0x33; 96], "live vertices are read at submission");

        crate::pieces::released(src.as_ptr() as usize, src.len());
        submit_deferred(&list);
        assert_eq!(dst, [0; 96], "released but readable bytes must be ignored");

        src.fill(0x55);
        range.place(&src);
        dst.fill(0xAA);
        submit_deferred(&list);
        assert_eq!(dst, [0; 96], "both addresses now belong to another piece");
        #[cfg(feature = "diagnostics")]
        assert_eq!(range.gone(), 2);
    }

    /// Valid draws keep the exact products the unchecked code computed:
    /// `rects * 3 * stride` (vertices) and `rects * 6 * stride` (scratch).
    #[test]
    fn rects_scratch_len_keeps_valid_products() {
        for &(rects, stride) in &[
            (0u64, 16u64),
            (1, 16),
            (1, u64::MAX / 6),
            (1_431_655_765, 16),
            (u64::from(u32::MAX) / 3, 2),
            (1_000_000, 1024),
        ] {
            let vertex = rects.checked_mul(3).unwrap().checked_mul(stride).unwrap();
            let scratch = rects.checked_mul(6).unwrap().checked_mul(stride).unwrap();
            assert_eq!(rects_scratch_len(rects, 3, stride), Some(vertex));
            assert_eq!(rects_scratch_len(rects, 6, stride), Some(scratch));
        }
    }

    /// The evidence's inputs: `rects = u32::MAX / 3`, `stride = u32::MAX`.
    /// Pre-fix, `rects * 6 * stride` wrapped to a wrong small u64; the
    /// helper must refuse instead.
    #[test]
    fn rects_scratch_len_refuses_overflow() {
        let rects = u64::from(u32::MAX) / 3;
        let stride = u64::from(u32::MAX);
        assert_eq!(
            rects.checked_mul(6).and_then(|v| v.checked_mul(stride)),
            None,
            "the pre-fix unchecked product must overflow"
        );
        // The pre-fix unchecked `rects * 6 * stride` wraps to this wrong
        // small value: a tiny scratch buffer for a huge draw.
        assert_eq!(rects.wrapping_mul(6).wrapping_mul(stride), 18446744056529682434);
        assert_eq!(rects_scratch_len(rects, 6, stride), None);
        // The vertex product `rects * 3 * stride` does not overflow here
        // (it wraps only past u64::MAX at the scratch factor 6); the
        // helper keeps it exact.
        assert_eq!(
            rects_scratch_len(rects, 3, stride),
            Some(rects.wrapping_mul(3).wrapping_mul(stride))
        );
    }

    /// A scratch product that fits u64 but not u32 (the reviewer's case:
    /// `rects = 699_050`, `stride = 2_048`) must be refused by the u32 cap
    /// before `list.scratch`: `SizeInBytes` is u32, so an unchecked
    /// `scratch_len as u32` would truncate the view.
    #[test]
    fn rects_scratch_len_refuses_u32_narrowing() {
        let rects = 699_050u64;
        let stride = 2_048u64;
        let vertex = rects_scratch_len(rects, 3, stride).unwrap();
        let scratch = rects_scratch_len(rects, 6, stride).unwrap();
        // The vertex span fits u32 (the source limit), so only the scratch
        // cap catches this shape.
        assert!(vertex <= u64::from(u32::MAX));
        assert_eq!(vertex, 4_294_963_200);
        // The scratch product fits u64 but not u32: the pre-cap code would
        // truncate `scratch as u32` in `SizeInBytes`.
        assert!(scratch > u64::from(u32::MAX));
        assert_eq!(scratch, 8_589_926_400);
        assert_ne!(u64::from(scratch as u32), scratch, "the truncation is lossy");
        // The guard's condition refuses this draw.
        assert!(scratch > u64::from(u32::MAX));
    }

    /// The range guard's `first + count` is added in u32: a near-max `first`
    /// plus a small `count` wraps to a small range, so the guard passes and
    /// the GPU is handed a tiny vertex span for a draw whose vertices are at
    /// the end of the buffer. The helper must add in u64 and refuse.
    #[test]
    fn rectangles_vertices_fit_refuses_wrapping_range() {
        // Pre-fix, `first + count` wraps to 0x10, `0x10 * 4 = 64 <= 4096`,
        // so the u32 sum passed the guard.
        let (first, count, stride, size) = (0xFFFF_FFF0u32, 0x20u32, 4u64, 4096u64);
        assert_eq!(
            u64::from(first.wrapping_add(count)) * stride,
            64,
            "the pre-fix wrapped product must fit the buffer"
        );
        assert!(
            !vertices_fit(first, count, stride, size),
            "a range that wraps in u32 must be refused, not drawn"
        );
        // A well-formed draw keeps passing: no behavior change in range.
        assert!(vertices_fit(100, 300, 16, 6400));
    }

    #[test]
    fn forgetting_a_heap_drops_only_that_heaps_picks() {
        let (gone, kept) = (usize::MAX - 1, usize::MAX - 2);
        {
            let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default);
            picks.insert(gone, Picks::default());
            picks.insert(kept, Picks::default());
        }

        forget_heap_at(gone);

        let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.as_ref().expect("the cache is made");
        assert!(!picks.contains_key(&gone), "the destroyed heap's picks must go");
        assert!(picks.contains_key(&kept), "another heap's picks must stay");
        drop(guard);
        forget_heap_at(kept);
    }

    #[test]
    fn table_slab_bumps_4byte_aligned_and_invalidates_on_list_or_heap_change() {
        use std::ptr::NonNull;
        use super::TableSlab;

        let mut backing = [0u32; 16];
        let mut slab = TableSlab {
            list_id: 7,
            heap_key: 0x1000,
            chunk: 0x2000,
            base_offset: 256,
            base_ptr: NonNull::new(backing.as_mut_ptr().cast()),
            used: 0,
            cap: 64,
            view: 99,
        };

        // Zero-byte requests must not bump or return a dangling end pointer.
        assert!(slab.alloc(7, 0x1000, 0).is_none());
        assert_eq!(slab.used, 0);

        let (c1, off1, p1) = slab.alloc(7, 0x1000, 12).expect("first alloc fits");
        assert_eq!((c1, off1), (0x2000, 256));
        assert_eq!(p1 as usize, backing.as_ptr() as usize);

        let (c2, off2, p2) = slab.alloc(7, 0x1000, 20).expect("second alloc bumps 4B-aligned");
        assert_eq!((c2, off2), (0x2000, 268));
        assert_eq!(p2 as usize, backing.as_ptr() as usize + 12);

        // Wrong list_id, wrong heap_key, or chunk == 0 must miss without advancing `used`.
        assert!(slab.alloc(8, 0x1000, 4).is_none());
        assert!(slab.alloc(7, 0x1001, 4).is_none());
        assert_eq!(slab.used, 32);

        // Overflow or exceeding remaining capacity (32 bytes left) must miss.
        assert!(slab.alloc(7, 0x1000, usize::MAX).is_none());
        assert!(slab.alloc(7, 0x1000, 36).is_none());
        let (_, off3, _) = slab.alloc(7, 0x1000, 32).expect("exact fit");
        assert_eq!(off3, 288);
        assert!(slab.alloc(7, 0x1000, 4).is_none());
        assert!(slab.alloc(7, 0x1000, 0).is_none());

        slab.clear();
        assert!(slab.alloc(7, 0x1000, 4).is_none());
        assert!(slab.base_ptr.is_none());
    }

    #[test]
    fn with_host_signature_returns_none_without_host_device() {
        if crate::host::host().is_some() {
            assert!(has_host_signature(0, 16));
            assert_eq!(with_host_signature(0, 16, |_| 42u32), Some(42));
        } else {
            assert!(!has_host_signature(0, 16));
            assert!(with_host_signature(0, 16, |_| ()).is_none());
        }
    }

    #[test]
    fn user_data_values_boundary_0_64_and_65_matches_heap_backed_behavior() {
        let mut scratch = Vec::new();
        let mut sent_new = Sent::default();
        let mut sent_ref = Sent::default();

        for (step, &dwords) in [0usize, 1, 64, 65, 64, 0, 65].iter().enumerate() {
            let mut buf = UserDataValues::take(dwords, &mut scratch);
            assert_eq!(matches!(buf, UserDataValues::Stack { .. }), dwords <= USER_DATA_STACK_DWORDS);
            assert_eq!(buf.as_slice().len(), dwords);
            assert!(buf.as_slice().iter().all(|&w| w == 0));

            let mut reference = vec![0u32; dwords];
            for i in (0..dwords).step_by(3) {
                let word = (step as u32) << 16 | i as u32 | 1;
                buf.as_mut_slice()[i] = word;
                reference[i] = word;
            }

            assert_eq!(buf.as_slice(), reference.as_slice());
            let r_new = sent_new.update_constants(false, 0, buf.as_slice());
            let r_ref = sent_ref.update_constants(false, 0, &reference);
            assert_eq!(r_new, r_ref);

            buf.put_back(&mut scratch);
            if dwords > USER_DATA_STACK_DWORDS {
                assert!(scratch.capacity() >= dwords);
            }
        }
    }
}

fn map_hud_scissors_into(
    output: &mut Vec<RECT>,
    source: &[RECT],
    viewport: D3D12_VIEWPORT,
) {
    output.clear();
    output.extend(source.iter().map(|r| RECT {
        left: (viewport.TopLeftX + r.left as f32 * viewport.Width / 3840.0).floor() as i32,
        right: (viewport.TopLeftX + r.right as f32 * viewport.Width / 3840.0).ceil() as i32,
        top: (viewport.TopLeftY + r.top as f32 * viewport.Height / 2160.0).floor() as i32,
        bottom: (viewport.TopLeftY + r.bottom as f32 * viewport.Height / 2160.0).ceil() as i32,
    }));
}

#[cfg(test)]
mod hud_scissors_reuse_tests {
    use super::{map_hud_scissors_into, RECT};
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    #[test]
    fn reuses_capacity_and_clears_previous_scissors() {
        let source = [RECT { left: 10, top: 20, right: 30, bottom: 40 }];
        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let mut output = Vec::new();

        map_hud_scissors_into(&mut output, &source, viewport);
        let capacity = output.capacity();
        assert_eq!(output.len(), 1);
        assert_eq!(
            (output[0].left, output[0].top, output[0].right, output[0].bottom),
            (5, 10, 15, 20)
        );

        map_hud_scissors_into(&mut output, &source, viewport);
        assert_eq!(output.capacity(), capacity);
        map_hud_scissors_into(&mut output, &[], viewport);
        assert!(output.is_empty());
        assert_eq!(output.capacity(), capacity);
    }
}

#[cfg(test)]
mod watch_bucket_tests {
    use super::*;

    #[test]
    fn picks_slots_meeting_matches_linear_reference() {
        let mut picks = Picks::<crate::shadow::Shadow>::default();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || -> u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        // Insert 600 slots across small, cross-bucket, and >4 MiB large watched ranges.
        for slot in 0..600u32 {
            let base = (next() % 64) << 19; // spans 0..32 MiB
            let len = match slot % 10 {
                0 => (5 + (next() % 8)) << 20, // large > 4 MiB
                1 => (1 + (next() % 4)) << 20, // multi-bucket <= 4 MiB
                _ => 64 + (next() % (1 << 19)), // small
            };
            picks.put(slot, Picked { copy: None, watch: (base, base + len), entry: None });
        }
        // Remove 150 slots to test unindexing.
        for slot in (0..600u32).step_by(4) {
            picks.take(slot);
        }
        // 200 randomized multi-range change queries compared against linear reference.
        for _ in 0..200 {
            let n_changes = 1 + (next() % 8) as usize;
            let mut raw = Vec::with_capacity(n_changes);
            for _ in 0..n_changes {
                let s = (next() % 64) << 19;
                let l = 1 + (next() % (6 << 20));
                raw.push((s, s + l));
            }
            let changes = joined(raw);
            let mut got = Vec::new();
            picks.slots_meeting(&changes, &mut got);
            got.sort_unstable();
            let mut expected = Vec::new();
            for (watch, at) in &picks.by_watch {
                if meets(&changes, *watch) {
                    expected.extend(at.iter().copied());
                }
            }
            expected.sort_unstable();
            // Assert exact multiplicity (no dedup) so every matching watch is
            // proven to be emitted once, matching the linear scan and `why[2]`.
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn slots_meeting_dedups_multi_bucket_watch_across_multiple_changes() {
        let mut picks = Picks::<crate::shadow::Shadow>::default();
        // A 4 MiB watched range starting halfway into bucket 0 spans 5 buckets
        // (buckets 0..=4) while staying <= WATCH_LARGE.
        let watch = (512 << 10, (512 << 10) + WATCH_LARGE);
        for slot in 0..64u32 {
            picks.put(slot, Picked { copy: None, watch, entry: None });
        }
        // Five disjoint change intervals, one inside each spanned bucket.
        let changes = joined(vec![
            (600 << 10, 700 << 10),
            ((1 << 20) + 100, (1 << 20) + 200),
            ((2 << 20) + 100, (2 << 20) + 200),
            ((3 << 20) + 100, (3 << 20) + 200),
            ((4 << 20) + 100, (4 << 20) + 200),
        ]);
        let mut got = Vec::new();
        picks.slots_meeting(&changes, &mut got);
        assert_eq!(got.len(), 64, "multi-bucket watch must be emitted once, not once per hit bucket/change");
        let cap_after_first = picks.seen_watches.capacity();
        assert!(cap_after_first > 0);
        // Subsequent pass reuses `seen_watches` without growing/allocating anew.
        got.clear();
        picks.slots_meeting(&changes, &mut got);
        assert_eq!(got.len(), 64);
        assert_eq!(picks.seen_watches.capacity(), cap_after_first);
    }
}

#[cfg(test)]
mod slot_table_tests {
    use super::SlotTable;

    /// The empty at a list's end leaves a slot not set or built since the
    /// last one, and empties one that was.
    #[test]
    fn an_empty_skips_a_slot_not_used_since_the_last() {
        let mut s = SlotTable { used: true, ..Default::default() };
        s.built.made = true;
        s.built.words.push(3);
        s.reuse();
        assert!(!s.built.made && s.built.words.is_empty());
        // Untouched since: left as the empty left it.
        s.built.words.push(7);
        s.reuse();
        assert_eq!(s.built.words, [7], "an unused slot's list is not touched");
        // Used again: emptied at the next.
        s.used = true;
        s.reuse();
        assert!(s.built.words.is_empty());
    }
}

#[cfg(test)]
mod picks_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{HeapPass, Mutex, Picked, Picks};

    fn snap_sorted(picks: &mut Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<(u32, u64, u64)> =
            picks.published_spans().iter().map(|(s, from, to)| (**s, *from, *to)).collect();
        out.sort_unstable();
        out
    }

    fn expected_from_slots(picks: &Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut by_id: std::collections::BTreeMap<u32, (u64, u64)> = Default::default();
        for picked in picks.slots.values() {
            if let Some((shadow, from, to)) = &picked.copy {
                by_id
                    .entry(**shadow)
                    .and_modify(|(min_f, max_t)| {
                        *min_f = (*min_f).min(*from);
                        *max_t = (*max_t).max(*to);
                    })
                    .or_insert((*from, *to));
            }
        }
        by_id.into_iter().map(|(id, (f, t))| (id, f, t)).collect()
    }

    #[test]
    fn picks_cached_spans_skip_rebuild_on_unchanged_and_interior_updates() {
        let mut picks = Picks::<u32>::default();
        let a = Arc::new(1u32);
        let b = Arc::new(2u32);

        picks.update(0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(1, Some(Picked { copy: Some((a.clone(), 200, 400)), watch: (200, 400), entry: Some(11) }));
        picks.update(2, Some(Picked { copy: Some((b.clone(), 0, 64)), watch: (0, 64), entry: None }));

        let first = picks.published_spans();
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        // Identical update is a complete no-op and keeps the exact same Arc.
        picks.update(0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(99, None);
        let second = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &second));

        // Interior range change inside [100, 500) does not invalidate the cached snapshot.
        picks.update(1, Some(Picked { copy: Some((a.clone(), 250, 350)), watch: (250, 350), entry: Some(11) }));
        let third = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &third));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));

        // Expanding the outer bound invalidates and updates the snapshot.
        picks.update(1, Some(Picked { copy: Some((a.clone(), 50, 600)), watch: (50, 600), entry: Some(11) }));
        let fourth = picks.published_spans();
        assert!(!Arc::ptr_eq(&first, &fourth));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 50, 600), (2, 0, 64)]);

        // Removing the outer-bound slot shrinks the span back to slot 0's [100, 500).
        picks.update(1, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        // Removing the last slot of copy `b` removes `b` from the snapshot.
        picks.update(2, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500)]);
        assert_eq!(picks.views, 1);

        // Removing the last remaining slot yields an empty snapshot.
        picks.update(0, None);
        assert_eq!(snap_sorted(&mut picks), Vec::<(u32, u64, u64)>::new());
        assert_eq!(picks.views, 0);
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    #[test]
    fn picks_cached_spans_match_recomputation_across_churn() {
        let mut picks = Picks::<u32>::default();
        let copies: Vec<Arc<u32>> = (0..8u32).map(Arc::new).collect();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 32
        };

        for _ in 0..2_000 {
            let slot = (next() % 64) as u32;
            let op = next() % 5;
            let now = if op == 0 {
                None
            } else if op == 1 {
                Some(Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(slot % 16) })
            } else {
                let c = &copies[(next() % copies.len() as u64) as usize];
                let from = (next() % 16) * 64;
                let len = ((next() % 16) + 1) * 64;
                Some(Picked {
                    copy: Some((c.clone(), from, from + len)),
                    watch: (from, from + len),
                    entry: (next() % 2 == 0).then_some(slot % 16),
                })
            };
            picks.update(slot, now);
            assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        }
    }

    #[test]
    fn heap_pass_eight_thread_burst_admits_one_and_waits_for_completion() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        const THREADS: usize = 8;
        let completed = Arc::new(AtomicU64::new(0));
        let lock = Arc::new(Mutex::new(()));
        let start = Arc::new(Barrier::new(THREADS));
        let winners = Arc::new(AtomicUsize::new(0));
        let skipped = Arc::new(AtomicUsize::new(0));
        let mirror_done = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let completed = Arc::clone(&completed);
            let lock = Arc::clone(&lock);
            let start = Arc::clone(&start);
            let winners = Arc::clone(&winners);
            let skipped = Arc::clone(&skipped);
            let mirror_done = Arc::clone(&mirror_done);
            handles.push(std::thread::spawn(move || {
                start.wait();
                if let Some(pass) = HeapPass::begin(&completed, &lock, 42) {
                    winners.fetch_add(1, Ordering::Relaxed);
                    // Simulate mirroring bindless descriptors before finishing:
                    // no sibling may escape `HeapPass::begin` before `mirror_done == 1`.
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    assert_eq!(skipped.load(Ordering::Acquire), 0);
                    mirror_done.store(1, Ordering::Release);
                    pass.finish();
                } else {
                    assert_eq!(mirror_done.load(Ordering::Acquire), 1);
                    assert_eq!(completed.load(Ordering::Acquire), 43);
                    skipped.fetch_add(1, Ordering::Release);
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::Relaxed), 1);
        assert_eq!(skipped.load(Ordering::Relaxed), THREADS - 1);
        assert_eq!(completed.load(Ordering::Acquire), 43);
    }

    #[test]
    fn heap_pass_serializes_overlapping_different_frames_and_skips_stale() {
        use std::sync::atomic::AtomicBool;

        let completed = Arc::new(AtomicU64::new(0));
        let lock = Arc::new(Mutex::new(()));

        let pass10 = HeapPass::begin(&completed, &lock, 10).unwrap();
        assert_eq!(completed.load(Ordering::Acquire), 0);

        let t2_entered = Arc::new(AtomicBool::new(false));
        let t2 = {
            let completed = Arc::clone(&completed);
            let lock = Arc::clone(&lock);
            let t2_entered = Arc::clone(&t2_entered);
            std::thread::spawn(move || {
                let pass11 = HeapPass::begin(&completed, &lock, 11).unwrap();
                assert_eq!(completed.load(Ordering::Acquire), 11);
                t2_entered.store(true, Ordering::Release);
                pass11.finish();
            })
        };

        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(!t2_entered.load(Ordering::Acquire));

        pass10.finish();
        t2.join().unwrap();
        assert!(t2_entered.load(Ordering::Acquire));
        assert_eq!(completed.load(Ordering::Acquire), 12);
        assert!(HeapPass::begin(&completed, &lock, 10).is_none());
        assert!(HeapPass::begin(&completed, &lock, 11).is_none());

        let stale_completed = AtomicU64::new(12);
        let stale_lock = Mutex::new(());
        assert!(HeapPass::begin(&stale_completed, &stale_lock, 10).is_none());
        assert_eq!(stale_completed.load(Ordering::Acquire), 12);
    }

    fn run_heap_pass(completed: &AtomicU64, lock: &Mutex<()>, frame: u64) -> bool {
        let Some(pass) = HeapPass::begin(completed, lock, frame) else { return false };
        pass.finish();
        true
    }

    #[test]
    fn heap_pass_frame_gate_rejects_out_of_order_and_duplicate_frames() {
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let frames = [0u64, 0, 11, 10, 11, 12];
        let admitted: Vec<bool> = frames.iter().map(|&f| run_heap_pass(&completed, &lock, f)).collect();
        assert_eq!(admitted, vec![true, false, true, false, false, true]);
        assert_eq!(completed.load(Ordering::Relaxed), 13);

        assert!(run_heap_pass(&completed, &lock, u64::MAX - 2));
        assert_eq!(completed.load(Ordering::Acquire), u64::MAX - 1);
        assert!(run_heap_pass(&completed, &lock, u64::MAX - 1));
        assert_eq!(completed.load(Ordering::Acquire), u64::MAX);
        assert!(!run_heap_pass(&completed, &lock, u64::MAX));
        assert!(!run_heap_pass(&completed, &lock, 0));
    }

    #[test]
    fn heap_pass_fast_path_and_gate_agree_at_saturation() {
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let fast_path = |frame: u64| completed.load(Ordering::Acquire) >= frame.saturating_add(1);

        assert!(!fast_path(u64::MAX - 2));
        assert!(run_heap_pass(&completed, &lock, u64::MAX - 2));
        assert!(fast_path(u64::MAX - 2));

        assert!(!fast_path(u64::MAX - 1));
        assert!(!fast_path(u64::MAX));
        assert!(run_heap_pass(&completed, &lock, u64::MAX));
        assert!(!run_heap_pass(&completed, &lock, u64::MAX - 1));

        assert!(fast_path(u64::MAX - 2));
        assert!(fast_path(u64::MAX - 1));
        assert!(fast_path(u64::MAX));
    }

    #[test]
    fn picked_same_and_unheard_check_slot_fields() {
        let a1 = Arc::new(1u32);
        let a2 = Arc::new(1u32);
        let base = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let identical = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_entry = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(8) };
        let diff_watch = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x3000), entry: Some(7) };
        let diff_arc = Picked { copy: Some((a2, 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_range = Picked { copy: Some((a1.clone(), 100, 256)), watch: (0x1000, 0x2000), entry: Some(7) };
        let no_copy = Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(7) };

        assert!(base.same(&identical));
        assert!(!base.same(&diff_entry));
        assert!(!base.same(&diff_watch));
        assert!(!base.same(&diff_arc));
        assert!(!base.same(&diff_range));
        assert!(!base.same(&no_copy));

        let mut picks = Picks::<u32>::default();
        picks.update(3, Some(base));

        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&identical)), None);
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_arc)), Some(3));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_range)), Some(4));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&no_copy)), Some(1));
            assert_eq!(Picks::unheard(picks.slots.get(&3), false, None), Some(0));
            assert_eq!(Picks::unheard(None, true, Some(&identical)), Some(2));
        }

        let snap = picks.published_spans();
        picks.update(3, Some(identical));
        assert!(Arc::ptr_eq(&snap, &picks.published_spans()));
        picks.update(3, Some(diff_entry));
        assert!(!picks.by_entry.contains(&(7, 3)));
        assert!(picks.by_entry.contains(&(8, 3)));
        let snap = picks.published_spans();
        picks.update(3, Some(diff_range));
        assert!(!Arc::ptr_eq(&snap, &picks.published_spans()));
    }

    #[ignore = "microbenchmark"]
    #[test]
    fn bench_published_spans_vs_rebuild() {
        const SLOTS: u32 = 80_000;
        const COPIES: usize = 6_400;
        const PASSES: usize = 100;
        const UNCHANGED_UPDATES: usize = 1_000;

        let copies: Vec<Arc<u32>> = (0..COPIES as u32).map(Arc::new).collect();
        let mut picks = Picks::<u32>::default();
        for slot in 0..SLOTS {
            let copy_idx = (slot as usize) % COPIES;
            let slot_in_copy = u64::from(slot / COPIES as u32);
            let from = slot_in_copy * 256;
            let to = from + 1024;
            let watch_base = (copy_idx as u64) * 0x1_0000;
            picks.update(
                slot,
                Some(Picked {
                    copy: Some((copies[copy_idx].clone(), from, to)),
                    watch: (watch_base, watch_base + 0x1_0000),
                    entry: Some(slot),
                }),
            );
        }
        let _ = picks.published_spans();

        let start_naive = std::time::Instant::now();
        for _ in 0..PASSES {
            let rebuilt: Vec<(Arc<u32>, u64, u64)> = picks
                .spans
                .values()
                .filter_map(|span| Some((span.shadow.clone(), *span.from.keys().next()?, *span.to.keys().next_back()?)))
                .collect();
            std::hint::black_box(&rebuilt);
        }
        let naive_spans_us = start_naive.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_cached = std::time::Instant::now();
        for _ in 0..PASSES {
            let cached = picks.published_spans();
            std::hint::black_box(&cached);
        }
        let cached_spans_us = start_cached.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_take_put = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                let took = picks.take(slot);
                std::hint::black_box(&took);
                picks.put(
                    slot,
                    Picked {
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    },
                );
            }
        }
        let take_put_us = start_take_put.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let before_snap = picks.published_spans();
        let start_update_noop = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                picks.update(
                    slot,
                    Some(Picked {
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    }),
                );
            }
        }
        let update_noop_us = start_update_noop.elapsed().as_secs_f64() * 1e6 / PASSES as f64;
        assert!(Arc::ptr_eq(&before_snap, &picks.published_spans()));

        println!(
            "bench_published_spans_vs_rebuild (80k slots, 6.4k copies, {PASSES} passes): naive_spans={naive_spans_us:.2} us/pass, cached_spans={cached_spans_us:.2} us/pass, take_put_1k={take_put_us:.2} us/pass, update_noop_1k={update_noop_us:.2} us/pass"
        );
    }

    #[test]
    fn heap_view_in_matches_alignment_bounds_and_overflow_checks() {
        use crate::descriptor::host::HostHeap;
        let bounds = Some((0x2_0000_0000u64, 0x2_4000_0000u64));
        assert_eq!(HostHeap::heap_view_in(None, 0x2_0000_0000, 64), None);
        assert_eq!(HostHeap::heap_view_in(bounds, 0x2_0000_0000, 64), Some(0));
        assert_eq!(HostHeap::heap_view_in(bounds, 0x2_0000_0100, 256), Some(16));
        // Unaligned (not multiple of 16 bytes from start) -> None.
        assert_eq!(HostHeap::heap_view_in(bounds, 0x2_0000_0004, 64), None);
        // Before start or running past end -> None.
        assert_eq!(HostHeap::heap_view_in(bounds, 0x1_FFFF_FFF0, 32), None);
        assert_eq!(HostHeap::heap_view_in(bounds, 0x2_3FFF_FFF0, 16), Some((0x3FFF_FFF0u64 >> 4) as u32));
        assert_eq!(HostHeap::heap_view_in(bounds, 0x2_3FFF_FFF0, 32), None);
        // Overflow guard.
        assert_eq!(HostHeap::heap_view_in(Some((0, u64::MAX)), u64::MAX - 15, 32), None);
    }

    #[test]
    fn reset_coalesce_caches_invalidates_stale_root_uav_and_transient_state() {
        let mut state = super::State::default();
        state.root_uav_slots.insert((1, 0x1000, 0x400), (7, None));
        state.root_uav_seq = 42;
        state.stage_no_stores = true;

        // Same stage sequence preserves root UAV slot reuse while clearing
        // transient per-list flags/caches.
        state.reset_coalesce_caches(42);
        assert_eq!(state.root_uav_slots.len(), 1);
        assert_eq!(state.root_uav_seq, 42);
        assert!(!state.stage_no_stores);
        assert!(state.rect_indirect_cache.is_none());

        // Advancing stage sequence (buffer create/destroy/rebind) must evict
        // cached root UAV slots across coalesced lists.
        state.stage_no_stores = true;
        state.reset_coalesce_caches(43);
        assert!(state.root_uav_slots.is_empty());
        assert_eq!(state.root_uav_seq, 0);
        assert!(!state.stage_no_stores);
        assert!(state.rect_indirect_cache.is_none());
    }

    #[test]
    fn vertex_and_index_buffer_dedup_preserves_standing_input_keys() {
        let mut state = super::State::default();
        let vb = super::VertexView { address: 0x1000, size: 256, stride: 32 };
        let ib = super::IndexView { address: 0x2000, size: 128, format: 57 };

        state.set_vertex_buffers(0, &[vb]);
        state.set_index_buffer(Some(&ib));
        let vk = ((1u64, 1u64), 2u64, 3u64, 1u32);
        let ik = ((1u64, 1u64), 2u64, 3u64, 0u32);
        state.input_vertex = Some(vk);
        state.input_index = Some(ik);

        // Identical rebinds must keep the standing keys intact.
        state.set_vertex_buffers(0, &[vb]);
        state.set_index_buffer(Some(&ib));
        state.clear_vertex_buffers(1, 3); // already default
        assert_eq!(state.input_vertex, Some(vk));
        assert_eq!(state.input_index, Some(ik));

        // Any actual change must invalidate the corresponding key.
        state.set_vertex_buffers(0, &[super::VertexView { stride: 64, ..vb }]);
        assert_eq!(state.input_vertex, None);
        assert_eq!(state.input_index, Some(ik));

        state.input_vertex = Some(vk);
        state.clear_vertex_buffers(0, 1);
        assert_eq!(state.input_vertex, None);

        state.set_index_buffer(None);
        assert_eq!(state.input_index, None);
    }

    #[test]
    fn built_counts_stale_respects_lasts_mask_and_moved() {
        let base = super::Counts { moved: 1, buffers: 2, textures: 3, objects: 4 };
        let mut built = super::Built {
            counts: base,
            words: vec![0; 4],
            ..Default::default()
        };
        built.reset_owing();
        // Only Lasts::List entry.
        built.note_owed((super::Lasts::List as u32) << super::LASTS_SHIFT);
        assert!(!built.counts_stale(base));
        assert!(!built.counts_stale(super::Counts { buffers: 9, textures: 9, objects: 9, ..base }));
        assert!(built.counts_stale(super::Counts { moved: 2, ..base }));

        // Adding a Lasts::Opening entry makes objects change stale, but not buffers/textures.
        built.note_owed((super::Lasts::Opening as u32) << super::LASTS_SHIFT);
        assert!(!built.counts_stale(super::Counts { buffers: 9, textures: 9, ..base }));
        assert!(built.counts_stale(super::Counts { objects: 5, ..base }));

        // Adding a Lasts::Counts entry makes buffers or textures change stale.
        built.note_owed((super::Lasts::Counts as u32) << super::LASTS_SHIFT);
        assert!(built.counts_stale(super::Counts { buffers: 3, ..base }));
        assert!(built.counts_stale(super::Counts { textures: 4, ..base }));
    }

    #[test]
    fn root_constants_inline_and_heap_spill_exact() {
        let mut c = super::RootConstants::empty();
        assert!(matches!(c, super::RootConstants::Inline { len: 0, .. }));
        assert_eq!(c.as_slice(), &[]);

        // Sparse offset write inside inline capacity zero-fills the gap.
        c.write_at(3, &[0x11, 0x22]);
        assert!(matches!(c, super::RootConstants::Inline { len: 5, .. }));
        assert_eq!(c.as_slice(), &[0, 0, 0, 0x11, 0x22]);

        // Overwriting earlier words preserves existing tail length.
        c.write_at(0, &[0xAA, 0xBB]);
        assert_eq!(c.as_slice(), &[0xAA, 0xBB, 0, 0x11, 0x22]);

        // Boundary 16-dword write stays inline (zero heap alloc).
        c.write_at(14, &[0xEE, 0xFF]);
        assert!(matches!(c, super::RootConstants::Inline { len: 16, .. }));
        assert_eq!(c.len(), 16);
        assert_eq!(c[0], 0xAA);
        assert_eq!(c[4], 0x22);
        assert_eq!(c[13], 0);
        assert_eq!(c[14], 0xEE);
        assert_eq!(c[15], 0xFF);

        // Spill past 16 dwords promotes cleanly to Heap preserving all inline words.
        c.write_at(18, &[0x99, 0x88]);
        assert!(matches!(c, super::RootConstants::Heap(_)));
        assert_eq!(c.len(), 20);
        assert_eq!(c[0], 0xAA);
        assert_eq!(c[15], 0xFF);
        assert_eq!(c[16], 0);
        assert_eq!(c[17], 0);
        assert_eq!(c[18], 0x99);
        assert_eq!(c[19], 0x88);
    }

    #[test]
    fn staged_placed_texture_srv_predicate_gates_steady_texture() {
        use crate::descriptor::View;
        use larp_shader::ResourceType;
        let mut tex_res = [0u32; 14];
        tex_res[0] = 3; // Texture2D (non-buffer)
        let mut buf_res = [0u32; 14];
        buf_res[0] = 1; // Buffer
        let desc = [0u32; 16];

        let tex_srv = View::Placed(false, tex_res, desc);
        let tex_uav = View::Placed(true, tex_res, desc);
        let buf_srv = View::Placed(false, buf_res, desc);

        // Only staged (`has_kept = true`) non-buffer placed SRVs qualify.
        assert!(super::is_staged_placed_texture_srv(&tex_srv, ResourceType::Srv, true));
        assert!(!super::is_staged_placed_texture_srv(&tex_srv, ResourceType::Srv, false));
        assert!(!super::is_staged_placed_texture_srv(&tex_srv, ResourceType::Uav, true));
        assert!(!super::is_staged_placed_texture_srv(&tex_uav, ResourceType::Srv, true));
        assert!(!super::is_staged_placed_texture_srv(&buf_srv, ResourceType::Srv, true));
    }

    #[test]
    fn const_view_caches_clear_on_reset_and_clear() {
        let mut state = super::State::default();
        state.const_views.insert((1, 0x1000, 256, 512), 42);
        state.scratch_const_views.insert((1, (7, 0), 0x2000, 256), 43);

        // Coalesced title-list boundary resets scratch constants (may be
        // overwritten between title lists) while keeping host-buffer `const_views`.
        state.reset_coalesce_caches(1);
        assert!(state.scratch_const_views.is_empty());
        assert_eq!(state.const_views.get(&(1, 0x1000, 256, 512)), Some(&42));

        // Full State::clear() empties both caches.
        state.scratch_const_views.insert((1, (7, 1), 0x3000, 256), 44);
        state.clear();
        assert!(state.const_views.is_empty());
        assert!(state.scratch_const_views.is_empty());
    }
}

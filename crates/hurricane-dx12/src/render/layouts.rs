//! The layouts of our textures in the list being recorded, and the barriers between its commands (`docs/PC_RENDER.md`, "Barriers").
//!
//! The rule that keeps lists independent of each other: every texture is at **home** (`COMMON`) when a list begins and when it ends. Home
//! is good for reading and copying on any queue, so only three things leave it: what shaders write, targets, and depth.
//!
//! * What shaders write is what the engine says: its barriers, and its note of the first state it wants a texture in in a segment
//!   ([`Tracker::state`]). That is remembered over the ends of our lists ([`Tracker::enter`]).
//! * A target is one as long as it is bound ([`Tracker::bind`]): the next draw into something else, a dispatch or a copy takes it back to
//!   what the engine said of it. So the engine's own barriers for its targets are not needed, and neither is its book-keeping of them.
//!
//! What a barrier waits for is everything in front of it: the engine's own lists do that too where it counts (its caches are flushed whole),
//! and it is right for every case. It costs this card 1 us, and no less with fewer stages. What does count is that a texture's barrier says
//! exactly what is done in the layout it is written in ([`Layout::uses`]): "anything by anybody" on both sides took 2.6 us instead of a half
//! (measured in `barriers_cost.rs`), and there are some hundred in a frame.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::decode::Part;
use super::fast::Map;
use super::textures::Tex;
use super::waits::{Wait, Waits};

/// A layout a texture of ours can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Layout {
    /// Read by anybody, and copied from and into (`DIRECT_QUEUE_COMMON` when `Tex::near`, else `COMMON`).
    Home,
    /// Always `COMMON`, for external passes (upscalers/filters) that expect `COMMON`.
    Open,
    /// Shaders write it.
    Written,
    Target,
    Depth,
    /// Depth that is tested against and may be read by shaders at the same time.
    DepthRead,
}

impl Layout {
    fn api(self, near: bool) -> D3D12_BARRIER_LAYOUT {
        match self {
            Layout::Home if near => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON,
            Layout::Home | Layout::Open => D3D12_BARRIER_LAYOUT_COMMON,
            Layout::Written => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            Layout::Target => D3D12_BARRIER_LAYOUT_RENDER_TARGET,
            Layout::Depth => D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
            Layout::DepthRead => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
        }
    }

    /// Who does something with a texture in this layout, and what.
    /// Compute command lists (`compute_queue == true`) must use `COMPUTE_SHADING` instead of
    /// graphics-inclusive `ALL_SHADING` per D3D12 Enhanced Barrier rules.
    fn uses(self, compute_queue: bool) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS) {
        let shading = if compute_queue { D3D12_BARRIER_SYNC_COMPUTE_SHADING } else { D3D12_BARRIER_SYNC_ALL_SHADING };
        match self {
            // (Read by anybody, and copied from and into.)
            Layout::Home | Layout::Open => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON),
            Layout::Written => (
                D3D12_BARRIER_SYNC(shading.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0),
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            ),
            Layout::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET),
            Layout::Depth => (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE),
            Layout::DepthRead => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 | shading.0),
                D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0),
            ),
        }
    }
}

/// A part of a texture: levels, slices and planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) mips: [u32; 2],
    pub(crate) slices: [u32; 2],
    pub(crate) planes: [u32; 2],
}

/// `[mips, slices, planes]` of a texture.
fn shape(tex: &Tex) -> [u32; 3] {
    [tex.title.mips.max(1), tex.title.slices(), tex.planes.max(1)]
}

impl Range {
    pub(crate) fn whole(tex: &Tex) -> Range {
        let [m, s, p] = shape(tex);
        Range { mips: [0, m], slices: [0, s], planes: [0, p] }
    }

    /// The engine's short form of a part (`+0x4dbe170`): first level, plane and slice; their numbers; the texture's levels, or everything.
    pub(crate) fn of_engine(words: [u16; 3], tex: &Tex) -> Range {
        if words[2] >= 0xf000 {
            return Range::whole(tex);
        }
        let [first, count, _] = words.map(u32::from);
        Range { mips: [first & 0xf, count & 0xf], slices: [first >> 5, count >> 5], planes: [first >> 4 & 1, 1 + (count >> 4 & 1)] }.within(tex)
    }

    /// A barrier's `D3D12_BARRIER_SUBRESOURCE_RANGE`.
    pub(crate) fn of_barrier(sub: [u32; 6], tex: &Tex) -> Range {
        let [mips, slices, _] = shape(tex);
        if sub[1] != 0 {
            return Range { mips: [sub[0], sub[1]], slices: [sub[2], sub[3]], planes: [sub[4], sub[5]] }.within(tex);
        }
        if sub[0] == u32::MAX {
            return Range::whole(tex);
        }
        Range::one(sub[0], mips, slices).within(tex)
    }

    /// The subresource of number `n`.
    pub(crate) fn one(n: u32, mips: u32, slices: u32) -> Range {
        Range { mips: [n % mips, 1], slices: [n / mips % slices, 1], planes: [n / (mips * slices), 1] }
    }

    /// What a target view names, of plane `plane`.
    pub(crate) fn of_part(part: &Part, plane: u32) -> Range {
        Range { mips: [part.first_mip, part.mips], slices: [part.first_slice, part.slices], planes: [plane, 1] }
    }

    fn within(self, tex: &Tex) -> Range {
        let cut = |[first, count]: [u32; 2], of: u32| {
            let first = first.min(of);
            [first, count.min(of - first)]
        };
        let [m, s, p] = shape(tex);
        Range { mips: cut(self.mips, m), slices: cut(self.slices, s), planes: cut(self.planes, p) }
    }

    /// The numbers of its subresources in a texture of `mips` levels and `slices` slices.
    fn each(self, mips: u32, slices: u32) -> impl Iterator<Item = usize> {
        let run = |[first, count]: [u32; 2]| first..first + count;
        run(self.planes).flat_map(move |p| run(self.slices).flat_map(move |s| run(self.mips).map(move |m| (m + mips * (s + slices * p)) as usize)))
    }

    fn api(self) -> D3D12_BARRIER_SUBRESOURCE_RANGE {
        D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: self.mips[0],
            NumMipLevels: self.mips[1],
            FirstArraySlice: self.slices[0],
            NumArraySlices: self.slices[1],
            FirstPlane: self.planes[0],
            NumPlanes: self.planes[1],
        }
    }
}

/// A texture's two rows, current layouts followed by those requested by the engine.
/// A target or an ordinary mip chain fits in the space of the two boxed slices.
const INLINE_PARTS: usize = 15;
enum Layouts {
    Inline { count: u8, rows: [Layout; 2 * INLINE_PARTS] },
    Large(Box<[Layout]>),
}

impl Layouts {
    fn new(count: usize) -> Self {
        if count <= INLINE_PARTS {
            Self::Inline { count: count as u8, rows: [Layout::Home; 2 * INLINE_PARTS] }
        } else {
            Self::Large(vec![Layout::Home; 2 * count].into_boxed_slice())
        }
    }

    #[inline]
    fn now(&self) -> &[Layout] {
        match self {
            Self::Inline { count, rows } => &rows[..usize::from(*count)],
            Self::Large(rows) => &rows[..rows.len() / 2],
        }
    }

    #[inline]
    fn rows(&mut self) -> (&mut [Layout], &mut [Layout]) {
        let rows = match self {
            Self::Inline { count, rows } => &mut rows[..2 * usize::from(*count)],
            Self::Large(rows) => rows.as_mut(),
        };
        rows.split_at_mut(rows.len() / 2)
    }
}

struct State {
    tex: Arc<Tex>,
    layouts: Layouts,
    /// The list being recorded may write it.
    wrote: bool,
}

/// A bound target: the texture, its part and the layout it must have.
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) tex: Arc<Tex>,
    pub(crate) range: Range,
    pub(crate) layout: Layout,
}

impl Bound {
    /// For people.
    pub(crate) fn says(&self) -> String {
        format!("tex{}:{:?}", self.tex.id, self.layout)
    }
}

/// One texture barrier to come. Of a depth texture whose twins shaders write ([`Tex::twins`]), [`Layout::Written`] is the twins': the texture
/// itself is at home meanwhile, and the texels go to the other side when that one is next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    resource: usize,
    /// [`Tex::near`]. (Depth twins are always `false`.)
    near: bool,
    /// What shaders write in place of each of its planes (0: the texture has none such).
    twins: [usize; 2],
    /// The levels and slices there are.
    of: [u32; 2],
    from: Layout,
    to: Layout,
    /// `None`: all of it.
    range: Option<Range>,
}

/// The texture barriers to come. Those of one batch go into one call, in no order; what changes a part a second time waits for the next.
#[derive(Default)]
struct Pending {
    changes: Vec<Change>,
    /// Where the last batch begins, and those before it.
    batch: usize,
    before: Vec<usize>,
}

/// Changes in this group affect disjoint subresources. Only older pending changes can overlap.
struct Disjoint<'a> {
    pending: &'a mut Pending,
    earlier: usize,
}

impl Pending {
    fn disjoint(&mut self) -> Disjoint<'_> {
        Disjoint { earlier: self.changes.len(), pending: self }
    }
}

impl Disjoint<'_> {
    /// `true`: two changes of a part took each other back, but what was written between must still be seen.
    fn push(&mut self, c: Change) -> bool {
        let p = &mut *self.pending;
        if p.batch < self.earlier
            && let Some(i) = p.changes[p.batch..self.earlier].iter().position(|o| o.resource == c.resource && o.meets(&c))
        {
            let i = p.batch + i;
            if p.changes[i].range == c.range {
                debug_assert_eq!(p.changes[i].to, c.from);
                p.changes[i].to = c.to;
                if p.changes[i].from == c.to {
                    p.changes.swap_remove(i);
                    // The last entry can move into the prefix. Keep searching it if it was older.
                    self.earlier = self.earlier.min(p.changes.len());
                    return true;
                }
                return false;
            }
            p.before.push(p.batch);
            p.batch = p.changes.len();
            self.earlier = p.batch;
        }
        p.changes.push(c);
        false
    }
}

/// One texture barrier.
fn barrier(resource: usize, near: bool, from: Layout, to: Layout, range: Option<Range>, compute_queue: bool) -> D3D12_TEXTURE_BARRIER {
    let ((before, wrote), (after, does)) = (from.uses(compute_queue), to.uses(compute_queue));
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: wrote,
        AccessAfter: does,
        LayoutBefore: from.api(near),
        LayoutAfter: to.api(near),
        // SAFETY: the texture's own pointer, which its state keeps alive; it is only lent (nothing counts it).
        pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
        Subresources: range.map_or(D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() }, Range::api),
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

/// Global vertex/pixel UAV drain between draws for RDNA 3 mesh-shader stability.
///
/// # Safety
/// `list` must be an open graphics command list.
pub(super) unsafe fn after_the_draws(list: &ID3D12GraphicsCommandList7) {
    let shaders = D3D12_BARRIER_SYNC_VERTEX_SHADING | D3D12_BARRIER_SYNC_PIXEL_SHADING;
    let all = D3D12_GLOBAL_BARRIER {
        SyncBefore: shaders,
        SyncAfter: shaders,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    };
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all },
    }];
    // SAFETY: caller guarantees an open command list and `all` lives for the call.
    unsafe { list.Barrier(&group) };
}

/// One call's barriers: these waits, and these layouts change.
fn put(list: &ID3D12GraphicsCommandList7, waits: &Waits, textures: &[D3D12_TEXTURE_BARRIER]) -> bool {
    let mut globals = [D3D12_GLOBAL_BARRIER::default(); 6];
    let mut n_globals = 0usize;
    for g in waits.api() {
        if n_globals < globals.len() {
            globals[n_globals] = g;
            n_globals += 1;
        }
    }
    if n_globals == 0 && textures.is_empty() {
        return false;
    }
    let group = |kind, n, anonymous| D3D12_BARRIER_GROUP { Type: kind, NumBarriers: n, Anonymous: anonymous };
    let global = group(D3D12_BARRIER_TYPE_GLOBAL, n_globals as u32, D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr() });
    let texture = group(D3D12_BARRIER_TYPE_TEXTURE, textures.len() as u32, D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() });
    let groups = [global, texture];
    // SAFETY: the arrays live for the call, the textures in the tracker's states.
    unsafe {
        match (n_globals != 0, !textures.is_empty()) {
            (true, true) => list.Barrier(&groups),
            (true, false) => list.Barrier(&groups[..1]),
            (false, true) => list.Barrier(&groups[1..]),
            (false, false) => unreachable!(),
        }
    }
    true
}

// Short, non-copy batches cover the common draw path. Use exactly the same descriptors
// as the general path. Depth twins still go through both transitions and the copy.
#[inline]
fn direct_batch<R>(changes: &[Change], compute_queue: bool, emit: impl FnOnce(&[D3D12_TEXTURE_BARRIER]) -> R) -> Option<R> {
    if changes.len() > 16 || changes.iter().any(Change::hands_over) {
        return None;
    }
    let mut slots = [const { std::mem::MaybeUninit::uninit() }; 16];
    for (slot, c) in slots.iter_mut().zip(changes) {
        slot.write(barrier(c.resource, c.near, c.from, c.to, c.range, compute_queue));
    }
    // SAFETY: the length check guarantees every entry in this prefix is initialized,
    // with the same layout as T. Barriers contain borrowed pointers inside ManuallyDrop.
    Some(emit(unsafe { std::slice::from_raw_parts(slots.as_ptr().cast(), changes.len()) }))
}

/// Copies the parts of a texture whose twins take over, or give back.
fn hand_over(list: &ID3D12GraphicsCommandList7, c: &Change) {
    let [mips, slices] = c.of;
    for i in c.parts().each(mips, slices) {
        let (plane, of_plane) = (i as u32 / (mips * slices), i as u32 % (mips * slices));
        let place = |resource: usize, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as in [`barrier`].
            pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        // (A twin has the one plane it stands for.)
        let (own, twin) = (place(c.resource, i as u32), place(c.twins[plane as usize], of_plane));
        let (to, from) = if c.to == Layout::Written { (twin, own) } else { (own, twin) };
        // SAFETY: a plane and a texture of the same shape and family, both at home.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

impl Change {
    /// Two adjacent rectangles may share a barrier only when their union is itself a rectangle.
    /// Keep plane boundaries and every hand-over to a depth twin intact.
    fn extend(&mut self, next: &Change) -> bool {
        if self.resource != next.resource || self.from != next.from || self.to != next.to || self.twins != [0; 2] || next.twins != [0; 2] {
            return false;
        }
        let (Some(a), Some(b)) = (&mut self.range, next.range) else { return false };
        if a.planes != b.planes {
            return false;
        }
        if a.slices == b.slices && a.mips[0] + a.mips[1] == b.mips[0] {
            a.mips[1] += b.mips[1];
        } else if a.mips == b.mips && a.slices[0] + a.slices[1] == b.slices[0] {
            a.slices[1] += b.slices[1];
        } else {
            return false;
        }
        true
    }

    /// Compact only a finished batch. Until then a later change may cancel just one of these parts.
    /// The prefix is a stack: a completed row of mips can join the preceding slices in turn.
    fn compact(batch: &mut [Change]) -> &[Change] {
        let mut len = 0;
        for i in 0..batch.len() {
            if len != i {
                batch[len] = batch[i];
            }
            len += 1;
            while len >= 2 {
                let (left, right) = batch.split_at_mut(len - 1);
                if !left[len - 2].extend(&right[0]) {
                    break;
                }
                len -= 1;
            }
        }
        &batch[..len]
    }

    /// It hands the texels to the twins or back.
    fn hands_over(&self) -> bool {
        self.twins[0] != 0 && (self.from == Layout::Written) != (self.to == Layout::Written)
    }

    /// The part it is of, of a texture with twins.
    fn parts(&self) -> Range {
        let planes = 1 + u32::from(self.twins[1] != 0);
        self.range.unwrap_or(Range { mips: [0, self.of[0]], slices: [0, self.of[1]], planes: [0, planes] })
    }

    /// The barriers of the twins for its part.
    fn of_twins(&self, from: Layout, to: Layout, compute_queue: bool) -> impl Iterator<Item = D3D12_TEXTURE_BARRIER> {
        let (twins, of, parts) = (self.twins, self.range, self.parts());
        (parts.planes[0]..parts.planes[0] + parts.planes[1])
            .map(move |plane| barrier(twins[plane as usize], false, from, to, of.map(|r| Range { planes: [0, 1], ..r }), compute_queue))
    }

    /// Whether the two have a subresource in common (of the same texture).
    fn meets(&self, other: &Change) -> bool {
        let (Some(a), Some(b)) = (self.range, other.range) else { return true };
        let runs = [(a.mips, b.mips), (a.slices, b.slices), (a.planes, b.planes)];
        runs.iter().all(|(x, y)| x[0] < y[0] + y[1] && y[0] < x[0] + x[1])
    }
}

/// Since the start (one recorder's).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) emitted: u64,
    pub(crate) textures: u64,
    pub(crate) entered: u64,
    /// Parts of depth textures copied to what shaders write, or back.
    pub(crate) handed: u64,
}

/// Pass 33A: skip `enter()`'s redundant `(SYNC_ALL, ACCESS_COMMON)` global fence by default
/// (every preceding list already ended with `leave()` + `emit()` and cross-queue waits use
/// D3D12 fences). Set `LARP_PC_NO_ENTER_FENCE=0` to restore the legacy entry fence.
fn skip_enter_fence() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_PC_NO_ENTER_FENCE").ok().as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// `LARP_SCOPED_GLOBAL` (default on; `0`/`off`/`false`/`no` opts out): replace
/// `(SYNC_ALL, ACCESS_COMMON)` global barriers on list-end, copy, and RTAS memory hazards
/// with scoped shading+copy+RTAS+indirect(+IA on direct queues) barriers to avoid full ROP drains.
pub(super) fn scoped_global() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_SCOPED_GLOBAL").ok().as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// See the module. One for each context.
#[derive(Default)]
pub(crate) struct Tracker {
    states: Map<u32, State>,
    bound: Vec<Bound>,
    /// Reusable swap buffer for `bind()` to avoid per-target-change heap allocations.
    prev_bound: Vec<Bound>,
    /// The bound targets are in their layouts.
    settled: bool,
    pending: Pending,
    /// What was written before must be seen by what comes: these waits.
    waits: Waits,
    /// True when recording on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (omits graphics-only sync/access bits).
    compute_queue: bool,
    /// True once the open list recorded any command that may write non-RT/DS GPU memory (UAVs).
    /// Read-only / RT-only lists skip `leave()`'s global `memory_work()` barrier while keeping all
    /// `Target`/`Depth`/`Written` -> `Home` texture layout barriers intact.
    wrote_work: bool,
    /// Scratch lists of barriers, kept between emits.
    before: Vec<D3D12_TEXTURE_BARRIER>,
    after: Vec<D3D12_TEXTURE_BARRIER>,
    pub(crate) counts: Counts,
}

impl Tracker {
    /// Creates a tracker configured for a direct (`false`) or compute (`true`) command queue.
    pub(crate) fn new(compute_queue: bool) -> Self {
        Self { compute_queue, ..Self::default() }
    }
    /// Changes the layout of a part: fast path for single-subresource ranges (common RT/depth case),
    /// one barrier where all subresources share a layout, else per-subresource.
    fn turn(pending: &mut Disjoint<'_>, waits: &mut Waits, state: &mut State, range: Range, fixed: Option<Layout>) {
        let [mips, slices, planes] = shape(&state.tex);
        let near = state.tex.near;
        if range.mips[1] == 1 && range.slices[1] == 1 && range.planes[1] == 1 {
            let i = (range.mips[0] + mips * (range.slices[0] + slices * range.planes[0])) as usize;
            let (now, requested) = state.layouts.rows();
            let target = fixed.unwrap_or(requested[i]);
            if state.tex.in_place.is_some() && !matches!(target, Layout::Home | Layout::Open) {
                state.wrote = true;
            }
            let from = now[i];
            if from != target {
                let resource = windows::core::Interface::as_raw(&state.tex.resource) as usize;
                let twins = state.tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
                let whole = mips == 1 && slices == 1 && planes == 1 && range.mips[0] == 0 && range.slices[0] == 0 && range.planes[0] == 0;
                if pending.push(Change { resource, near, twins, of: [mips, slices], from, to: target, range: (!whole).then_some(range) }) {
                    waits.all();
                }
                now[i] = target;
            }
            return;
        }
        let mut each = range.each(mips, slices);
        let Some(first) = each.next() else { return };
        let (now, requested) = state.layouts.rows();
        let want = |i: usize| fixed.unwrap_or_else(|| requested[i]);
        let (from, target) = (now[first], want(first));
        let alike = each.all(|i| now[i] == from && want(i) == target);
        if alike {
            if state.tex.in_place.is_some() && !matches!(target, Layout::Home | Layout::Open) {
                state.wrote = true;
            }
            if from == target {
                return;
            }
        }
        let resource = windows::core::Interface::as_raw(&state.tex.resource) as usize;
        let twins = state.tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
        let of = [mips, slices];
        if alike {
            let whole = range == Range::whole(&state.tex);
            if pending.push(Change { resource, near, twins, of, from, to: target, range: (!whole).then_some(range) }) {
                waits.all();
            }
            if whole {
                now.fill(target);
            } else {
                range.each(mips, slices).for_each(|i| now[i] = target);
            }
            return;
        }
        for i in range.each(mips, slices) {
            let (from, to) = (now[i], want(i));
            if state.tex.in_place.is_some() && !matches!(to, Layout::Home | Layout::Open) {
                state.wrote = true;
            }
            if from != to {
                if pending.push(Change { resource, near, twins, of, from, to, range: Some(Range::one(i as u32, mips, slices)) }) {
                    waits.all();
                }
                now[i] = to;
            }
        }
    }

    /// True when `self.bound` is already in its target layouts and untouched since the last `bind()`.
    #[inline]
    pub(crate) fn is_settled(&self) -> bool {
        self.settled
    }

    fn state_of<'a>(states: &'a mut Map<u32, State>, tex: &Arc<Tex>) -> &'a mut State {
        states.entry(tex.id).or_insert_with(|| {
            tex.touch();
            let n = shape(tex).iter().product::<u32>() as usize;
            State { tex: tex.clone(), layouts: Layouts::new(n), wrote: false }
        })
    }

    fn entry(&mut self, tex: &Arc<Tex>) -> &mut State {
        Self::state_of(&mut self.states, tex)
    }

    /// The engine says how a part of a texture is used from here on: shaders write it, or not. `now`: the change is due (a list of ours is
    /// being recorded, and it is no target the part becomes, which binding it sees to).
    pub(crate) fn state(&mut self, tex: &Arc<Tex>, range: Range, written: bool, now: bool) {
        let to = if written && tex.written() { Layout::Written } else { Layout::Home };
        if to == Layout::Written {
            self.wrote_work = true;
        }
        let state = if to == Layout::Home {
            let Some(state) = self.states.get_mut(&tex.id) else { return };
            state
        } else {
            Self::state_of(&mut self.states, tex)
        };
        let [mips, slices, _] = shape(tex);
        let (_, want) = state.layouts.rows();
        if range == Range::whole(tex) {
            want.fill(to);
        } else {
            range.each(mips, slices).for_each(|i| want[i] = to);
        }
        if now {
            Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, range, Some(to));
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// Records that the open command list emitted work that may write UAV/buffer memory, so
    /// [`Self::leave`] emits a scoped `memory_work()` flush before the list closes.
    #[inline]
    pub(crate) fn mark_wrote_work(&mut self) {
        self.wrote_work = true;
    }

    /// What was written before is seen by what comes (full barrier).
    pub(crate) fn memory(&mut self) {
        self.waits.all();
    }

    /// Scoped work barrier (shader/copy/RTAS/indirect + IB/VB on direct queues, avoiding ROP drains).
    /// Preserves any already-pending full `Wait::FULL` barrier, and falls back to `memory()` if `LARP_SCOPED_GLOBAL=0`.
    pub(crate) fn memory_work(&mut self) {
        if scoped_global() {
            self.waits.add(if self.compute_queue { Wait::WORK_COMPUTE } else { Wait::WORK });
        } else {
            self.waits.all();
        }
    }

    /// What was written before is seen by what comes (exact stage/access barrier).
    pub(crate) fn wait(&mut self, w: Wait) {
        self.waits.add(w);
    }

    /// The next draw's targets. (Told again for every draw: nothing to do as long as they are the same and nothing moved them.)
    pub(crate) fn bind(&mut self, targets: &[Bound]) {
        let same = self.bound.len() == targets.len()
            && self.bound.iter().zip(targets).all(|(a, b)| a.tex.id == b.tex.id && a.range == b.range && a.layout == b.layout);
        if same && self.settled {
            return;
        }
        if !same {
            // What is no target any more goes back; what stays one keeps its layout.
            std::mem::swap(&mut self.bound, &mut self.prev_bound);
            self.bound.clear();
            self.bound.extend_from_slice(targets);
            for b in self.prev_bound.iter().filter(|b| !targets.iter().any(|t| t.tex.id == b.tex.id && t.range == b.range)) {
                if let Some(state) = self.states.get_mut(&b.tex.id) {
                    Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, b.range, None);
                }
            }
            self.prev_bound.clear();
        }
        for b in targets {
            let state = Self::state_of(&mut self.states, &b.tex);
            Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, b.range, Some(b.layout));
        }
        self.settled = true;
    }

    /// Nothing is drawn into for now: targets go back to what the engine said of them.
    #[cfg(test)]
    pub(crate) fn unbind(&mut self) {
        for b in std::mem::take(&mut self.bound) {
            self.back(&b);
        }
        self.settled = false;
    }

    fn back(&mut self, b: &Bound) {
        if let Some(state) = self.states.get_mut(&b.tex.id) {
            Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, b.range, None);
        }
    }

    /// A command of ours (a copy) takes the part at home; [`Self::after_visit`] says that it is over.
    pub(crate) fn visit(&mut self, tex: &Arc<Tex>, range: Range) {
        tex.touch();
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, range, Some(Layout::Home));
        }
    }

    /// External passes (upscalers/filters) expect all of `tex` in `COMMON`; [`Self::after_visit`] returns it.
    pub(crate) fn open(&mut self, tex: &Arc<Tex>) {
        let whole = Range::whole(tex);
        if !tex.near {
            return self.visit(tex, whole);
        }
        let state = Self::state_of(&mut self.states, tex);
        Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, whole, Some(Layout::Open));
    }

    /// What was at home for a command goes back to what the engine said.
    pub(crate) fn after_visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn(&mut self.pending.disjoint(), &mut self.waits, state, range, None);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// The list being recorded copies something into the texture.
    pub(crate) fn wrote(&mut self, tex: &Arc<Tex>) {
        if tex.in_place.is_some() {
            self.entry(tex).wrote = true;
        }
    }

    /// The textures the list may have written so far (since this was last asked) that the title's processor reads in place ([`Tex::in_place`]).
    pub(crate) fn written(&mut self) -> Vec<Arc<Tex>> {
        let read = |s: &mut State| (std::mem::take(&mut s.wrote) && s.tex.in_place.is_some()).then(|| s.tex.clone());
        self.states.values_mut().filter_map(read).collect()
    }

    /// A list begins: what the engine said of textures in this segment holds for it too.
    pub(crate) fn enter(&mut self) {
        if !skip_enter_fence() {
            self.waits.all();
        }
        self.settled = false;
        self.wrote_work = false;
        debug_assert!(self.pending.changes.is_empty());
        // Each state owns a distinct live resource (Textures::make), visited once per list boundary.
        let mut pending = self.pending.disjoint();
        for state in self.states.values_mut() {
            if state.layouts.rows().1.iter().any(|w| *w != Layout::Home) {
                self.counts.entered += 1;
                self.wrote_work = true;
                let whole = Range::whole(&state.tex);
                Self::turn(&mut pending, &mut self.waits, state, whole, None);
            }
        }
    }

    /// A list ends: everything goes home. Its [`Self::written`].
    pub(crate) fn leave(&mut self) -> Vec<Arc<Tex>> {
        let written = self.written();
        self.bound.clear();
        self.settled = false;
        if self.wrote_work {
            self.memory_work();
        }
        let mut pending = self.pending.disjoint();
        for state in self.states.values_mut() {
            if state.layouts.now().iter().all(|&l| l == Layout::Home) {
                continue;
            }
            let whole = Range::whole(&state.tex);
            Self::turn(&mut pending, &mut self.waits, state, whole, Some(Layout::Home));
        }
        written
    }

    /// Nothing recorded in the list is worth running: it is as if it had not begun (nothing was sent, everything is at home).
    pub(crate) fn forget(&mut self) {
        self.pending.changes.clear();
        self.pending.before.clear();
        self.pending.batch = 0;
        self.waits.clear();
        self.wrote_work = false;
    }

    /// The textures that left home in this segment.
    pub(crate) fn seen(&self) -> Vec<Arc<Tex>> {
        self.states.values().map(|s| s.tex.clone()).collect()
    }

    /// A segment of the engine's ended (no list is open): it says anew what it wants of a texture from here on.
    pub(crate) fn segment(&mut self) {
        debug_assert!(self.states.values().all(|s| s.layouts.now().iter().all(|l| *l == Layout::Home)));
        self.states.clear();
    }

    /// Whether a texture is written by shaders as far as the engine said (for the log).
    #[cfg(test)]
    fn layout(&self, tex: &Tex, subresource: usize) -> Layout {
        self.states.get(&tex.id).map_or(Layout::Home, |s| s.layouts.now()[subresource])
    }

    /// Puts the barriers that wait into the list.
    pub(crate) fn emit(&mut self, list: &ID3D12GraphicsCommandList7) {
        if self.pending.changes.is_empty() {
            if !self.waits.is_empty() {
                self.counts.emitted += u64::from(put(list, &self.waits, &[]));
                self.waits.clear();
                self.pending.before.clear();
                self.pending.batch = 0;
            }
            return;
        }
        let changes_len = self.pending.changes.len();
        let empty_waits = Waits::default();
        let mut full_waits = Waits::default();
        full_waits.all();
        let compute_queue = self.compute_queue;
        let emit_batch = |raw: &mut [Change], waits: &Waits, before: &mut Vec<D3D12_TEXTURE_BARRIER>, after: &mut Vec<D3D12_TEXTURE_BARRIER>, counts: &mut Counts| {
            let of = Change::compact(raw);
            counts.textures += of.len() as u64;
            if let Some(sent) = direct_batch(of, compute_queue, |batch| put(list, waits, batch)) {
                counts.emitted += u64::from(sent);
                return;
            }
            // What hands texels to twins or back has the copy between two barriers: both sides at home, then where they go.
            before.clear();
            after.clear();
            let mut hands = 0u64;
            for c in of {
                if !c.hands_over() {
                    before.push(barrier(c.resource, c.near, c.from, c.to, c.range, compute_queue));
                    continue;
                }
                hands += 1;
                match (c.from, c.to) {
                    (Layout::Written, to) => {
                        before.extend(c.of_twins(Layout::Written, Layout::Home, compute_queue));
                        if to != Layout::Home {
                            after.push(barrier(c.resource, c.near, Layout::Home, to, c.range, compute_queue));
                        }
                    }
                    (from, _) => {
                        if from != Layout::Home {
                            before.push(barrier(c.resource, c.near, from, Layout::Home, c.range, compute_queue));
                        }
                        after.extend(c.of_twins(Layout::Home, Layout::Written, compute_queue));
                    }
                }
            }
            counts.emitted += u64::from(put(list, if hands != 0 { &full_waits } else { waits }, before));
            if hands != 0 {
                of.iter().filter(|c| c.hands_over()).for_each(|c| hand_over(list, c));
                counts.handed += hands;
                counts.emitted += u64::from(put(list, &full_waits, after));
            }
        };
        if self.pending.before.is_empty() {
            emit_batch(&mut self.pending.changes, &self.waits, &mut self.before, &mut self.after, &mut self.counts);
        } else {
            self.pending.before.push(self.pending.batch);
            let starts = &self.pending.before;
            for (n, &from) in starts.iter().enumerate() {
                let to = starts.get(n + 1).copied().unwrap_or(changes_len);
                emit_batch(&mut self.pending.changes[from..to], if n == 0 { &self.waits } else { &empty_waits }, &mut self.before, &mut self.after, &mut self.counts);
            }
            self.pending.before.clear();
        }
        self.pending.changes.clear();
        self.waits.clear();
        self.pending.batch = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{DEPTH, Shape, TARGET, Textures, UNORDERED};

    fn texture(textures: &Textures, mips: u32, slices: u32, format: u32, flags: u32) -> Arc<Tex> {
        Arc::new(textures.make(Shape { dimension: 3, width: 64, height: 64, depth: slices, mips, format, samples: 1, flags }).expect("a texture"))
    }

    #[test]
    fn scoped_work_barriers_pass_debug_layer_on_direct_and_compute_queues() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let uav_tex = texture(&textures, 1, 1, 28, UNORDERED);
        for (kind, compute_queue) in [(D3D12_COMMAND_LIST_TYPE_DIRECT, false), (D3D12_COMMAND_LIST_TYPE_COMPUTE, true)] {
            // SAFETY: valid test command allocator and list of matching queue type.
            unsafe {
                let allocator: ID3D12CommandAllocator = gpu.device.CreateCommandAllocator(kind).unwrap();
                let list: ID3D12GraphicsCommandList7 = gpu.device.CreateCommandList(0, kind, &allocator, None).unwrap();
                let mut t = Tracker::new(compute_queue);
                t.enter();
                assert_eq!(t.waits.is_empty(), skip_enter_fence());
                t.state(&uav_tex, Range::whole(&uav_tex), true, true);
                t.memory_work();
                t.emit(&list);
                t.mark_wrote_work();
                t.leave();
                t.emit(&list);
                list.Close().expect("scoped work and UAV texture barriers accepted by D3D12");
            }
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn read_only_list_skips_leave_memory_work() {
        let mut t = Tracker::new(false);
        t.enter();
        assert!(!t.wrote_work);
        t.leave();
        assert!(t.waits.is_empty(), "read-only list should not queue memory_work() on leave");

        t.enter();
        t.mark_wrote_work();
        t.leave();
        assert!(!t.waits.is_empty(), "UAV/write list must queue memory_work() on leave");

        t.forget();
        t.enter();
        assert!(!t.wrote_work, "enter() must clear wrote_work for the next list");
    }

    #[test]
    fn the_engines_short_ranges_and_barriers_name_the_same_parts() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let t = texture(&textures, 5, 3, 28, TARGET);
        let r = |mips, slices, planes| Range { mips, slices, planes };
        assert_eq!(Range::of_engine([0xffff, 0xffff, 0xffff], &t), r([0, 5], [0, 3], [0, 1]));
        // Level 2 to 3 of slice 1.
        assert_eq!(Range::of_engine([2 | 1 << 5, 2 | 1 << 5, 0x5003], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([2, 2, 1, 1, 0, 1], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([u32::MAX, 0, 0, 0, 0, 0], &t), Range::whole(&t));
        assert_eq!(Range::of_barrier([7, 0, 0, 0, 0, 0], &t), r([2, 1], [1, 1], [0, 1]));
        // Past the end: what there is of it.
        assert_eq!(Range::of_barrier([4, 9, 2, 9, 0, 9], &t), r([4, 1], [2, 1], [0, 1]));
        assert_eq!(r([1, 2], [1, 2], [0, 1]).each(5, 3).collect::<Vec<_>>(), [6, 7, 11, 12]);
    }

    #[test]
    fn disjoint_changes_find_older_entries_after_cancellations() {
        let change = |resource| Change { resource, near: false, twins: [0; 2], of: [1, 1], from: Layout::Home, to: Layout::Target, range: None };
        let home = |resource| Change { from: Layout::Target, to: Layout::Home, ..change(resource) };
        let mut p = Pending::default();
        {
            let mut group = p.disjoint();
            for resource in 1..=3 {
                assert!(!group.push(change(resource)));
            }
            assert_eq!(group.earlier, 0);
        }
        {
            let mut next = p.disjoint();
            // The last entry moves into the first slot and can still cancel.
            assert!(next.push(home(1)));
            assert!(next.push(home(3)));
            assert!(next.push(home(2)));
        }
        assert!(p.changes.is_empty());
        for resource in 1..=3 {
            p.disjoint().push(change(resource));
        }
        let mut next = p.disjoint();
        assert!(!next.push(change(4)));
        // A newer entry moves into the prefix. Its last older neighbour still matters.
        assert!(next.push(home(1)));
        assert!(next.push(home(3)));
        assert_eq!(p.changes, [change(4), change(2)]);
        assert!(p.before.is_empty());
    }

    #[test]
    fn disjoint_mips_split_from_a_whole_texture_only_once() {
        let whole = Change { resource: 7, near: false, twins: [8, 0], of: [4, 1], from: Layout::Home, to: Layout::Written, range: None };
        let mip = |i| Change { range: Some(Range::one(i, 4, 1)), from: Layout::Written, to: Layout::Home, ..whole };
        let mut p = Pending::default();
        p.disjoint().push(whole);
        let mut group = p.disjoint();
        assert!(!group.push(mip(0)));
        assert!(!group.push(mip(2)));
        assert_eq!(p.before, [0]);
        assert_eq!(p.batch, 1);
        assert_eq!(p.changes, [whole, mip(0), mip(2)]);
        // A separate request can touch a mip from the previous group.
        assert!(!p.disjoint().push(Change { from: Layout::Home, to: Layout::Depth, ..mip(0) }));
        assert_eq!(p.changes, [whole, Change { to: Layout::Depth, ..mip(0) }, mip(2)]);
    }

    /// Goes through what a frame does to textures; the debug layer checks every barrier against the ones before it.
    #[test]
    fn textures_leave_home_and_come_back_with_barriers_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let colour = texture(&textures, 4, 2, 28, TARGET | UNORDERED);
        let other = texture(&textures, 1, 1, 10, TARGET);
        let depth = texture(&textures, 1, 1, 45, DEPTH);
        let mut t = Tracker::default();
        let target = |tex: &Arc<Tex>, range, layout| Bound { tex: tex.clone(), range, layout };
        let level = |m| Range { mips: [m, 1], slices: [0, 1], planes: [0, 1] };
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // (The second time level 3 is written already, so its neighbours change one by one, and level 2 in the barrier that waits for it.)
        for calls in [4, 2] {
            t.enter();
            gpu.run(|l| {
                // (A list of barriers alone is something the debug layer remarks on.)
                // SAFETY: a buffer of ours that outlives the run.
                unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                // Shaders write two levels, one is then drawn into and back.
                t.state(&colour, Range { mips: [1, 2], slices: [0, 2], planes: [0, 1] }, true, true);
                t.emit(l);
                assert_eq!((t.layout(&colour, 0), t.layout(&colour, 1), t.layout(&colour, 6)), (Layout::Home, Layout::Written, Layout::Written));
                let planes = |p| Range { mips: [0, 1], slices: [0, 1], planes: [p, 1] };
                let first = [target(&colour, level(1), Layout::Target), target(&depth, planes(0), Layout::DepthRead), target(&depth, planes(1), Layout::Depth)];
                t.bind(&first);
                t.emit(l);
                let before = t.counts.textures;
                t.bind(&first);
                t.emit(l);
                assert_eq!((t.counts.textures, t.layout(&colour, 1)), (before, Layout::Target), "the same targets again cost nothing");
                // The engine reads the level while it is still bound; the next draw takes it back.
                t.state(&colour, level(1), false, true);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Home);
                t.bind(&first);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Target);
                // Another target: the first goes to what was said last, depth stays.
                t.bind(&[target(&other, Range::whole(&other), Layout::Target), first[1].clone(), first[2].clone()]);
                t.emit(l);
                assert_eq!((t.layout(&colour, 1), t.layout(&colour, 2), t.layout(&depth, 0)), (Layout::Home, Layout::Written, Layout::DepthRead));
                t.unbind();
                t.emit(l);
                assert_eq!((t.layout(&other, 0), t.layout(&depth, 1)), (Layout::Home, Layout::Home));
                // Changed twice before a command: one barrier where it is the same part, two calls where it is not.
                let before = (t.counts.emitted, t.counts.textures);
                t.state(&colour, level(2), false, true);
                t.bind(&[target(&colour, level(2), Layout::Target)]);
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.counts.textures - before.1), (1, 1));
                t.unbind();
                t.state(&colour, Range { mips: [1, 3], slices: [0, 1], planes: [0, 1] }, true, true);
                t.visit(&colour, level(2));
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.layout(&colour, 2), t.layout(&colour, 3)), (calls, Layout::Home, Layout::Written));
                t.after_visit(&colour, level(2));
                t.emit(l);
                assert_eq!(t.layout(&colour, 2), Layout::Written);
                t.leave();
                t.emit(l);
            });
            assert!((0..8).all(|i| t.layout(&colour, i) == Layout::Home), "everything is home at the end of a list");
        }
        // The second list began with what shaders write; a new segment does not.
        assert_eq!(t.counts.entered, 1);
        t.segment();
        t.enter();
        assert!(t.pending.changes.is_empty() && t.waits.is_empty() == skip_enter_fence());
        // Without a list only the wish is noted.
        t.state(&colour, level(3), true, false);
        assert!(t.pending.changes.is_empty());
        t.enter();
        assert_eq!(t.pending.changes.len(), 1);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// The card has no depth texture that shaders write: the texels go to another one, and come back when something else is next.
    #[test]
    fn what_shaders_write_of_a_depth_texture_goes_there_and_comes_back() {
        const ROW: u64 = 256;
        const SLICE: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 3, 53, DEPTH | UNORDERED);
        let twin = tex.twins[0].clone().expect("one for shaders to write");
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 6 * SLICE, D3D12_RESOURCE_FLAG_NONE);
        let texels: Vec<u8> = (0..3 * SLICE / 2).flat_map(|i| ((i * 37 + 11) as u16).to_le_bytes()).collect();
        gpu.write_buffer(&bytes, 0, &texels);
        let slice = |s| Range { mips: [0, 1], slices: [s, 1], planes: [0, 1] };
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texel_side = |s: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s },
        };
        let byte_side = |at: u64| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(53), Width: 64, Height: 64, Depth: 1, RowPitch: ROW as u32 },
                },
            },
        };
        // Views of what shaders write, one for each slice: where the processor finds them, and where the card does.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for s in 0..3 {
                let asked = [57, 5, 0, s, 1, 0, 0, 0, 0, 0];
                let (w, _) = tex.view(Some(&asked), true).expect("a view for shaders to write");
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, 0), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, s: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(s * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                l.ClearUnorderedAccessViewUint(card, here, &twin, &[value; 4], &[]);
            }
        };
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole slices, both sides at home.
            (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&texel_side(s), 0, 0, 0, &byte_side(u64::from(s) * SLICE), None) });
            t.memory();
            // Slice 1: from home and home again.
            t.state(&tex, slice(1), true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 1), t.layout(&tex, 0)), (1, Layout::Written, Layout::Home));
            write(l, 1, 0x1234);
            // Said twice before a command, there and back: nothing to do.
            t.state(&tex, slice(1), false, true);
            t.state(&tex, slice(1), true, true);
            t.memory();
            t.emit(l);
            assert_eq!(t.counts.handed, 1);
            t.state(&tex, slice(1), false, true);
            // Slice 2: a target, then written, then a target again, and home with the list's end.
            let target = [Bound { tex: tex.clone(), range: slice(2), layout: Layout::Depth }];
            t.bind(&target);
            t.emit(l);
            t.unbind();
            t.state(&tex, slice(2), true, true);
            t.emit(l);
            write(l, 2, 0x4321);
            t.state(&tex, slice(2), false, false);
            t.bind(&target);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 2)), (4, Layout::Depth));
            t.leave();
            t.emit(l);
        });
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: as above.
                (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&byte_side((3 + u64::from(s)) * SLICE), 0, 0, 0, &texel_side(s), None) });
            });
            let all = gpu.read_buffer(&bytes, 3 * SLICE, 3 * SLICE);
            // (Of each row what the texture has: 128 bytes.)
            move |s: u64, y: u64| all[(s * SLICE + y * ROW) as usize..][..128].to_vec()
        };
        let of = |value: u16| value.to_le_bytes().repeat(64);
        let row = read_back();
        for y in [0, 63] {
            assert_eq!(row(0, y), texels[(y * ROW) as usize..][..128], "nobody wrote the first slice");
            assert_eq!((row(1, y), row(2, y)), (of(0x1234), of(0x4321)));
        }
        // On a compute queue too.
        // SAFETY: objects of our own; the wait returns when the queue is done.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("an allocator");
            let l: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).expect("a list");
            let mut ct = Tracker::new(true);
            ct.enter();
            ct.state(&tex, slice(0), true, true);
            ct.emit(&l);
            write(&l, 0, 0x777);
            ct.leave();
            ct.emit(&l);
            l.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("done");
        }
        let row = read_back();
        assert_eq!((row(0, 0), row(0, 63), row(1, 5), row(2, 5)), (of(0x777), of(0x777), of(0x1234), of(0x4321)));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
    /// Depth with a stencil: compute programs write each half on its own, and the other one keeps what it has.
    #[test]
    fn both_halves_of_depth_with_a_stencil_go_there_and_come_back() {
        const ROW: u64 = 256;
        const PART: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        // Two slices; the parts in the buffer as the texture numbers them: depth, depth, stencil, stencil.
        let tex = texture(&textures, 1, 2, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 8 * PART, D3D12_RESOURCE_FLAG_NONE);
        let mut first = vec![0u8; 4 * PART as usize];
        for i in 0..2 * PART as usize / 4 {
            first[4 * i..][..4].copy_from_slice(&((i % 9973) as f32 / 9973.0).to_le_bytes());
        }
        for (i, b) in first[2 * PART as usize..].iter_mut().enumerate() {
            *b = if i % 256 < 64 { (i * 7 / 3) as u8 } else { 0 };
        }
        gpu.write_buffer(&bytes, 0, &first);
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texels = |part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        let place = |at: u64, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at + u64::from(part) * PART,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if part < 2 { 39 } else { 60 }),
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: ROW as u32,
                    },
                },
            },
        };
        // The views compute programs write through: 16-bit numbers and bytes, as the engine asks for them.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for part in 0..4 {
                let (slice, plane) = (part % 2, part / 2);
                let (w, of) = tex.view(Some(&[[56, 62][plane as usize], 5, 0, slice, 1, plane, 0, 0, 0, 0]), true).expect("a view");
                assert_eq!(of.plane, plane);
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        // A kind of light, as the engine writes it down and compares it, and bits beside it.
        let kind = |k: u32| k as f32 * 1.525_902_2e-5;
        let write = |l: &ID3D12GraphicsCommandList7, part: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(part * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                if part < 2 {
                    l.ClearUnorderedAccessViewFloat(card, here, tex.viewed(true, 0), &[kind(value); 4], &[]);
                } else {
                    l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, 1), &[value; 4], &[]);
                }
            }
        };
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: whole parts, both sides at home.
                (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&place(4 * PART, p), 0, 0, 0, &texels(p), None) });
            });
            let all = gpu.read_buffer(&bytes, 4 * PART, 4 * PART);
            // (Of each row what the part has.)
            move |part: usize, y: usize| all[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec()
        };
        let before = |part: usize, y: usize| first[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec();
        let depth = |k: u32| kind(k).to_le_bytes().repeat(64);
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole parts, both sides at home.
            (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&texels(p), 0, 0, 0, &place(0, p), None) });
            t.memory();
            // The stencil of the second slice alone, then both halves of the first.
            t.state(&tex, Range { mips: [0, 1], slices: [1, 1], planes: [1, 1] }, true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 3), t.layout(&tex, 1)), (1, Layout::Written, Layout::Home));
            write(l, 3, 0x85);
            t.state(&tex, Range { mips: [0, 1], slices: [0, 1], planes: [0, 2] }, true, true);
            t.emit(l);
            write(l, 0, 3);
            write(l, 2, 7);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 31, 63] {
            assert_eq!((row(0, y), row(2, y)), (depth(3), vec![7; 64]), "row {y}: both halves written");
            assert_eq!((row(1, y), row(3, y)), (before(1, y), vec![0x85; 64]), "row {y}: the stencil alone");
        }
        // All of it at once, of which one part is written, on its way to be a target that is only compared.
        t.segment();
        t.enter();
        gpu.run(|l| {
            t.state(&tex, Range::whole(&tex), true, true);
            t.emit(l);
            write(l, 1, 254);
            t.state(&tex, Range::whole(&tex), false, false);
            t.bind(&[Bound { tex: tex.clone(), range: Range::whole(&tex), layout: Layout::DepthRead }]);
            t.emit(l);
            assert_eq!(t.layout(&tex, 1), Layout::DepthRead);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 63] {
            assert_eq!((row(0, y), row(1, y), row(2, y), row(3, y)), (depth(3), depth(254), vec![7; 64], vec![0x85; 64]), "row {y}");
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    fn told(t: &Tracker) -> Vec<D3D12_BARRIER_LAYOUT> {
        t.pending.changes.iter().map(|c| c.to.api(c.near)).collect()
    }

    #[test]
    fn targets_and_depth_rest_in_direct_queue_common_on_one_queue() {
        let Some(gpu) = Gpu::get() else { return };
        for (one, rest) in [(true, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON), (false, D3D12_BARRIER_LAYOUT_COMMON)] {
            let textures = Textures::new(&gpu.device).expect("textures").on_one_queue(one);
            let colour = texture(&textures, 1, 1, 28, TARGET | UNORDERED);
            let depth = texture(&textures, 1, 1, 45, DEPTH);
            let uav_only = texture(&textures, 1, 1, 28, UNORDERED);
            assert_eq!((colour.near, depth.near, uav_only.near), (one, one, false));
            let mut t = Tracker::default();
            let whole = |tex: &Arc<Tex>, layout| Bound { tex: tex.clone(), range: Range::whole(tex), layout };
            t.bind(&[whole(&colour, Layout::Target), whole(&depth, Layout::Depth)]);
            t.forget();
            t.unbind();
            assert_eq!(told(&t), [rest; 2], "one queue: {one}");
            t.forget();
            t.open(&colour);
            t.open(&depth);
            assert_eq!(told(&t), if one { vec![D3D12_BARRIER_LAYOUT_COMMON; 2] } else { vec![] });
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn depth_twins_and_open_pass_debug_layer_when_near() {
        let Some(gpu) = Gpu::get() else { return };
        for one in [true, false] {
            let textures = Textures::new(&gpu.device).expect("textures").on_one_queue(one);
            let colour = texture(&textures, 1, 1, 28, TARGET | UNORDERED);
            let depth = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
            assert!(depth.twins[0].is_some());
            let mut t = Tracker::default();
            t.enter();
            gpu.run(|l| {
                t.bind(&[Bound { tex: colour.clone(), range: Range::whole(&colour), layout: Layout::Target }]);
                t.state(&depth, Range::whole(&depth), true, true);
                t.emit(l);
                let handed = t.counts.handed;
                t.open(&colour);
                t.open(&depth);
                t.emit(l);
                assert!(t.counts.handed > handed, "one queue: {one}");
                t.after_visit(&colour, Range::whole(&colour));
                t.after_visit(&depth, Range::whole(&depth));
                t.memory();
                t.leave();
                t.emit(l);
            });
            assert_eq!((t.layout(&colour, 0), t.layout(&depth, 0)), (Layout::Home, Layout::Home));
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
